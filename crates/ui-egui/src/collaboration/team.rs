//! The team space: signing in to a hub by email, the team's documents, and who each one is
//! shared with. The hub keeps every document online; opening one joins its room, with no
//! invitation to pass around.

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use designcraft_collab_core::{
    Identity,
    hub::{Account, Document, HubClient, Request, Response, Team},
};
use egui::{Button, RichText, TextEdit, Ui};
use web_time::Instant;

use super::{Collaboration, controls, people};
use crate::{DesignApp, i18n::tr, theme::Tokens};

/// How often the lists are read again while signed in.
const REFRESH: Duration = Duration::from_secs(4);
const CARD: egui::Vec2 = egui::vec2(176.0, 92.0);

/// What a request was for, to make sense of its answer.
enum Asked {
    Code,
    Session,
    Documents,
    Publish,
    Open,
    Pass,
}

/// The team document this editor has open.
pub(super) struct Opened {
    pub(super) id: String,
    pub(super) doc_uid: u64,
}

#[derive(Default)]
pub(super) struct TeamSpace {
    /// The hub's address as typed, when neither the environment nor the preferences have one.
    address: String,
    client: Option<HubClient>,
    asked: BTreeMap<u64, Asked>,
    started: bool,
    account: Option<Account>,
    teams: Vec<Team>,
    team: Option<String>,
    pub(super) documents: Vec<Document>,
    pub(super) email: String,
    pub(super) code: String,
    code_sent: bool,
    /// The code being entered is one a teammate made, not one the hub mailed.
    with_pass: bool,
    /// Whether the hub mails sign-in codes, once it has said.
    mail: Option<bool>,
    /// The latest one-time code made for someone, as (email, code), to hand over.
    pass: Option<(String, String)>,
    /// Put the caret in the code field once, when it first appears.
    focus_code: bool,
    /// The person asked to take the open document off the team and has yet to confirm.
    confirm_delete: bool,
    pub(super) new_team: String,
    naming_team: bool,
    invite: String,
    /// The latest thing to tell the person, and whether it is a problem.
    message: Option<(String, bool)>,
    refreshed: Option<Instant>,
    /// A document being opened: its id, until its room is joined.
    opening: Option<String>,
    /// The local document just added to the team, as (uid, revision): its tab closes when the
    /// online copy opens, unless it was edited in between.
    published_from: Option<(u64, u64)>,
    pub(super) opened: Option<Opened>,
}

pub(super) enum TeamAction {
    SendCode,
    /// Enter a code a teammate made, without asking the hub for mail.
    UsePass,
    Verify,
    ChangeEmail,
    SignOut,
    SelectTeam(String),
    CreateTeam,
    Invite(String),
    RemoveMember(String),
    /// Make a one-time sign-in code for this member of the team.
    MakePass(String),
    Publish,
    Open(String),
    Share {
        document: String,
        email: String,
        allow: bool,
    },
    Delete(String),
}

impl TeamSpace {
    pub(super) fn signed_in(&self) -> bool {
        self.account.is_some()
    }

    fn busy(&self) -> bool {
        !self.asked.is_empty()
    }

    fn team(&self) -> Option<&Team> {
        self.teams.iter().find(|team| Some(&team.id) == self.team.as_ref())
    }

    fn owns_team(&self) -> bool {
        let Some(account) = &self.account else { return false };
        self.team().is_some_and(|team| team.members.iter().any(|member| member.email == account.email && member.owner))
    }

    /// The open team document's record, as the hub last listed it.
    fn opened_document(&self) -> Option<&Document> {
        let opened = self.opened.as_ref()?;
        self.documents.iter().find(|document| document.id == opened.id)
    }

    fn say(&mut self, text: impl Into<String>, problem: bool) {
        self.message = Some((text.into(), problem));
    }
}

/// "Edited 3 h ago", from the hub's clock reading and this computer's.
fn edited(lang: &str, updated: u64) -> String {
    let now = SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |elapsed| elapsed.as_secs());
    let minutes = now.saturating_sub(updated) / 60;
    let (template, count) = match minutes {
        0 => return tr(lang, "Edited just now").to_string(),
        1..=59 => ("Edited {count} min ago", minutes),
        60..=1439 => ("Edited {count} h ago", minutes / 60),
        _ => ("Edited {count} d ago", minutes / 1440),
    };
    tr(lang, template).replace("{count}", &count.to_string())
}

/// Names for a row: "Anna, Mikkel" or "Anna and 3 others".
fn names(lang: &str, people: &[String]) -> String {
    match people {
        [] => String::new(),
        [one] => one.clone(),
        [one, two] => format!("{one}, {two}"),
        [one, rest @ ..] => tr(lang, "{name} and {count} others").replace("{name}", one).replace("{count}", &rest.len().to_string()),
    }
}

