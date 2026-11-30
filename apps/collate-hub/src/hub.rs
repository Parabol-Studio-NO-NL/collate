//! What a hub knows and decides: accounts, sign-in codes, teams, their documents, and the rooms
//! it keeps running. Everything here runs on one thread, one request at a time.
use std::collections::BTreeMap;
use std::fs;
use std::os::unix::fs::DirBuilderExt;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use craft_atomic::{NewFilePermissions, WriteOptions};
use designcraft_collab_core::{
    ActorId,
    hub::{Account, Call, Document, Member, Request, Response, Team, random_bytes},
};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::directory;
use crate::mail::Mailer;
use crate::room_server::Server;

const CODE_LIFETIME: Duration = Duration::from_secs(10 * 60);
const CODE_ATTEMPTS: u8 = 5;
const CODE_INTERVAL: Duration = Duration::from_secs(20);
/// How long a code handed over by a teammate stays usable, in seconds.
const PASS_LIFETIME: u64 = 7 * 24 * 60 * 60;
/// Letters and digits that cannot be mistaken for each other when read out or retyped.
const PASS_ALPHABET: &[u8; 32] = b"ABCDEFGHJKLMNPQRSTUVWXYZ23456789";
const PASS_LENGTH: usize = 10;
/// A room with nobody in it is put to sleep after this long. Its edits are already on disk.
const ROOM_IDLE: Duration = Duration::from_secs(15 * 60);
const OPEN_TIMEOUT: Duration = Duration::from_secs(20);
const SAVE_INTERVAL: Duration = Duration::from_secs(5);
const MAX_NAME: usize = 60;
const MAX_TEAM_MEMBERS: usize = 200;

#[derive(Clone, Deserialize, Serialize)]
struct AccountRecord {
    id: String,
    email: String,
    name: String,
}

#[derive(Clone, Deserialize, Serialize)]
struct MemberRecord {
    email: String,
    owner: bool,
}

#[derive(Clone, Deserialize, Serialize)]
struct TeamRecord {
    id: String,
    name: String,
    members: Vec<MemberRecord>,
}

#[derive(Clone, Deserialize, Serialize)]
struct DocumentRecord {
    id: String,
    team: String,
    title: String,
    updated: u64,
    /// The email of the account that published it.
    owner: String,
    /// The other team members it is shared with.
    #[serde(default)]
    people: Vec<String>,
}

/// Everything the hub keeps between restarts, apart from the rooms' own directories.
#[derive(Default, Deserialize, Serialize)]
struct State {
    accounts: Vec<AccountRecord>,
    /// A signed-in device's key, in hex, and the account it acts for.
    devices: BTreeMap<String, String>,
    teams: Vec<TeamRecord>,
    documents: Vec<DocumentRecord>,
    /// One-time sign-in codes handed to a person by a teammate, by digest, never in the clear.
    #[serde(default)]
    passes: Vec<PassRecord>,
}

#[derive(Clone, Deserialize, Serialize)]
struct PassRecord {
    email: String,
    /// SHA-256 of the code, in hex.
    digest: String,
    /// Seconds since the Unix epoch.
    expires: u64,
}

struct PendingCode {
    code: String,
    name: String,
    device: ActorId,
    sent: Instant,
    attempts: u8,
}

struct ActiveRoom {
    server: Server,
    revision: u64,
    empty_since: Option<Instant>,
}

pub(crate) struct Hub {
    dir: PathBuf,
    relay: bool,
    invite_only: bool,
    mailer: Mailer,
    state: State,
    codes: BTreeMap<String, PendingCode>,
    /// Wrong guesses at each address's handed-over code since it was made.
    pass_misses: BTreeMap<String, u8>,
    /// While the hub has no accounts: a code the first person signs in with, from the hub's log.
    setup: Option<String>,
    rooms: BTreeMap<String, ActiveRoom>,
    opening: Vec<(String, Call, Instant)>,
    dirty: bool,
    saved: Instant,
}

fn now() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |elapsed| elapsed.as_secs())
}

fn new_id() -> String {
    random_bytes()[..10].iter().map(|byte| format!("{byte:02x}")).collect()
}

