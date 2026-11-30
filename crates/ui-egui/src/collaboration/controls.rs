use std::ops::Range;

use designcraft_collab::{CommentAnchor, Operation, RoomProtocol, SharedId};
use designcraft_collab_core::ActorId;
use designcraft_doc::{AssetId, Document, StoryId, TextSel};
use designcraft_engine::Session;
#[cfg(test)]
use egui::Context;
use egui::{Button, Color32, RichText, Stroke, TextEdit, Ui};
use serde_json::json;
use web_time::Instant;

use super::{Collaboration, Mode, Room, history::HistoryAction, linked_copy, oversized, people, team};
use crate::{DesignApp, app::file_dialogs::Bound, i18n::tr, theme::Tokens};

/// How long "Invitation copied" stays up.
const COPIED_SECONDS: f32 = 2.5;
/// A badge in the top bar, and the smallest target a pointer can be asked to hit.
const BADGE: f32 = 24.0;
/// Room for a name in a list of people, leaving space for a badge and two buttons. A longer
/// name is cut short with an ellipsis.
pub(super) fn name_width(ui: &Ui) -> f32 {
    (ui.available_width() - 150.0).clamp(84.0, 180.0)
}

enum Action {
    Connect(bool),
    StartNewRoom,
    ShareLinkedCopy,
    OpenSavedRoomCopy,
    ReceiveSeed,
    CancelDownload,
    Reconnect,
    Disconnect,
    ChooseArtworkFolder,
    ClearArtworkFolder,
    History(HistoryAction),
    Comment(Box<Operation>),
    SelectCommentText(StoryId, Range<usize>),
    ShowImage(AssetId),
    Person(PersonAction),
    Team(team::TeamAction),
}

#[derive(Clone, Copy)]
enum PersonAction {
    GoTo(ActorId),
    Follow(Option<ActorId>),
}

impl DesignApp {
    /// The Share panel on its own, for tests that drive it without the rest of the interface.
    #[cfg(test)]
    pub(crate) fn show_collaboration(&mut self, ctx: &Context) {
        egui::Window::new("Share")
            .id(egui::Id::unique("share-document"))
            .collapsible(false)
            .default_width(320.0)
            .show(ctx, |ui| self.share_panel(ui));
    }

    /// The Share panel: the team, the room, the people in it and their comments.
    pub(crate) fn share_panel(&mut self, ui: &mut Ui) {
        let language = &self.ui.language.clone();
        let current_page = crate::canvas::current_page(self).unwrap_or(0);
        let history = [self.shared_history_enabled("edit.undo"), self.shared_history_enabled("edit.redo")].map(|flag| flag.unwrap_or(false));
        let needs_address = self.hub_address().trim().is_empty();
        let c = &mut self.collaboration;
        // The name people saw last time, once, so clearing the field stays cleared.
        if !std::mem::replace(&mut c.name_restored, true) && c.name.is_empty() {
            c.name = self.ui.share_name.clone();
        }
        let action = show(c, &self.session, language, ui, current_page, history, needs_address);
        if (c.room.is_some() || c.joining.is_some()) && !c.name.trim().is_empty() && self.ui.share_name != c.name.trim() {
            self.ui.share_name = c.name.trim().to_owned();
        }
        match action {
            Some(Action::Connect(host)) => {
                if let Err(error) = self.connect_collaboration(host) {
                    self.collaboration.message = if host && self.collaboration.room_conflict.is_some() { None } else { Some(error) };
                }
            }
            Some(Action::StartNewRoom) => {
                if let Err(error) = self.start_new_room_from_current() {
                    self.collaboration.message = Some(error);
                }
            }
            Some(Action::ShareLinkedCopy) => {
                if let Err(error) = self.ask_share_linked_copy() {
                    self.collaboration.message = Some(error);
                }
            }
            Some(Action::OpenSavedRoomCopy) => {
                if let Err(error) = self.open_saved_room_copy() {
                    self.collaboration.message = Some(error);
                }
            }
            Some(Action::ReceiveSeed) => {
                if let Err(error) = self.start_seed_download() {
                    self.collaboration.message = Some(error);
                }
            }
            Some(Action::CancelDownload) => {
                self.collaboration.joining = None;
            }
            Some(Action::Reconnect) => {
                if let Err(error) = self.reconnect_collaboration()
                    && let Some(room) = self.collaboration.room.as_mut()
                {
                    room.error = Some(error);
                }
            }
            Some(Action::ChooseArtworkFolder) => {
                let title = tr(&self.ui.language, "Choose shared artwork folder").to_string();
                if let Err(error) = self.ask_folder(&title, Bound::App, |app, path| {
                    app.collaboration.artwork_folder = Some(path.into());
                    app.collaboration.message = None;
                    Ok(serde_json::Value::Null)
                }) {
                    self.collaboration.message = Some(error);
                }
            }
            Some(Action::ClearArtworkFolder) => self.collaboration.artwork_folder = None,
            Some(Action::Disconnect) => {
                let _ = self.leave_room();
            }
            Some(Action::Person(action)) => self.person_action(action),
            Some(Action::Team(action)) => self.team_action(action),
            Some(Action::History(action)) => {
                let command = if action == HistoryAction::Undo { "edit.undo" } else { "edit.redo" };
                if let Some(Err(error)) = self.shared_history_command(command)
                    && let Some(room) = self.collaboration.room.as_mut()
                {
                    room.error = Some(error);
                }
            }
            Some(Action::Comment(edit)) => {
                let Some(room) = self.collaboration.room.as_mut() else { return };
                let posted = matches!(&*edit, Operation::CreateComment { .. } | Operation::Reply { .. });
                match room.queue_local(&mut self.session, vec![*edit]) {
                    Ok(()) if posted => {
                        self.collaboration.comment.clear();
                        self.collaboration.reply_to = None;
                        self.collaboration.comment_needs_text_selection = false;
                    }
                    Ok(()) => {}
                    Err(error) => room.error = Some(error),
                }
            }
            Some(Action::ShowImage(asset)) => {
                if self.run("links.goTo", json!({"asset": asset.0})).is_ok()
                    && let Some(st) = self.session.active()
                    && let Some(loc) = st.selection.items.first().and_then(|&id| st.doc.find(id))
                    && let Some(item) = st.doc.item_at(&loc)
                {
                    let bounds = st.doc.parent_xf(&loc).transform_rect_bbox(item.bounds());
                    crate::canvas::go_to_spread_rect(self, loc.spread, bounds);
                }
            }
            Some(Action::SelectCommentText(story, range)) => {
                if self.run("tool.select", json!({"tool": "type"})).is_ok()
                    && self.run("text.select", json!({"story": story.0, "anchor": range.start, "focus": range.end})).is_ok()
                    && let Some(st) = self.session.active()
                {
                    let layout = self.session.cache.get(&st.doc, story, None);
                    let location = designcraft_compose::caret(&layout, range.start)
                        .and_then(|(frame, ..)| layout.frames.get(frame))
                        .and_then(|frame| st.doc.find(frame.frame));
                    if let Some(loc) = location
                        && let Some(item) = st.doc.item_at(&loc)
                    {
                        let bounds = st.doc.parent_xf(&loc).transform_rect_bbox(item.bounds());
                        crate::canvas::go_to_spread_rect(self, loc.spread, bounds);
                    }
                }
            }
            None => {}
        }
    }