impl DesignApp {
    /// The hub this editor uses: set for the process, or remembered from the last sign-in.
    pub(super) fn hub_address(&self) -> String {
        std::env::var("COLLATE_HUB").ok().filter(|address| !address.trim().is_empty()).unwrap_or_else(|| self.ui.hub_address.clone())
    }

    /// Where this computer's key for the hub is kept, beside the preferences.
    fn device_key_path(&self) -> Option<PathBuf> {
        Some(self.session.recovery_dir.as_ref()?.parent()?.join("team-device.key"))
    }

    /// This computer's identity to the hub. Signing in ties it to an email address, so it is
    /// kept between launches where there is a place to keep it.
    fn device_identity(&self) -> Identity {
        let Some(path) = self.device_key_path() else { return Identity::generate() };
        if let Ok(bytes) = std::fs::read(&path)
            && let Ok(bytes) = <[u8; 32]>::try_from(bytes.as_slice())
        {
            return Identity::from_bytes(&bytes);
        }
        let identity = Identity::generate();
        let mut options = std::fs::OpenOptions::new();
        options.write(true).create(true).truncate(true);
        #[cfg(unix)]
        std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
        if let Some(folder) = path.parent() {
            let _ = std::fs::create_dir_all(folder);
        }
        if let Ok(mut file) = options.open(&path) {
            let _ = std::io::Write::write_all(&mut file, &identity.to_bytes());
        }
        identity
    }

    fn hub_client(&mut self) -> Result<&mut HubClient, String> {
        if self.collaboration.team.client.is_none() {
            let typed = self.collaboration.team.address.trim().to_owned();
            let address = if typed.is_empty() { self.hub_address() } else { typed };
            if address.trim().is_empty() {
                return Err("Enter your team's server address.".into());
            }
            let client = HubClient::connect(&address, self.device_identity())?;
            self.collaboration.team.address = address;
            self.collaboration.team.client = Some(client);
        }
        self.collaboration.team.client.as_mut().ok_or_else(|| "Could not reach the Collate hub.".into())
    }

    fn ask(&mut self, request: Request, asked: Asked) {
        self.ask_with(request, Vec::new(), asked);
    }

    fn ask_with(&mut self, request: Request, body: Vec<u8>, asked: Asked) {
        match self.hub_client() {
            Ok(client) => {
                let id = client.send_with_body(request, body);
                self.collaboration.team.asked.insert(id, asked);
            }
            Err(error) => self.collaboration.team.say(error, true),
        }
    }

    fn refresh_team(&mut self) {
        self.collaboration.team.refreshed = Some(Instant::now());
        self.ask(Request::Me, Asked::Session);
        if let Some(team) = self.collaboration.team.team.clone() {
            self.ask(Request::Documents { team }, Asked::Documents);
        }
    }

    pub(super) fn poll_team(&mut self, ctx: &egui::Context) {
        if !std::mem::replace(&mut self.collaboration.team.started, true) && !self.hub_address().trim().is_empty() {
            // A computer that signed in before picks its session up again, and one that has not
            // learns how this hub signs people in.
            self.ask(Request::Me, Asked::Session);
        }
        let mut replies = Vec::new();
        if let Some(client) = self.collaboration.team.client.as_mut() {
            while let Some(reply) = client.try_reply() {
                replies.push(reply);
            }
        }
        for (id, reply) in replies {
            let asked = self.collaboration.team.asked.remove(&id);
            self.on_hub_reply(asked, reply);
        }
        // A team document's room: note when it is joined, and forget it when it is left.
        let team = &mut self.collaboration.team;
        let mut replaced = None;
        match (&self.collaboration.room, &self.collaboration.joining) {
            (Some(room), _) => {
                if let Some(id) = team.opening.take() {
                    team.opened = Some(Opened { id, doc_uid: room.doc_uid });
                    replaced = team.published_from.take();
                }
                if team.opened.as_ref().is_some_and(|opened| opened.doc_uid != room.doc_uid) {
                    team.opened = None;
                }
            }
            (None, None) => {
                team.opened = None;
                if team.opening.take().is_some() {
                    team.published_from = None;
                    if let Some(error) = self.collaboration.message.take() {
                        team.say(error, true);
                    }
                }
            }
            (None, Some(_)) => {}
        }
        if let Some((uid, revision)) = replaced
            && let Some(index) = self.session.documents().iter().position(|st| st.uid == uid && st.revision == revision)
        {
            // The same pages are now in the team's copy; one tab for one document.
            let online = self.session.active_index();
            let _ = self.run("file.close", serde_json::json!({"index": index}));
            if let Some(online) = online.filter(|&online| online != index) {
                let _ = self.run("file.activate", serde_json::json!({"index": if online > index { online - 1 } else { online }}));
            }
        }
        let team = &mut self.collaboration.team;
        if team.signed_in() || team.busy() {
            if team.signed_in() && !team.busy() && team.refreshed.is_none_or(|at| at.elapsed() >= REFRESH) {
                self.refresh_team();
            }
            ctx.request_repaint_after(Duration::from_millis(250));
        }
    }

