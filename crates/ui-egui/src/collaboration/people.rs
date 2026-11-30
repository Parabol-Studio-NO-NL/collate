//! The people in a room: each person's colour and initials, where they are working, and
//! keeping one of them in view.

use std::collections::BTreeMap;

use designcraft_collab_core::ActorId;
use designcraft_doc::{Document, SpreadRef};
use designcraft_geom::{Point, Rect as DRect};
use designcraft_tools::CanvasLayout;
use egui::Color32;
use serde_json::{Value, json};
use web_time::Instant;

use super::Room;
use crate::{DesignApp, canvas::Xf, i18n::tr};

/// Identity colours. They are the same in every theme, so a person keeps one colour on the page,
/// in the top bar and in the Share window. Each carries white text at 4.5:1 or better.
pub(super) const COLORS: [Color32; 8] = [
    Color32::from_rgb(21, 102, 166),
    Color32::from_rgb(140, 67, 143),
    Color32::from_rgb(15, 118, 88),
    Color32::from_rgb(167, 71, 26),
    Color32::from_rgb(159, 51, 82),
    Color32::from_rgb(84, 82, 190),
    Color32::from_rgb(104, 98, 12),
    Color32::from_rgb(168, 38, 134),
];

/// The name an unattended room server joins under. It hosts the room and is not a person to go to.
pub(super) const SERVER_NAME: &str = "Collate room server";
/// How long a "joined" or "left" notice stays on the canvas.
const NOTICE_SECONDS: f32 = 4.0;
/// The part of the view, from each edge, a followed pointer may enter before the view moves.
const FOLLOW_MARGIN: f32 = 0.12;

/// One colour per person. Everyone computes the same answer from the same roster: each identity
/// prefers one colour, and where two prefer the same one the lower identity keeps it.
fn assign(roster: impl IntoIterator<Item = ActorId>) -> BTreeMap<ActorId, usize> {
    let mut people: Vec<ActorId> = roster.into_iter().collect();
    people.sort_unstable();
    people.dedup();
    let mut taken = [false; COLORS.len()];
    let mut colors = BTreeMap::new();
    for actor in people {
        let preferred = usize::from(actor.0[0]) % COLORS.len();
        let index = (0..COLORS.len()).map(|step| (preferred + step) % COLORS.len()).find(|&index| !taken[index]).unwrap_or(preferred);
        taken[index] = true;
        colors.insert(actor, index);
    }
    colors
}

/// A colour for someone known only by a name or address, such as a team member who is not in the room.
pub(super) fn color_for(text: &str) -> Color32 {
    let sum = text.bytes().fold(0_usize, |sum, byte| sum.wrapping_mul(31).wrapping_add(usize::from(byte)));
    COLORS[sum % COLORS.len()]
}

/// Up to two letters for a person's badge: the first of their first and last words.
pub(super) fn initials(name: &str) -> String {
    let letter = |word: &str| word.chars().find(|c| c.is_alphanumeric());
    let mut words = name.split_whitespace();
    let first = words.next().and_then(letter);
    let last = words.next_back().and_then(letter);
    let badge: String = first.into_iter().chain(last).flat_map(char::to_uppercase).collect();
    if badge.is_empty() { name.trim().chars().take(1).collect() } else { badge }
}

/// A place on a document spread, in that spread's coordinates.
#[derive(Clone, Copy)]
pub(super) struct Focus {
    pub(super) spread: usize,
    pub(super) rect: DRect,
}

impl Focus {
    /// The absolute index of the page the place is on.
    fn page(&self, doc: &Document) -> usize {
        let within = doc.spreads.get(self.spread).and_then(|spread| spread.page_at_x(self.rect.center().x)).unwrap_or(0);
        doc.first_page_of_spread(self.spread) + within
    }
}

/// Keeping one person's pointer in view. Scrolling or zooming by hand ends it.
#[derive(Clone, Copy)]
pub(super) struct Follow {
    pub(super) actor: ActorId,
    /// The view as following left it, to tell a move the user made from one made here.
    view: Option<(Point, f64)>,
}

/// Someone arrived or went. Shown briefly on the canvas and read out.
pub(super) struct Arrival {
    pub(super) name: String,
    pub(super) joined: bool,
    at: Instant,
}

impl Arrival {
    pub(super) fn new(name: String, joined: bool) -> Self {
        Self { name, joined, at: Instant::now() }
    }

    pub(super) fn text(&self, lang: &str) -> String {
        tr(lang, if self.joined { "{name} joined" } else { "{name} left" }).replace("{name}", &self.name)
    }
}