    /// Leave the room, dropping any edit it has not confirmed. The document stays open.
    pub(super) fn leave_room(&mut self) -> Result<(), String> {
        if let Some(room) = self.collaboration.room.as_mut()
            && let Err(error) = room.clear_pending(&mut self.session)
        {
            room.stop_with_error(&error);
            return Err(error);
        }
        self.collaboration.room = None;
        self.collaboration.comment.clear();
        self.collaboration.reply_to = None;
        self.collaboration.comment_needs_text_selection = false;
        self.collaboration.confirm_discard = false;
        self.collaboration.confirm_stop = false;
        self.collaboration.copied = None;
        self.session.defer_document_edits(None);
        Ok(())
    }

    pub(crate) fn collaboration_button(&mut self, ui: &mut Ui) {
        let lang = self.ui.language.clone();
        // Filled while the document is not shared or is live; outlined while it is not reachable.
        let (label, filled) = match &self.collaboration.room {
            None => ("Share", true),
            Some(room) if room.fatal => ("Not connected", false),
            Some(room) if room.online => ("Sharing", true),
            Some(room) if room.has_joined => ("Reconnecting…", false),
            Some(_) => ("Connecting…", false),
        };
        let live = self.collaboration.room.as_ref().is_some_and(|room| room.online && !room.fatal);
        if share_pill(ui, tr(&lang, label), filled, live).clicked() {
            let _ = self.run("app.shareDocument", serde_json::Value::Null);
        }
        // The other people in the room, beside the button that opened it.
        let Some(room) = &self.collaboration.room else { return };
        let doc = self.session.active().filter(|st| st.uid == room.doc_uid).map(|st| &st.doc);
        let mut action = None;
        for peer in room.others() {
            let page = doc.and_then(|doc| room.page_of(peer.actor, doc)).map(|page| self.session.page_label(page));
            let following = room.is_following(peer.actor);
            let badge = badge(ui, &peer.name, room.color(peer.actor), BADGE, following, egui::Sense::click());
            badge.widget_info(|| egui::WidgetInfo::selected(egui::Role::Button, true, following, &peer.name));
            egui::Popup::menu(&badge).show(|ui| {
                ui.label(RichText::new(&peer.name).strong());
                ui.label(RichText::new(place(&lang, page.as_deref())).small());
                ui.separator();
                action = person_buttons(ui, &lang, peer.actor, &peer.name, page.is_some(), following, true).or(action);
            });
            badge.on_hover_text(&peer.name);
        }
        if let Some(action) = action {
            self.person_action(action);
        }
    }