    fn on_hub_reply(&mut self, asked: Option<Asked>, reply: Result<Response, String>) {
        let response = match reply {
            Ok(Response::Failed(error)) | Err(error) => {
                if matches!(asked, Some(Asked::Open)) {
                    self.collaboration.team.opening = None;
                }
                // A background refresh that fails says so only when nothing more useful is up.
                let quiet = matches!(asked, Some(Asked::Session | Asked::Documents)) && self.collaboration.team.signed_in();
                if !quiet || self.collaboration.team.message.is_none() {
                    self.collaboration.team.say(error, true);
                }
                return;
            }
            Ok(response) => response,
        };
        match response {
            Response::CodeSent => {
                let team = &mut self.collaboration.team;
                team.code_sent = true;
                team.focus_code = true;
                team.code.clear();
                team.message = None;
            }
            Response::Session { account, teams, mail } => {
                let team = &mut self.collaboration.team;
                team.mail = Some(mail);
                let arrived = account.is_some() && team.account.is_none();
                team.account = account;
                team.teams = teams;
                if team.team.as_ref().is_none_or(|id| !team.teams.iter().any(|t| &t.id == id)) {
                    team.team = team.teams.first().map(|t| t.id.clone());
                    team.documents.clear();
                }
                if team.account.is_none() {
                    team.documents.clear();
                    team.team = None;
                }
                if arrived {
                    team.code_sent = false;
                    team.with_pass = false;
                    team.code.clear();
                    team.message = None;
                    let address = team.address.clone();
                    if let Some(account) = &team.account
                        && self.collaboration.name.trim().is_empty()
                    {
                        self.collaboration.name = account.name.clone();
                    }
                    if !address.is_empty() && self.ui.hub_address != address {
                        self.ui.hub_address = address;
                    }
                    self.refresh_team();
                }
            }
            Response::Documents { team, documents } => {
                if self.collaboration.team.team.as_ref() == Some(&team) {
                    self.collaboration.team.documents = documents;
                }
            }
            Response::Published(document) => {
                let note = tr(&self.ui.language, "Added to the team. Its online copy is opening in a new tab.").to_string();
                self.collaboration.team.say(note, false);
                self.collaboration.team.documents.insert(0, document.clone());
                self.open_team_document(document.id);
            }
            Response::Pass { email, code } => {
                let team = &mut self.collaboration.team;
                team.message = None;
                team.pass = Some((email, code));
            }
            Response::Opened { document, invitation } => {
                let c = &mut self.collaboration;
                c.join_code = invitation;
                if c.name.trim().is_empty()
                    && let Some(account) = &c.team.account
                {
                    c.name = if account.name.is_empty() { account.email.clone() } else { account.name.clone() };
                }
                c.team.opening = Some(document);
                if let Err(error) = self.start_seed_download() {
                    self.collaboration.team.opening = None;
                    self.collaboration.team.say(error, true);
                }
            }
            Response::Failed(_) => {}
        }
    }

    /// Open a team document. Its room on the hub is the document, so there is no file to find.
    fn open_team_document(&mut self, id: String) {
        if let Some(opened) = &self.collaboration.team.opened
            && opened.id == id
        {
            // Already here: bring its tab to the front.
            let uid = opened.doc_uid;
            if let Some(index) = self.session.documents().iter().position(|st| st.uid == uid) {
                let _ = self.run("file.activate", serde_json::json!({"index": index}));
            }
            return;
        }
        if self.collaboration.joining.is_some() || self.collaboration.team.opening.is_some() {
            return;
        }
        if let Some(room) = &self.collaboration.room {
            // One shared document at a time: the one that is open makes way.
            if self.collaboration_blocks_close() {
                let wait = tr(&self.ui.language, "Wait for your edits to sync before opening another document.").to_string();
                self.collaboration.team.say(wait, true);
                return;
            }
            let uid = room.doc_uid;
            let was_team_document = self.collaboration.team.opened.is_some();
            if let Err(error) = self.leave_room() {
                self.collaboration.team.say(error, true);
                return;
            }
            // The hub has every edit of a team document, so its tab can go with the room.
            if was_team_document && let Some(index) = self.session.documents().iter().position(|st| st.uid == uid) {
                let _ = self.run("file.close", serde_json::json!({"index": index}));
            }
        }
        self.collaboration.team.message = None;
        self.ask(Request::Open { document: id }, Asked::Open);
    }

