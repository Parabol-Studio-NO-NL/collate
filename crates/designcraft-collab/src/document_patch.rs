//! Any change to a native document, as property-level edits that every peer can apply.
//!
//! The typed operations cover text and artwork with their own merge rules. Everything else a
//! command can do (styles, swatches, frame options, grids, moving objects between pages, and the
//! next feature someone adds) travels as a document patch. The serialized document is the
//! schema: a patch names each value it changed by its path, with lists of identified objects
//! (spreads, pages, frames, layers) addressed by ID instead of position.
//!
//! Patches merge last-writer-wins, as the host orders them. Two people changing different
//! properties of one frame both keep their change. When they change the same property, the later
//! edit wins. An edit to an object someone else deleted is dropped. Stacking and list order merge
//! by moving only what the author moved.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::sync::Arc;

use base64::{Engine, engine::general_purpose::STANDARD};
use designcraft_doc::{Asset, AssetData, AssetId, Document, Spread, StoryId};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use serde_json::{Map, Value};

use crate::Error;

/// A bound on one edit, which also bounds the work of applying it.
const MAX_CHANGES: usize = 50_000;
/// Artwork that travels inside a patch. Larger images use the room's artwork transfer.
pub const MAX_PATCH_ARTWORK: usize = 24 * 1024 * 1024;
/// The largest list whose reordering is merged item by item; longer lists merge insertions only.
const MAX_ORDER_CELLS: usize = 4_000_000;
/// Top-level document fields kept as shared pointers, so a patch rebuilds only what it touched.
const SPREADS: &str = "spreads";
const PARENTS: &str = "parents";
const STORIES: &str = "stories";
const ASSETS: &str = "assets";
/// The ID counter is reconciled from [`DocumentPatch::ids`], never written as a value.
const NEXT_ID: &str = "nextId";

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(tag = "kind", rename_all = "camelCase", deny_unknown_fields)]
pub enum PatchChange {
    /// Write a value. `before` is absent when the value is new.
    Set {
        path: Vec<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        before: Option<Value>,
        after: Value,
    },
    Remove {
        path: Vec<String>,
        before: Value,
    },
    /// The order of an identified list, as IDs.
    Order {
        path: Vec<String>,
        before: Vec<String>,
        after: Vec<String>,
    },
}

impl PatchChange {
    fn path(&self) -> &[String] {
        match self {
            Self::Set { path, .. } | Self::Remove { path, .. } | Self::Order { path, .. } => path,
        }
    }

    fn path_mut(&mut self) -> &mut Vec<String> {
        match self {
            Self::Set { path, .. } | Self::Remove { path, .. } | Self::Order { path, .. } => path,
        }
    }

    /// The same change, one level down: for applying to one element of a list or map.
    fn below(&self, depth: usize) -> Self {
        let mut change = self.clone();
        change.path_mut().drain(..depth);
        change
    }
}

/// Embedded artwork an edit adds or replaces, by asset.
#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct PatchArtwork {
    pub asset: u64,
    /// Base64.
    pub bytes: String,
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct DocumentPatch {
    pub changes: Vec<PatchChange>,
    /// The document's ID counter before and after the edit. The IDs above the first, up to and
    /// including the second, are new objects.
    pub ids: [u64; 2],
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub artwork: Vec<PatchArtwork>,
}

fn json<T: Serialize + ?Sized>(value: &T) -> Result<Value, Error> {
    serde_json::to_value(value).map_err(|_| Error::UnsupportedEdit)
}

fn from_json<T: DeserializeOwned>(value: Value) -> Result<T, Error> {
    serde_json::from_value(value).map_err(|_| Error::UnsupportedEdit)
}

/// An object key as a path step. Steps starting with `#` name list elements by ID.
fn key_step(key: &str) -> String {
    if key.starts_with(['#', '\\']) { format!("\\{key}") } else { key.to_owned() }
}

fn step_key(step: &str) -> &str {
    step.strip_prefix('\\').unwrap_or(step)
}