impl Room {
    pub(super) fn color(&self, actor: ActorId) -> Color32 {
        let roster = self.peers.keys().copied().chain(self.local.as_ref().map(|peer| peer.actor));
        let index = assign(roster).get(&actor).copied().unwrap_or(usize::from(actor.0[0]) % COLORS.len());
        COLORS[index]
    }

    /// Where a person is working: under their pointer, or else at the first object they selected.
    pub(super) fn focus(&self, actor: ActorId, doc: &Document) -> Option<Focus> {
        let state = self.presence.get(&actor)?;
        if let Some((id, [x, y])) = state.cursor
            && let Some(spread) = doc.spreads.iter().position(|spread| spread.id == id)
        {
            return Some(Focus { spread, rect: DRect::new(x, y, x, y) });
        }
        state.selection.iter().find_map(|id| {
            let local = self.replica.local_id(id)?;
            doc.spreads.iter().enumerate().find_map(|(spread, content)| {
                let item = content.items.iter().find(|item| item.id == local)?;
                Some(Focus { spread, rect: item.xf.transform_rect_bbox(item.inner_bounds()) })
            })
        })
    }

    /// The absolute index of the page a person is working on.
    pub(super) fn page_of(&self, actor: ActorId, doc: &Document) -> Option<usize> {
        self.focus(actor, doc).map(|focus| focus.page(doc))
    }

    /// Whether `actor` is an unattended server keeping this room online.
    pub(super) fn is_server(&self, actor: ActorId) -> bool {
        self.host == Some(actor) && self.peers.get(&actor).is_some_and(|peer| peer.name == SERVER_NAME)
    }

    /// The other people in the room, without a server that only hosts it.
    pub(super) fn others(&self) -> impl Iterator<Item = &designcraft_collab_core::Peer> {
        self.peers.values().filter(|peer| !self.is_server(peer.actor))
    }

    pub(super) fn is_following(&self, actor: ActorId) -> bool {
        self.following.is_some_and(|follow| follow.actor == actor)
    }

    /// The current notice, until it has been up long enough.
    pub(super) fn arrival(&mut self) -> Option<&Arrival> {
        if self.arrival.as_ref().is_some_and(|arrival| arrival.at.elapsed().as_secs_f32() > NOTICE_SECONDS) {
            self.arrival = None;
        }
        self.arrival.as_ref()
    }

    /// The person a command names: by display name, ignoring case, when exactly one matches.
    fn person_named(&self, name: &str) -> Result<ActorId, String> {
        let mut matches = self.others().filter(|peer| peer.name.eq_ignore_ascii_case(name.trim()));
        match (matches.next(), matches.next()) {
            (Some(peer), None) => Ok(peer.actor),
            (Some(_), Some(_)) => Err("More than one person in the room has that name.".into()),
            _ => Err("Nobody in the room has that name.".into()),
        }
    }
}

impl DesignApp {
    /// Scroll the shared document to where `actor` is working. Go Back returns.
    pub(crate) fn go_to_collaborator(&mut self, actor: ActorId) -> Result<(), String> {
        let room = self.collaboration.room.as_ref().ok_or("Share a document first.")?;
        let st = self.session.active().filter(|st| st.uid == room.doc_uid).ok_or("Open the shared document first.")?;
        let name = room.peers.get(&actor).ok_or("That person has left the room.")?.name.clone();
        let Some(focus) = room.focus(actor, &st.doc) else {
            return Err(tr(&self.ui.language, "{name} is not working on a page right now.").replace("{name}", &name));
        };
        if st.editing_parents {
            let page = focus.page(&st.doc);
            if let Some(pages) = crate::canvas::page_box(self) {
                crate::canvas::page_box_go(self, &pages, page);
            }
        } else {
            crate::canvas::go_to_spread_rect(self, SpreadRef::Doc(focus.spread), focus.rect);
        }
        Ok(())
    }

    /// Keep `actor` in view from now on, or stop following with `None`.
    pub(crate) fn follow_collaborator(&mut self, actor: Option<ActorId>) -> Result<(), String> {
        let room = self.collaboration.room.as_mut().ok_or("Share a document first.")?;
        let Some(actor) = actor else {
            room.following = None;
            return Ok(());
        };
        if !room.peers.contains_key(&actor) {
            return Err("That person has left the room.".into());
        }
        room.following = Some(Follow { actor, view: None });
        // Start where they are now. Someone who is not on a page yet is followed once they are.
        let _ = self.go_to_collaborator(actor);
        Ok(())
    }