    fn publish_active_document(&mut self) {
        let Some(team) = self.collaboration.team.team.clone() else { return };
        let Some(st) = self.session.active() else { return };
        if self.collaboration.room.as_ref().is_some_and(|room| room.doc_uid == st.uid) {
            return;
        }
        let title = st.title();
        let title = title.strip_suffix(".designcraft").unwrap_or(&title).trim().to_owned();
        let title = if title.is_empty() { tr(&self.ui.language, "Untitled").to_string() } else { title.chars().take(60).collect() };
        let mut document = (*st.doc).clone();
        document.title = title.clone();
        let mut bytes = std::io::Cursor::new(Vec::new());
        if let Err(error) = designcraft_format::write(&mut bytes, &document, None) {
            self.collaboration.team.say(error.to_string(), true);
            return;
        }
        self.collaboration.team.published_from = Some((st.uid, st.revision));
        let note = tr(&self.ui.language, "Adding the document to the team…").to_string();
        self.collaboration.team.say(note, false);
        self.ask_with(Request::Publish { team, title }, bytes.into_inner(), Asked::Publish);
    }

    pub(super) fn team_action(&mut self, action: TeamAction) {
        match action {
            TeamAction::SendCode => {
                // A different address typed after a failed try gets a fresh connection.
                let typed = self.collaboration.team.address.trim().to_owned();
                if self.collaboration.team.account.is_none() && self.collaboration.team.asked.is_empty() {
                    self.collaboration.team.client = None;
                    self.collaboration.team.address = typed;
                }
                let email = self.collaboration.team.email.trim().to_owned();
                let name = self.collaboration.name.trim().to_owned();
                self.collaboration.team.message = None;
                self.collaboration.team.with_pass = false;
                self.ask(Request::SignIn { email, name }, Asked::Code);
            }
            TeamAction::UsePass => {
                let team = &mut self.collaboration.team;
                if team.account.is_none() && team.asked.is_empty() {
                    // The address may be new: the code goes to whichever hub it names.
                    team.client = None;
                    team.address = team.address.trim().to_owned();
                }
                team.with_pass = true;
                team.code_sent = true;
                team.focus_code = true;
                team.code.clear();
                team.message = None;
            }
            TeamAction::Verify => {
                let (email, code) = (self.collaboration.team.email.trim().to_owned(), self.collaboration.team.code.trim().to_owned());
                let name = self.collaboration.name.trim().to_owned();
                self.ask(Request::Verify { email, name, code }, Asked::Session);
            }
            TeamAction::ChangeEmail => {
                let team = &mut self.collaboration.team;
                team.code_sent = false;
                team.with_pass = false;
                team.code.clear();
                team.message = None;
            }
            TeamAction::SignOut => {
                self.ask(Request::SignOut, Asked::Session);
            }
            TeamAction::SelectTeam(id) => {
                self.collaboration.team.team = Some(id);
                self.collaboration.team.documents.clear();
                self.refresh_team();
            }
            TeamAction::CreateTeam => {
                let name = std::mem::take(&mut self.collaboration.team.new_team);
                self.collaboration.team.naming_team = false;
                // The newest team is the one to look at.
                self.collaboration.team.team = None;
                self.ask(Request::CreateTeam { name }, Asked::Session);
            }
            TeamAction::Invite(email) => {
                let Some(team) = self.collaboration.team.team.clone() else { return };
                self.collaboration.team.invite.clear();
                self.ask(Request::Invite { team: team.clone(), email: email.clone() }, Asked::Session);
                // A hub that cannot mail them hands the inviter a code to pass on instead.
                if self.collaboration.team.mail == Some(false) {
                    self.ask(Request::Pass { team, email: email.clone() }, Asked::Pass);
                }
                // Invited from inside a document, a new person is given that document too.
                if let Some(document) = self.collaboration.team.opened.as_ref().map(|opened| opened.id.clone()) {
                    self.ask(Request::Share { document, email, allow: true }, Asked::Documents);
                }
            }
            TeamAction::RemoveMember(email) => {
                let Some(team) = self.collaboration.team.team.clone() else { return };
                self.ask(Request::RemoveMember { team, email }, Asked::Session);
            }
            TeamAction::MakePass(email) => {
                let Some(team) = self.collaboration.team.team.clone() else { return };
                self.ask(Request::Pass { team, email }, Asked::Pass);
            }
            TeamAction::Publish => self.publish_active_document(),
            TeamAction::Open(id) => self.open_team_document(id),
            TeamAction::Share { document, email, allow } => self.ask(Request::Share { document, email, allow }, Asked::Documents),
            TeamAction::Delete(document) => self.ask(Request::Delete { document }, Asked::Documents),
        }
    }