    fn person_action(&mut self, action: PersonAction) {
        let result = match action {
            PersonAction::GoTo(actor) => self.go_to_collaborator(actor),
            PersonAction::Follow(actor) => self.follow_collaborator(actor),
        };
        if let Err(error) = result {
            let message = tr(&self.ui.language, &error).to_string();
            self.status(message);
        }
    }
}

/// Text that reads on `fill`: white on a dark accent, black on a light one.
pub(super) fn text_on(fill: Color32) -> Color32 {
    let [r, g, b, _] = fill.to_normalized_gamma_f32();
    if 0.299 * r + 0.587 * g + 0.114 * b > 0.6 { Color32::BLACK } else { Color32::WHITE }
}

/// The app bar's Share button: a pill with the two-people icon. `live` adds a dot for a room that
/// is connected.
fn share_pill(ui: &mut Ui, label: &str, filled: bool, live: bool) -> egui::Response {
    let t = Tokens::get(ui.ctx());
    let font = crate::theme::semibold(12.5);
    let ink = if filled { text_on(t.accent_strong) } else { t.text_strong };
    let galley = ui.painter().layout_no_wrap(label.to_owned(), font, ink);
    let (icon, gap, pad, height) = (14.0, 6.0, 12.0, 24.0);
    let dot = if live { 6.0 + gap } else { 0.0 };
    let width = pad + icon + gap + galley.size().x + dot + pad;
    let (rect, response) = ui.allocate_exact_size(egui::vec2(width, height), egui::Sense::click());
    let response = response.on_hover_cursor(egui::CursorIcon::PointingHand);
    let painter = ui.painter();
    let radius = height / 2.0;
    if filled {
        let fill = if response.is_pointer_button_down_on() {
            t.accent_strong.gamma_multiply(0.85)
        } else if response.hovered() {
            t.accent
        } else {
            t.accent_strong
        };
        painter.rect_filled(rect, radius, fill);
    } else {
        painter.rect(rect, radius, if response.hovered() { t.hover } else { t.button }, Stroke::new(1.0, t.accent_strong), egui::StrokeKind::Inside);
    }
    if response.has_focus() {
        painter.rect_stroke(rect.expand(2.0), radius + 2.0, Stroke::new(1.5, t.accent), egui::StrokeKind::Outside);
    }
    let mut x = rect.min.x + pad;
    let icon_rect = egui::Rect::from_center_size(egui::pos2(x + icon / 2.0, rect.center().y), egui::vec2(icon, icon));
    crate::icons::paint(painter, icon_rect, "panel-share", ink);
    x += icon + gap;
    crate::rtl::paint(painter, egui::pos2(x, rect.center().y), egui::Align2::LEFT_CENTER, label, crate::theme::semibold(12.5), ink);
    if live {
        x += galley.size().x + gap;
        painter.circle_filled(egui::pos2(x + 3.0, rect.center().y), 3.0, ink);
    }
    response.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, true, label));
    response
}

/// A person's initials on their colour. `ring` marks the person the view follows.
pub(super) fn badge(ui: &mut Ui, name: &str, color: Color32, size: f32, ring: bool, sense: egui::Sense) -> egui::Response {
    let (rect, response) = ui.allocate_exact_size(egui::vec2(size, size), sense);
    let t = Tokens::get(ui.ctx());
    let radius = size / 2.0 - 2.0;
    let painter = ui.painter();
    painter.circle_filled(rect.center(), radius, color);
    if response.has_focus() || response.hovered() || ring {
        painter.circle_stroke(rect.center(), radius + 1.25, Stroke::new(1.5, if response.has_focus() { t.accent } else { t.text_strong }));
    }
    painter.text(rect.center(), egui::Align2::CENTER_CENTER, people::initials(name), egui::FontId::proportional(radius), Color32::WHITE);
    response
}

/// "Page 12", or that the person is not on a page.
fn place(lang: &str, page: Option<&str>) -> String {
    match page {
        Some(page) => tr(lang, "Page {page}").replace("{page}", page),
        None => tr(lang, "Not on a page").to_string(),
    }
}

/// Go to and Follow for one person: menu items under a badge, or buttons in the list of people.
fn person_buttons(ui: &mut Ui, lang: &str, actor: ActorId, name: &str, located: bool, following: bool, in_menu: bool) -> Option<PersonAction> {
    let go_label = tr(lang, "Go to");
    // A menu item says what choosing it does; a button in the list stays pressed while following.
    let follow_label = tr(lang, if following && in_menu { "Stop following" } else { "Follow" });
    let go = ui.add_enabled(located, Button::new(go_label));
    let follow = ui.add(Button::new(follow_label).selected(following && !in_menu));
    if !in_menu {
        // In a list of people, each button's name says whose it is.
        ui.ctx().accesskit_node_builder(go.id, |node| node.set_label(format!("{go_label} {name}")));
        ui.ctx().accesskit_node_builder(follow.id, |node| node.set_label(format!("{follow_label} {name}")));
    }
    let action = if go.clicked() {
        Some(PersonAction::GoTo(actor))
    } else if follow.clicked() {
        Some(PersonAction::Follow((!following).then_some(actor)))
    } else {
        None
    };
    if in_menu && action.is_some() {
        ui.close();
    }
    action
}

