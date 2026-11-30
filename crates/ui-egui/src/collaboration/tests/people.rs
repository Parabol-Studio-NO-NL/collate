use designcraft_collab_core::ActorId;
use designcraft_doc::SpreadRef;
use designcraft_tools::CanvasLayout;
use egui::{Context, Event, Pos2, RawInput, Rect, vec2};
use egui_kittest::{
    Harness,
    kittest::{NodeT, Queryable},
};

use super::*;

const WINDOW: egui::Vec2 = vec2(1200.0, 760.0);

/// A host and a guest in one room on a document with `pages` single pages.
fn pair(pages: usize, host: &str, guest: &str) -> (DesignApp, DesignApp) {
    let seed = Document::new(&NewDocument { facing_pages: false, pages, ..NewDocument::default() });
    let mut host = editor(&seed, host);
    let mut guest = editor(&seed, guest);
    host.connect_collaboration(true).unwrap();
    wait_for(&mut [&mut host], "host starts", |apps| room(apps[0]).can_edit() && room(apps[0]).invitation.is_some());
    join(&mut guest, room(&host).invitation.as_deref().unwrap());
    wait_for(&mut [&mut host, &mut guest], "guest joins", |apps| room(apps[1]).can_edit() && !room(apps[0]).peers.is_empty());
    (host, guest)
}

fn canvas_frame(app: &mut DesignApp, ctx: &Context, event: Option<Event>) {
    let raw = RawInput { screen_rect: Some(Rect::from_min_size(Pos2::ZERO, WINDOW)), events: event.into_iter().collect(), ..Default::default() };
    app.poll_collaboration(ctx);
    let mut output = ctx.run_ui(raw, |ui| crate::canvas::show(app, ui));
    output.textures_delta.clear();
}

/// Where `actor` is working, on `app`'s screen.
fn on_screen(app: &DesignApp, actor: ActorId) -> Option<Pos2> {
    let st = app.session.doc().ok()?;
    let focus = room(app).focus(actor, &st.doc)?;
    let layout = CanvasLayout::new(&st.doc, false);
    let slot = layout.slot(SpreadRef::Doc(focus.spread))?;
    Some(crate::canvas::Xf::new(app.canvas_rect?, app.view()?).to_screen(slot.to_canvas(focus.rect.center())))
}

fn person<'a>(people: &'a serde_json::Value, name: &str) -> &'a serde_json::Value {
    people["people"].as_array().unwrap().iter().find(|person| person["name"] == name).unwrap()
}

#[test]
fn following_keeps_a_person_in_view_until_the_view_is_moved_by_hand() {
    let (mut host, mut guest) = pair(8, "Lead", "Follower");
    let lead = room(&host).local.as_ref().unwrap().actor;
    let (host_ctx, guest_ctx) = (Context::default(), Context::default());
    let frames = |host: &mut DesignApp, guest: &mut DesignApp, stage: &str, done: &dyn Fn(&DesignApp, &DesignApp) -> bool| {
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            canvas_frame(host, &host_ctx, None);
            canvas_frame(guest, &guest_ctx, None);
            if done(host, guest) {
                return;
            }
            assert!(Instant::now() < deadline, "{stage}");
            thread::sleep(Duration::from_millis(10));
        }
    };
    let in_view = |app: &DesignApp| on_screen(app, lead).is_some_and(|at| app.canvas_rect.is_some_and(|rect| rect.contains(at)));
    let lead_page = |guest: &DesignApp, page: u64| person(&guest.share_people(), "Lead")["page"] == page;
    let lead_works_on = |host: &mut DesignApp, page: usize| {
        crate::canvas::go_to_page(host, page - 1);
        let centre = host.canvas_rect.unwrap().center();
        canvas_frame(host, &host_ctx, Some(Event::PointerMoved(centre)));
    };

    frames(&mut host, &mut guest, "both canvases are laid out", &|host, guest| host.canvas_rect.is_some() && guest.canvas_rect.is_some());
    lead_works_on(&mut host, 7);
    frames(&mut host, &mut guest, "the guest hears where the lead is", &|_, guest| lead_page(guest, 7));
    assert!(!in_view(&guest), "the lead starts out of the guest's view");

    guest.run("app.shareFollow", json!({"name": "lead"})).unwrap();
    frames(&mut host, &mut guest, "following brings the lead into view", &|_, guest| in_view(guest));
    assert_eq!(person(&guest.share_people(), "Lead")["following"], true);

    lead_works_on(&mut host, 2);
    frames(&mut host, &mut guest, "the view goes with the lead to another page", &|_, guest| lead_page(guest, 2) && in_view(guest));

    // Scrolling away is the user taking the view back.
    let away = {
        let view = guest.view_mut().unwrap();
        view.origin.y += 6000.0;
        view.origin
    };
    frames(&mut host, &mut guest, "a scroll ends following", &|_, guest| person(&guest.share_people(), "Lead")["following"] == false);
    lead_works_on(&mut host, 5);
    frames(&mut host, &mut guest, "the lead moves on", &|_, guest| lead_page(guest, 5));
    assert_eq!(guest.view().unwrap().origin, away);
    assert!(guest.run("app.shareFollow", json!({"name": "Nobody"})).is_err());
}