/// A lower-case address made only of the characters mail addresses ordinarily use. The hub
/// puts addresses in file names and hands them to the operator's mail command, so anything
/// else is refused. Whether the address exists is the mail's business.
fn email(text: &str) -> Result<String, String> {
    let text = text.trim().to_lowercase();
    let plain = |part: &str, extra: &str| !part.is_empty() && part.chars().all(|c| c.is_ascii_alphanumeric() || extra.contains(c));
    let well_formed = text.len() <= 254
        && text.split_once('@').is_some_and(|(user, host)| {
            plain(user, "._%+-")
                && plain(host, ".-")
                && host.contains('.')
                && !host.starts_with(['.', '-'])
                && !host.ends_with(['.', '-'])
                && !host.contains("..")
        });
    if well_formed { Ok(text) } else { Err("Enter an email address.".into()) }
}

fn name(text: &str, what: &str) -> Result<String, String> {
    let text = text.trim();
    if text.is_empty() || text.chars().count() > MAX_NAME || text.chars().any(char::is_control) {
        return Err(format!("Enter a {what} of up to {MAX_NAME} characters."));
    }
    Ok(text.to_owned())
}

/// A fresh code to hand over: ten characters from [`PASS_ALPHABET`], shown as two groups.
fn new_pass() -> String {
    // 256 is a multiple of the alphabet's 32 letters, so every letter is equally likely.
    let letters: String = random_bytes()[..PASS_LENGTH].iter().map(|byte| char::from(PASS_ALPHABET[usize::from(*byte) % 32])).collect();
    format!("{}-{}", &letters[..PASS_LENGTH / 2], &letters[PASS_LENGTH / 2..])
}

/// The digest a handed-over code is kept as, from the code however it was typed.
fn pass_digest(code: &str) -> String {
    let typed: String = code.chars().filter(char::is_ascii_alphanumeric).map(|c| c.to_ascii_uppercase()).collect();
    Sha256::digest(typed.as_bytes()).iter().map(|byte| format!("{byte:02x}")).collect()
}

fn failed(error: impl Into<String>) -> Response {
    Response::Failed(error.into())
}

impl Hub {
    pub(crate) fn open(dir: &Path, relay: bool, invite_only: bool, mailer: Mailer) -> Result<Self, String> {
        for folder in [dir.to_owned(), dir.join("rooms"), dir.join("removed")] {
            match fs::DirBuilder::new().mode(0o700).create(&folder) {
                Ok(()) => {}
                Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {}
                Err(error) => return Err(format!("{}: {error}", folder.display())),
            }
        }
        let state = match fs::read(dir.join("hub.json")) {
            Ok(bytes) => serde_json::from_slice(&bytes).map_err(|error| format!("hub.json: {error}"))?,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => State::default(),
            Err(error) => return Err(format!("hub.json: {error}")),
        };
        Ok(Self {
            dir: dir.to_owned(),
            relay,
            invite_only,
            mailer,
            state,
            codes: BTreeMap::new(),
            pass_misses: BTreeMap::new(),
            setup: None,
            rooms: BTreeMap::new(),
            opening: Vec::new(),
            dirty: false,
            saved: Instant::now(),
        })
    }

    fn save(&mut self) -> Result<(), String> {
        let bytes = serde_json::to_vec_pretty(&self.state).map_err(|error| error.to_string())?;
        WriteOptions::default()
            .with_new_file_permissions(NewFilePermissions::Private)
            .atomic_write(&self.dir.join("hub.json"), &bytes)
            .map_err(|error| format!("hub.json: {error}"))?;
        self.dirty = false;
        self.saved = Instant::now();
        Ok(())
    }

    /// Whether sign-in codes go out by mail, rather than into a folder only the operator reads.
    fn mails(&self) -> bool {
        matches!(self.mailer, Mailer::Command(_))
    }

    /// The code the first person signs in with, while the hub has no accounts. It changes each
    /// time the hub starts and stops working once someone has signed in.
    pub(crate) fn setup_code(&mut self) -> Option<String> {
        if !self.state.accounts.is_empty() {
            return None;
        }
        Some(self.setup.get_or_insert_with(new_pass).clone())
    }

    /// Whether `code` is a usable handed-over code for `address`. A wrong guess counts against
    /// it, and enough of them throw it away.
    fn take_pass(&mut self, address: &str, code: &str) -> bool {
        let digest = pass_digest(code);
        if self.state.accounts.is_empty() && self.setup.as_deref().is_some_and(|setup| pass_digest(setup) == digest) {
            self.setup = None;
            return true;
        }
        let Some(index) = self.state.passes.iter().position(|pass| pass.email == address && pass.expires > now()) else { return false };
        if self.state.passes[index].digest == digest {
            self.state.passes.remove(index);
            self.pass_misses.remove(address);
            self.dirty = true;
            return true;
        }
        let misses = self.pass_misses.entry(address.to_owned()).or_default();
        *misses += 1;
        if *misses >= CODE_ATTEMPTS {
            self.pass_misses.remove(address);
            self.state.passes.remove(index);
            self.dirty = true;
        }
        false
    }