fn show(
    c: &mut Collaboration,
    session: &Session,
    lang: &str,
    ui: &mut Ui,
    current_page: usize,
    history: [bool; 2],
    needs_address: bool,
) -> Option<Action> {
    if c.linked_copy.is_some() {
        let message = ui.label(tr(lang, "Preparing the shared copy…"));
        ui.ctx().accesskit_node_builder(message.id, |node| node.set_live(egui::accesskit::Live::Polite));
        return None;
    }
    if let Some(joining) = &c.joining {
        if let Some(progress) = joining.artwork_progress() {
            artwork_progress(ui, lang, progress);
        } else {
            ui.label(tr(lang, "Receiving the shared document…"));
        }
        return ui.button(tr(lang, "Cancel")).clicked().then_some(Action::CancelDownload);
    }
    if c.room.is_some() {
        return show_room(c, session, lang, ui, current_page, history);
    }
    let context = team::PanelContext { needs_address, can_publish: session.active().is_some(), in_room: false };
    let team = team::show(c, lang, ui, context).map(Action::Team);
    ui.add_space(6.0);
    // Without a hub, an invitation is the way to share. With a team it is the exception.
    let invitation = egui::CollapsingHeader::new(tr(lang, "Share with an invitation instead"))
        .id_salt("share-by-invitation")
        .default_open(!c.team.signed_in())
        .show(ui, |ui| show_start(c, session, lang, ui));
    team.or(invitation.body_returned.flatten())
}

/// Before a room: share the open document, or join someone else's.
fn show_start(c: &mut Collaboration, session: &Session, lang: &str, ui: &mut Ui) -> Option<Action> {
    // A room that ended on its own leaves nothing to confirm or to report as copied.
    c.confirm_stop = false;
    c.copied = None;
    let has_document = session.active().is_some();
    ui.label(tr(lang, "Your name"));
    ui.add(TextEdit::singleline(&mut c.name).char_limit(60).hint_text(tr(lang, "Shown to the people you work with")));
    let has_name = !c.name.trim().is_empty();
    let mut action = None;
    if has_document {
        ui.add_space(8.0);
        ui.strong(tr(lang, "Share this document"));
        let conflicted = c.room_conflict.as_ref().is_some_and(|conflict| conflict.applies(session));
        let relay = c.relay.get_or_insert(RoomProtocol::CURRENT.is_automerge());
        ui.checkbox(relay, tr(lang, "Let people join from other networks")).on_hover_text(tr(
            lang,
            "Uses an encrypted relay when a direct connection is not possible. Leave it off when everyone is on the same network.",
        ));
        let folder = if RoomProtocol::Automerge.is_supported() { show_artwork_folder(c, lang, ui) } else { None };
        let host = if let Some(conflict) = c.room_conflict.as_mut().filter(|conflict| conflict.applies(session)) {
            let message = ui.label(tr(
                lang,
                "This document differs from the saved room. Starting a new room keeps the previous room and creates a new invitation.",
            ));
            ui.ctx().accesskit_node_builder(message.id, |node| node.set_live(egui::accesskit::Live::Polite));
            let start = ui.add_enabled(has_name, room_button(lang, "Start a new room from this version"));
            if std::mem::take(&mut conflict.focus_start) && start.enabled() {
                start.request_focus();
            }
            if start.clicked() {
                Some(Action::StartNewRoom)
            } else if ui.add(room_button(lang, "Open saved room copy")).clicked() {
                Some(Action::OpenSavedRoomCopy)
            } else {
                None
            }
        } else {
            let oversized = oversized_images(c, session);
            let can_copy = RoomProtocol::Automerge.is_supported();
            let shown = if can_copy && !oversized.is_empty() { show_oversized(lang, ui, oversized) } else { None };
            let (label, action) = if can_copy && !oversized.is_empty() {
                ("Share a copy with smaller images…", Action::ShareLinkedCopy)
            } else if can_copy && session.active().is_some_and(|state| linked_copy::has_linked_artwork(&state.doc)) {
                ("Share a copy with artwork…", Action::ShareLinkedCopy)
            } else {
                ("Start sharing", Action::Connect(true))
            };
            ui.add_enabled(has_name, primary_button(ui, lang, label)).clicked().then_some(action).or(shown)
        };
        let recovery = cfg!(target_os = "macos")
            && !conflicted
            && session.recovery_dir.is_some()
            && session.active().is_some_and(|state| state.path.is_some())
            && ui.collapsing(tr(lang, "Room recovery"), |ui| ui.add(room_button(lang, "Open saved room copy")).clicked()).body_returned == Some(true);
        action = folder.or(host).or(recovery.then_some(Action::OpenSavedRoomCopy));
        ui.separator();
    }
    ui.add_space(if has_document { 0.0 } else { 8.0 });
    ui.strong(tr(lang, "Join a room"));
    ui.label(tr(lang, "Invitation"));
    ui.add(TextEdit::singleline(&mut c.join_code).password(true).char_limit(4096).hint_text(tr(lang, "Paste the invitation you were sent")));
    let can_join = has_name && !c.join_code.trim().is_empty();
    let join = if has_document { room_button(lang, "Join room") } else { primary_button(ui, lang, "Join room") };
    if ui.add_enabled(can_join, join).on_hover_text(tr(lang, "Opens the shared document in a new tab.")).clicked() {
        action = action.or(Some(Action::ReceiveSeed));
    }
    if has_document
        && ui
            .add_enabled(can_join, room_button(lang, "Join with open document"))
            .on_hover_text(tr(lang, "For returning to a room with the saved copy you already have open."))
            .clicked()
    {
        action = action.or(Some(Action::Connect(false)));
    }
    if !has_name {
        ui.small(tr(lang, "Enter your name to share or join."));
    }
    if let Some(message) = &c.message {
        message_label(ui, lang, message, false);
    }
    action
}

