//! How the hub reaches people: the operator's own mail command, or a folder on the hub's disk
//! while nothing is configured.
use std::fs;
use std::io::Write;
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::time::{SystemTime, UNIX_EPOCH};

pub(crate) enum Mailer {
    /// A shell command that sends one message. It gets the recipient in `COLLATE_MAIL_TO`, the
    /// subject in `COLLATE_MAIL_SUBJECT` and the text on standard input.
    Command(String),
    /// Messages are written here, one file each, for the operator to read. For trying a hub out.
    Outbox(PathBuf),
}

impl Mailer {
    pub(crate) fn send(&self, to: &str, subject: &str, text: &str) -> Result<(), String> {
        let failed = |error: std::io::Error| format!("The hub could not send mail: {error}");
        match self {
            Mailer::Command(command) => {
                let mut child = Command::new("/bin/sh")
                    .args(["-c", command])
                    .env("COLLATE_MAIL_TO", to)
                    .env("COLLATE_MAIL_SUBJECT", subject)
                    .stdin(Stdio::piped())
                    .stdout(Stdio::null())
                    .spawn()
                    .map_err(failed)?;
                if let Some(mut input) = child.stdin.take() {
                    input.write_all(text.as_bytes()).map_err(failed)?;
                }
                let status = child.wait().map_err(failed)?;
                if status.success() { Ok(()) } else { Err("The hub's mail command failed. Its operator can see why in the hub's log.".into()) }
            }
            Mailer::Outbox(folder) => {
                match fs::DirBuilder::new().mode(0o700).create(folder) {
                    Ok(()) => {}
                    Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {}
                    Err(error) => return Err(failed(error)),
                }
                let stamp = SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |elapsed| elapsed.as_nanos());
                let path = folder.join(format!("{stamp}-{to}.txt"));
                let mut file = fs::OpenOptions::new().write(true).create_new(true).mode(0o600).open(&path).map_err(failed)?;
                file.write_all(format!("To: {to}\nSubject: {subject}\n\n{text}").as_bytes()).map_err(failed)?;
                // The log names the file, never the code in it.
                eprintln!("No mail command is set. The message for {to} is in {}", path.display());
                Ok(())
            }
        }
    }
}