    /// The team's part of the Home screen: sign in, or the documents to open.
    pub(crate) fn team_home(&mut self, ui: &mut Ui) {
        let lang = self.ui.language.clone();
        let needs_address = self.hub_address().trim().is_empty();
        let t = Tokens::get(ui.ctx());
        let c = &mut self.collaboration;
        let busy = c.joining.is_some() || c.team.opening.is_some();
        let mut action = None;
        ui.add_space(24.0);
        ui.label(crate::rtl::widget(ui, RichText::new(tr(&lang, "Team documents")).font(crate::theme::semibold(15.0)).color(t.text_strong)));
        ui.add_space(8.0);
        if !c.team.signed_in() {
            ui.label(
                RichText::new(tr(&lang, "Sign in to open your team's documents from any computer and work on them together.")).color(t.text_dim),
            );
            ui.add_space(6.0);
            ui.scope(|ui| {
                ui.set_max_width(300.0);
                action = sign_in(&mut c.team, &mut c.name, &lang, ui, needs_address);
            });
        } else {
            ui.horizontal_wrapped(|ui| action = team_picker(&mut c.team, &lang, ui));
            ui.add_space(8.0);
            if c.team.team.is_none() {
                ui.label(RichText::new(tr(&lang, "Make a team to keep documents online and invite people to them.")).color(t.text_dim));
            } else if c.team.documents.is_empty() {
                ui.label(RichText::new(tr(&lang, "No documents yet. Open a document and choose Share to add it to the team.")).color(t.text_dim));
            }
            let opening = c.team.opening.clone();
            ui.horizontal_wrapped(|ui| {
                for document in &c.team.documents {
                    let waking = opening.as_ref() == Some(&document.id);
                    if document_card(ui, &lang, document, waking, !busy || waking).clicked() && !busy {
                        action = Some(TeamAction::Open(document.id.clone()));
                    }
                }
            });
            message(&c.team, &lang, ui);
        }
        if let Some(action) = action {
            self.team_action(action);
        }
    }
}

fn message(team: &TeamSpace, lang: &str, ui: &mut Ui) {
    if let Some((text, _)) = &team.message {
        let label = ui.label(tr(lang, text));
        ui.ctx().accesskit_node_builder(label.id, |node| node.set_live(egui::accesskit::Live::Polite));
    }
}

fn submitted(ui: &Ui, field: &egui::Response) -> bool {
    field.lost_focus() && ui.input(|input| input.key_pressed(egui::Key::Enter))
}

/// Email sign-in: an address, then the code the hub mailed to it.
fn sign_in(team: &mut TeamSpace, name: &mut String, lang: &str, ui: &mut Ui, needs_address: bool) -> Option<TeamAction> {
    let mut action = None;
    let waiting = team.busy();
    if !team.code_sent {
        if needs_address {
            ui.label(tr(lang, "Server address"));
            ui.add(
                TextEdit::singleline(&mut team.address)
                    .char_limit(4096)
                    .hint_text(tr(lang, "From whoever runs your team's hub"))
                    .desired_width(f32::INFINITY),
            );
        }
        ui.label(tr(lang, "Your name"));
        ui.add(TextEdit::singleline(name).char_limit(60).hint_text(tr(lang, "Shown to the people you work with")).desired_width(f32::INFINITY));
        ui.label(tr(lang, "Email"));
        let field =
            ui.add(TextEdit::singleline(&mut team.email).char_limit(254).hint_text(tr(lang, "you@studio.example")).desired_width(f32::INFINITY));
        let ready = !waiting && team.email.contains('@') && !name.trim().is_empty() && (!needs_address || !team.address.trim().is_empty());
        // A hub without mail signs people in only with codes their teammates make.
        let mails = team.mail != Some(false);
        if mails {
            if (ui.add_enabled(ready, controls::primary_button(ui, lang, "Email me a sign-in code")).clicked() || submitted(ui, &field)) && ready {
                action = Some(TeamAction::SendCode);
            }
            if ui.add_enabled(ready, Button::new(tr(lang, "I have a code from a teammate"))).clicked() {
                action = Some(TeamAction::UsePass);
            }
        } else {
            if (ui.add_enabled(ready, controls::primary_button(ui, lang, "Enter a code from a teammate")).clicked() || submitted(ui, &field)) && ready
            {
                action = Some(TeamAction::UsePass);
            }
            ui.label(
                RichText::new(tr(lang, "Ask someone in your team to choose Code beside your name in Share & Comments."))
                    .small()
                    .color(Tokens::get(ui.ctx()).text_dim),
            );
        }
    } else {
        let note =
            if team.with_pass { tr(lang, "Enter the code a teammate made for {email}.") } else { tr(lang, "We sent a 6-digit code to {email}.") };
        let sent = ui.label(note.replace("{email}", team.email.trim()));
        ui.ctx().accesskit_node_builder(sent.id, |node| node.set_live(egui::accesskit::Live::Polite));
        ui.label(tr(lang, "Sign-in code"));
        let (limit, hint) = if team.with_pass { (16, "ABCDE-FGHJK") } else { (6, "000000") };
        let field = ui.add(TextEdit::singleline(&mut team.code).char_limit(limit).hint_text(hint).desired_width(140.0));
        if std::mem::take(&mut team.focus_code) {
            field.request_focus();
        }
        let typed = team.code.chars().filter(char::is_ascii_alphanumeric).count();
        let ready = !waiting && if team.with_pass { typed == 10 } else { team.code.trim().len() == 6 };
        ui.horizontal(|ui| {
            if (ui.add_enabled(ready, controls::primary_button(ui, lang, "Sign in")).clicked() || submitted(ui, &field)) && ready {
                action = Some(TeamAction::Verify);
            }
            if ui.button(tr(lang, "Use another email")).clicked() {
                action = Some(TeamAction::ChangeEmail);
            }
        });
    }
    message(team, lang, ui);
    action
}