/// In a room: its state, the invitation, who is here, shared history, comments and leaving.
fn show_room(c: &mut Collaboration, session: &Session, lang: &str, ui: &mut Ui, current_page: usize, history: [bool; 2]) -> Option<Action> {
    let room = c.room.as_mut()?;
    let t = Tokens::get(ui.ctx());
    if let Some(progress) = room.artwork_progress().filter(|_| room.online && !room.fatal) {
        artwork_progress(ui, lang, progress);
    } else {
        let status = room_status(room, session);
        ui.horizontal(|ui| {
            let (dot, _) = ui.allocate_exact_size(egui::vec2(8.0, 8.0), egui::Sense::hover());
            ui.painter().circle_filled(dot.center(), 4.0, if status == "Connected" { t.accent } else { t.text_disabled });
            let message = ui.label(tr(lang, status));
            ui.ctx().accesskit_node_builder(message.id, |node| node.set_live(egui::accesskit::Live::Polite));
        });
    }
    if let Some(error) = &room.error {
        message_label(ui, lang, error, false);
    }
    if let Some(notice) = &room.notice {
        message_label(ui, lang, notice, true);
    }
    if let Some(code) = &room.invitation {
        ui.horizontal(|ui| {
            if ui.add(primary_button(ui, lang, "Copy invitation")).clicked() {
                ui.ctx().copy_text(code.clone());
                c.copied = Some(Instant::now());
            }
            if c.copied.is_some_and(|at| at.elapsed().as_secs_f32() < COPIED_SECONDS) {
                let copied = ui.label(tr(lang, "Invitation copied"));
                ui.ctx().accesskit_node_builder(copied.id, |node| node.set_live(egui::accesskit::Live::Polite));
                ui.ctx().request_repaint_after(std::time::Duration::from_millis(250));
            }
        });
        ui.small(tr(lang, "Anyone with the invitation can edit. Send it privately."));
    }

    let mut action = None;
    let doc = session.active().filter(|st| st.uid == room.doc_uid).map(|st| &st.doc);
    ui.add_space(8.0);
    ui.strong(tr(lang, "People"));
    let team_document = c.team.opened.is_some();
    let name_width = name_width(ui);
    egui::Grid::new("share-people").num_columns(3).spacing(egui::vec2(8.0, 6.0)).show(ui, |ui| {
        for (peer, you) in room.local.iter().map(|peer| (peer, true)).chain(room.peers.values().map(|peer| (peer, false))) {
            // A team's hub is where the document lives, not someone in it.
            if team_document && room.is_server(peer.actor) {
                continue;
            }
            let following = room.is_following(peer.actor);
            badge(ui, &peer.name, room.color(peer.actor), 22.0, following, egui::Sense::hover());
            let page = doc.and_then(|doc| room.page_of(peer.actor, doc)).map(|page| session.page_label(page));
            let server = room.is_server(peer.actor);
            let detail = if you {
                tr(lang, if matches!(room.mode, Mode::Host { .. }) { "You · Host" } else { "You" }).to_string()
            } else if server {
                tr(lang, "Keeps this room online").to_string()
            } else {
                let host = (room.host == Some(peer.actor)).then(|| tr(lang, "Host").to_string());
                host.into_iter().chain(Some(place(lang, page.as_deref()))).collect::<Vec<_>>().join(" · ")
            };
            ui.vertical(|ui| {
                ui.set_width(name_width);
                ui.spacing_mut().item_spacing.y = 0.0;
                ui.add(egui::Label::new(&peer.name).truncate());
                ui.add(egui::Label::new(RichText::new(detail).small().color(t.text_dim)).truncate());
            });
            if !you && !server {
                ui.horizontal(|ui| {
                    action = person_buttons(ui, lang, peer.actor, &peer.name, page.is_some(), following, false).map(Action::Person).or(action.take());
                });
            }
            ui.end_row();
        }
    });
    let nobody_else = room.others().next().is_none() && room.online && !room.fatal;
    let has_invitation = room.invitation.is_some();
    if c.team.opened.is_some() {
        ui.add_space(8.0);
        let context = team::PanelContext { needs_address: false, can_publish: false, in_room: true };
        action = team::show(c, lang, ui, context).map(Action::Team).or(action);
    }
    let room = c.room.as_mut()?;
    if nobody_else && c.team.opened.is_none() {
        let waiting = if has_invitation { "Nobody else is here yet. Send the invitation to bring people in." } else { "Nobody else is here yet." };
        ui.label(RichText::new(tr(lang, waiting)).small().color(t.text_dim));
    }

    if matches!(room.mode, Mode::Guest { .. }) && (!room.online || room.fatal) {
        ui.label(tr(lang, "New invitation"));
        ui.add(TextEdit::singleline(&mut c.join_code).password(true).char_limit(4096).hint_text(tr(lang, "Paste a new invitation from the host")));
        if ui.add_enabled(!c.join_code.trim().is_empty(), Button::new(tr(lang, "Reconnect"))).clicked() {
            action = Some(Action::Reconnect);
        }
    }
    if let Some(st) = session.active().filter(|st| st.uid == room.doc_uid) {
        // A team document lives on the hub, so there is nothing local to recover.
        #[cfg(target_os = "macos")]
        if st.path.is_none() && c.team.opened.is_none() {
            ui.label(tr(lang, "Save a local copy to enable room recovery."));
        }
        ui.horizontal(|ui| {
            if ui.add_enabled(history[0], Button::new(tr(lang, "Undo my edit"))).clicked() {
                action = Some(Action::History(HistoryAction::Undo));
            }
            if ui.add_enabled(history[1], Button::new(tr(lang, "Redo my edit"))).clicked() {
                action = Some(Action::History(HistoryAction::Redo));
            }
        });
        ui.separator();
        ui.strong(tr(lang, "Comments"));
        action = comments(c, st, lang, ui, current_page).or(action);
    }
    let room = c.room.as_ref()?;
    let pending = !room.pending.is_empty() || room.typing.is_some() || session.has_deferred_edit();
    if (room.paused_typing().is_some() || room.story_queue_blocked) && ui.button(tr(lang, "Copy queued typing")).clicked() {
        let mut typing = room.declined_story_text();
        typing.push_str(room.paused_typing().unwrap_or_default());
        if !typing.is_empty() {
            ui.ctx().copy_text(typing);
        }
    }
    ui.separator();
    // A host who leaves takes the room with them, so that asks first while others are in it.
    let hosting = matches!(room.mode, Mode::Host { .. });
    let others = room.peers.len();
    if !pending && ui.button(tr(lang, if hosting { "Stop sharing" } else { "Leave room" })).clicked() {
        if hosting && others > 0 {
            c.confirm_stop = true;
        } else {
            return Some(Action::Disconnect);
        }
    }
    if !pending && c.confirm_stop {
        if others == 0 {
            c.confirm_stop = false;
        } else {
            let warning = ui.label(tr(lang, "This disconnects everyone in the room. To carry on later, share again and send a new invitation."));
            ui.ctx().accesskit_node_builder(warning.id, |node| node.set_live(egui::accesskit::Live::Polite));
            ui.horizontal(|ui| {
                if ui.button(tr(lang, "Keep sharing")).clicked() {
                    c.confirm_stop = false;
                }
                if ui.button(tr(lang, "Stop for everyone")).clicked() {
                    action = Some(Action::Disconnect);
                }
            });
        }
    }
    if pending && ui.button(tr(lang, "Discard unconfirmed edit…")).clicked() {
        c.confirm_discard = true;
    }
    if pending && c.confirm_discard {
        ui.label(tr(lang, "Leaving may discard an edit the host has not confirmed."));
        ui.horizontal(|ui| {
            if ui.button(tr(lang, "Keep waiting")).clicked() {
                c.confirm_discard = false;
            }
            if ui.button(tr(lang, "Discard and leave")).clicked() {
                action = Some(Action::Disconnect);
            }
        });
    }
    action
}