/// A list element's identity: its `id`, when it has one that is a number or a string. Swatches,
/// styles and other named things without an ID are known by `name`, and a list of words by each
/// word, so two people adding to one of them both keep what they added.
fn element_id(value: &Value) -> Option<String> {
    let Some(object) = value.as_object() else {
        return value.as_str().map(|text| format!("={text}"));
    };
    match object.get("id") {
        Some(Value::Number(number)) => Some(number.to_string()),
        Some(Value::String(text)) => Some(format!("'{text}")),
        Some(_) => None,
        None => object.get("name")?.as_str().map(|name| format!("~{name}")),
    }
}

/// The IDs of a list whose elements all have distinct IDs.
fn list_ids(values: &[Value]) -> Option<Vec<String>> {
    let ids: Vec<String> = values.iter().map(element_id).collect::<Option<_>>()?;
    let distinct: HashSet<&String> = ids.iter().collect();
    (distinct.len() == ids.len()).then_some(ids)
}

fn diff_value(path: &mut Vec<String>, a: &Value, b: &Value, out: &mut Vec<PatchChange>) {
    if a == b {
        return;
    }
    match (a, b) {
        (Value::Object(x), Value::Object(y)) => {
            for (key, old) in x {
                if path.is_empty() && key == NEXT_ID {
                    continue;
                }
                path.push(key_step(key));
                match (y.get(key), old) {
                    (Some(new), _) => diff_value(path, old, new, out),
                    // A list left out once it is empty: its elements go one by one, so what
                    // someone else adds meanwhile stays.
                    (None, Value::Array(_)) => diff_value(path, old, &Value::Array(Vec::new()), out),
                    (None, _) => out.push(PatchChange::Remove { path: path.clone(), before: old.clone() }),
                }
                path.pop();
            }
            for (key, new) in y.iter().filter(|(key, _)| !x.contains_key(*key)) {
                if path.is_empty() && key == NEXT_ID {
                    continue;
                }
                path.push(key_step(key));
                match new {
                    // A list that was left out while empty gains elements one by one.
                    Value::Array(_) => diff_value(path, &Value::Array(Vec::new()), new, out),
                    _ => out.push(PatchChange::Set { path: path.clone(), before: None, after: new.clone() }),
                }
                path.pop();
            }
        }
        (Value::Array(x), Value::Array(y)) => match (list_ids(x), list_ids(y)) {
            (Some(old_ids), Some(new_ids)) if !x.is_empty() || !y.is_empty() => {
                let old: HashMap<&str, &Value> = old_ids.iter().map(String::as_str).zip(x).collect();
                for (id, new) in new_ids.iter().zip(y) {
                    path.push(format!("#{id}"));
                    match old.get(id.as_str()) {
                        Some(previous) => diff_value(path, previous, new, out),
                        None => out.push(PatchChange::Set { path: path.clone(), before: None, after: new.clone() }),
                    }
                    path.pop();
                }
                let kept: HashSet<&str> = new_ids.iter().map(String::as_str).collect();
                for (id, previous) in old_ids.iter().zip(x).filter(|(id, _)| !kept.contains(id.as_str())) {
                    path.push(format!("#{id}"));
                    out.push(PatchChange::Remove { path: path.clone(), before: previous.clone() });
                    path.pop();
                }
                if old_ids != new_ids {
                    out.push(PatchChange::Order { path: path.clone(), before: old_ids, after: new_ids });
                }
            }
            _ => out.push(PatchChange::Set { path: path.clone(), before: Some(a.clone()), after: b.clone() }),
        },
        _ => out.push(PatchChange::Set { path: path.clone(), before: Some(a.clone()), after: b.clone() }),
    }
}

fn child<'a>(value: &'a mut Value, step: &str) -> Option<&'a mut Value> {
    match step.strip_prefix('#') {
        Some(id) => value.as_array_mut()?.iter_mut().find(|element| element_id(element).as_deref() == Some(id)),
        None => value.as_object_mut()?.get_mut(step_key(step)),
    }
}