#[test]
fn the_share_window_names_each_person_and_asks_before_ending_a_room_they_are_in() {
    let (host, guest) = pair(1, "Studio lead", "Second designer");
    // The host hears the guest arrive. The guest is not told about the people already there.
    let arrival = room(&host).arrival.as_ref().unwrap();
    assert!(arrival.joined && arrival.name == "Second designer");
    assert!(room(&guest).arrival.is_none());
    assert_ne!(room(&host).color(room(&guest).local.as_ref().unwrap().actor), room(&host).color(room(&host).local.as_ref().unwrap().actor));

    let mut host = host;
    host.open_collaboration_dialog();
    let mut h = Harness::builder().with_size(vec2(600.0, 760.0)).build_ui_state(|ui, app: &mut DesignApp| app.show_collaboration(ui.ctx()), host);
    h.run_steps(3);
    assert_eq!(h.state().ui.share_name, "Studio lead");
    assert_eq!(h.get_by_label("Follow Second designer").accesskit_node().role(), egui::accesskit::Role::Button);
    h.get_by_label("Go to Second designer");

    h.get_by_label("Stop sharing").click();
    h.run_steps(3);
    assert!(h.state().collaboration.room.is_some(), "one click must not end a room other people are in");
    assert_eq!(h.get_by_label_contains("disconnects everyone").accesskit_node().live(), egui::accesskit::Live::Polite);
    h.get_by_label("Keep sharing").click();
    h.run_steps(3);
    assert!(h.query_by_label("Stop for everyone").is_none() && h.state().collaboration.room.is_some());

    h.get_by_label("Stop sharing").click();
    h.run_steps(3);
    h.get_by_label("Stop for everyone").click();
    h.run_steps(3);
    assert!(h.state().collaboration.room.is_none());
    drop(guest);
}

#[test]
fn a_person_in_the_top_bar_can_be_followed_from_the_keyboard() {
    let (host, guest) = pair(1, "Studio lead", "Second designer");
    let second = room(&guest).local.as_ref().unwrap().actor;
    let mut h = Harness::builder().with_size(vec2(1440.0, 900.0)).build_ui_state(
        |ui, app: &mut DesignApp| {
            let ctx = ui.ctx().clone();
            app.logic(&ctx);
            app.ui(ui);
        },
        host,
    );
    h.run_steps(4);
    h.get_by_label("Sharing");
    let badge = h.get_by_label("Second designer");
    assert_eq!(badge.accesskit_node().role(), egui::accesskit::Role::Button);
    badge.focus();
    h.run_steps(2);
    h.key_press(egui::Key::Enter);
    h.run_steps(3);
    h.get_by_label("Follow").click();
    h.run_steps(3);
    assert!(room(h.state()).is_following(second));
    h.get_by_label("Stop following").click();
    h.run_steps(3);
    assert!(room(h.state()).following.is_none());
    drop(guest);
}

#[test]
fn the_share_window_offers_the_name_used_last_time_once() {
    let mut app = DesignApp::new(Session::new(), Services::default());
    app.ui.share_name = "Returning designer".into();
    app.open_collaboration_dialog();
    let mut h = Harness::builder().with_size(vec2(600.0, 500.0)).build_ui_state(|ui, app: &mut DesignApp| app.show_collaboration(ui.ctx()), app);
    h.run_steps(2);
    assert_eq!(h.state().collaboration.name, "Returning designer");
    // Clearing the field is the user's choice; the saved name is not pushed back in.
    h.state_mut().collaboration.name.clear();
    h.run_steps(2);
    assert!(h.state().collaboration.name.is_empty());
}