/// A message whose first line is fixed text and whose later lines may name files.
/// Each line is translated on its own; a line naming a file is shown as written.
fn message_label(ui: &mut Ui, lang: &str, message: &str, announce: bool) {
    let text = message.lines().map(|line| tr(lang, line)).collect::<Vec<_>>().join("\n");
    let label = ui.label(text);
    if announce {
        ui.ctx().accesskit_node_builder(label.id, |node| node.set_live(egui::accesskit::Live::Polite));
    }
}

fn oversized_images<'a>(c: &'a mut Collaboration, session: &Session) -> &'a [oversized::OversizedImage] {
    let Some(st) = session.active() else { return &[] };
    let key = (st.uid, st.revision);
    if c.oversized.as_ref().is_none_or(|(cached, _)| *cached != key) {
        c.oversized = Some((key, oversized::oversized_images(&st.doc)));
    }
    c.oversized.as_ref().map_or(&[], |(_, images)| images)
}

/// Name each image a room cannot share and say what sharing does about it.
fn show_oversized(lang: &str, ui: &mut Ui, images: &[oversized::OversizedImage]) -> Option<Action> {
    let heading = if images.len() == 1 { "One image is too large to share" } else { "Some images are too large to share" };
    let heading = ui.strong(tr(lang, heading));
    ui.ctx().accesskit_node_builder(heading.id, |node| node.set_live(egui::accesskit::Live::Polite));
    let mut action = None;
    for image in images.iter().take(5) {
        ui.horizontal(|ui| {
            let size =
                tr(lang, "{width} × {height} px").replace("{width}", &image.pixels.0.to_string()).replace("{height}", &image.pixels.1.to_string());
            ui.label(format!("{} · {size}", image.name));
            let show = tr(lang, "Show");
            let button = ui.add(Button::new(show));
            let name = format!("{show} {}", image.name);
            ui.ctx().accesskit_node_builder(button.id, |node| node.set_label(name));
            if button.clicked() {
                action = Some(Action::ShowImage(image.id));
            }
        });
    }
    if images.len() > 5 {
        ui.label(tr(lang, "and {count} more").replace("{count}", &(images.len() - 5).to_string()));
    }
    ui.label(tr(lang, oversized::LIMIT));
    ui.label(tr(lang, "Sharing makes a copy with smaller versions of these images. This document keeps the originals."));
    action
}

