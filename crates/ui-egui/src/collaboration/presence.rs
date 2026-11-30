use std::time::Duration;

use designcraft_collab::SharedId;
use designcraft_doc::{Document, SpreadId, SpreadRef};
use designcraft_geom::Point;
use designcraft_tools::CanvasLayout;
use egui::{Color32, Rect, Stroke, StrokeKind};
use serde::{Deserialize, Serialize};
use web_time::Instant;

use super::{Message, Mode, encode_for_protocol};
use crate::{DesignApp, canvas::Xf, i18n::tr, theme::Tokens};

const INTERVAL: Duration = Duration::from_millis(85);
const MAX_SELECTION: usize = 32;
/// How quickly a drawn pointer closes on its reported place, as a time constant in seconds.
const EASE_SECONDS: f32 = 0.06;
/// Screen distance, in points, below which a drawn pointer is placed exactly.
const SNAP: f32 = 0.25;
const LABEL_FONT: f32 = 11.0;

/// A remote pointer as drawn. Reports arrive about twelve times a second; easing between them
/// reads as movement instead of jumps.
#[derive(Clone, Copy)]
pub(super) struct Pointer {
    spread: SpreadId,
    at: Point,
}

#[derive(Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Presence {
    pub(super) cursor: Option<(SpreadId, [f64; 2])>,
    pub(super) selection: Vec<SharedId>,
}

impl Presence {
    pub(super) fn is_valid(&self) -> bool {
        self.selection.len() <= MAX_SELECTION
            && self.cursor.is_none_or(|(_, coordinates)| coordinates.into_iter().all(|point| point.is_finite() && point.abs() < 1e6))
    }
}

impl DesignApp {
    pub(crate) fn draw_collaboration_presence(
        &mut self,
        ui: &egui::Ui,
        painter: &egui::Painter,
        xf: &Xf,
        doc: &Document,
        layout: &CanvasLayout,
        pointer: Option<egui::Pos2>,
    ) {
        if !self.collaboration.room.as_ref().is_some_and(|room| self.session.active().is_some_and(|st| st.uid == room.doc_uid)) {
            return;
        }
        self.keep_followed_in_view(xf, doc, layout);
        let Some(room) = self.collaboration.room.as_mut() else { return };
        let Some(st) = self.session.active() else { return };
        if let Some(local) = &room.local
            && !room.fatal
            && room.last_presence.is_none_or(|at| at.elapsed() >= INTERVAL)
        {
            let cursor = pointer
                .and_then(|p| layout.spread_at(xf.to_canvas(p)))
                .and_then(|(spread, point)| doc.spread(spread).map(|spread| (spread.id, [point.x, point.y])));
            let selection = st.selection.items.iter().filter_map(|&item| room.replica.shared_id(item)).take(MAX_SELECTION).collect();
            let state = Presence { cursor, selection };
            if matches!(room.mode, Mode::Host { .. }) {
                room.relay_presence(local.actor, state);
            } else if matches!(room.mode, Mode::Guest { ready: true, .. })
                && let Ok(bytes) = encode_for_protocol(Message::Presence { actor: local.actor, state }, room.protocol)
            {
                let _ = room.transport.submit(bytes);
            }
            room.last_presence = Some(Instant::now());
        }

        // An animation time of zero is how the interface asks for no motion.
        let ease = if ui.style().animation_time > 0.0 { 1.0 - (-ui.input(|input| input.stable_dt).min(0.1) / EASE_SECONDS).exp() } else { 1.0 };
        let mut easing = false;
        for (actor, state) in &room.presence {
            let Some(peer) = room.peers.get(actor) else { continue };
            let color = room.color(*actor);
            let mut tagged = state.cursor.is_some();
            for id in &state.selection {
                let Some(local_id) = room.replica.local_id(id) else { continue };
                for slot in &layout.slots {
                    if let Some(item) = doc.spread(slot.spread).and_then(|s| s.items.iter().find(|item| item.id == local_id)) {
                        let bounds = xf.rect((slot.xf * item.xf).transform_rect_bbox(item.inner_bounds()));
                        // A pale rim keeps the outline visible on a pasteboard close to its colour.
                        painter.rect_stroke(bounds.expand(2.0), 0.0, Stroke::new(1.0, Color32::from_white_alpha(150)), StrokeKind::Outside);
                        painter.rect_stroke(bounds, 0.0, Stroke::new(2.0, color), StrokeKind::Outside);
                        // With their pointer off the page, the outline says whose it is.
                        if !std::mem::replace(&mut tagged, true) && painter.clip_rect().intersects(bounds) {
                            name_tag(painter, bounds.left_top() + egui::vec2(-2.0, -LABEL_FONT - 8.0), &peer.name, color);
                        }
                        break;
                    }
                }
            }
            let Some((id, [x, y])) = state.cursor else {
                room.pointers.remove(actor);
                continue;
            };
            let Some(index) = doc.spreads.iter().position(|spread| spread.id == id) else { continue };
            let Some(slot) = layout.slot(SpreadRef::Doc(index)) else { continue };
            let reported = Point::new(x, y);
            let mut at = room.pointers.get(actor).filter(|drawn| drawn.spread == id).map_or(reported, |drawn| drawn.at);
            at = Point::new(at.x + (reported.x - at.x) * f64::from(ease), at.y + (reported.y - at.y) * f64::from(ease));
            if xf.to_screen(slot.to_canvas(at)).distance(xf.to_screen(slot.to_canvas(reported))) < SNAP {
                at = reported;
            } else {
                easing = true;
            }
            room.pointers.insert(*actor, Pointer { spread: id, at });
            let p = xf.to_screen(slot.to_canvas(at));
            if !painter.clip_rect().contains(p) {
                continue;
            }
            painter.add(egui::Shape::convex_polygon(
                vec![p, p + egui::vec2(2.0, 15.0), p + egui::vec2(5.5, 10.0), p + egui::vec2(11.5, 9.0)],
                color,
                Stroke::new(0.75, Color32::WHITE),
            ));
            name_tag(painter, p + egui::vec2(12.0, 7.0), &peer.name, color);
        }
        if easing {
            ui.request_repaint();
        } else if !room.presence.is_empty() {
            ui.request_repaint_after(INTERVAL);
        }
        self.draw_presence_notice(ui, painter);
    }