/// Apply one change below `root`, last-writer-wins. A change under something that is gone is dropped.
fn apply_value(root: &mut Value, change: &PatchChange) {
    let path = change.path();
    if let PatchChange::Order { before, after, .. } = change {
        let mut target = Some(root);
        for step in path {
            target = target.and_then(|value| child(value, step));
        }
        if let Some(Value::Array(list)) = target {
            merge_order(list, before, after);
        }
        return;
    }
    let Some((last, parents)) = path.split_last() else {
        if let PatchChange::Set { after, .. } = change {
            *root = after.clone();
        }
        return;
    };
    let mut parent = Some(root);
    for (index, step) in parents.iter().enumerate() {
        // A list that is left out while empty is there to add to.
        let list_next = path.get(index + 1).is_some_and(|next| next.starts_with('#'));
        if list_next
            && !step.starts_with('#')
            && let Some(Value::Object(map)) = parent.as_deref_mut()
        {
            map.entry(step_key(step).to_owned()).or_insert_with(|| Value::Array(Vec::new()));
        }
        parent = parent.and_then(|value| child(value, step));
    }
    let Some(parent) = parent else { return };
    match (change, last.strip_prefix('#'), parent) {
        (PatchChange::Set { after, .. }, Some(id), Value::Array(list)) => match list.iter_mut().find(|e| element_id(e).as_deref() == Some(id)) {
            Some(existing) => *existing = after.clone(),
            None => list.push(after.clone()),
        },
        (PatchChange::Set { after, .. }, None, Value::Object(map)) => {
            map.insert(step_key(last).to_owned(), after.clone());
        }
        (PatchChange::Remove { .. }, Some(id), Value::Array(list)) => list.retain(|e| element_id(e).as_deref() != Some(id)),
        (PatchChange::Remove { .. }, None, Value::Object(map)) => {
            map.remove(step_key(last));
        }
        _ => {}
    }
}

/// The IDs that keep their relative order from `before` to `after`.
fn kept_in_order(before: &[String], after: &[String]) -> HashSet<String> {
    let shared: HashSet<&String> = before.iter().collect();
    let after: Vec<&String> = after.iter().filter(|id| shared.contains(id)).collect();
    let present: HashSet<&String> = after.iter().copied().collect();
    let before: Vec<&String> = before.iter().filter(|id| present.contains(id)).collect();
    if before.len().saturating_mul(after.len()) > MAX_ORDER_CELLS {
        // Too long to compare cheaply: treat only insertions as moves.
        return before.into_iter().cloned().collect();
    }
    let (n, m) = (before.len(), after.len());
    let mut table = vec![0_u32; (n + 1) * (m + 1)];
    for i in (0..n).rev() {
        for j in (0..m).rev() {
            table[i * (m + 1) + j] = if before[i] == after[j] {
                table[(i + 1) * (m + 1) + j + 1] + 1
            } else {
                table[(i + 1) * (m + 1) + j].max(table[i * (m + 1) + j + 1])
            };
        }
    }
    let (mut i, mut j, mut kept) = (0, 0, HashSet::new());
    while i < n && j < m {
        if before[i] == after[j] {
            kept.insert(before[i].clone());
            i += 1;
            j += 1;
        } else if table[(i + 1) * (m + 1) + j] >= table[i * (m + 1) + j + 1] {
            i += 1;
        } else {
            j += 1;
        }
    }
    kept
}