fn show_artwork_folder(c: &Collaboration, lang: &str, ui: &mut Ui) -> Option<Action> {
    ui.collapsing(tr(lang, "Shared artwork folder"), |ui| {
        ui.label(tr(lang, "Choose the same synced folder on each computer to share large originals."));
        if let Some(path) = &c.artwork_folder {
            let name = path.file_name().unwrap_or(path.as_os_str()).to_string_lossy();
            let selected = tr(lang, "Using {name}").replace("{name}", &name);
            let message = ui.label(selected);
            ui.ctx().accesskit_node_builder(message.id, |node| node.set_live(egui::accesskit::Live::Polite));
        }
        ui.horizontal(|ui| {
            if ui.add(room_button(lang, "Choose folder…")).clicked() {
                Some(Action::ChooseArtworkFolder)
            } else if c.artwork_folder.is_some() && ui.add(room_button(lang, "Clear folder")).clicked() {
                Some(Action::ClearArtworkFolder)
            } else {
                None
            }
        })
        .inner
    })
    .body_returned
    .flatten()
}

fn room_status(room: &Room, session: &Session) -> &'static str {
    if room.fatal {
        return "Connection stopped";
    }
    if room.story_queue_blocked {
        return "Some edits need attention";
    }
    if room.story_draft.is_some() {
        return match (room.online, room.storage.is_durable()) {
            (true, _) => "Syncing your edits…",
            (false, true) => "Offline. Edits are saved on this Mac.",
            (false, false) => "Offline. Your edits are waiting to sync.",
        };
    }
    if !room.online && room.can_draft_story() {
        return "Offline. Edits are saved on this Mac.";
    }
    if room.paused_typing().is_some() {
        return "Queued typing paused";
    }
    if !room.pending.is_empty() || room.typing.is_some() || session.has_deferred_edit() {
        return "Waiting for the host to confirm your edit";
    }
    match (room.can_edit(), room.online, &room.mode) {
        (true, true, _) => "Connected",
        (true, false, _) => "Offline. You can queue one edit.",
        (false, _, Mode::Host { .. }) if room.local.is_some() => "Room history is full",
        _ => "Connecting…",
    }
}

fn room_button<'a>(lang: &str, label: &'a str) -> Button<'a> {
    Button::new(tr(lang, label)).min_size(egui::vec2(0.0, 24.0))
}

/// The one action a section is for.
pub(super) fn primary_button<'a>(ui: &Ui, lang: &str, label: &'a str) -> Button<'a> {
    primary_button_text(ui, tr(lang, label).to_owned())
}

/// A primary action whose label carries a name.
pub(super) fn primary_button_text<'a>(ui: &Ui, label: String) -> Button<'a> {
    let t = Tokens::get(ui.ctx());
    Button::new(RichText::new(label).color(text_on(t.accent_strong))).fill(t.accent_strong).min_size(egui::vec2(0.0, 24.0))
}

fn artwork_progress(ui: &mut Ui, lang: &str, progress: super::attachments::ArtworkProgress) {
    let template = if progress.sending { "Sending artwork ({percent}%)" } else { "Receiving artwork ({percent}%)" };
    let fraction = progress.bytes as f64 / progress.total.max(1) as f64;
    let label = tr(lang, template).replace("{percent}", &((fraction * 100.0) as u32).to_string());
    ui.add(egui::ProgressBar::new(fraction as f32).text(label));
}