    fn account(&self, device: ActorId) -> Option<&AccountRecord> {
        let id = self.state.devices.get(&device.to_string())?;
        self.state.accounts.iter().find(|account| &account.id == id)
    }

    fn signed_in(&self, device: ActorId) -> Result<AccountRecord, String> {
        self.account(device).cloned().ok_or_else(|| "Sign in first.".into())
    }

    fn team_of(&self, team: &str, email: &str) -> Result<&TeamRecord, String> {
        self.state.teams.iter().find(|t| t.id == team && t.members.iter().any(|m| m.email == email)).ok_or_else(|| "You are not in that team.".into())
    }

    /// Whether `email` runs the team: an owner sees and manages every document in it.
    fn owns_team(&self, team: &str, email: &str) -> bool {
        self.state.teams.iter().any(|t| t.id == team && t.members.iter().any(|m| m.email == email && m.owner))
    }

    fn can_open(&self, record: &DocumentRecord, email: &str) -> bool {
        self.team_of(&record.team, email).is_ok()
            && (record.owner == email || record.people.iter().any(|p| p == email) || self.owns_team(&record.team, email))
    }

    fn document_for(&self, document: &str, email: &str) -> Result<&DocumentRecord, String> {
        let record = self.state.documents.iter().find(|d| d.id == document).ok_or("That document is no longer on the hub.")?;
        if self.can_open(record, email) { Ok(record) } else { Err("That document has not been shared with you.".into()) }
    }

    fn manages(&self, record: &DocumentRecord, email: &str) -> bool {
        record.owner == email || self.owns_team(&record.team, email)
    }

    fn documents(&self, team: &str, email: &str) -> Response {
        let mut documents: Vec<Document> =
            self.state.documents.iter().filter(|d| d.team == team && self.can_open(d, email)).map(|d| self.listed(d)).collect();
        documents.sort_by(|a, b| b.updated.cmp(&a.updated).then_with(|| a.title.cmp(&b.title)));
        Response::Documents { team: team.to_owned(), documents }
    }

    /// Close a document's room and change its access, so a way in handed out earlier stops working.
    fn lock_out(&mut self, document: &str) {
        self.rooms.remove(document);
        if let Err(error) = directory::rotate_invite(&self.room_dir(document)) {
            eprintln!("Could not change the access to document {document}: {error}");
        }
    }

    fn room_dir(&self, document: &str) -> PathBuf {
        self.dir.join("rooms").join(document)
    }

    fn session(&self, device: ActorId) -> Response {
        let mail = self.mails();
        let Some(account) = self.account(device) else { return Response::Session { account: None, teams: Vec::new(), mail } };
        let teams = self
            .state
            .teams
            .iter()
            .filter(|team| team.members.iter().any(|member| member.email == account.email))
            .map(|team| Team {
                id: team.id.clone(),
                name: team.name.clone(),
                members: team
                    .members
                    .iter()
                    .map(|member| Member {
                        name: self.state.accounts.iter().find(|a| a.email == member.email).map_or_else(String::new, |a| a.name.clone()),
                        email: member.email.clone(),
                        owner: member.owner,
                    })
                    .collect(),
            })
            .collect();
        Response::Session { account: Some(Account { id: account.id.clone(), email: account.email.clone(), name: account.name.clone() }), teams, mail }
    }

    fn listed(&self, record: &DocumentRecord) -> Document {
        Document {
            id: record.id.clone(),
            team: record.team.clone(),
            title: record.title.clone(),
            owner: record.owner.clone(),
            people: record.people.clone(),
            updated: record.updated,
            editing: self.rooms.get(&record.id).map_or_else(Vec::new, |room| room.server.people()),
        }
    }

    /// Answer one request. `Open` may answer later, once the room has an address.
    pub(crate) fn handle(&mut self, call: Call) {
        let device = call.device;
        if let Request::Open { document } = &call.request {
            let document = document.clone();
            match self.wake(device, &document) {
                Ok(()) => self.opening.push((document, call, Instant::now())),
                Err(error) => call.reply(failed(error)),
            }
            return;
        }
        let response = match self.answer(device, &call.request, &call.body) {
            Ok(response) => response,
            Err(error) => failed(error),
        };
        if self.dirty
            && let Err(error) = self.save()
        {
            eprintln!("Could not save the hub's records: {error}");
            call.reply(failed("The hub could not save that. Try again."));
            return;
        }
        call.reply(response);
    }

