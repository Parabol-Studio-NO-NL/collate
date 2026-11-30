//! One always-on process for a studio: it signs people in, keeps their teams, and
//! hosts every team document so it is there whenever someone opens Collate.
#[cfg(unix)]
use designcraft_ui_egui::room_server;
#[cfg(unix)]
#[path = "../../collate-room-server/src/directory.rs"]
mod directory;
#[cfg(unix)]
mod hub;
#[cfg(unix)]
mod mail;

#[cfg(unix)]
const USAGE: &str = "Usage:
  collate-hub serve DATA_DIR [--relay] [--port UDP_PORT] [--invite-only] [--mail-command COMMAND]
  collate-hub export DATA_DIR DOCUMENT_ID SNAPSHOT.designcraft

serve keeps the hub running and writes the address editors connect to in DATA_DIR/address.txt.
  --relay         also be reachable through the public iroh relays (for a machine behind a router)
  --port          the UDP port to listen on (default 7340)
  --invite-only   after the first account, only invited email addresses may sign in
  --mail-command  a shell command that sends one message: recipient in COLLATE_MAIL_TO, subject
                  in COLLATE_MAIL_SUBJECT, text on standard input. Without it, people sign in
                  with one-time codes their teammates make in Collate, and messages are written
                  to DATA_DIR/outbox for you to read.";

#[cfg(unix)]
fn run() -> Result<(), String> {
    use std::path::Path;

    use designcraft_collab_core::{Identity, hub::HubListener};

    let args: Vec<String> = std::env::args().skip(1).collect();
    match args.iter().map(String::as_str).collect::<Vec<_>>().as_slice() {
        ["--help" | "-h"] => {
            println!("{USAGE}");
            Ok(())
        }
        ["export", dir, document, output] => hub::Hub::export(Path::new(dir), document, Path::new(output)),
        ["serve", dir, options @ ..] => {
            let dir = Path::new(dir);
            let (mut relay, mut invite_only, mut port, mut mail) = (false, false, 7340_u16, None);
            let mut options = options.iter();
            while let Some(option) = options.next() {
                match *option {
                    "--relay" => relay = true,
                    "--invite-only" => invite_only = true,
                    "--port" => port = options.next().and_then(|port| port.parse().ok()).ok_or("Give --port a UDP port number.")?,
                    "--mail-command" => mail = Some(options.next().ok_or("Give --mail-command a command.")?.to_string()),
                    _ => return Err(USAGE.into()),
                }
            }
            let mailer = mail.map_or_else(|| mail::Mailer::Outbox(dir.join("outbox")), mail::Mailer::Command);
            let mut hub = hub::Hub::open(dir, relay, invite_only, mailer)?;
            if let Some(code) = hub.setup_code() {
                eprintln!("No one has signed in yet. The first person signs in with any email address and the code {code}");
            }
            // The hub's own key: editors recognise the hub by it, so it must outlive restarts.
            let key_path = dir.join("hub.key");
            let identity = match std::fs::read(&key_path) {
                Ok(bytes) => Identity::from_bytes(&<[u8; 32]>::try_from(bytes.as_slice()).map_err(|_| "hub.key is damaged.")?),
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                    let identity = Identity::generate();
                    craft_atomic::WriteOptions::default()
                        .with_new_file_permissions(craft_atomic::NewFilePermissions::Private)
                        .write_new(&key_path, &identity.to_bytes())
                        .map_err(|error| format!("hub.key: {error}"))?;
                    identity
                }
                Err(error) => return Err(format!("hub.key: {error}")),
            };
            let listener = HubListener::bind(identity, relay, port)?;
            let mut published = None;
            loop {
                if let Some(error) = listener.failure() {
                    return Err(error);
                }
                let address = listener.address();
                if address.is_some() && address != published {
                    let path = dir.join("address.txt");
                    std::fs::write(&path, address.as_deref().unwrap_or_default()).map_err(|error| format!("address.txt: {error}"))?;
                    eprintln!("The hub is running. Its address for editors is in {}", path.display());
                    published = address;
                }
                while let Some(call) = listener.try_call() {
                    hub.handle(call);
                }
                std::thread::sleep(hub.tick());
            }
        }
        _ => Err(USAGE.into()),
    }
}

fn main() -> std::process::ExitCode {
    #[cfg(unix)]
    let result = run();
    #[cfg(not(unix))]
    let result: Result<(), String> = Err("The hub requires Linux or macOS.".into());
    if let Err(error) = result {
        eprintln!("{error}");
        return std::process::ExitCode::FAILURE;
    }
    std::process::ExitCode::SUCCESS
}