/// Place what the author inserted or moved next to its neighbour in their order. Everything
/// else keeps the order the list has now, including concurrent changes by others.
fn merge_order(list: &mut Vec<Value>, before: &[String], after: &[String]) {
    let kept = kept_in_order(before, after);
    let moved: Vec<&String> = after.iter().filter(|id| !kept.contains(*id)).collect();
    let moving: HashSet<&str> = moved.iter().map(|id| id.as_str()).collect();
    let mut pool: HashMap<String, Value> = HashMap::new();
    let mut ordered: Vec<(Option<String>, Value)> = Vec::new();
    for element in list.drain(..) {
        let id = element_id(&element);
        match id {
            Some(id) if moving.contains(id.as_str()) => {
                pool.insert(id, element);
            }
            id => ordered.push((id, element)),
        }
    }
    for id in moved {
        let Some(element) = pool.remove(id) else { continue };
        let at = after.iter().position(|other| other == id).unwrap_or(0);
        let position = |wanted: &String| ordered.iter().position(|(existing, _)| existing.as_ref() == Some(wanted));
        let index = after[..at]
            .iter()
            .rev()
            .find_map(position)
            .map(|previous| previous + 1)
            .or_else(|| after[at + 1..].iter().find_map(position))
            .unwrap_or(ordered.len());
        ordered.insert(index, (Some(id.clone()), element));
    }
    list.extend(ordered.into_iter().map(|(_, element)| element));
}

/// Shift every integer in `range` by `shift`: the IDs a concurrent edit also allocated.
fn shift_ids(value: &mut Value, range: (u64, u64), shift: u64) {
    match value {
        Value::Number(number) => {
            if let Some(id) = number.as_u64().filter(|id| (range.0..range.1).contains(id)) {
                *number = (id + shift).into();
            }
        }
        Value::Array(list) => list.iter_mut().for_each(|element| shift_ids(element, range, shift)),
        Value::Object(map) => {
            let entries: Vec<(String, Value)> = std::mem::take(map).into_iter().collect();
            for (key, mut element) in entries {
                shift_ids(&mut element, range, shift);
                map.insert(shift_text(&key, range, shift), element);
            }
        }
        _ => {}
    }
}

/// A path step or map key that is an ID in `range`, shifted. `#12` and `12` both name ID 12.
fn shift_text(text: &str, range: (u64, u64), shift: u64) -> String {
    let (prefix, digits) = text.strip_prefix('#').map_or(("", text), |rest| ("#", rest));
    match digits.parse::<u64>() {
        Ok(id) if (range.0..range.1).contains(&id) && digits == id.to_string() => format!("{prefix}{}", id + shift),
        _ => text.to_owned(),
    }
}

impl DocumentPatch {
    pub fn is_empty(&self) -> bool {
        self.changes.is_empty() && self.artwork.is_empty() && self.ids[0] == self.ids[1]
    }

    /// The changes that turn `before` into `after`.
    pub fn diff(before: &Document, after: &Document) -> Result<Self, Error> {
        let mut changes = Vec::new();
        diff_spreads(SPREADS, &before.spreads, &after.spreads, &mut changes)?;
        diff_spreads(PARENTS, &before.parents, &after.parents, &mut changes)?;
        diff_map(STORIES, &before.stories, &after.stories, &mut changes)?;
        diff_map(ASSETS, &before.assets, &after.assets, &mut changes)?;
        diff_value(&mut Vec::new(), &json(&skeleton(before))?, &json(&skeleton(after))?, &mut changes);
        let mut artwork = Vec::new();
        let mut size = 0_usize;
        for (id, asset) in &after.assets {
            let previous = before.assets.get(id);
            if previous.is_some_and(|old| Arc::ptr_eq(old, asset) || old.data == asset.data) {
                continue;
            }
            let bytes = asset.data.embedded_bytes().cloned().or_else(|| asset.data.resident()).ok_or(Error::ArtworkNeedsNewRoom)?;
            size = size.saturating_add(bytes.len());
            if size > MAX_PATCH_ARTWORK {
                return Err(Error::Limit);
            }
            artwork.push(PatchArtwork { asset: id.0, bytes: STANDARD.encode(bytes.as_slice()) });
        }
        if changes.len() > MAX_CHANGES {
            return Err(Error::Limit);
        }
        Ok(Self { changes, ids: [before.next_id, after.next_id], artwork })
    }

