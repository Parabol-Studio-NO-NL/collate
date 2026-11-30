use designcraft_doc::build::NewDocument;
use designcraft_doc::geom::{Affine, Rect, shapes};
use designcraft_doc::{Item, ItemId, Shape, SpreadRef};

use super::*;

fn seed() -> Document {
    let mut doc = Document::new(&NewDocument { pages: 3, facing_pages: false, ..NewDocument::default() });
    add_frame(&mut doc, 0, 10.0);
    add_frame(&mut doc, 0, 40.0);
    doc
}

fn add_frame(doc: &mut Document, spread: usize, x: f64) -> ItemId {
    let id = ItemId(doc.alloc());
    let frame = Item::new(id, doc.default_layer(), Shape::Rectangle, shapes::rectangle(Rect::new(x, 0.0, x + 10.0, 20.0)));
    doc.insert_item(SpreadRef::Doc(spread), frame, None).unwrap();
    id
}

fn frames(doc: &Document, spread: usize) -> Vec<ItemId> {
    doc.spreads[spread].items.iter().map(|item| item.id).collect()
}

/// Edit a copy of `base`, and the patch that makes the same edit.
fn edit(base: &Document, change: impl FnOnce(&mut Document)) -> (Document, DocumentPatch) {
    let mut after = base.clone();
    change(&mut after);
    let patch = DocumentPatch::diff(base, &after).unwrap();
    (after, patch)
}

#[test]
fn a_patch_reproduces_its_edit_and_leaves_untouched_spreads_shared() {
    let base = seed();
    let first = frames(&base, 0)[0];
    let (after, patch) = edit(&base, |doc| {
        let item = doc.item_mut(first).unwrap();
        item.opacity = 0.5;
        item.name = "Hero".into();
        doc.swatches.truncate(doc.swatches.len() - 1);
        doc.settings.slug = [9.0, 9.0, 9.0, 9.0];
        add_frame(doc, 2, 70.0);
    });
    let applied = patch.apply(&base).unwrap();
    assert_eq!(applied, after);
    assert!(Arc::ptr_eq(&applied.spreads[1], &base.spreads[1]), "an untouched spread keeps its shared copy");
    let through_wire: DocumentPatch = serde_json::from_slice(&serde_json::to_vec(&patch).unwrap()).unwrap();
    assert_eq!(through_wire.apply(&base).unwrap(), after);
}

#[test]
fn concurrent_edits_to_different_properties_of_one_frame_both_survive() {
    let base = seed();
    let first = frames(&base, 0)[0];
    let (_, opacity) = edit(&base, |doc| doc.item_mut(first).unwrap().opacity = 0.25);
    let (_, moved) = edit(&base, |doc| doc.item_mut(first).unwrap().xf = Affine::translate((30.0, 5.0)));
    let merged = moved.apply(&opacity.apply(&base).unwrap()).unwrap();
    let item = merged.item(first).unwrap();
    assert_eq!(item.opacity, 0.25);
    assert_eq!(item.xf, Affine::translate((30.0, 5.0)));
    // The same property: the edit applied last wins.
    let (_, other) = edit(&base, |doc| doc.item_mut(first).unwrap().opacity = 0.75);
    assert_eq!(other.apply(&opacity.apply(&base).unwrap()).unwrap().item(first).unwrap().opacity, 0.75);
}

#[test]
fn a_frame_moved_to_another_page_keeps_a_concurrent_edit_on_its_old_page() {
    let base = seed();
    let [first, second] = frames(&base, 0)[..] else { panic!() };
    let (_, moved) = edit(&base, |doc| {
        let item = doc.spreads[0].items.iter().find(|item| item.id == first).unwrap().clone();
        Arc::make_mut(&mut doc.spreads[0]).items.retain(|item| item.id != first);
        Arc::make_mut(&mut doc.spreads[1]).items.push(item);
    });
    let (_, renamed) = edit(&base, |doc| doc.item_mut(second).unwrap().name = "Caption".into());
    let merged = moved.apply(&renamed.apply(&base).unwrap()).unwrap();
    assert_eq!(frames(&merged, 0), [second]);
    assert_eq!(frames(&merged, 1), [first]);
    assert_eq!(merged.item(second).unwrap().name, "Caption");
}

