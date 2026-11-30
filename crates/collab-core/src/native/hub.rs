//! The control channel between an editor and a Collate hub: who you are, your teams and their
//! documents. A hub is one always-on process on a machine the studio chooses. It answers these
//! requests and hosts each document's room; the room traffic itself uses the peer transport.
//!
//! Every request arrives on an authenticated, encrypted connection, so the hub knows which
//! device is asking. Signing in ties that device's key to an email address.

use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use iroh::{
    Endpoint, EndpointAddr, RelayMode, SecretKey,
    endpoint::{Connection, presets},
};
use serde::{Deserialize, Serialize};
use std::{
    sync::{Arc, Mutex, mpsc as std_mpsc},
    thread,
    time::Duration,
};
use tokio::{
    runtime::Builder,
    sync::{Semaphore, mpsc, oneshot},
    time::{interval, timeout},
};
use tokio_util::sync::CancellationToken;

use super::{Identity, actor, host::advertised_address, wire};
use crate::ActorId;

const ALPN: &[u8] = b"collate/hub/1";
const PREFIX: &str = "collate-hub:";
const MAX_ADDRESS: usize = 4096;
/// The largest document a publish may carry: a room's artwork limit and its layout.
pub const MAX_BODY: u64 = (1024 + 8) * 1024 * 1024;
const CHUNK: usize = 32 * 1024;
const CONNECT_TIMEOUT: Duration = Duration::from_secs(12);
const REPLY_TIMEOUT: Duration = Duration::from_secs(90);
/// A stalled upload gives up after this long without one chunk arriving.
const CHUNK_TIMEOUT: Duration = Duration::from_secs(60);
const MAX_CONNECTIONS: usize = 128;

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct Account {
    pub id: String,
    pub email: String,
    pub name: String,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct Member {
    pub email: String,
    /// Empty until the person has signed in once.
    pub name: String,
    pub owner: bool,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct Team {
    pub id: String,
    pub name: String,
    pub members: Vec<Member>,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct Document {
    pub id: String,
    pub team: String,
    pub title: String,
    /// The email of the person who added it. They and the team's owners decide who else opens it.
    pub owner: String,
    /// The emails of the other team members who can open it.
    pub people: Vec<String>,
    /// Seconds since the Unix epoch.
    pub updated: u64,
    /// The names of the people in the document now.
    pub editing: Vec<String>,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub enum Request {
    /// Send a sign-in code to this address.
    SignIn {
        email: String,
        name: String,
    },
    /// Trade a code for this device being signed in: the one mailed to the address, or a
    /// one-time code a teammate was given for it. `name` names a new account.
    Verify {
        email: String,
        name: String,
        code: String,
    },
    /// A one-time sign-in code for a member of the team, to hand over in any chat. It is how a
    /// hub without mail lets people in, and how someone signs in on another computer.
    Pass {
        team: String,
        email: String,
    },
    SignOut,
    /// The signed-in account and its teams.
    Me,
    CreateTeam {
        name: String,
    },
    Invite {
        team: String,
        email: String,
    },
    RemoveMember {
        team: String,
        email: String,
    },
    Documents {
        team: String,
    },
    /// Add the document in the request body to a team and keep it online.
    Publish {
        team: String,
        title: String,
    },
    /// Let a team member open the document, or stop letting them.
    Share {
        document: String,
        email: String,
        allow: bool,
    },
    /// Start the document's room if it is asleep and answer with a way in.
    Open {
        document: String,
    },
    Delete {
        document: String,
    },
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub enum Response {
    CodeSent,
    /// `account` is `None` for a device that is not signed in.
    Session {
        account: Option<Account>,
        teams: Vec<Team>,
        /// Whether the hub can email sign-in codes. Without mail, people sign in with a code
        /// from a teammate.
        mail: bool,
    },
    Documents {
        team: String,
        documents: Vec<Document>,
    },
    Published(Document),
    /// A one-time sign-in code for `email`.
    Pass {
        email: String,
        code: String,
    },
    Opened {
        document: String,
        invitation: String,
    },
    Failed(String),
}

#[derive(Deserialize, Serialize)]
struct Envelope {
    request: Request,
    body: u64,
}

/// Where a hub can be reached, as the text an operator hands to their team.
#[derive(Deserialize, Serialize)]
struct Address {
    address: EndpointAddr,
    relay: bool,
}

impl Address {
    fn parse(text: &str) -> Result<Self, String> {
        let error = || "Use the server address from your Collate hub.".to_owned();
        let payload = text.trim().strip_prefix(PREFIX).ok_or_else(error)?;
        if payload.is_empty() || payload.len() > MAX_ADDRESS {
            return Err(error());
        }
        let bytes = URL_SAFE_NO_PAD.decode(payload).map_err(|_| error())?;
        let address: Self = match postcard::take_from_bytes(&bytes) {
            Ok((address, [])) => address,
            _ => return Err(error()),
        };
        if !address.valid() {
            return Err(error());
        }
        Ok(address)
    }

    fn code(&self) -> Option<String> {
        let payload = URL_SAFE_NO_PAD.encode(postcard::to_allocvec(self).ok()?);
        (self.valid() && payload.len() <= MAX_ADDRESS).then(|| format!("{PREFIX}{payload}"))
    }

    fn valid(&self) -> bool {
        (self.relay || self.address.ip_addrs().next().is_some())
            && self.address.addrs.len() <= wire::MAX_TICKET_ADDRESSES
            && self.address.addrs.iter().all(|addr| addr.is_ip() || self.relay && addr.is_relay())
            && self.address.ip_addrs().all(|addr| addr.port() != 0 && !addr.ip().is_unspecified())
    }
}

/// The hub a server address names, without connecting to it.
pub fn hub_identity(address: &str) -> Result<ActorId, String> {
    Address::parse(address).map(|address| actor(address.address.id))
}

/// Unpredictable bytes for identifiers and sign-in codes.
pub fn random_bytes() -> [u8; 32] {
    SecretKey::generate().to_bytes()
}

async fn bind(identity: Identity, relay: bool, port: Option<u16>) -> Result<Endpoint, String> {
    let builder = if relay { Endpoint::builder(presets::N0) } else { Endpoint::builder(presets::Minimal).relay_mode(RelayMode::Disabled) };
    let builder = match port {
        Some(port) => builder
            .clear_ip_transports()
            .bind_addr((std::net::Ipv4Addr::UNSPECIFIED, port))
            .and_then(|b| b.bind_addr_with_opts((std::net::Ipv6Addr::UNSPECIFIED, port), iroh::endpoint::BindOpts::default().set_is_required(false)))
            .map_err(|_| "Invalid hub bind address.")?
            .alpns(vec![ALPN.into()]),
        None => builder,
    };
    builder.secret_key(identity.0).bind().await.map_err(|_| "Could not start hub networking.".into())
}

struct Job {
    id: u64,
    request: Request,
    body: Vec<u8>,
}

/// An editor's line to its hub. Requests are answered in order; poll [`HubClient::try_reply`]
/// from the interface thread.
pub struct HubClient {
    jobs: mpsc::UnboundedSender<Job>,
    replies: std_mpsc::Receiver<(u64, Result<Response, String>)>,
    next: u64,
    stopping: CancellationToken,
}

impl HubClient {
    pub fn connect(address: &str, identity: Identity) -> Result<Self, String> {
        let address = Address::parse(address)?;
        let (jobs, inbox) = mpsc::unbounded_channel();
        let (report, replies) = std_mpsc::channel();
        let stopping = CancellationToken::new();
        let stop = stopping.clone();
        let runtime = Builder::new_current_thread().enable_all().build().map_err(|_| "Could not initialize hub networking.")?;
        thread::Builder::new()
            .name("collate-hub-client".into())
            .spawn(move || {
                runtime.block_on(async {
                    tokio::select! {
                        _ = stop.cancelled() => {},
                        _ = client(address, identity, inbox, report) => {},
                    }
                });
            })
            .map_err(|_| "Could not start hub networking.")?;
        Ok(Self { jobs, replies, next: 0, stopping })
    }

    /// Queue a request and answer with the number its reply will carry.
    pub fn send(&mut self, request: Request) -> u64 {
        self.send_with_body(request, Vec::new())
    }

    pub fn send_with_body(&mut self, request: Request, body: Vec<u8>) -> u64 {
        self.next += 1;
        // A closed worker answers nothing; the caller's own timeout reports the hub as unreachable.
        let _ = self.jobs.send(Job { id: self.next, request, body });
        self.next
    }

    pub fn try_reply(&mut self) -> Option<(u64, Result<Response, String>)> {
        self.replies.try_recv().ok()
    }
}

impl Drop for HubClient {
    fn drop(&mut self) {
        self.stopping.cancel();
    }
}

async fn client(
    address: Address,
    identity: Identity,
    mut inbox: mpsc::UnboundedReceiver<Job>,
    report: std_mpsc::Sender<(u64, Result<Response, String>)>,
) {
    let endpoint = match bind(identity, address.relay, None).await {
        Ok(endpoint) => endpoint,
        Err(error) => {
            while let Some(job) = inbox.recv().await {
                let _ = report.send((job.id, Err(error.clone())));
            }
            return;
        }
    };
    let mut connection: Option<Connection> = None;
    while let Some(job) = inbox.recv().await {
        let mut result = Err("Could not reach the Collate hub.".to_owned());
        // A connection that went quiet is replaced once before the request is given up.
        for _ in 0..2 {
            if connection.is_none() {
                connection = timeout(CONNECT_TIMEOUT, endpoint.connect(address.address.clone(), ALPN)).await.ok().and_then(Result::ok);
            }
            let Some(open) = &connection else { break };
            match call(open, &job).await {
                Ok(response) => {
                    result = Ok(response);
                    break;
                }
                Err(_) => connection = None,
            }
        }
        if report.send((job.id, result)).is_err() {
            break;
        }
    }
    endpoint.close().await;
}

async fn call(connection: &Connection, job: &Job) -> Result<Response, String> {
    let streams =
        timeout(CONNECT_TIMEOUT, connection.open_bi()).await.map_err(|_| "The hub did not answer.")?.map_err(|_| "The hub connection closed.")?;
    let (mut output, mut input) = wire::framed(streams);
    wire::write(&mut output, &Envelope { request: job.request.clone(), body: job.body.len() as u64 }, CONNECT_TIMEOUT).await?;
    for chunk in job.body.chunks(CHUNK) {
        wire::write(&mut output, &chunk, CHUNK_TIMEOUT).await?;
    }
    timeout(REPLY_TIMEOUT, wire::read(&mut input)).await.map_err(|_| "The hub did not answer.")?
}

/// One request waiting for the hub's answer.
pub struct Call {
    /// The device that asked, as authenticated by the connection.
    pub device: ActorId,
    pub request: Request,
    pub body: Vec<u8>,
    reply: oneshot::Sender<Response>,
}

impl Call {
    pub fn reply(self, response: Response) {
        let _ = self.reply.send(response);
    }
}

/// The hub's side of the control channel. Dropping it closes the endpoint.
pub struct HubListener {
    calls: std_mpsc::Receiver<Call>,
    address: Arc<Mutex<Option<String>>>,
    failure: Arc<Mutex<Option<String>>>,
    stopping: CancellationToken,
}

impl HubListener {
    /// Listen on a fixed UDP port. With `relay`, the hub is also reachable through the public
    /// iroh relays, which lets a machine behind a home or office router serve its team.
    pub fn bind(identity: Identity, relay: bool, port: u16) -> Result<Self, String> {
        let (report, calls) = std_mpsc::channel();
        let address = Arc::new(Mutex::new(None));
        let failure = Arc::new(Mutex::new(None));
        let stopping = CancellationToken::new();
        let (published, failed, stop) = (address.clone(), failure.clone(), stopping.clone());
        let runtime = Builder::new_current_thread().enable_all().build().map_err(|_| "Could not initialize hub networking.")?;
        thread::Builder::new()
            .name("collate-hub".into())
            .spawn(move || {
                let result = runtime.block_on(async {
                    tokio::select! {
                        _ = stop.cancelled() => Ok(()),
                        result = listen(identity, relay, port, report, published) => result,
                    }
                });
                if let (Err(error), Ok(mut failure)) = (result, failed.lock()) {
                    *failure = Some(error);
                }
            })
            .map_err(|_| "Could not start hub networking.")?;
        Ok(Self { calls, address, failure, stopping })
    }

    /// The address to give to editors, once the hub knows how it can be reached.
    pub fn address(&self) -> Option<String> {
        self.address.lock().ok().and_then(|address| address.clone())
    }

    /// Why the listener stopped, if it has.
    pub fn failure(&self) -> Option<String> {
        self.failure.lock().ok().and_then(|failure| failure.clone())
    }

    pub fn try_call(&self) -> Option<Call> {
        self.calls.try_recv().ok()
    }
}

impl Drop for HubListener {
    fn drop(&mut self) {
        self.stopping.cancel();
    }
}

async fn listen(
    identity: Identity,
    relay: bool,
    port: u16,
    report: std_mpsc::Sender<Call>,
    published: Arc<Mutex<Option<String>>>,
) -> Result<(), String> {
    let endpoint = bind(identity, relay, Some(port)).await?;
    if relay {
        let _ = timeout(Duration::from_secs(4), endpoint.online()).await;
    }
    let seats = Arc::new(Semaphore::new(MAX_CONNECTIONS));
    let mut address_check = interval(Duration::from_secs(3));
    loop {
        tokio::select! {
            _ = address_check.tick() => {
                let code = Address { address: advertised_address(&endpoint), relay }.code();
                if let (Some(code), Ok(mut published)) = (code, published.lock()) {
                    *published = Some(code);
                }
            }
            incoming = endpoint.accept() => {
                let Some(incoming) = incoming else { return Err("The hub endpoint closed.".into()) };
                let Ok(seat) = seats.clone().try_acquire_owned() else { continue };
                let report = report.clone();
                tokio::spawn(async move {
                    let _seat = seat;
                    if let Ok(Ok(connection)) = timeout(CONNECT_TIMEOUT, incoming).await {
                        serve(connection, report).await;
                    }
                });
            }
        }
    }
}

async fn serve(connection: Connection, report: std_mpsc::Sender<Call>) {
    let device = actor(connection.remote_id());
    while let Ok(streams) = connection.accept_bi().await {
        let report = report.clone();
        tokio::spawn(async move {
            let (mut output, mut input) = wire::framed(streams);
            let response = match receive(&mut input).await {
                Ok((request, body)) => {
                    let (reply, answer) = oneshot::channel();
                    match report.send(Call { device, request, body, reply }) {
                        Ok(()) => timeout(REPLY_TIMEOUT, answer)
                            .await
                            .ok()
                            .and_then(Result::ok)
                            .unwrap_or_else(|| Response::Failed("The hub is busy. Try again.".into())),
                        Err(_) => Response::Failed("The hub is shutting down.".into()),
                    }
                }
                Err(error) => Response::Failed(error),
            };
            if wire::write(&mut output, &response, CONNECT_TIMEOUT).await.is_ok() {
                let _ = output.get_mut().finish();
                let _ = timeout(Duration::from_secs(2), output.get_mut().stopped()).await;
            }
        });
    }
}

async fn receive(input: &mut wire::Input) -> Result<(Request, Vec<u8>), String> {
    let envelope: Envelope = timeout(CONNECT_TIMEOUT, wire::read(input)).await.map_err(|_| "The request did not arrive.")??;
    if envelope.body > MAX_BODY {
        return Err("The document is too large for the hub.".into());
    }
    let mut body = Vec::new();
    body.try_reserve_exact(envelope.body as usize).map_err(|_| "The hub is out of memory for this document.")?;
    while (body.len() as u64) < envelope.body {
        let chunk: Vec<u8> = timeout(CHUNK_TIMEOUT, wire::read(input)).await.map_err(|_| "The upload stalled.")??;
        if chunk.is_empty() || body.len() + chunk.len() > envelope.body as usize {
            return Err("The upload does not match its announced size.".into());
        }
        body.extend_from_slice(&chunk);
    }
    Ok((envelope.request, body))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Instant;

    fn wait<T>(mut poll: impl FnMut() -> Option<T>) -> T {
        let deadline = Instant::now() + Duration::from_secs(20);
        loop {
            if let Some(value) = poll() {
                return value;
            }
            assert!(Instant::now() < deadline, "the hub did not answer");
            thread::sleep(Duration::from_millis(5));
        }
    }

    #[test]
    fn a_request_reaches_the_hub_with_its_body_and_the_callers_device_key() {
        let hub = HubListener::bind(Identity::generate(), false, 0).unwrap();
        let address = wait(|| hub.address());
        let device = Identity::generate();
        let expected = device.actor();
        let mut client = HubClient::connect(&address, device).unwrap();
        // Larger than one chunk, so the hub has to put the pieces back together.
        let body: Vec<u8> = (0..CHUNK * 3 + 17).map(|i| (i % 251) as u8).collect();
        let sent = client.send_with_body(Request::Publish { team: "t".into(), title: "Book".into() }, body.clone());
        let call = wait(|| hub.try_call());
        assert_eq!(call.device, expected);
        assert_eq!(call.body, body);
        assert!(matches!(&call.request, Request::Publish { title, .. } if title == "Book"));
        call.reply(Response::Failed("no such team".into()));
        let (id, reply) = wait(|| client.try_reply());
        assert_eq!(id, sent);
        assert!(matches!(reply, Ok(Response::Failed(reason)) if reason == "no such team"));
    }

    #[test]
    fn an_address_from_somewhere_else_is_refused_before_connecting() {
        assert!(HubClient::connect("codesign-peer:AAAA", Identity::generate()).is_err());
        assert!(hub_identity("collate-hub:").is_err());
    }
}