    /// Stories whose content this patch changes or removes.
    pub fn stories(&self) -> BTreeSet<StoryId> {
        self.changes
            .iter()
            .filter_map(|change| match change.path() {
                [field, key, ..] if field == STORIES => step_key(key).parse().ok().map(StoryId),
                _ => None,
            })
            .collect()
    }

    /// Apply to `document`, last-writer-wins. IDs the author allocated that the document has since
    /// given to something else move above its counter.
    pub fn apply(&self, document: &Document) -> Result<Document, Error> {
        if self.changes.len() > MAX_CHANGES || self.ids[0] > self.ids[1] {
            return Err(Error::Limit);
        }
        let shifted;
        let patch = if self.ids[1] > self.ids[0] && document.next_id > self.ids[0] {
            shifted = self.shifted(document.next_id - self.ids[0]);
            &shifted
        } else {
            self
        };
        let mut by_field: BTreeMap<&str, Vec<&PatchChange>> = BTreeMap::new();
        let mut rest = Vec::new();
        for change in &patch.changes {
            match change.path().first().map(String::as_str) {
                Some(field @ (SPREADS | PARENTS | STORIES | ASSETS)) => by_field.entry(field).or_default().push(change),
                _ => rest.push(change),
            }
        }
        let mut result = if rest.is_empty() {
            document.clone()
        } else {
            let mut value = json(&skeleton(document))?;
            for change in rest {
                apply_value(&mut value, change);
            }
            if let Some(map) = value.as_object_mut() {
                map.insert(NEXT_ID.into(), document.next_id.into());
            }
            let mut rebuilt: Document = from_json(value)?;
            rebuilt.spreads.clone_from(&document.spreads);
            rebuilt.parents.clone_from(&document.parents);
            rebuilt.stories.clone_from(&document.stories);
            rebuilt.assets.clone_from(&document.assets);
            rebuilt.alpha_outlines.clone_from(&document.alpha_outlines);
            rebuilt.font_scope = document.font_scope;
            rebuilt
        };
        for (field, changes) in by_field {
            match field {
                SPREADS => apply_spreads(&mut result.spreads, &changes)?,
                PARENTS => apply_spreads(&mut result.parents, &changes)?,
                STORIES => apply_map(&mut result.stories, &changes, |_, _| Ok(()))?,
                _ => apply_map(&mut result.assets, &changes, |id, asset| patch.attach_artwork(document, id, asset))?,
            }
        }
        result.next_id = document.next_id.max(patch.ids[1]);
        Ok(result)
    }

    /// The IDs the author allocated, as a half-open range.
    fn new_ids(&self) -> (u64, u64) {
        (self.ids[0] + 1, self.ids[1] + 1)
    }

    fn shifted(&self, shift: u64) -> Self {
        let range = self.new_ids();
        let mut patch = self.clone();
        for change in &mut patch.changes {
            for step in change.path_mut() {
                *step = shift_text(step, range, shift);
            }
            match change {
                PatchChange::Set { after, .. } => shift_ids(after, range, shift),
                PatchChange::Order { before, after, .. } => {
                    for id in before.iter_mut().chain(after.iter_mut()) {
                        *id = shift_text(id, range, shift);
                    }
                }
                PatchChange::Remove { .. } => {}
            }
        }
        for artwork in &mut patch.artwork {
            if (range.0..range.1).contains(&artwork.asset) {
                artwork.asset += shift;
            }
        }
        patch.ids = [self.ids[0] + shift, self.ids[1] + shift];
        patch
    }

    /// Give a new or changed asset its bytes: from the patch, or the ones it already had.
    fn attach_artwork(&self, document: &Document, id: &str, asset: &mut Asset) -> Result<(), Error> {
        let previous = id.parse().ok().and_then(|id| document.assets.get(&AssetId(id)));
        if let Some(artwork) = self.artwork.iter().find(|artwork| artwork.asset.to_string() == id) {
            let bytes = STANDARD.decode(&artwork.bytes).map_err(|_| Error::UnsupportedEdit)?;
            asset.data = AssetData::embedded(bytes);
        } else if let Some(previous) = previous {
            asset.data = previous.data.clone();
        } else {
            return Err(Error::UnknownResource);
        }
        if let (Some(proxy), Some(old)) = (asset.proxy.as_mut(), previous.and_then(|previous| previous.proxy.as_ref())) {
            proxy.data = old.data.clone();
        }
        Ok(())
    }
}