    /// Above the page: who the view is following, or who just arrived or left.
    fn draw_presence_notice(&mut self, ui: &egui::Ui, painter: &egui::Painter) {
        let lang = self.ui.language.clone();
        let Some(room) = self.collaboration.room.as_mut() else { return };
        let followed = room.following.and_then(|follow| room.peers.get(&follow.actor).map(|peer| (peer.name.clone(), room.color(follow.actor))));
        let arrival = room.arrival().map(|arrival| arrival.text(&lang));
        if followed.is_none() && arrival.is_none() {
            return;
        }
        let screen = painter.clip_rect();
        if let Some((_, color)) = &followed {
            painter.rect_stroke(screen, 0.0, Stroke::new(2.0, *color), StrokeKind::Inside);
        }
        let t = Tokens::get(ui.ctx());
        let mut stop = false;
        egui::Area::new(egui::Id::unique("share-presence-notice"))
            .order(egui::Order::Foreground)
            .pivot(egui::Align2::CENTER_TOP)
            .fixed_pos(screen.center_top() + egui::vec2(0.0, 10.0))
            .constrain_to(screen)
            .show(ui.ctx(), |ui| {
                egui::Frame::new()
                    .fill(t.panel)
                    .stroke(Stroke::new(1.0, t.border))
                    .corner_radius(f32::from(t.radius) + 4.0)
                    .inner_margin(egui::Margin::symmetric(10, 5))
                    .show(ui, |ui| {
                        ui.horizontal(|ui| {
                            if let Some((name, color)) = &followed {
                                let (dot, _) = ui.allocate_exact_size(egui::vec2(8.0, 8.0), egui::Sense::hover());
                                ui.painter().circle_filled(dot.center(), 4.0, *color);
                                let label = ui.label(tr(&lang, "Following {name}").replace("{name}", name));
                                ui.ctx().accesskit_node_builder(label.id, |node| node.set_live(egui::accesskit::Live::Polite));
                                stop = ui.button(tr(&lang, "Stop following")).clicked();
                            } else if let Some(text) = &arrival {
                                let label = ui.label(text);
                                ui.ctx().accesskit_node_builder(label.id, |node| node.set_live(egui::accesskit::Live::Polite));
                            }
                        });
                    });
            });
        if stop {
            room.following = None;
        }
        if arrival.is_some() {
            ui.request_repaint_after(Duration::from_millis(250));
        }
    }
}

/// A person's name on their colour, with its top-left corner at `at`.
fn name_tag(painter: &egui::Painter, at: egui::Pos2, name: &str, color: Color32) {
    let name = painter.layout_no_wrap(name.to_owned(), egui::FontId::proportional(LABEL_FONT), Color32::WHITE);
    painter.rect_filled(Rect::from_min_size(at, name.size() + egui::vec2(10.0, 4.0)), 4.0, color);
    painter.galley(at + egui::vec2(5.0, 2.0), name, Color32::WHITE);
}