/// Which team is shown, a way to make another, and who is signed in.
fn team_picker(team: &mut TeamSpace, lang: &str, ui: &mut Ui) -> Option<TeamAction> {
    let mut action = None;
    if !team.teams.is_empty() {
        let current = team.team().map_or_else(String::new, |t| t.name.clone());
        craft_ui::ComboBox::from_id_salt("team-picker").selected_text(current).show_ui(ui, |ui| {
            for listed in &team.teams {
                if ui.selectable_label(Some(&listed.id) == team.team.as_ref(), &listed.name).clicked() && Some(&listed.id) != team.team.as_ref() {
                    action = Some(TeamAction::SelectTeam(listed.id.clone()));
                }
            }
        });
    }
    if team.naming_team || team.teams.is_empty() {
        let field = ui.add(TextEdit::singleline(&mut team.new_team).char_limit(60).hint_text(tr(lang, "Team name")).desired_width(150.0));
        let ready = !team.new_team.trim().is_empty() && !team.busy();
        if (ui.add_enabled(ready, Button::new(tr(lang, "Create team"))).clicked() || submitted(ui, &field)) && ready {
            action = Some(TeamAction::CreateTeam);
        }
        if !team.teams.is_empty() && ui.button(tr(lang, "Cancel")).clicked() {
            team.naming_team = false;
        }
    } else if ui.button(tr(lang, "New team…")).clicked() {
        team.naming_team = true;
    }
    if let Some(account) = &team.account {
        let t = Tokens::get(ui.ctx());
        ui.label(RichText::new(&account.email).small().color(t.text_dim));
        if ui.small_button(tr(lang, "Sign out")).clicked() {
            action = Some(TeamAction::SignOut);
        }
        if team.team.is_some() && ui.small_button(tr(lang, "Code for another computer")).clicked() {
            action = Some(TeamAction::MakePass(account.email.clone()));
        }
    }
    action
}

/// One team document on the Home screen: its name, and who is in it or when it last changed.
fn document_card(ui: &mut Ui, lang: &str, document: &Document, waking: bool, enabled: bool) -> egui::Response {
    let t = Tokens::get(ui.ctx());
    let (rect, response) = ui.allocate_exact_size(CARD, if enabled { egui::Sense::click() } else { egui::Sense::hover() });
    let painter = ui.painter();
    painter.rect_filled(rect, 6.0, if response.hovered() && enabled { t.hover } else { t.panel });
    if response.has_focus() {
        painter.rect_stroke(rect, 6.0, egui::Stroke::new(1.5, t.accent), egui::StrokeKind::Inside);
    }
    let inner = rect.shrink(12.0);
    let title = painter.layout(document.title.clone(), crate::theme::semibold(13.0), t.text_strong, inner.width());
    painter.with_clip_rect(egui::Rect::from_min_size(inner.min, egui::vec2(inner.width(), 34.0))).galley(inner.min, title, t.text_strong);
    let (detail, live) = if waking {
        (tr(lang, "Opening…").to_string(), false)
    } else if document.editing.is_empty() {
        (edited(lang, document.updated), false)
    } else {
        (tr(lang, "{names} here now").replace("{names}", &names(lang, &document.editing)), true)
    };
    let detail_at = egui::pos2(inner.min.x + if live { 12.0 } else { 0.0 }, inner.max.y - 12.0);
    if live {
        painter.circle_filled(egui::pos2(inner.min.x + 4.0, inner.max.y - 5.0), 4.0, t.accent);
    }
    let detail_text = painter.layout_no_wrap(detail.clone(), egui::FontId::proportional(11.0), t.text_dim);
    painter.with_clip_rect(rect.shrink(8.0)).galley(detail_at, detail_text, t.text_dim);
    let label = format!("{}, {detail}", document.title);
    response.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, enabled, &label));
    response
}