/// The document without the fields a patch addresses element by element.
fn skeleton(document: &Document) -> Document {
    let mut skeleton = document.clone();
    skeleton.spreads.clear();
    skeleton.parents.clear();
    skeleton.stories.clear();
    skeleton.assets.clear();
    skeleton.alpha_outlines.clear();
    skeleton
}

fn spread_id(spread: &Spread) -> Result<String, Error> {
    Ok(json(&spread.id)?.to_string())
}

fn diff_spreads(field: &str, before: &[Arc<Spread>], after: &[Arc<Spread>], out: &mut Vec<PatchChange>) -> Result<(), Error> {
    let old_ids = before.iter().map(|spread| spread_id(spread)).collect::<Result<Vec<_>, _>>()?;
    let new_ids = after.iter().map(|spread| spread_id(spread)).collect::<Result<Vec<_>, _>>()?;
    let old: HashMap<&str, &Arc<Spread>> = old_ids.iter().map(String::as_str).zip(before).collect();
    let mut path = vec![field.to_owned()];
    for (id, spread) in new_ids.iter().zip(after) {
        path.push(format!("#{id}"));
        match old.get(id.as_str()) {
            Some(previous) if Arc::ptr_eq(previous, spread) => {}
            Some(previous) => diff_value(&mut path, &json(previous)?, &json(spread)?, out),
            None => out.push(PatchChange::Set { path: path.clone(), before: None, after: json(spread)? }),
        }
        path.pop();
    }
    let kept: HashSet<&str> = new_ids.iter().map(String::as_str).collect();
    for (id, previous) in old_ids.iter().zip(before).filter(|(id, _)| !kept.contains(id.as_str())) {
        out.push(PatchChange::Remove { path: vec![field.to_owned(), format!("#{id}")], before: json(previous)? });
    }
    if old_ids != new_ids {
        out.push(PatchChange::Order { path: vec![field.to_owned()], before: old_ids, after: new_ids });
    }
    Ok(())
}

fn map_key<K: Serialize>(key: &K) -> Result<String, Error> {
    match json(key)? {
        Value::String(text) => Ok(key_step(&text)),
        other => Ok(other.to_string()),
    }
}

fn diff_map<K: Serialize + Ord, V: Serialize>(
    field: &str,
    before: &BTreeMap<K, Arc<V>>,
    after: &BTreeMap<K, Arc<V>>,
    out: &mut Vec<PatchChange>,
) -> Result<(), Error> {
    for (key, value) in after {
        let mut path = vec![field.to_owned(), map_key(key)?];
        match before.get(key) {
            Some(previous) if Arc::ptr_eq(previous, value) => {}
            Some(previous) => diff_value(&mut path, &json(previous)?, &json(value)?, out),
            None => out.push(PatchChange::Set { path, before: None, after: json(value)? }),
        }
    }
    for (key, previous) in before.iter().filter(|(key, _)| !after.contains_key(key)) {
        out.push(PatchChange::Remove { path: vec![field.to_owned(), map_key(key)?], before: json(previous)? });
    }
    Ok(())
}

/// Apply the changes under one element: `None` when the element is or becomes absent.
fn apply_element(mut element: Option<Value>, changes: &[&PatchChange]) -> Option<Value> {
    for change in changes {
        match (change, change.path().len()) {
            (PatchChange::Set { after, .. }, 2) => element = Some(after.clone()),
            (PatchChange::Remove { .. }, 2) => element = None,
            (_, depth) if depth > 2 => {
                if let Some(value) = element.as_mut() {
                    apply_value(value, &change.below(2));
                }
            }
            _ => {}
        }
    }
    element
}