    fn answer(&mut self, device: ActorId, request: &Request, body: &[u8]) -> Result<Response, String> {
        match request {
            Request::SignIn { email: address, name: display } => {
                let address = email(address)?;
                let known = self.state.accounts.iter().any(|a| a.email == address);
                let display = if known && display.trim().is_empty() { String::new() } else { name(display, "name")? };
                let invited = self.state.teams.iter().any(|team| team.members.iter().any(|member| member.email == address));
                if self.invite_only && !known && !invited && !self.state.accounts.is_empty() {
                    return Err("This hub is for invited people. Ask a team owner to add your email.".into());
                }
                if self.codes.get(&address).is_some_and(|pending| pending.sent.elapsed() < CODE_INTERVAL) {
                    return Err("A code was just sent. Check your mail, or try again in a moment.".into());
                }
                let random = random_bytes();
                let digits = u32::from_le_bytes([random[0], random[1], random[2], random[3]]) % 1_000_000;
                let code = format!("{digits:06}");
                self.mailer.send(
                    &address,
                    "Your Collate sign-in code",
                    &format!("Your Collate sign-in code is {code}\n\nIt works for 10 minutes, on the computer that asked for it.\nIf you did not ask for it, ignore this message.\n"),
                )?;
                self.codes.insert(address, PendingCode { code, name: display, device, sent: Instant::now(), attempts: 0 });
                Ok(Response::CodeSent)
            }
            Request::Verify { email: address, name: display, code } => {
                let address = email(address)?;
                let wrong = || "That code is not right, or it has expired. Ask for a new one.".to_owned();
                let mailed = self.codes.get(&address).is_some_and(|pending| pending.code == code.trim());
                let display = if mailed {
                    let pending = self.codes.get_mut(&address).ok_or_else(wrong)?;
                    pending.attempts += 1;
                    let usable = pending.device == device && pending.sent.elapsed() < CODE_LIFETIME && pending.attempts <= CODE_ATTEMPTS;
                    let pending = self.codes.remove(&address).ok_or_else(wrong)?;
                    if !usable {
                        return Err(wrong());
                    }
                    pending.name
                } else if self.take_pass(&address, code) {
                    let known = self.state.accounts.iter().any(|a| a.email == address);
                    if known && display.trim().is_empty() { String::new() } else { name(display, "name")? }
                } else {
                    // A wrong guess at a mailed code counts against it too.
                    if let Some(pending) = self.codes.get_mut(&address) {
                        pending.attempts += 1;
                        if pending.device != device || pending.attempts > CODE_ATTEMPTS {
                            self.codes.remove(&address);
                        }
                    }
                    return Err(wrong());
                };
                let id = match self.state.accounts.iter_mut().find(|a| a.email == address) {
                    Some(account) => {
                        if !display.is_empty() {
                            account.name = display;
                        }
                        account.id.clone()
                    }
                    None => {
                        let id = new_id();
                        self.state.accounts.push(AccountRecord { id: id.clone(), email: address, name: display });
                        id
                    }
                };
                self.state.devices.insert(device.to_string(), id);
                self.dirty = true;
                Ok(self.session(device))
            }
            Request::SignOut => {
                self.dirty |= self.state.devices.remove(&device.to_string()).is_some();
                Ok(self.session(device))
            }
            Request::Me => Ok(self.session(device)),
            Request::CreateTeam { name: title } => {
                let account = self.signed_in(device)?;
                let title = name(title, "team name")?;
                self.state.teams.push(TeamRecord { id: new_id(), name: title, members: vec![MemberRecord { email: account.email, owner: true }] });
                self.dirty = true;
                Ok(self.session(device))
            }
            Request::Invite { team, email: address } => {
                let account = self.signed_in(device)?;
                let address = email(address)?;
                let title = self.team_of(team, &account.email)?.name.clone();
                let record = self.state.teams.iter_mut().find(|t| &t.id == team).ok_or("That team is gone.")?;
                if record.members.len() >= MAX_TEAM_MEMBERS {
                    return Err("This team is full.".into());
                }
                if !record.members.iter().any(|member| member.email == address) {
                    record.members.push(MemberRecord { email: address.clone(), owner: false });
                    self.dirty = true;
                    // The invitation is the membership. The mail only tells them it is there.
                    let from = if account.name.is_empty() { account.email.clone() } else { account.name.clone() };
                    let note = format!(
                        "{from} added you to the team \u{201c}{title}\u{201d} in Collate.\n\nOpen Collate and sign in with this email address to see the team's documents.\n"
                    );
                    if let Err(error) = self.mailer.send(&address, &format!("You were added to {title} in Collate"), &note) {
                        eprintln!("Could not send the invitation mail: {error}");
                    }
                }
                Ok(self.session(device))
            }
            Request::Pass { team, email: address } => {
                let account = self.signed_in(device)?;
                let address = email(address)?;
                let record = self.team_of(team, &account.email)?;
                if !record.members.iter().any(|member| member.email == address) {
                    return Err("Add that person to the team first.".into());
                }
                // A code for someone who already has an account signs a new computer in as them.
                let known = self.state.accounts.iter().any(|a| a.email == address);
                if known && address != account.email && !self.owns_team(team, &account.email) {
                    return Err("Only a team owner can make a code for someone who has signed in before.".into());
                }
                let code = new_pass();
                self.state.passes.retain(|pass| pass.email != address && pass.expires > now());
                self.state.passes.push(PassRecord { email: address.clone(), digest: pass_digest(&code), expires: now() + PASS_LIFETIME });
                self.pass_misses.remove(&address);
                self.dirty = true;
                Ok(Response::Pass { email: address, code })
            }
            Request::RemoveMember { team, email: address } => {
                let account = self.signed_in(device)?;
                let address = email(address)?;
                self.team_of(team, &account.email)?;
                let record = self.state.teams.iter_mut().find(|t| &t.id == team).ok_or("That team is gone.")?;
                let owner = record.members.iter().any(|m| m.email == account.email && m.owner);
                if !owner && address != account.email {
                    return Err("Only a team owner can remove someone else.".into());
                }
                if record.members.iter().filter(|m| m.owner).count() == 1 && record.members.iter().any(|m| m.email == address && m.owner) {
                    return Err("A team needs an owner. Make someone else an owner first, or delete its documents.".into());
                }
                record.members.retain(|member| member.email != address);
                self.dirty = true;
                // Whoever left may still hold a way into rooms they could open. Close those and change the locks.
                let mut documents = Vec::new();
                for record in self.state.documents.iter_mut().filter(|d| &d.team == team) {
                    if record.owner == address || record.people.iter().any(|p| p == &address) {
                        record.people.retain(|p| p != &address);
                        documents.push(record.id.clone());
                    }
                }
                for document in documents {
                    self.lock_out(&document);
                }
                Ok(self.session(device))
            }
            Request::Documents { team } => {
                let account = self.signed_in(device)?;
                self.team_of(team, &account.email)?;
                Ok(self.documents(team, &account.email))
            }
            Request::Share { document, email: address, allow } => {
                let account = self.signed_in(device)?;
                let address = email(address)?;
                let record = self.document_for(document, &account.email)?.clone();
                if !self.manages(&record, &account.email) {
                    return Err("Only the person who added the document, or a team owner, can change who opens it.".into());
                }
                self.team_of(&record.team, &address).map_err(|_| "Add that person to the team first.".to_owned())?;
                let listed = record.people.iter().any(|p| p == &address);
                if *allow && !listed && address != record.owner {
                    if let Some(stored) = self.state.documents.iter_mut().find(|d| &d.id == document) {
                        stored.people.push(address.clone());
                    }
                    self.dirty = true;
                    let from = if account.name.is_empty() { account.email.clone() } else { account.name.clone() };
                    let note = format!(
                        "{from} invited you to work on \u{201c}{}\u{201d} in Collate.\n\nOpen Collate and sign in with this email address. The document is on your Home screen.\n",
                        record.title
                    );
                    if let Err(error) = self.mailer.send(&address, &format!("{from} invited you to {} in Collate", record.title), &note) {
                        eprintln!("Could not send the invitation mail: {error}");
                    }
                } else if !*allow && listed {
                    if let Some(stored) = self.state.documents.iter_mut().find(|d| &d.id == document) {
                        stored.people.retain(|p| p != &address);
                    }
                    self.dirty = true;
                    self.lock_out(document);
                }
                Ok(self.documents(&record.team, &account.email))
            }
            Request::Publish { team, title } => {
                let account = self.signed_in(device)?;
                self.team_of(team, &account.email)?;
                let title = name(title, "document name")?;
                if body.is_empty() {
                    return Err("The document did not arrive.".into());
                }
                let id = new_id();
                let upload = tempfile::Builder::new().prefix(".upload-").tempfile_in(&self.dir).map_err(|error| error.to_string())?;
                fs::write(upload.path(), body).map_err(|error| error.to_string())?;
                directory::init(&self.room_dir(&id), Some(upload.path()))?;
                let record = DocumentRecord { id, team: team.clone(), title, updated: now(), owner: account.email, people: Vec::new() };
                let listed = self.listed(&record);
                self.state.documents.push(record);
                self.dirty = true;
                Ok(Response::Published(listed))
            }
            Request::Delete { document } => {
                let account = self.signed_in(device)?;
                let record = self.document_for(document, &account.email)?.clone();
                if !self.manages(&record, &account.email) {
                    return Err("Only a team owner or the person who added the document can remove it.".into());
                }
                self.rooms.remove(document);
                // Kept on the hub's disk, out of every list, until its operator clears it out.
                fs::rename(self.room_dir(document), self.dir.join("removed").join(format!("{}-{document}", now())))
                    .map_err(|error| error.to_string())?;
                self.state.documents.retain(|d| &d.id != document);
                self.dirty = true;
                Ok(self.documents(&record.team, &account.email))
            }
            Request::Open { .. } => Err("Open is answered once its room is awake.".into()),
        }
    }