/// What the Share panel needs to know about the document in front.
pub(super) struct PanelContext {
    pub(super) needs_address: bool,
    /// A document is open and is not in a room.
    pub(super) can_publish: bool,
    pub(super) in_room: bool,
}

/// The team's part of the Share panel.
pub(super) fn show(c: &mut Collaboration, lang: &str, ui: &mut Ui, context: PanelContext) -> Option<TeamAction> {
    let t = Tokens::get(ui.ctx());
    let mut action = None;
    if !c.team.signed_in() {
        if context.in_room {
            return None;
        }
        ui.strong(tr(lang, "Your team"));
        ui.label(
            RichText::new(tr(
                lang,
                "Sign in to keep this document online for your team. No invitations to send, and it is there whenever someone opens Collate.",
            ))
            .small()
            .color(t.text_dim),
        );
        return sign_in(&mut c.team, &mut c.name, lang, ui, context.needs_address);
    }
    let me = c.team.account.as_ref().map(|account| account.email.clone()).unwrap_or_default();
    if let Some(document) = c.team.opened_document().cloned() {
        // In a team document: who can open it, chosen from the team.
        ui.strong(tr(lang, "Who can open this document"));
        let manages = document.owner == me || c.team.owns_team();
        let members = c.team.team().map(|team| team.members.clone()).unwrap_or_default();
        let name_width = controls::name_width(ui);
        egui::Grid::new("document-people").num_columns(3).spacing(egui::vec2(8.0, 6.0)).show(ui, |ui| {
            for member in &members {
                let shown = if member.name.is_empty() { member.email.clone() } else { member.name.clone() };
                let owner = member.email == document.owner;
                let invited = owner || document.people.contains(&member.email);
                controls::badge(ui, &shown, people::color_for(&member.email), 22.0, false, egui::Sense::hover());
                ui.vertical(|ui| {
                    ui.set_width(name_width);
                    ui.spacing_mut().item_spacing.y = 0.0;
                    ui.add(egui::Label::new(&shown).truncate());
                    let detail = if owner {
                        tr(lang, "Added this document").to_string()
                    } else if !member.name.is_empty() {
                        member.email.clone()
                    } else {
                        tr(lang, "Has not signed in yet").to_string()
                    };
                    ui.add(egui::Label::new(RichText::new(detail).small().color(t.text_dim)).truncate());
                });
                if owner {
                    ui.label(RichText::new(tr(lang, "Owner")).small().color(t.text_dim));
                } else if manages {
                    let (verb, allow) = if invited { ("Remove", false) } else { ("Invite", true) };
                    let button = ui.add_enabled(!c.team.busy(), Button::new(tr(lang, verb)));
                    ui.ctx().accesskit_node_builder(button.id, |node| node.set_label(format!("{} {shown}", tr(lang, verb))));
                    if button.clicked() {
                        action = Some(TeamAction::Share { document: document.id.clone(), email: member.email.clone(), allow });
                    }
                } else {
                    ui.label(RichText::new(tr(lang, if invited { "Can edit" } else { "Not invited" })).small().color(t.text_dim));
                }
                ui.end_row();
            }
        });
        if manages {
            action = invite_field(&mut c.team, lang, ui, "Invite someone new by email").or(action);
            if !c.team.confirm_delete {
                if ui.small_button(tr(lang, "Take this document off the team…")).clicked() {
                    c.team.confirm_delete = true;
                }
            } else {
                let warning = ui.label(tr(lang, "The team can no longer open it. Everyone keeps the copy they have open."));
                ui.ctx().accesskit_node_builder(warning.id, |node| node.set_live(egui::accesskit::Live::Polite));
                ui.horizontal(|ui| {
                    if ui.button(tr(lang, "Keep it")).clicked() {
                        c.team.confirm_delete = false;
                    }
                    if ui.button(tr(lang, "Take it off the team")).clicked() {
                        c.team.confirm_delete = false;
                        action = Some(TeamAction::Delete(document.id.clone()));
                    }
                });
            }
        }
    } else if !context.in_room {
        ui.horizontal_wrapped(|ui| action = team_picker(&mut c.team, lang, ui));
        if let Some(team) = c.team.team().cloned() {
            if context.can_publish {
                let label = tr(lang, "Add this document to {team}").replace("{team}", &team.name);
                if ui.add_enabled(!c.team.busy(), controls::primary_button_text(ui, label)).clicked() {
                    action = Some(TeamAction::Publish);
                }
                ui.label(
                    RichText::new(tr(lang, "The team's hub keeps it online. You choose who in the team can open it.")).small().color(t.text_dim),
                );
            }
            ui.add_space(6.0);
            ui.strong(tr(lang, "Members"));
            let owner = c.team.owns_team();
            let name_width = controls::name_width(ui);
            egui::Grid::new("team-members").num_columns(3).spacing(egui::vec2(8.0, 6.0)).show(ui, |ui| {
                for member in &team.members {
                    let shown = if member.name.is_empty() { member.email.clone() } else { member.name.clone() };
                    controls::badge(ui, &shown, people::color_for(&member.email), 22.0, false, egui::Sense::hover());
                    ui.vertical(|ui| {
                        ui.set_width(name_width);
                        ui.spacing_mut().item_spacing.y = 0.0;
                        ui.add(egui::Label::new(&shown).truncate());
                        let detail = match (member.owner, member.name.is_empty()) {
                            (true, _) => tr(lang, "Owner").to_string(),
                            (false, true) => tr(lang, "Invited").to_string(),
                            (false, false) => member.email.clone(),
                        };
                        ui.add(egui::Label::new(RichText::new(detail).small().color(t.text_dim)).truncate());
                    });
                    ui.horizontal(|ui| {
                        // Someone yet to sign in can be handed a code by anyone in the team; an
                        // owner can also make one that signs a member in on another computer.
                        if member.email != me && (member.name.is_empty() || owner) {
                            let button = ui.add_enabled(!c.team.busy(), Button::new(tr(lang, "Code")));
                            ui.ctx().accesskit_node_builder(button.id, |node| node.set_label(format!("{} {shown}", tr(lang, "Sign-in code for"))));
                            if button.clicked() {
                                action = Some(TeamAction::MakePass(member.email.clone()));
                            }
                        }
                        if owner && !member.owner {
                            let button = ui.add_enabled(!c.team.busy(), Button::new(tr(lang, "Remove")));
                            ui.ctx().accesskit_node_builder(button.id, |node| node.set_label(format!("{} {shown}", tr(lang, "Remove"))));
                            if button.clicked() {
                                action = Some(TeamAction::RemoveMember(member.email.clone()));
                            }
                        }
                    });
                    ui.end_row();
                }
            });
            action = invite_field(&mut c.team, lang, ui, "Invite to the team by email").or(action);
        }
    }
    pass_note(&mut c.team, lang, ui);
    message(&c.team, lang, ui);
    action
}