fn apply_spreads(list: &mut Vec<Arc<Spread>>, changes: &[&PatchChange]) -> Result<(), Error> {
    if changes.iter().any(|change| change.path().len() == 1 && !matches!(change, PatchChange::Order { .. })) {
        // The whole list was written: rebuild it.
        let mut value = Value::Object(Map::from_iter([(SPREADS.to_owned(), json(list)?)]));
        for change in changes {
            let mut relative = (*change).clone();
            relative.path_mut()[0] = SPREADS.to_owned();
            apply_value(&mut value, &relative);
        }
        *list = from_json(value.get_mut(SPREADS).map(Value::take).unwrap_or(Value::Array(Vec::new())))?;
        return Ok(());
    }
    let mut ids = list.iter().map(|spread| spread_id(spread)).collect::<Result<Vec<_>, _>>()?;
    let mut groups: BTreeMap<String, Vec<&PatchChange>> = BTreeMap::new();
    let mut orders = Vec::new();
    for change in changes {
        match change.path() {
            [_] => orders.push(*change),
            [_, element, ..] => {
                if let Some(id) = element.strip_prefix('#') {
                    groups.entry(id.to_owned()).or_default().push(change);
                }
            }
            [] => {}
        }
    }
    for (id, changes) in groups {
        let position = ids.iter().position(|existing| *existing == id);
        let current = position.map(|index| json(&list[index])).transpose()?;
        match (position, apply_element(current, &changes)) {
            (Some(index), Some(value)) => list[index] = Arc::new(from_json(value)?),
            (Some(index), None) => {
                list.remove(index);
                ids.remove(index);
            }
            (None, Some(value)) => {
                let spread: Spread = from_json(value)?;
                ids.push(spread_id(&spread)?);
                list.push(Arc::new(spread));
            }
            (None, None) => {}
        }
    }
    if !orders.is_empty() {
        // Reorder through placeholders that carry only the ID, then put the spreads back.
        let mut placeholders: Vec<Value> =
            ids.iter().map(|id| serde_json::json!({ "id": serde_json::from_str::<Value>(id).unwrap_or(Value::Null) })).collect();
        for order in orders {
            if let PatchChange::Order { before, after, .. } = order {
                merge_order(&mut placeholders, before, after);
            }
        }
        let mut by_id: HashMap<String, Arc<Spread>> = ids.into_iter().zip(list.drain(..)).collect();
        for placeholder in placeholders {
            if let Some(spread) = element_id(&placeholder).and_then(|id| by_id.remove(&id)) {
                list.push(spread);
            }
        }
    }
    Ok(())
}

fn apply_map<K, V>(
    map: &mut BTreeMap<K, Arc<V>>,
    changes: &[&PatchChange],
    mut finish: impl FnMut(&str, &mut V) -> Result<(), Error>,
) -> Result<(), Error>
where
    K: Serialize + DeserializeOwned + Ord + Clone,
    V: Serialize + DeserializeOwned + Clone,
{
    let mut groups: BTreeMap<String, Vec<&PatchChange>> = BTreeMap::new();
    for change in changes {
        match change.path() {
            [_, key, ..] => groups.entry(step_key(key).to_owned()).or_default().push(change),
            _ => return Err(Error::UnsupportedEdit),
        }
    }
    for (key, changes) in groups {
        let parsed: BTreeMap<K, Value> = from_json(Value::Object(Map::from_iter([(key.clone(), Value::Null)])))?;
        let Some(id) = parsed.into_keys().next() else { return Err(Error::UnsupportedEdit) };
        let current = map.get(&id).map(json).transpose()?;
        match apply_element(current, &changes) {
            Some(value) => {
                let mut value: V = from_json(value)?;
                finish(&key, &mut value)?;
                map.insert(id, Arc::new(value));
            }
            None => {
                map.remove(&id);
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests;
