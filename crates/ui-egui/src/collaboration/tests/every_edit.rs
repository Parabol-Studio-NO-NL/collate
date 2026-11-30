//! A guest can make any edit in a shared document, sees it at once, and every peer ends up with
//! the same document. Concurrent edits to different properties both survive.

use super::*;

fn seed() -> (Document, [u64; 4]) {
    let mut app = DesignApp::new(Session::new(), Services::default());
    app.run("file.new", json!({"pages": 3, "facingPages": false})).unwrap();
    let mut frame = |rect: [f64; 4]| app.run("frame.create", json!({"rect": rect, "content": "unassigned"})).unwrap()["id"].as_u64().unwrap();
    let deleted = frame([40.0, 40.0, 140.0, 140.0]);
    let resized = frame([200.0, 40.0, 300.0, 140.0]);
    let moved = frame([40.0, 300.0, 140.0, 400.0]);
    let text =
        app.run("frame.create", json!({"rect": [200, 300, 500, 600], "content": "text", "text": "Columns of text"})).unwrap()["id"].as_u64().unwrap();
    app.run("object.textFrameOptions", json!({"columns": 3, "ids": [text]})).unwrap();
    (document(&app).clone(), [deleted, resized, moved, text])
}

fn settle(host: &mut DesignApp, guest: &mut DesignApp, stage: &str) {
    wait_for(&mut [host, guest], stage, |apps| {
        let (host, guest) = (room(apps[0]), room(apps[1]));
        guest.pending.is_empty() && guest.revision == host.revision && document(apps[0]) == document(apps[1])
    });
}

fn spread_of(doc: &Document, id: u64) -> Option<usize> {
    doc.spreads.iter().position(|spread| spread.items.iter().any(|item| item.id == ItemId(id)))
}

#[test]
fn a_guest_edits_anything_and_both_editors_converge() {
    let (seed, [deleted, resized, moved, text]) = seed();
    let mut host = editor(&seed, "Host");
    let mut guest = editor(&seed, "Guest");
    host.connect_collaboration(true).unwrap();
    wait_for(&mut [&mut host], "host starts", |apps| room(apps[0]).can_edit() && room(apps[0]).invitation.is_some());
    join(&mut guest, room(&host).invitation.as_deref().unwrap());
    wait_for(&mut [&mut host, &mut guest], "guest joins", |apps| room(apps[1]).can_edit());

    // Deleting something the host made.
    guest.run("selection.set", json!({"ids": [deleted]})).unwrap();
    guest.run("edit.clear", json!({})).unwrap();
    assert!(document(&guest).item(ItemId(deleted)).is_none(), "the guest sees the deletion before the host confirms it");
    // Resizing, moving to another page, and changing text frame columns, queued behind it.
    let before = document(&guest).item(ItemId(resized)).unwrap().bounds();
    guest.run("transform.scale", json!({"sx": 2.0, "sy": 1.5, "ids": [resized]})).unwrap();
    guest.run("transform.move", json!({"dx": 0.0, "dy": 0.0, "ids": [moved], "toSpread": {"kind": "doc", "index": 1}})).unwrap();
    guest.run("object.textFrameOptions", json!({"columns": 2, "ids": [text]})).unwrap();
    // Document-wide resources.
    guest.run("selection.set", json!({"ids": []})).unwrap();
    let swatch = guest.run("swatch.new", json!({})).unwrap()["name"].as_str().unwrap().to_owned();
    guest.run("style.paragraph.create", json!({"name": "Shared body", "chars": {"size": 9}})).unwrap();
    // A modular grid, as the panel's Apply does.
    let grid = json!({"spread": 2, "columns": 4, "rows": 6, "columnGutter": 12.0, "gutterLines": 1, "leading": 13.0, "fit": true});
    guest.run("layout.modularBaselineGrid", grid).unwrap();
    assert!(room(&guest).pending.len() > 1, "later edits queue behind unconfirmed ones instead of waiting");
    settle(&mut host, &mut guest, "the guest's edits reach the host");

    let doc = document(&host);
    assert!(doc.item(ItemId(deleted)).is_none());
    let after = doc.item(ItemId(resized)).unwrap().bounds();
    assert!(after.width() > before.width() && after.height() > before.height(), "{before:?} → {after:?}");
    assert_eq!(spread_of(doc, moved), Some(1));
    assert!(doc.swatches.iter().any(|candidate| candidate.name == swatch), "{swatch}");
    assert!(doc.styles.paragraph.iter().any(|style| style.name == "Shared body"));
    assert_eq!(doc.spreads[2].pages[0].modular_grid.map(|grid| grid.columns), Some(4));
    let frame = serde_json::to_value(doc.item(ItemId(text)).unwrap()).unwrap();
    assert!(frame.to_string().contains("\"columns\":2"), "{frame}");

    // At the same moment, the host fades a frame and the guest moves it: both changes stay.
    host.run("object.opacity", json!({"opacity": 0.5, "ids": [resized]})).unwrap();
    guest.run("transform.move", json!({"dx": 30.0, "dy": 0.0, "ids": [resized]})).unwrap();
    settle(&mut host, &mut guest, "concurrent edits to one frame");
    let item = document(&host).item(ItemId(resized)).unwrap();
    assert_eq!(item.opacity, 0.5);
    assert!((item.bounds().x0 - after.x0 - 30.0).abs() < 1e-6, "{:?}", item.bounds());

    // The guest can take back their own move with shared undo.
    guest.shared_history_command("edit.undo").unwrap().unwrap();
    settle(&mut host, &mut guest, "undo of a patch");
    let item = document(&host).item(ItemId(resized)).unwrap();
    assert!((item.bounds().x0 - after.x0).abs() < 1e-6 && item.opacity == 0.5, "{:?}", item.bounds());

    // Moving a text frame changes the frame, not its story, so typing in it keeps its history.
    guest.run("transform.move", json!({"dx": 5.0, "dy": 5.0, "ids": [text]})).unwrap();
    settle(&mut host, &mut guest, "a text frame moves");
    let (commit, _) = room(&host).history.last().unwrap();
    let [Operation::Document { patch }] = commit.proposal.edits.as_slice() else { panic!("the move was not a document patch") };
    assert!(patch.stories().is_empty(), "{:?}", patch.changes);
}