    /// The Share commands scripts and the control channel use: who is here, go to, follow.
    pub(crate) fn run_share_command(&mut self, id: &str, params: &Value) -> Option<Result<Value, String>> {
        let named = |app: &Self| -> Result<ActorId, String> {
            let room = app.collaboration.room.as_ref().ok_or("Share a document first.")?;
            room.person_named(params["name"].as_str().ok_or("Name the person: {\"name\": …}.")?)
        };
        Some(match id {
            "app.sharePeople" => Ok(self.share_people()),
            "app.shareGoTo" => named(self).and_then(|actor| self.go_to_collaborator(actor)).map(|()| Value::Null),
            "app.shareFollow" if params.get("name").is_none_or(Value::is_null) => self.follow_collaborator(None).map(|()| Value::Null),
            "app.shareFollow" => named(self).and_then(|actor| self.follow_collaborator(Some(actor))).map(|()| Value::Null),
            _ => return None,
        })
    }

    pub(super) fn share_people(&self) -> Value {
        let Some(room) = &self.collaboration.room else { return json!({"sharing": false, "people": []}) };
        let doc = self.session.documents().iter().find(|st| st.uid == room.doc_uid).map(|st| &st.doc);
        let person = |peer: &designcraft_collab_core::Peer, you: bool| {
            json!({
                "name": peer.name,
                "you": you,
                "host": room.host == Some(peer.actor),
                "server": room.is_server(peer.actor),
                "page": doc.and_then(|doc| room.page_of(peer.actor, doc)).map(|page| page + 1),
                "following": room.is_following(peer.actor),
            })
        };
        let people: Vec<Value> =
            room.local.iter().map(|peer| person(peer, true)).chain(room.peers.values().map(|peer| person(peer, false))).collect();
        json!({"sharing": true, "online": room.online && !room.fatal, "people": people})
    }

    /// Move the view when the followed person's pointer nears its edge or leaves it.
    pub(super) fn keep_followed_in_view(&mut self, xf: &Xf, doc: &Document, layout: &CanvasLayout) {
        let Some(room) = self.collaboration.room.as_ref() else { return };
        let Some(mut follow) = room.following else { return };
        let present = room.peers.contains_key(&follow.actor);
        let target =
            room.focus(follow.actor, doc).and_then(|focus| layout.slot(SpreadRef::Doc(focus.spread)).map(|slot| slot.to_canvas(focus.rect.center())));
        let (Some(screen), Some(view)) = (self.canvas_rect, self.view().copied()) else { return };
        let moved_by_hand = follow.view.is_some_and(|left| left != (view.origin, view.zoom));
        if !present || moved_by_hand {
            if let Some(room) = self.collaboration.room.as_mut() {
                room.following = None;
            }
            return;
        }
        let mut origin = view.origin;
        if let Some(target) = target
            && !screen.shrink2(screen.size() * FOLLOW_MARGIN).contains(xf.to_screen(target))
        {
            let centre = xf.to_canvas(screen.center());
            origin = Point::new(origin.x + target.x - centre.x, origin.y + target.y - centre.y);
            if let Some(view) = self.view_mut() {
                view.origin = origin;
            }
        }
        follow.view = Some((origin, view.zoom));
        if let Some(room) = self.collaboration.room.as_mut() {
            room.following = Some(follow);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn actor(first: u8, second: u8) -> ActorId {
        let mut bytes = [0; 32];
        bytes[0] = first;
        bytes[1] = second;
        ActorId(bytes)
    }

    #[test]
    fn people_who_prefer_the_same_colour_get_different_ones_in_any_join_order() {
        // All four identities prefer the first colour.
        let people = [actor(0, 4), actor(8, 3), actor(16, 2), actor(24, 1)];
        let colors = assign(people);
        let mut distinct: Vec<usize> = colors.values().copied().collect();
        distinct.sort_unstable();
        distinct.dedup();
        assert_eq!(distinct.len(), people.len());
        assert_eq!(assign(people.into_iter().rev()), colors);
    }

    #[test]
    fn identity_colours_carry_white_text() {
        fn channel(value: u8) -> f32 {
            let value = f32::from(value) / 255.0;
            if value <= 0.04045 { value / 12.92 } else { ((value + 0.055) / 1.055).powf(2.4) }
        }
        for color in COLORS {
            let luminance = 0.2126 * channel(color.r()) + 0.7152 * channel(color.g()) + 0.0722 * channel(color.b());
            assert!(1.05 / (luminance + 0.05) >= 4.5, "{color:?}");
        }
    }

    #[test]
    fn initials_come_from_the_first_and_last_word() {
        assert_eq!(initials("anna maria larsen"), "AL");
        assert_eq!(initials("Øyvind"), "Ø");
        assert_eq!(initials("  (studio)  mac 2 "), "S2");
        assert_eq!(initials("…"), "…");
    }
}