    /// Make sure a member's document has a running room.
    fn wake(&mut self, device: ActorId, document: &str) -> Result<(), String> {
        let account = self.signed_in(device)?;
        self.document_for(document, &account.email)?;
        if !self.rooms.contains_key(document) {
            let server = directory::open(&self.room_dir(document), self.relay, 0)?;
            let revision = server.revision();
            self.rooms.insert(document.to_owned(), ActiveRoom { server, revision, empty_since: Some(Instant::now()) });
        }
        Ok(())
    }

    /// Run the rooms for a moment. Answers how long the hub may rest before the next call.
    pub(crate) fn tick(&mut self) -> Duration {
        let mut rest = Duration::from_millis(40);
        let mut stopped = Vec::new();
        for (id, room) in &mut self.rooms {
            match room.server.poll() {
                Ok(wait) => rest = rest.min(wait),
                Err(error) => {
                    eprintln!("Document {id} stopped: {error}");
                    stopped.push(id.clone());
                    continue;
                }
            }
            if room.server.revision() != room.revision {
                room.revision = room.server.revision();
                if let Some(record) = self.state.documents.iter_mut().find(|d| &d.id == id) {
                    record.updated = now();
                    self.dirty = true;
                }
            }
            room.empty_since = if room.server.people().is_empty() { room.empty_since.or_else(|| Some(Instant::now())) } else { None };
            if room.empty_since.is_some_and(|since| since.elapsed() > ROOM_IDLE) {
                stopped.push(id.clone());
            }
        }
        for id in stopped {
            self.rooms.remove(&id);
        }
        let mut waiting = Vec::new();
        for (document, call, asked) in std::mem::take(&mut self.opening) {
            match self.rooms.get(&document) {
                Some(room) => match room.server.invitation() {
                    Some(invitation) => call.reply(Response::Opened { document, invitation: invitation.to_owned() }),
                    None if asked.elapsed() > OPEN_TIMEOUT => call.reply(failed("The document's room did not start. Try again.")),
                    None => {
                        rest = rest.min(Duration::from_millis(10));
                        waiting.push((document, call, asked));
                    }
                },
                None => call.reply(failed("The document's room stopped. Try again.")),
            }
        }
        self.opening = waiting;
        self.codes.retain(|_, pending| pending.sent.elapsed() < CODE_LIFETIME);
        if self.dirty
            && self.saved.elapsed() > SAVE_INTERVAL
            && let Err(error) = self.save()
        {
            eprintln!("Could not save the hub's records: {error}");
            self.saved = Instant::now();
        }
        rest
    }

    /// Write one document's current state as a standalone file.
    pub(crate) fn export(dir: &Path, document: &str, output: &Path) -> Result<(), String> {
        if document.is_empty() || !document.chars().all(|c| c.is_ascii_hexdigit()) {
            return Err("Name the document by its identifier from hub.json.".into());
        }
        directory::export(&dir.join("rooms").join(document), output)
    }
}

#[cfg(test)]
mod tests;