#[test]
fn frames_two_people_create_at_once_both_exist_with_their_own_ids() {
    let base = seed();
    let (_, left) = edit(&base, |doc| {
        add_frame(doc, 0, 100.0);
    });
    let (_, right) = edit(&base, |doc| {
        add_frame(doc, 0, 200.0);
    });
    let merged = right.apply(&left.apply(&base).unwrap()).unwrap();
    let ids = frames(&merged, 0);
    assert_eq!(ids.len(), 4);
    assert_eq!(ids.iter().collect::<HashSet<_>>().len(), 4, "{ids:?}");
    assert!(ids.iter().all(|id| id.0 <= merged.next_id), "the counter has reached every ID");
    let lefts: Vec<f64> = merged.spreads[0].items.iter().map(|item| item.bounds().x0).collect();
    assert!(lefts.contains(&100.0) && lefts.contains(&200.0), "{lefts:?}");
}

#[test]
fn an_edit_to_a_frame_someone_deleted_is_dropped_and_stacking_merges() {
    let base = seed();
    let [first, second] = frames(&base, 0)[..] else { panic!() };
    let (_, deleted) = edit(&base, |doc| Arc::make_mut(&mut doc.spreads[0]).items.retain(|item| item.id != first));
    let (_, renamed) = edit(&base, |doc| doc.item_mut(first).unwrap().name = "Gone".into());
    let merged = renamed.apply(&deleted.apply(&base).unwrap()).unwrap();
    assert_eq!(frames(&merged, 0), [second]);

    // One person brings the back frame forward while another adds a frame.
    let (_, forward) = edit(&base, |doc| Arc::make_mut(&mut doc.spreads[0]).items.reverse());
    let (_, added) = edit(&base, |doc| {
        add_frame(doc, 0, 300.0);
    });
    let merged = forward.apply(&added.apply(&base).unwrap()).unwrap();
    let ids = frames(&merged, 0);
    assert_eq!(ids.len(), 3);
    let position = |id| ids.iter().position(|other| *other == id).unwrap();
    assert!(position(first) > position(second), "{ids:?}");
}

#[test]
fn undoing_a_patch_restores_what_it_changed_and_keeps_later_unrelated_edits() {
    let base = seed();
    let [first, second] = frames(&base, 0)[..] else { panic!() };
    let (after, patch) = edit(&base, |doc| doc.item_mut(first).unwrap().opacity = 0.1);
    let undo = DocumentPatch::diff(&after, &base).unwrap();
    let (_, later) = edit(&after, |doc| doc.item_mut(second).unwrap().name = "Later".into());
    let current = later.apply(&patch.apply(&base).unwrap()).unwrap();
    let undone = undo.apply(&current).unwrap();
    assert_eq!(undone.item(first).unwrap().opacity, base.item(first).unwrap().opacity);
    assert_eq!(undone.item(second).unwrap().name, "Later");
}

#[test]
fn two_people_adding_swatches_styles_and_words_at_once_both_keep_theirs() {
    let base = seed();
    let add = |name: &'static str| {
        move |doc: &mut Document| {
            let mut swatch = doc.swatches[0].clone();
            swatch.name = name.into();
            doc.swatches.push(swatch);
            let styles = Arc::make_mut(&mut doc.styles);
            let mut style = styles.paragraph[0].clone();
            style.name = name.into();
            styles.paragraph.push(style);
            doc.user_words.push(name.to_lowercase());
        }
    };
    let (_, first) = edit(&base, add("Ochre"));
    let (_, second) = edit(&base, add("Teal"));
    let merged = second.apply(&first.apply(&base).unwrap()).unwrap();
    for name in ["Ochre", "Teal"] {
        assert!(merged.swatches.iter().any(|swatch| swatch.name == name), "swatch {name}");
        assert!(merged.styles.paragraph.iter().any(|style| style.name == name), "style {name}");
        assert!(merged.user_words.contains(&name.to_lowercase()), "word {name}");
    }
    // Editing one style leaves a concurrent edit to another alone.
    let (_, rebased_style) = edit(&base, |doc| Arc::make_mut(&mut doc.styles).paragraph[0].based_on = Some("Ochre".into()));
    let (_, dropped_last) = edit(&base, |doc| doc.swatches.truncate(doc.swatches.len() - 1));
    let merged = dropped_last.apply(&rebased_style.apply(&base).unwrap()).unwrap();
    assert_eq!(merged.swatches.len(), base.swatches.len() - 1);
    assert_ne!(merged.styles.paragraph[0], base.styles.paragraph[0]);
}