/// The code just made for someone, to copy and send them in any chat.
fn pass_note(team: &mut TeamSpace, lang: &str, ui: &mut Ui) {
    let Some((email, code)) = team.pass.clone() else { return };
    let t = Tokens::get(ui.ctx());
    ui.add_space(6.0);
    egui::Frame::new().fill(t.input).stroke(egui::Stroke::new(1.0, t.input_border)).corner_radius(6.0).inner_margin(egui::Margin::same(10)).show(
        ui,
        |ui| {
            ui.set_width(ui.available_width());
            ui.label(RichText::new(tr(lang, "Sign-in code for {email}").replace("{email}", &email)).small().color(t.text_dim));
            let shown = ui.label(RichText::new(&code).monospace().size(18.0).color(t.text_strong));
            ui.ctx().accesskit_node_builder(shown.id, |node| node.set_live(egui::accesskit::Live::Polite));
            ui.label(RichText::new(tr(lang, "Send it to them in any chat. It works once, within 7 days.")).small().color(t.text_dim));
            ui.horizontal(|ui| {
                if ui.button(tr(lang, "Copy")).clicked() {
                    ui.ctx().copy_text(code.clone());
                    team.say(tr(lang, "Copied the code.").to_string(), false);
                }
                if ui.button(tr(lang, "Done")).clicked() {
                    team.pass = None;
                }
            });
        },
    );
}

fn invite_field(team: &mut TeamSpace, lang: &str, ui: &mut Ui, hint: &str) -> Option<TeamAction> {
    let mut action = None;
    ui.horizontal(|ui| {
        let field = ui.add(TextEdit::singleline(&mut team.invite).char_limit(254).hint_text(tr(lang, hint)).desired_width(200.0));
        let ready = team.invite.contains('@') && !team.busy();
        if (ui.add_enabled(ready, Button::new(tr(lang, "Invite"))).clicked() || submitted(ui, &field)) && ready {
            action = Some(TeamAction::Invite(team.invite.trim().to_owned()));
        }
    });
    action
}