fn comments(c: &mut Collaboration, st: &designcraft_engine::DocState, lang: &str, ui: &mut Ui, current_page: usize) -> Option<Action> {
    let room = c.room.as_ref()?;
    let enabled = room.can_edit();
    let display_replica = room.story_draft.as_ref().map_or(&room.replica, |draft| &draft.visible);
    let mut action = None;
    egui::ScrollArea::vertical().id_salt("shared-comments").max_height(220.0).show(ui, |ui| {
        for thread in room.replica.comments() {
            ui.push_id(&thread.id, |ui| {
                ui.small(author(room, &thread.id));
                ui.label(&thread.text);
                let target = display_replica.comment_text_range(&st.doc, &thread.anchor);
                let orphaned = if thread.anchor.is_text() { target.is_none() } else { display_replica.comment_is_orphaned(&st.doc, thread) };
                if orphaned {
                    ui.small(tr(lang, "Anchor removed"));
                }
                for reply in &thread.replies {
                    ui.indent(&reply.id, |ui| {
                        ui.small(author(room, &reply.id));
                        ui.label(&reply.text);
                    });
                }
                ui.horizontal_wrapped(|ui| {
                    if let Some((story, range)) = target
                        && ui.button(tr(lang, "Select text")).clicked()
                    {
                        action = Some(Action::SelectCommentText(story, range));
                    }
                    if ui.add_enabled(enabled, Button::new(tr(lang, "Reply"))).clicked() {
                        c.reply_to = Some(thread.id.clone());
                    }
                    let resolve_label = if thread.resolved { "Reopen" } else { "Resolve" };
                    if ui.add_enabled(enabled, Button::new(tr(lang, resolve_label))).clicked() {
                        action = Some(Action::Comment(Box::new(Operation::SetResolved { thread: thread.id.clone(), resolved: !thread.resolved })));
                    }
                });
                ui.separator();
            });
        }
    });
    let local = room.local.as_ref()?;
    let text_selection = st.selection.text.filter(|selection| !selection.is_caret());
    let anchor = if let Some(selection) = text_selection {
        selected_text_anchor(ui, room, st, selection)
    } else if c.comment_needs_text_selection {
        None
    } else {
        st.selection
            .items
            .first()
            .and_then(|id| room.replica.shared_id(*id))
            .map(CommentAnchor::Object)
            .or_else(|| page_anchor(st.selection.page.unwrap_or(current_page), &st.doc))
    };
    if c.reply_to.is_none() {
        if text_selection.is_some() {
            let caption = if anchor.is_some() { "Attached to selected text" } else { "This text selection can’t be anchored." };
            ui.small(tr(lang, caption));
        } else if c.comment_needs_text_selection {
            ui.small(tr(lang, "Select text to reattach this comment."));
        }
    }
    ui.add_enabled(
        enabled,
        TextEdit::multiline(&mut c.comment)
            .desired_width(f32::INFINITY)
            .desired_rows(2)
            .char_limit(1000)
            .hint_text(tr(lang, if c.reply_to.is_some() { "Write a reply" } else { "Write a comment" })),
    );
    if c.comment.is_empty() {
        c.comment_needs_text_selection = false;
    }
    let can_post = enabled && (c.reply_to.is_some() || anchor.is_some()) && !c.comment.trim().is_empty();
    ui.horizontal(|ui| {
        if ui.add_enabled(can_post, Button::new(tr(lang, "Post"))).clicked() {
            let id = SharedId::Created { actor: local.actor.to_string(), sequence: room.next_sequence, index: 0 };
            let text = c.comment.trim().to_owned();
            let edit = match c.reply_to.as_ref() {
                Some(thread) => Some(Operation::Reply { thread: thread.clone(), id, text }),
                None => anchor.map(|anchor| Operation::CreateComment { id, anchor, text }),
            };
            action = edit.map(Box::new).map(Action::Comment);
        }
        if c.reply_to.is_some() && ui.button(tr(lang, "Cancel reply")).clicked() {
            c.reply_to = None;
        }
    });
    action
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct CommentSelection {
    document: u64,
    document_revision: u64,
    room_revision: u64,
    actor: designcraft_collab_core::ActorId,
    selection: TextSel,
}

fn selected_text_anchor(ui: &Ui, room: &Room, st: &designcraft_engine::DocState, selection: TextSel) -> Option<CommentAnchor> {
    if selection.cell.is_some() {
        return None;
    }
    let key = ui.make_persistent_id("text-comment-selection");
    let source = CommentSelection {
        document: st.uid,
        document_revision: st.revision,
        room_revision: room.revision,
        actor: room.local.as_ref()?.actor,
        selection,
    };
    if let Some((saved, anchor)) = ui.data(|data| data.get_temp::<(CommentSelection, Option<CommentAnchor>)>(key))
        && saved == source
    {
        return anchor;
    }
    let anchor = room.replica.text_comment_anchor(&st.doc, selection.story, selection.range());
    ui.data_mut(|data| data.insert_temp(key, (source, anchor.clone())));
    anchor
}

fn page_anchor(index: usize, doc: &Document) -> Option<CommentAnchor> {
    doc.spreads.iter().flat_map(|spread| &spread.pages).nth(index).map(|page| CommentAnchor::Page(page.id))
}

fn author(room: &Room, id: &SharedId) -> String {
    let Some(actor) = id.author() else { return String::new() };
    room.peers
        .values()
        .chain(room.local.iter())
        .find(|peer| peer.actor.to_string() == actor)
        .map_or_else(|| actor.chars().take(12).collect(), |peer| peer.name.clone())
}
