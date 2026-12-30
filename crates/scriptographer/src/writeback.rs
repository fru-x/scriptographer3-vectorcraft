//! Paper.js's change log as a `document.patch`: removed items are removed, new items inserted,
//! changed items replaced, and a container whose children changed gets its new order. Patterns
//! and symbols a script changed or made go back as the patch's `patterns` and `symbols`, and the
//! artboards it changed as its `artboards`.
//!
//! A changed path goes back through the node it came from: only what a script changed is written,
//! so what Paper.js can't show (more fills and strokes, gradient midpoints, corner and smooth anchors)
//! stays as it was.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use craft_geom::{Affine, Anchor, AnchorKind, FillRule, PathData, Point, Rect, SubPath};
use serde_json::{Map, Value as Json, json};
use vectorcraft_color::{BlendMode, Color, Freeform, FreeformPoint, Gradient, GradientGeom, GradientKind, GradientPaint, GradientStop, Paint};
use vectorcraft_doc::pattern::{Overlap, PatternDef, TileType};
use vectorcraft_doc::{
    Appearance, Dash, Document, ImageBlob, ImageObject, LayerColor, LineCap, LineJoin, LinkInfo, LiveShape, Node, NodeId, NodeKind, Scaling,
    StrokeAlign, TextWrap,
};
use vectorcraft_engine::uses_document_resources;

use crate::binding::{Patch, node, number};
use crate::effects;
use crate::host::{file_path, item_json, raster_centre, tree_json};
use crate::text;
use crate::{Call, Error, Value, method, object};

/// Paper.js's `ChangeFlag`s.
mod change {
    pub const STRUCTURE: u32 = 0x1;
    /// Everything that changes an item's own content or attributes: `TRANSFORM`, `GEOMETRY`,
    /// `STROKE`, `PAINT`, `COMPOSITE`, `METADATA`, `CONTENT` and `PIXELS`.
    pub const CONTENT: u32 = 0x2 | 0x4 | 0x8 | 0x10 | 0x20 | 0x40 | 0x80 | PIXELS;
    pub const PIXELS: u32 = 0x100;
    pub const CHILDREN: u32 = 0x400;
}

/// One entry of the change log: `reordered` when the item's children changed in order other than by
/// items inserted and removed.
pub(crate) struct Change<H> {
    item: H,
    flags: u32,
    reordered: bool,
    key: Option<NodeId>,
    inserted: bool,
    class: String,
}

impl<H: Clone + 'static> Change<H> {
    pub(crate) fn read(call: &mut dyn Call<H>, item: H, flags: u32, reordered: bool) -> Result<Self, Error> {
        let key = match call.get(&item, "key")? {
            Value::Number(n) if n.is_finite() && n >= 0.0 => Some(NodeId(n as u64)),
            _ => None,
        };
        let inserted = matches!(method(call, &item, "isInserted", &[])?, Value::Bool(true));
        let class = match call.get(&item, "className")? {
            Value::String(class) => class,
            _ => String::new(),
        };
        Ok(Self { item, flags, reordered, key, inserted, class })
    }
}

/// The compound path with a key that `change` is a change of: a change of its children, or of a path
/// without a key in it.
fn compound_owner<H: Clone + 'static>(call: &mut dyn Call<H>, change: &Change<H>) -> Result<Option<(NodeId, H)>, Error> {
    if change.class == "CompoundPath" && change.flags & change::CHILDREN != 0 {
        return Ok(change.key.map(|id| (id, change.item.clone())));
    }
    if change.key.is_none()
        && let Value::Js(parent) = call.get(&change.item, "parent")?
        && matches!(call.get(&parent, "className")?, Value::String(class) if class == "CompoundPath")
        && let Value::Number(key) = call.get(&parent, "key")?
    {
        return Ok(Some((NodeId(key as u64), parent)));
    }
    Ok(None)
}

/// Writes back a container whose clip mask moved: its node with `clip: true` (through `replaced`)
/// and its order list with the mask first, so future writes keep that order.
fn apply_clip_parents<H: Clone + 'static>(
    call: &mut dyn Call<H>,
    doc: &Document,
    clip_parents: &[(NodeId, H)],
    replaced_ids: &mut Vec<NodeId>,
    parents: &mut Vec<(NodeId, H, bool)>,
    replace: &mut Vec<Json>,
    images: &mut Vec<ImageBlob>,
) -> Result<(), Error> {
    for (id, parent) in clip_parents {
        if !replaced_ids.contains(id) {
            let change = Change::read(call, parent.clone(), change::CONTENT, false)?;
            replace.extend(replaced(call, doc, node(doc, *id)?, &change, images)?);
            replaced_ids.push(*id);
        }
        if let Some(at) = parents.iter().position(|(p, _, _)| *p == *id) {
            parents[at].2 = true;
        } else {
            parents.push((*id, parent.clone(), true));
        }
    }
    Ok(())
}

/// Groups and layers clip by their first child, but Paper.js clips by any child marked with
/// `clipMask`. Put such a child first in the script's container too, so the order we write below
/// and the script's order agree; return the containers to write with `clip: true` and a new order.
/// New items and changed ones both count: a script can mark a path it just made. A container the
/// script just made has no key of the document's: moving the mask in it is enough, as it goes in
/// whole through `News::add`, which reads its children after the move.
fn normalize_clipping_parents<H: Clone + 'static>(call: &mut dyn Call<H>, changes: &[Change<H>]) -> Result<Vec<(NodeId, H)>, Error> {
    let mut out = Vec::new();
    let mut seen = HashSet::new();
    for change in changes {
        if !matches!(call.get(&change.item, "clipMask")?, Value::Bool(true)) || number(call.get(&change.item, "index")?) == 0.0 {
            continue;
        }
        let Value::Js(parent) = call.get(&change.item, "parent")? else { continue };
        let parent_key = call.get(&parent, "key")?;
        if let Value::Number(key) = parent_key {
            // An existing container is written back below with `clip: true` and a new order.
            let id = NodeId(key as u64);
            if seen.insert(id) {
                method(call, &parent, "insertChild", &[Value::Number(0.0), Value::Js(change.item.clone())])?;
                out.push((id, parent));
            }
        } else if matches!(
            call.get(&parent, "className")?,
            Value::String(class) if class == "Group" || class == "Layer"
        ) {
            method(call, &parent, "insertChild", &[Value::Number(0.0), Value::Js(change.item.clone())])?;
        }
    }
    Ok(out)
}

/// Moves a child a script marked with `clipMask` first in its group inside a definition's art in
/// the script's groups, at any depth of the art, after the art was exported in its order. The top
/// level of a pattern's art is left as it is: the document holds a pattern's pieces as a list,
/// without a group that could clip.
fn normalize_definition_clips<H: Clone + 'static>(call: &mut dyn Call<H>, container: &H, move_mask: bool) -> Result<(), Error> {
    if !matches!(call.get(container, "className")?, Value::String(class) if class == "Group" || class == "Layer") {
        return Ok(());
    }
    let children = object(call, container, "children")?;
    let count = number(call.get(&children, "length")?) as usize;
    let mut list = Vec::with_capacity(count);
    for i in 0..count {
        list.push(object(call, &children, &i.to_string())?);
    }
    for child in &list {
        normalize_definition_clips(call, child, true)?;
    }
    if move_mask {
        let mut mask = None;
        for (i, child) in list.iter().enumerate() {
            if matches!(call.get(child, "clipMask")?, Value::Bool(true)) {
                mask = Some(i);
                break;
            }
        }
        if let Some(index) = mask.filter(|i| *i != 0) {
            method(call, container, "insertChild", &[Value::Number(0.0), Value::Js(list[index].clone())])?;
        }
    }
    Ok(())
}

/// Puts the child a script marked with `clipMask` first in each group of a definition's art in the
/// document, before pieces Paper.js can't show too, as the script's group has it. `json` is the
/// art as exported before the script's groups were moved: its children are the pieces Paper.js
/// shows, in the order of the result's shown pieces. Called on a symbol's art and on each piece of
/// a pattern's art, whose top level is a list without a group that could clip.
fn place_definition_masks(node: &mut Node, json: &Json) {
    let (NodeKind::Group { children, .. } | NodeKind::Layer { children, .. }) = &mut node.kind else {
        return;
    };
    let Some(json_children) = json.get(1).and_then(|props| props.get("children")).and_then(Json::as_array) else {
        return;
    };
    let shown: Vec<usize> = children.iter().enumerate().filter_map(|(i, child)| tree_json(child).is_some().then_some(i)).collect();
    for (&index, child_json) in shown.iter().zip(json_children) {
        place_definition_masks(Arc::make_mut(&mut children[index]), child_json);
    }
    let mask = json_children.iter().position(|child| child.get(1).and_then(|props| props.get("clipMask")).and_then(Json::as_bool) == Some(true));
    if let Some(&index) = mask.and_then(|position| shown.get(position))
        && index != 0
    {
        let child = children.remove(index);
        children.insert(0, child);
    }
}

/// The patch of the document `uid` for `changes` and `definitions`, made against `doc`, or `None`
/// when they change nothing. `documents` are all the open documents by their uids: an item
/// that arrives from one of them unchanged goes in as it was there ([`News::kept_moved_art`]).
pub(crate) fn patch<H: Clone + 'static>(
    call: &mut dyn Call<H>,
    uid: u64,
    doc: &Arc<Document>,
    documents: &[(u64, Arc<Document>)],
    changes: Vec<Change<H>>,
    definitions: &[H],
    artboards: Vec<Json>,
) -> Result<Option<Patch<H>>, Error> {
    // New definitions get their keys before the items that use them are exported, so they refer
    // to them by key:
    let created = create(call, doc, definitions)?;
    let (patterns, symbols) = written_definitions(call, doc, definitions)?;
    let mut remove = Vec::new();
    let mut replace = Vec::new();
    let mut news = News { insert: Vec::new(), inserted: Vec::new(), new: HashMap::new(), order: Vec::new(), images: Vec::new(), documents };
    let mut parents = Vec::new();
    let clip_parents = normalize_clipping_parents(call, &changes)?;
    // A compound path's children are its geometry: a change of one, or of which it has, is the
    // compound's.
    let mut compounds = Vec::new();
    let (mut replaced_ids, mut texts) = (Vec::new(), Vec::new());
    for change in &changes {
        if let Some(compound) = compound_owner(call, change)? {
            compounds.push(compound);
            continue;
        }
        match change.key {
            Some(id) if !change.inserted => {
                if change.flags & change::STRUCTURE != 0 {
                    remove.push(json!(id.0));
                }
            }
            Some(id) => {
                // Paper.js tells a container about its masks as about its children:
                if change.flags & change::CONTENT != 0 || change.flags & change::CHILDREN != 0 && changed_clip(call, doc, change)?.is_some() {
                    replace.extend(replaced(call, doc, node(doc, id)?, change, &mut news.images)?);
                    replaced_ids.push(id);
                    if is_text(&change.class) {
                        texts.push(change.item.clone());
                    }
                }
                if change.flags & change::CHILDREN != 0 {
                    parents.push((id, change.item.clone(), change.reordered));
                }
            }
            // A new item inside another new item goes in with that one.
            None if change.inserted => {
                let parent = call.get(&change.item, "parent")?;
                let parent_key = match &parent {
                    Value::Js(parent) => match call.get(parent, "key")? {
                        Value::Number(n) => Some(n as u64),
                        _ if is_project(call, parent)? => None,
                        _ => continue,
                    },
                    _ => None,
                };
                let index = number(call.get(&change.item, "index")?) as u64;
                news.add(call, &change.item, json!(parent_key), Some(index))?;
            }
            None => {}
        }
    }
    for (id, item) in compounds {
        if !replaced_ids.contains(&id) {
            let change = Change::read(call, item, change::CONTENT, false)?;
            replace.extend(replaced(call, doc, node(doc, id)?, &change, &mut news.images)?);
            replaced_ids.push(id);
        }
    }
    // The items linked with changed text go with it, whether Paper.js reports them or not.
    let mut at = 0;
    while let Some(item) = texts.get(at).cloned() {
        at += 1;
        for linked in story_items(call, &item)? {
            if let Value::Number(key) = call.get(&linked, "key")?
                && !replaced_ids.contains(&NodeId(key as u64))
            {
                let change = Change::read(call, linked.clone(), change::CONTENT, false)?;
                replace.extend(replaced(call, doc, node(doc, NodeId(key as u64))?, &change, &mut news.images)?);
                replaced_ids.push(NodeId(key as u64));
                texts.push(linked);
            }
        }
    }
    // The parent's node writes `clip: true`, and its order list places the mask first.
    // Moving a mask rewrites the whole container through `replaced(CONTENT)`: on a layer of
    // 40,000 objects that is the full layer. It only happens when a mask moves.
    apply_clip_parents(call, doc, &clip_parents, &mut replaced_ids, &mut parents, &mut replace, &mut news.images)?;
    let threads = threads(call, doc, &texts, &news)?;
    let mut reordered = Vec::new();
    for (id, item, is_reordered) in parents {
        // The new items of a container that only gained and lost items go in by their indices, as
        // long as they come in the order of their places: else, its children go whole.
        let indices: Vec<u64> =
            news.insert.iter().filter(|insert| insert["parent"] == json!(id.0)).filter_map(|insert| insert["index"].as_u64()).collect();
        let is_in_order = indices.windows(2).all(|pair| pair[0] < pair[1]);
        if !is_reordered && is_in_order && !matches!(call.get(&item, HOLDS_UNWRITTEN)?, Value::Bool(true)) {
            continue;
        }
        let children = object(call, &item, "children")?;
        let count = number(call.get(&children, "length")?) as usize;
        let mut slots = Vec::new();
        for i in 0..count {
            let child = object(call, &children, &i.to_string())?;
            match call.get(&child, "key")? {
                Value::Number(key) => slots.push(json!(key as u64)),
                _ if is_unwritten(call, &child)? || is_loading(call, &child)? => {}
                _ => {
                    let paper_id = number(call.get(&child, "id")?) as u64;
                    let k = news.new.get(&paper_id).ok_or_else(|| Error::Script("a new item is missing from the change log".into()))?;
                    slots.push(json!({ "new": k }));
                }
            }
        }
        news.order.push(json!({ "parent": id.0, "children": slots }));
        reordered.push(id);
    }
    // A child that left its parent and is in no order list went to another project, another
    // document: it's gone from this one.
    let listed: HashSet<u64> = news.order.iter().flat_map(|o| o["children"].as_array().into_iter().flatten()).filter_map(Json::as_u64).collect();
    for id in reordered {
        for child in node(doc, id)?.children().into_iter().flatten() {
            if !listed.contains(&child.id.0) && !remove.contains(&json!(child.id.0)) {
                remove.push(json!(child.id.0));
            }
        }
    }
    let mut params = Map::new();
    let News { insert, inserted, order, images, .. } = news;
    let images = images.iter().map(|image| json!({ "mime": image.mime, "dataBase64": vectorcraft_format::base64_encode(&image.bytes) })).collect();
    for (key, list) in [
        ("images", images),
        ("patterns", patterns),
        ("symbols", symbols),
        ("remove", remove),
        ("insert", insert),
        ("replace", replace),
        ("order", order),
        ("threads", threads),
        ("artboards", artboards),
    ] {
        if !list.is_empty() {
            params.insert(key.into(), Json::Array(list));
        }
    }
    if params.is_empty() {
        return Ok(None);
    }
    params.insert("label".into(), json!("Script"));
    // A script acts for the user, and Paper.js's `locked` only keeps the mouse off an item:
    params.insert("editLocked".into(), json!(true));
    Ok(Some(Patch::new(uid, doc.clone(), Json::Object(params), inserted, created)))
}

/// Gives each new definition of `definitions`, which have no key yet, its name in the document and
/// its key: the name it has, or "New Symbol" or "New Pattern", numbered where the document or an
/// earlier one has it. Returns the keys. Swatches get none: colors go in without them, see
/// [`resolved`].
fn create<H: Clone + 'static>(call: &mut dyn Call<H>, doc: &Document, definitions: &[H]) -> Result<Vec<String>, Error> {
    let mut created: Vec<String> = Vec::new();
    for definition in definitions {
        if matches!(call.get(definition, "key")?, Value::String(_)) {
            continue;
        }
        let (is_symbol, prefix, base) = match call.get(definition, "className")? {
            Value::String(class) if class == "SymbolDefinition" => (true, "symbol", "New Symbol"),
            Value::String(class) if class == "PatternDefinition" => (false, "pattern", "New Pattern"),
            _ => continue,
        };
        let base = match call.get(definition, "name")? {
            Value::String(name) if !name.trim().is_empty() => name.trim().to_owned(),
            _ => base.to_owned(),
        };
        let is_taken = |name: &str| {
            created.contains(&format!("{prefix}/{name}"))
                || if is_symbol { doc.symbol(name).is_some() } else { doc.pattern(name).is_some() || doc.swatch_name_taken(name) }
        };
        let name = std::iter::once(base.clone()).chain((2..).map(|i| format!("{base} {i}"))).find(|name| !is_taken(name)).unwrap_or(base);
        call.set(definition, "name", &Value::String(name.clone()))?;
        let key = format!("{prefix}/{name}");
        call.set(definition, "key", &Value::String(key.clone()))?;
        created.push(key);
    }
    Ok(created)
}

/// The patch's `patterns` and `symbols` for `definitions`, all with their keys. Their art goes in
/// as Paper.js has it, except a piece the script left as it was: it goes back as the document had
/// it, so what Paper.js can't show stays — a symbol whose art itself is such a piece too, with
/// the root attributes the script set on the group Paper.js holds for it. Paper.js places a
/// pattern's art by the colour's matrix alone, and VectorCraft from the tile's origin, so the art
/// moves by the origin of the document's tile.
fn written_definitions<H: Clone + 'static>(call: &mut dyn Call<H>, doc: &Document, definitions: &[H]) -> Result<(Vec<Json>, Vec<Json>), Error> {
    let (mut patterns, mut symbols) = (Vec::new(), Vec::new());
    for definition in definitions {
        let Value::String(key) = call.get(definition, "key")? else { continue };
        let item = object(call, definition, "item")?;
        let json = exported_paths(call, &item)?;
        if let Some(name) = key.strip_prefix("symbol/") {
            let node = new_node(&json)?;
            let mut art = match doc.symbols.iter().find(|symbol| symbol.name == name) {
                Some(symbol) if tree_json(&symbol.art).is_none() => kept_root_art(&symbol.art, &node).unwrap_or(node),
                Some(symbol) => kept_art(&symbol.art, node),
                None => node,
            };
            place_definition_masks(&mut art, &json);
            symbols.push(json!({ "name": name, "art": node_json(&art)? }));
        } else if let Some(name) = key.strip_prefix("pattern/") {
            let existing = doc.pattern(name);
            let origin = existing.map_or(Point::ZERO, |pattern| pattern.tile.origin());
            let to_doc = Affine::translate(origin.to_vec2());
            // A group holds the art, as the document's patterns have it:
            let pieces = match json.get(0).and_then(Json::as_str) {
                Some("Group") => json.get(1).and_then(|props| props.get("children")).and_then(Json::as_array).cloned().unwrap_or_default(),
                _ => vec![json],
            };
            let old: &[Arc<Node>] = existing.map_or(&[], |pattern| &pattern.art);
            let mut new = Vec::with_capacity(pieces.len());
            for json in &pieces {
                let mut node = new_node(json)?;
                node.transform(to_doc, Scaling { patterns: true, ..Scaling::default() });
                new.push(Arc::new(node));
            }
            let mut kept = kept_pieces(old, new);
            let shown: Vec<usize> = kept.iter().enumerate().filter_map(|(i, piece)| tree_json(piece).is_some().then_some(i)).collect();
            for (&index, piece_json) in shown.iter().zip(&pieces) {
                place_definition_masks(Arc::make_mut(&mut kept[index]), piece_json);
            }
            let art = kept.iter().map(|piece| node_json(piece)).collect::<Result<Vec<_>, Error>>()?;
            let mut entry = written_tiling(call, definition, existing, origin)?;
            entry.insert("name".into(), json!(name));
            entry.insert("art".into(), json!(art));
            patterns.push(Json::Object(entry));
        }
        normalize_definition_clips(call, &item, key.starts_with("symbol/"))?;
    }
    Ok((patterns, symbols))
}

/// Is `new` the art `old` was, as Paper.js shows both? What Paper.js can't show in either — more
/// fills and strokes, gradient midpoints, corner and smooth anchors — doesn't count, so an
/// unchanged piece keeps the document's own.
fn same_art(old: &Node, new: &Node) -> bool {
    match (tree_json(old), tree_json(new)) {
        (Some(old), Some(new)) => is_close(&old, &new),
        _ => false,
    }
}

/// `new`, as Paper.js has the art, with what the script left as it was put back as the document had
/// it: the art itself when it is the same, a piece whose geometry the script left as it was with
/// only its changes applied to the document's own piece, or in a group the pieces it holds,
/// kept only when they line up with the same geometry. A piece whose geometry changed — moved,
/// swapped with another or replaced — goes back as `new` is.
fn kept_art(old: &Node, mut new: Node) -> Node {
    if same_art(old, &new) {
        return old.clone();
    }
    if matches!(old.kind, NodeKind::Group { .. }) && matches!(new.kind, NodeKind::Group { .. }) {
        // The document's group only where its pieces stayed where they were: a group a script
        // swapped in or moved would otherwise keep the fills and mask of the group that was
        // at its place while its pieces are the new ones.
        if same_geometry(old, &new) {
            let mut kept = old.clone();
            if let (Some(before), Some(after)) = (tree_json(old), tree_json(&new)) {
                let props = after.get(1).and_then(Json::as_object).cloned().unwrap_or_default();
                let before_props = before.get(1).cloned().unwrap_or(Json::Null);
                apply_attributes(&mut kept, &props, &before_props);
            }
            copy_piece_flags(&mut kept, &new);
            if let (NodeKind::Group { children: old_children, .. }, NodeKind::Group { children: new_children, .. }) = (&old.kind, &new.kind)
                && let NodeKind::Group { children, .. } = &mut kept.kind
            {
                *children = kept_pieces(old_children, new_children.clone());
            }
            return kept;
        }
        if let (NodeKind::Group { children: old_children, .. }, NodeKind::Group { children: new_children, .. }) = (&old.kind, &mut new.kind) {
            *new_children = kept_pieces(old_children, std::mem::take(new_children));
        }
        return new;
    }
    // Pieces line up by place alone, so a changed piece takes the document's own only where
    // its geometry is still the one at that place: applying another piece's changes over it
    // would keep the wrong piece's fills and strokes under it.
    if !same_geometry(old, &new) {
        return new;
    }
    let (Some(before), Some(after)) = (tree_json(old), tree_json(&new)) else {
        return new;
    };
    let mut kept = old.clone();
    let applied = match after.get(0).and_then(Json::as_str) {
        Some("Path") | Some("CompoundPath") => apply(&mut kept, &after, &before).is_ok(),
        // The symbol and its matrix are the ones that were, as `same_geometry` checked them:
        Some("SymbolItem") => {
            let props = after.get(1).and_then(Json::as_object).cloned().unwrap_or_default();
            let before_props = before.get(1).cloned().unwrap_or(Json::Null);
            apply_attributes(&mut kept, &props, &before_props);
            true
        }
        _ => return new,
    };
    if !applied {
        return new;
    }
    copy_piece_flags(&mut kept, &new);
    kept
}

/// Is `new` at the same place with the same geometry as `old`, as Paper.js shows both: the same
/// path or compound path, the same symbol instance in the same place, or a group whose pieces
/// line up one by one with the same geometry as `old`'s.
fn same_geometry(old: &Node, new: &Node) -> bool {
    match (&old.kind, &new.kind) {
        (NodeKind::Group { children: a, .. }, NodeKind::Group { children: b, .. }) => {
            let shown: Vec<_> = a.iter().filter(|piece| tree_json(piece).is_some()).collect();
            shown.len() == b.len() && shown.iter().zip(b.iter()).all(|(old, new)| same_geometry(old, new))
        }
        (NodeKind::SymbolInstance { symbol: a, xf: x }, NodeKind::SymbolInstance { symbol: b, xf: y }) => a == b && is_same_affine(x, y),
        _ => {
            let geometry = |node: &Node| match &node.kind {
                NodeKind::Path { path, .. } => Some(path.clone()),
                NodeKind::Compound { children, .. } => {
                    let mut subpaths = Vec::new();
                    for child in children {
                        subpaths.extend(child.path_data()?.subpaths.iter().cloned());
                    }
                    Some(PathData::new(subpaths))
                }
                _ => None,
            };
            match (geometry(old), geometry(new)) {
                (Some(old), Some(new)) => is_same_path(&old, &new),
                _ => false,
            }
        }
    }
}

/// The name, visibility, locking, clipping and guide `new` carries, which `apply()` doesn't
/// write, on the piece `kept` was applied to.
fn copy_piece_flags(kept: &mut Node, new: &Node) {
    kept.name = new.name.clone();
    kept.visible = new.visible;
    kept.locked = new.locked;
    match (&mut kept.kind, &new.kind) {
        (NodeKind::Path { clipping, guide, .. }, NodeKind::Path { clipping: new_clipping, guide: new_guide, .. }) => {
            *clipping = *new_clipping;
            *guide = *new_guide;
        }
        (
            NodeKind::Group { clip, .. } | NodeKind::Layer { clip, .. },
            NodeKind::Group { clip: new_clip, .. } | NodeKind::Layer { clip: new_clip, .. },
        ) => {
            *clip = *new_clip;
        }
        _ => {}
    }
}

/// The pieces `new` of a tile or a group with what the script left as it was put back, and with the
/// pieces of `old` Paper.js has no class for, which it never saw, at their place. Only while the
/// others line up one by one: with pieces added or removed, all of them are the new ones. Pieces
/// are lined up by place, so [`kept_art`] applies a changed piece to the document's own only
/// where its geometry is unchanged there.
fn kept_pieces(old: &[Arc<Node>], new: Vec<Arc<Node>>) -> Vec<Arc<Node>> {
    let is_shown = |piece: &Arc<Node>| tree_json(piece).is_some();
    if old.iter().filter(|piece| is_shown(piece)).count() != new.len() {
        return new;
    }
    let mut new = new.into_iter();
    old.iter()
        .map(|piece| match is_shown(piece).then(|| new.next()).flatten() {
            Some(new) => Arc::new(kept_art(piece, Arc::unwrap_or_clone(new))),
            None => piece.clone(),
        })
        .collect()
}

/// The root art `old`, which Paper.js has no class for (an image, a blend, a mesh), under the
/// root attributes `new` carries beyond the empty group Paper.js holds for it: a script that
/// touched the definition but left that group empty left the art as it was, those attributes
/// apart. A group with children is art the script put there instead, and goes back as it is.
fn kept_root_art(old: &Node, new: &Node) -> Option<Node> {
    let NodeKind::Group { children, .. } = &new.kind else { return None };
    if !children.is_empty() {
        return None;
    }
    let mut kept = old.clone();
    if let Some(name) = &new.name {
        kept.name = Some(name.clone());
    }
    if new.opacity != 1.0 {
        kept.opacity = new.opacity;
    }
    if new.blend != BlendMode::Normal {
        kept.blend = new.blend;
    }
    if !new.visible {
        kept.visible = false;
    }
    if new.locked {
        kept.locked = true;
    }
    Some(kept)
}

/// A pattern's tiling as a patch gives it: its tile type, overlap, and the tile at `origin`, or
/// the spacing around the art for a tile sized to it, the size Paper.js gives a tile without one.
fn written_tiling<H: Clone + 'static>(
    call: &mut dyn Call<H>,
    definition: &H,
    existing: Option<&PatternDef>,
    origin: Point,
) -> Result<Map<String, Json>, Error> {
    let pair = |call: &mut dyn Call<H>, object: &H, name: &str, [x, y]: [&str; 2]| -> Result<[f64; 2], Error> {
        Ok(match call.get(object, name)? {
            Value::Js(pair) => [number(call.get(&pair, x)?), number(call.get(&pair, y)?)],
            _ => [0.0, 0.0],
        })
    };
    let size = pair(call, definition, "size", ["width", "height"])?;
    let spacing = pair(call, definition, "spacing", ["width", "height"])?;
    let pitch = pair(call, definition, "pitch", ["width", "height"])?;
    let shift = pair(call, definition, "shift", ["x", "y"])?;
    let item = object(call, definition, "item")?;
    let bounds = pair(call, &item, "bounds", ["width", "height"])?;
    let tile_type = tile_type(pitch, shift)
        .ok_or_else(|| Error::Script(format!("VectorCraft patterns don't tile with the pitch {pitch:?} and the shift {shift:?}")))?;
    let overlap = Overlap {
        right_in_front: matches!(call.get(definition, "rightInFront")?, Value::Bool(true)),
        bottom_in_front: matches!(call.get(definition, "bottomInFront")?, Value::Bool(true)),
    };
    // A pattern sized to its art stays so while its size is the art's, and a new one is so unless
    // the script sized it:
    let is_sized_to_art = is_close(&json!(size), &json!(bounds)) && existing.is_none_or(|pattern| pattern.size_tile_to_art);
    let mut json = Map::new();
    json.insert("tileType".into(), json!(tile_type));
    json.insert("overlap".into(), json!(overlap));
    json.insert("sizeTileToArt".into(), json!(is_sized_to_art));
    if is_sized_to_art {
        json.insert("hSpacing".into(), json!(spacing[0]));
        json.insert("vSpacing".into(), json!(spacing[1]));
    } else {
        json.insert("tile".into(), json!([origin.x, origin.y, size[0] + spacing[0], size[1] + spacing[1]]));
    }
    Ok(json)
}

/// The tile type of Paper.js's pitch and shift of tiles, as [`tiling`](crate::host::tiling) gives
/// them; none for those VectorCraft has no tile type for.
fn tile_type(pitch: [f64; 2], shift: [f64; 2]) -> Option<TileType> {
    let is = |a: [f64; 2], b: [f64; 2]| is_close(&json!(a), &json!(b));
    let is_grid = is(pitch, [1.0, 1.0]);
    Some(match shift {
        [0.0, 0.0] if is_grid => TileType::Grid,
        [offset, 0.0] if is_grid => TileType::BrickByRow { offset },
        [0.0, offset] if is_grid => TileType::BrickByColumn { offset },
        _ => [TileType::HexByColumn, TileType::HexByRow].into_iter().find(|&hex| {
            let (hex_pitch, hex_shift) = crate::host::tiling(hex);
            is(pitch, hex_pitch) && is(shift, hex_shift)
        })?,
    })
}

/// The new items of a patch: each one an insert, in its parent's place, the parents first.
struct News<'a, H> {
    insert: Vec<Json>,
    /// The items, in the order of their inserts, which get the inserts' ids.
    inserted: Vec<H>,
    /// New items by Paper.js id: their index among the inserts.
    new: HashMap<u64, usize>,
    order: Vec<Json>,
    /// The images the new and changed rasters show.
    images: Vec<ImageBlob>,
    /// All the open documents by their uids, whose nodes a new item may have come from.
    documents: &'a [(u64, Arc<Document>)],
}

impl<H: Clone + 'static> News<'_, H> {
    /// Inserts `item` into `parent` (an id, `null` or `{new: k}`) at `index`, and a group's or
    /// layer's new children after it. The children it holds, new or already in the document, are
    /// its order list, so objects a script moved into a new group keep their ids. Returns its index
    /// among the inserts, or `None` for an item the document can't hold, which is left out.
    fn add(&mut self, call: &mut dyn Call<H>, item: &H, parent: Json, index: Option<u64>) -> Result<Option<usize>, Error> {
        // A raster whose image is loading goes in once it has, which it reports as a change:
        if is_unwritten(call, item)? || is_loading(call, item)? {
            hold_unwritten(call, item)?;
            return Ok(None);
        }
        let k = self.insert.len();
        // The rest of the script's changes go in without it, and it stays out from now on:
        let (container, mut node) = match container_node(call, item, &mut self.images) {
            Ok(made) => made,
            Err(e) => {
                call.set(item, UNWRITTEN, &Value::Bool(true))?;
                hold_unwritten(call, item)?;
                let class = call.get(item, "className")?;
                let class = call.to_string(&class)?;
                let reason = e.to_string();
                let reason = reason.lines().next().unwrap_or_default();
                call.host()?.borrow_mut().print(format!("The new {class} isn't in the document: {reason}"));
                return Ok(None);
            }
        };
        // An item that came from another document and that the script didn't change goes in as
        // it was there, with what Paper.js can't show in it:
        if let Some(kept) = self.kept_moved_art(&node, moved_from(call, item)?) {
            node = kept;
        }
        if let NodeKind::Text(t) = &mut node.kind {
            let link = link(call, item)?;
            **t = text::written(None, None, (**t).clone(), link);
        }
        let mut entry = json!({ "parent": parent, "node": node_json(&node)? });
        if let Some(index) = index {
            entry["index"] = json!(index);
        }
        self.insert.push(entry);
        self.inserted.push(item.clone());
        self.new.insert(number(call.get(item, "id")?) as u64, k);
        if !container {
            return Ok(Some(k));
        }
        let children = object(call, item, "children")?;
        let count = number(call.get(&children, "length")?) as usize;
        let mut slots = Vec::new();
        let mut mask = None;
        for i in 0..count {
            let child = object(call, &children, &i.to_string())?;
            let slot = match call.get(&child, "key")? {
                Value::Number(key) => json!(key as u64),
                _ => match self.add(call, &child, json!({ "new": k }), None)? {
                    Some(added) => json!({ "new": added }),
                    None => continue,
                },
            };
            // The document clips by its first child: put a mask Paper.js marked elsewhere first.
            if mask.is_none() && matches!(call.get(&child, "clipMask")?, Value::Bool(true)) {
                mask = Some(slot);
            } else {
                slots.push(slot);
            }
        }
        if let Some(mask) = mask {
            slots.insert(0, mask);
        }
        if !slots.is_empty() {
            self.order.push(json!({ "parent": { "new": k }, "children": slots }));
        }
        Ok(Some(k))
    }

    /// The node `new` as it was in the other document it came from, when the script didn't
    /// change it on its way: that document's node `source` names, when it is, as Paper.js
    /// shows both ([`same_art`]), so what Paper.js can't show in it — more fills and strokes,
    /// a live shape — stays. `None` for an item with no source, which is text, which goes back
    /// by its story, whose source node the script changed, or which refers to its document's
    /// patterns, swatches or styles: cloned as it is, it would name this document's instead.
    fn kept_moved_art(&self, new: &Node, source: Option<(u64, NodeId)>) -> Option<Node> {
        if matches!(new.kind, NodeKind::Text(_)) {
            return None;
        }
        let (uid, id) = source?;
        let old = self.documents.iter().find(|(other, _)| *other == uid)?.1.node(id)?;
        (!uses_document_resources(old) && same_art(old, new)).then(|| old.clone())
    }
}

/// Where `item` came from, as the document uid and key recorded on it when it changed project
/// (`_source = [host, key]`, the host carrying its document's uid): core stamps it before the
/// item loses its key there and clears it when the new host gives it its own, so the write-back
/// reads it still set. `None` for an item made here, which never changed project.
fn moved_from<H: Clone + 'static>(call: &mut dyn Call<H>, item: &H) -> Result<Option<(u64, NodeId)>, Error> {
    let Value::Js(source) = call.get(item, "_source")? else { return Ok(None) };
    let Value::Js(host) = call.get(&source, "0")? else { return Ok(None) };
    Ok(match (call.get(&host, "uid")?, call.get(&source, "1")?) {
        (Value::Number(uid), Value::Number(key)) if uid >= 0.0 && key >= 0.0 => Some((uid as u64, NodeId(key as u64))),
        _ => None,
    })
}

/// The node of the new `item`, without its children, and whether it's a container, whose children
/// go in after it.
fn container_node<H: Clone + 'static>(call: &mut dyn Call<H>, item: &H, images: &mut Vec<ImageBlob>) -> Result<(bool, Node), Error> {
    if matches!(call.get(item, "className")?, Value::String(class) if class == "Raster") {
        let mut image =
            ImageObject { key: String::new(), width: 0, height: 0, xf: Affine::IDENTITY, link: None, placement: Default::default(), pixels: None };
        images.push(write_pixels(call, item, &mut image)?);
        write_matrix(call, item, &mut image)?;
        // A clone of a linked image, or one moved in from another document, links to its file too:
        image.link = linked(call, item)?.as_deref().and_then(file_path).map(LinkInfo::new);
        let mut node = Node::new(NodeId(0), NodeKind::Image(Box::new(image)));
        apply_attributes(&mut node, &attributes(call, item)?, &Json::Null);
        node.name = match call.get(item, "name")? {
            Value::String(name) if !name.is_empty() => Some(name),
            _ => None,
        };
        node.visible = !matches!(call.get(item, "visible")?, Value::Bool(false));
        node.locked = matches!(call.get(item, "locked")?, Value::Bool(true));
        return Ok((false, node));
    }
    let mut json = exported_item(call, item)?;
    let container = matches!(json.get(0).and_then(Json::as_str), Some("Group" | "Layer"));
    let mut clipped = false;
    if container && let Some(props) = json.get_mut(1).and_then(Json::as_object_mut) {
        clipped = is_clipped(props);
        props.remove("children");
    }
    let mut node = new_node(&json)?;
    if let NodeKind::Group { clip, .. } | NodeKind::Layer { clip, .. } = &mut node.kind {
        *clip = clipped;
    }
    Ok((container, node))
}

/// Gives `image` the raster's pixels, embedded, as a PNG of its size, which it returns.
fn write_pixels<H: Clone + 'static>(call: &mut dyn Call<H>, raster: &H, image: &mut ImageObject) -> Result<ImageBlob, Error> {
    if number(call.get(raster, "width")?) * number(call.get(raster, "height")?) == 0.0 {
        return Err(Error::Script("it has no pixels".into()));
    }
    let data = crate::handle(method(call, raster, "getImageData", &[])?, "getImageData()")?;
    let (width, height) = (number(call.get(&data, "width")?) as u32, number(call.get(&data, "height")?) as u32);
    let bytes = crate::handle(call.get(&data, "data")?, "data")?;
    let bytes = call.bytes(&bytes)?;
    let pixels = image::RgbaImage::from_raw(width, height, bytes).ok_or_else(|| Error::Script("its pixels can't be read".into()))?;
    let mut png = Vec::new();
    pixels.write_to(&mut std::io::Cursor::new(&mut png), image::ImageFormat::Png).map_err(|e| Error::Script(e.to_string()))?;
    let blob = ImageBlob::png(png);
    *image = ImageObject { key: blob.content_key(), width, height, link: None, placement: Default::default(), ..image.clone() };
    Ok(blob)
}

/// `raster.linked`: the `file://` URL of the file the raster's image is linked to.
fn linked<H: Clone + 'static>(call: &mut dyn Call<H>, raster: &H) -> Result<Option<String>, Error> {
    Ok(match call.get(raster, "linked")? {
        Value::String(url) => Some(url),
        _ => None,
    })
}

/// Is `item` a raster whose image is still loading?
fn is_loading<H: Clone + 'static>(call: &mut dyn Call<H>, item: &H) -> Result<bool, Error> {
    if !matches!(call.get(item, "className")?, Value::String(class) if class == "Raster") || matches!(call.get(item, "loaded")?, Value::Bool(true)) {
        return Ok(false);
    }
    Ok(match call.get(item, "image")? {
        Value::Js(image) => matches!(call.get(&image, "complete")?, Value::Bool(false)),
        _ => false,
    })
}

/// Gives `image` the transform of the raster's matrix, unless it's the one it has but for the
/// precision of floats.
fn write_matrix<H: Clone + 'static>(call: &mut dyn Call<H>, raster: &H, image: &mut ImageObject) -> Result<(), Error> {
    let matrix = item_matrix(call, raster)?;
    let xf = matrix * raster_centre(image).inverse();
    if matrix.is_finite() && !is_same_affine(&xf, &image.xf) {
        image.xf = xf;
    }
    Ok(())
}

fn item_matrix<H: Clone + 'static>(call: &mut dyn Call<H>, item: &H) -> Result<Affine, Error> {
    let matrix = object(call, item, "matrix")?;
    let mut values = [0.0; 6];
    for (value, key) in values.iter_mut().zip(["a", "b", "c", "d", "tx", "ty"]) {
        *value = number(call.get(&matrix, key)?);
    }
    Ok(Affine::new(values))
}

/// The property that marks an item the document can't hold, which write-back leaves out.
const UNWRITTEN: &str = "_unwritten";

/// The property that marks a container holding such an item, whose children's indices aren't the
/// document's: its children go whole.
const HOLDS_UNWRITTEN: &str = "_holdsUnwritten";

fn is_unwritten<H: Clone + 'static>(call: &mut dyn Call<H>, item: &H) -> Result<bool, Error> {
    Ok(matches!(call.get(item, UNWRITTEN)?, Value::Bool(true)))
}

/// Marks the container of `item`, which the document can't hold, wherever the script puts it.
fn hold_unwritten<H: Clone + 'static>(call: &mut dyn Call<H>, item: &H) -> Result<(), Error> {
    if let Value::Js(parent) = call.get(item, "parent")? {
        call.set(&parent, HOLDS_UNWRITTEN, &Value::Bool(true))?;
    }
    Ok(())
}

fn is_text(class: &str) -> bool {
    matches!(class, "PointText" | "AreaText" | "PathText")
}

/// The text items of the story of the text item `item`, in order.
fn story_items<H: Clone + 'static>(call: &mut dyn Call<H>, item: &H) -> Result<Vec<H>, Error> {
    let story = object(call, item, "story")?;
    let items = object(call, &story, "textItems")?;
    let count = number(call.get(&items, "length")?) as usize;
    (0..count).map(|i| object(call, &items, &i.to_string())).collect()
}

/// Where the text item `item` is in its story.
fn link<H: Clone + 'static>(call: &mut dyn Call<H>, item: &H) -> Result<text::Link, Error> {
    let items = story_items(call, item)?;
    let Some(first) = items.first().filter(|_| items.len() > 1) else {
        return Ok(text::Link::Alone);
    };
    let first = number(call.get(first, "id")?);
    Ok(if number(call.get(item, "id")?) == first { text::Link::First } else { text::Link::Later })
}

/// The patch's `threads`: the stories of the text items `texts` and of the new text items, each
/// its items in order (keys, or `{new: k}`), where that differs from the document's threads.
fn threads<H: Clone + 'static>(call: &mut dyn Call<H>, doc: &Document, texts: &[H], news: &News<H>) -> Result<Vec<Json>, Error> {
    let mut items = texts.to_vec();
    for item in &news.inserted {
        if matches!(call.get(item, "className")?, Value::String(class) if is_text(&class)) {
            items.push(item.clone());
        }
    }
    let (mut threads, mut seen) = (Vec::new(), HashSet::new());
    for item in items {
        let linked = story_items(call, &item)?;
        let Some(first) = linked.first() else { continue };
        if !seen.insert(number(call.get(first, "id")?) as u64) {
            continue;
        }
        let (mut slots, mut keys) = (Vec::new(), Vec::new());
        for item in &linked {
            match call.get(item, "key")? {
                Value::Number(key) => {
                    slots.push(json!(key as u64));
                    keys.push(Some(NodeId(key as u64)));
                }
                _ => {
                    let paper_id = number(call.get(item, "id")?) as u64;
                    let k = news.new.get(&paper_id).ok_or_else(|| Error::Script("linked text that isn't in the project can't be written".into()))?;
                    slots.push(json!({ "new": k }));
                    keys.push(None);
                }
            }
        }
        let unchanged = match keys.first().copied().flatten().and_then(|key| text::thread(doc, key)) {
            Some(thread) => keys.len() == thread.len() && keys.iter().zip(thread).all(|(key, frame)| *key == Some(*frame)),
            None => keys.len() < 2,
        };
        if !unchanged {
            threads.push(Json::Array(slots));
        }
    }
    Ok(threads)
}

fn is_project<H>(call: &mut dyn Call<H>, item: &H) -> Result<bool, Error> {
    Ok(matches!(call.get(item, "className")?, Value::String(c) if c == "Project"))
}

/// The item's JSON, as `exportJson()` gives it, with the gradients and swatches it shares through
/// its dictionary in place, see [`resolved`].
pub(crate) fn export<H: Clone + 'static>(call: &mut dyn Call<H>, item: &H) -> Result<Json, Error> {
    let json = exported(call, item)?;
    Ok(match json.as_array().map(Vec::as_slice) {
        Some([Json::Array(dictionary), item]) if dictionary.first().and_then(Json::as_str) == Some("dictionary") => {
            let definitions = dictionary.get(1).and_then(Json::as_object).cloned().unwrap_or_default();
            resolved(item, &definitions)
        }
        _ => json,
    })
}

/// The item's JSON as [`export`], or its path's when it is a `Shape` that no live shape is (a
/// rectangle with elliptical corners), without going through its children.
fn exported_item<H: Clone + 'static>(call: &mut dyn Call<H>, item: &H) -> Result<Json, Error> {
    let mut json = export(call, item)?;
    shape_to_path(call, item, &mut json)?;
    Ok(json)
}

/// The item's JSON as [`export`], with each `Shape` that no live shape is replaced by its path at
/// any depth of its art.
pub(crate) fn exported_paths<H: Clone + 'static>(call: &mut dyn Call<H>, item: &H) -> Result<Json, Error> {
    let mut json = export(call, item)?;
    shape_paths(call, item, &mut json)?;
    Ok(json)
}

/// Replaces `json`, the item's JSON, by its path's when the item is a `Shape` that no live shape
/// is, and returns whether it did.
fn shape_to_path<H: Clone + 'static>(call: &mut dyn Call<H>, item: &H, json: &mut Json) -> Result<bool, Error> {
    let is_pathless_shape =
        json.get(0).and_then(Json::as_str) == Some("Shape") && json.get(1).and_then(Json::as_object).is_some_and(|props| live_shape(props).is_none());
    if !is_pathless_shape {
        return Ok(false);
    }
    let path = crate::handle(method(call, item, "toPath", &[Value::Bool(false)])?, "path")?;
    *json = export(call, &path)?;
    Ok(true)
}

/// Replaces, in `json`, the item and each child that is a `Shape` that no live shape is by its path,
/// through the children of a container.
fn shape_paths<H: Clone + 'static>(call: &mut dyn Call<H>, item: &H, json: &mut Json) -> Result<(), Error> {
    if shape_to_path(call, item, json)? {
        return Ok(());
    }
    let count = json.get(1).and_then(|props| props.get("children")).and_then(Json::as_array).map_or(0, Vec::len);
    if count == 0 {
        return Ok(());
    }
    let Value::Js(list) = call.get(item, "children")? else { return Ok(()) };
    for i in 0..count {
        let child_item = object(call, &list, &i.to_string())?;
        let child = json
            .get_mut(1)
            .and_then(Json::as_object_mut)
            .and_then(|props| props.get_mut("children"))
            .and_then(Json::as_array_mut)
            .and_then(|children| children.get_mut(i));
        if let Some(child) = child {
            shape_paths(call, &child_item, child)?;
        }
    }
    Ok(())
}

/// A Paper.js object's own JSON, the scope's `exportJson()` parsed, its numbers rounded to 12 decimals: past
/// what a document holds, unlike the 5 Paper.js writes by default, but short of the noise of float
/// arithmetic (`0.19999999999999998`).
pub(crate) fn exported<H: Clone + 'static>(call: &mut dyn Call<H>, object: &H) -> Result<Json, Error> {
    let paper = crate::paper(call)?;
    let options = call.new_object()?;
    call.set(&options, "precision", &Value::Number(12.0))?;
    match method(call, &paper, "exportJson", &[Value::Js(object.clone()), Value::Js(options)])? {
        Value::String(json) => serde_json::from_str(&json).map_err(|e| Error::Script(format!("exportJson(): {e}"))),
        _ => Err(Error::Script("exportJson() didn't return a string".into())),
    }
}

/// `json` with each reference to a definition, `["#id"]`, replaced by it, and each color that
/// refers to a swatch by the color it shows, as the document doesn't get the script's swatches.
fn resolved(json: &Json, definitions: &Map<String, Json>) -> Json {
    match json {
        Json::Array(list) => match list.as_slice() {
            [Json::String(id)] => definitions.get(id).map_or_else(|| json.clone(), |definition| resolved(definition, definitions)),
            _ => {
                let list: Vec<Json> = list.iter().map(|json| resolved(json, definitions)).collect();
                swatch_color(&list).unwrap_or(Json::Array(list))
            }
        },
        Json::Object(map) => Json::Object(map.iter().map(|(key, json)| (key.clone(), resolved(json, definitions))).collect()),
        _ => json.clone(),
    }
}

/// The color that a Paper.js color shows which refers to a swatch: `['swatch', ['SwatchDefinition',
/// { color }], tint?]` is the swatch's color, tinted, and `['swatch', ['SwatchDefinition',
/// { gradient }], origin, …]` its gradient, placed there. None for any other JSON.
fn swatch_color(list: &[Json]) -> Option<Json> {
    let [Json::String(kind), Json::Array(swatch), values @ ..] = list else { return None };
    let [Json::String(class), props] = swatch.as_slice() else { return None };
    if kind != "swatch" || class != "SwatchDefinition" {
        return None;
    }
    if let Some(gradient) = props.get("gradient") {
        return Some(Json::Array([json!("gradient"), gradient.clone()].into_iter().chain(values.iter().cloned()).collect()));
    }
    // Paper.js shows a swatch without a color as black:
    let (color, alpha) = props.get("color").and_then(color).unwrap_or((Color::Gray { k: 1.0 }, 1.0));
    let tint = values.first().and_then(Json::as_f64).unwrap_or(1.0);
    Some(crate::host::solid(color.tinted(tint as f32), alpha))
}

fn node_json(node: &Node) -> Result<Json, Error> {
    serde_json::to_value(node).map_err(|e| Error::Script(format!("writing an object: {e}")))
}

/// The node `original` with the item's changes: content for paths and compound paths, attributes
/// for everything, or `None` when that's the node as it is. Containers send no children, so they
/// keep theirs. Text is written as [`text::written`] says, by where it is in its story.
fn replaced<H: Clone + 'static>(
    call: &mut dyn Call<H>,
    doc: &Document,
    original: &Node,
    change: &Change<H>,
    images: &mut Vec<ImageBlob>,
) -> Result<Option<Json>, Error> {
    let mut node = original.clone();
    let mut before = item_json(original, &Default::default());
    // The script was given this apart, as a flag of the item's record:
    if matches!(original.kind, NodeKind::Path { clipping: true, .. }) {
        before[1]["clipMask"] = Json::Bool(true);
    }
    match change.class.as_str() {
        "Path" | "CompoundPath" => {
            let json = export(call, &change.item)?;
            apply(&mut node, &json, &before)?;
        }
        "Shape" => {
            let json = export(call, &change.item)?;
            let props = json.get(1).and_then(Json::as_object).cloned().unwrap_or_default();
            match live_shape(&props) {
                Some(live) => {
                    if let NodeKind::Path { path, live: shape, .. } = &mut node.kind
                        && !is_same_path(path, &live.to_path())
                    {
                        *path = live.to_path();
                        *shape = Some(Box::new(live));
                    }
                    let mut appearance = (*node.appearance).clone();
                    apply_style(&mut appearance, &props, &before[1], &|| node.geometric_bounds().unwrap_or(Rect::ZERO));
                    node.appearance = appearance.into();
                    apply_attributes(&mut node, &props, &before[1]);
                }
                // One that no live shape is, as its path:
                None => {
                    let path = crate::handle(method(call, &change.item, "toPath", &[Value::Bool(false)])?, "path")?;
                    apply(&mut node, &export(call, &path)?, &before)?;
                }
            }
        }
        "SymbolItem" => {
            let json = export(call, &change.item)?;
            let props = json.get(1).and_then(Json::as_object).cloned().unwrap_or_default();
            if let NodeKind::SymbolInstance { symbol, xf } = &mut node.kind
                && let Some((now, matrix)) = instance(&props)
            {
                *symbol = now;
                // A transform unchanged but for the precision of JSON stays as it was:
                if !is_same_affine(&matrix, xf) {
                    *xf = matrix;
                }
            }
            apply_attributes(&mut node, &props, &before[1]);
        }
        // Read without exporting it, which would write out its pixels:
        "Raster" => {
            if let NodeKind::Image(image) = &mut node.kind {
                // An image the script is loading keeps the one it has until it has loaded:
                if change.flags & change::PIXELS != 0 && !is_loading(call, &change.item)? {
                    images.push(write_pixels(call, &change.item, image)?);
                }
                write_matrix(call, &change.item, image)?;
                // `raster.embed()` drops the link, and the image keeps its pixels:
                if linked(call, &change.item)?.is_none() {
                    image.link = None;
                }
            }
            let props = attributes(call, &change.item)?;
            apply_attributes(&mut node, &props, &before[1]);
        }
        "PointText" | "AreaText" | "PathText" => {
            let json = export(call, &change.item)?;
            if let NodeKind::Text(t) = &original.kind {
                let view = text::story_view(doc, original.id, t);
                let (seen, shown) = text::unfolded(&view, &original.appearance);
                let placement = match story_items(call, &change.item)?.first() {
                    Some(first) => Some(item_matrix(call, first)?),
                    None => None,
                };
                let (mut edited, first) = text::text_object(&json, Some((&seen, &shown)), placement)?;
                let mut appearance = (*original.appearance).clone();
                text::fold(&mut edited, &first, shown.contains(&true), &mut appearance);
                node.appearance = appearance.into();
                let link = link(call, &change.item)?;
                node.kind = NodeKind::Text(Box::new(text::written(Some(t), Some(&view), edited, link)));
            }
            let props = json.get(1).and_then(Json::as_object).cloned().unwrap_or_default();
            apply_attributes(&mut node, &props, &before[1]);
        }
        _ => {
            let props = attributes(call, &change.item)?;
            apply_attributes(&mut node, &props, &before[1]);
        }
    }
    node.name = match call.get(&change.item, "name")? {
        Value::String(name) if !name.is_empty() => Some(name),
        _ => None,
    };
    node.visible = matches!(call.get(&change.item, "visible")?, Value::Bool(true));
    node.locked = matches!(call.get(&change.item, "locked")?, Value::Bool(true));
    match &mut node.kind {
        NodeKind::Path { clipping, guide, .. } => {
            *clipping = matches!(call.get(&change.item, "clipMask")?, Value::Bool(true));
            *guide = matches!(call.get(&change.item, "guide")?, Value::Bool(true));
        }
        NodeKind::Group { clip, .. } | NodeKind::Layer { clip, .. } => *clip = changed_clip(call, doc, change)?.unwrap_or(*clip),
        _ => {}
    }
    // A change of what the document doesn't keep, such as a path's stroke profile, changes nothing:
    if node == *original {
        return Ok(None);
    }
    // Sent without its children, a container keeps the ones it has; a compound path's are its
    // geometry. Left out before writing, as a layer may hold many:
    let is_container = !matches!(node.kind, NodeKind::Compound { .. }) && original.children().is_some();
    if is_container && let Some(children) = node.children_mut() {
        children.clear();
    }
    let mut json = node_json(&node)?;
    if is_container && let Some(kind) = json.get_mut("kind").and_then(Json::as_object_mut) {
        kind.remove(children_key(&node));
    }
    Ok(Some(json))
}

/// Whether the group or layer of `change` clips, when the script changed that. One that clips by
/// what Paper.js can't mark as a mask, such as text, reads as one that doesn't, and stays as it is.
fn changed_clip<H: Clone + 'static>(call: &mut dyn Call<H>, doc: &Document, change: &Change<H>) -> Result<Option<bool>, Error> {
    let Some(NodeKind::Group { children, .. } | NodeKind::Layer { children, .. }) = change.key.and_then(|id| doc.node(id)).map(|node| &node.kind)
    else {
        return Ok(None);
    };
    let was = children.iter().any(|child| matches!(child.kind, NodeKind::Path { clipping: true, .. }));
    let is = matches!(call.get(&change.item, "clipped")?, Value::Bool(true));
    Ok((is != was).then_some(is))
}

fn children_key(node: &Node) -> &'static str {
    match node.kind {
        NodeKind::Envelope { .. } => "content",
        NodeKind::Repeat(_) => "source",
        _ => "children",
    }
}

/// The attributes of an item Paper.js doesn't export whole: opacity, blend mode, text wrap, effects
/// and data.
fn attributes<H: Clone + 'static>(call: &mut dyn Call<H>, item: &H) -> Result<Map<String, Json>, Error> {
    let mut props = Map::new();
    if let Value::Number(opacity) = call.get(item, "opacity")? {
        props.insert("opacity".into(), json!(opacity));
    }
    if let Value::String(mode) = call.get(item, "blendMode")? {
        props.insert("blendMode".into(), json!(mode));
    }
    if let Value::Js(wrap) = call.get(item, "textWrap")? {
        props.insert(
            "textWrap".into(),
            json!({ "offset": number(call.get(&wrap, "offset")?), "invert": matches!(call.get(&wrap, "invert")?, Value::Bool(true)) }),
        );
    }
    if let Value::Js(list) = call.get(item, "effects")? {
        let mut effects = Vec::new();
        for i in 0..number(call.get(&list, "length")?) as usize {
            if let Value::Js(effect) = call.get(&list, &i.to_string())? {
                effects.push(exported(call, &effect)?);
            }
        }
        if !effects.is_empty() {
            props.insert("effects".into(), Json::Array(effects));
        }
    }
    let data = call.get(item, "data")?;
    let globals = crate::dialog::globals(call)?;
    let data = crate::dialog::to_json(call, &globals, &data)?;
    if data.as_object().is_some_and(|data| !data.is_empty()) {
        props.insert("data".into(), data);
    }
    Ok(props)
}

/// Applies a path or compound path's Paper.js JSON to `node`, where it differs from `before`, the
/// JSON the item was read with.
pub fn apply(node: &mut Node, json: &Json, before: &Json) -> Result<(), Error> {
    let props = json.get(1).and_then(Json::as_object).ok_or_else(|| Error::Script("not an item's JSON".into()))?;
    let before_props = before.get(1).cloned().unwrap_or(Json::Null);
    let path = path_data(json, node.path_data())?;
    // A live shape whose geometry a script changed is a plain path, as after any path edit. The
    // points it didn't move stay exactly as they were:
    match &mut node.kind {
        NodeKind::Path { path: p, live, .. } if !is_same_path(p, &path) => {
            *p = changed_path(Some(p), path);
            *live = None;
        }
        NodeKind::Compound { children, .. } => write_compound(children, path),
        _ => {}
    }
    let fill_rule =
        |props: &Json| if props.get("fillRule").and_then(Json::as_str) == Some("evenodd") { FillRule::EvenOdd } else { FillRule::NonZero };
    if fill_rule(&json[1]) != fill_rule(&before_props)
        && let NodeKind::Path { rule, .. } | NodeKind::Compound { rule, .. } = &mut node.kind
    {
        *rule = fill_rule(&json[1]);
    }
    let mut appearance = (*node.appearance).clone();
    apply_style(&mut appearance, props, &before_props, &|| node.geometric_bounds().unwrap_or(Rect::ZERO));
    node.appearance = appearance.into();
    apply_attributes(node, props, &before_props);
    Ok(())
}

/// Opacity, blend mode, text wrap, effects and data, where they differ from `before`.
fn apply_attributes(node: &mut Node, props: &Map<String, Json>, before: &Json) {
    let changed = |key: &str| props.get(key).filter(|v| Some(*v) != before.get(key));
    if let Some(opacity) = changed("opacity").and_then(Json::as_f64) {
        node.opacity = opacity.clamp(0.0, 1.0) as f32;
    }
    if let Some(mode) = changed("blendMode").and_then(Json::as_str) {
        node.blend = blend_mode(mode);
    }
    // A text wrap that isn't set is left out of the JSON:
    let wrap = props.get("textWrap").unwrap_or(&Json::Null);
    if wrap != before.get("textWrap").unwrap_or(&Json::Null) {
        node.extras_mut().wrap = wrap.as_object().map(|w| TextWrap {
            offset: w.get("offset").and_then(Json::as_f64).filter(|n| n.is_finite()).unwrap_or(6.0),
            invert: w.get("invert").and_then(Json::as_bool).unwrap_or(false),
        });
    }
    // Effects on fills and strokes stay, as Paper.js only has an item's own:
    let list = props.get("effects").unwrap_or(&Json::Null);
    if !is_close(list, before.get("effects").unwrap_or(&Json::Null)) {
        let mut appearance = (*node.appearance).clone();
        let mut list: Vec<_> = list.as_array().into_iter().flatten().filter_map(effects::effect).collect();
        // What a script keeps in its effect stays with that effect, wherever it now is, matched
        // in two passes: first every effect with the same id and the same parameters of its own
        // (the ones the script sets, without the kept ones), then the remaining ones with the
        // one at their place with the same id, so an effect whose parameters changed in place
        // keeps what it drew and can't take what a later effect matches exactly:
        let given = |params: &Json| match params.as_object() {
            Some(map) => Json::Object(map.iter().filter(|(key, _)| !key.starts_with('_')).map(|(k, v)| (k.clone(), v.clone())).collect()),
            None => params.clone(),
        };
        let restore = |effect: &mut vectorcraft_doc::Effect, before: &vectorcraft_doc::Effect| {
            if let (Some(params), Some(kept)) = (effect.params.as_object_mut(), before.params.as_object()) {
                params.extend(kept.iter().filter(|(key, _)| key.starts_with('_')).map(|(k, v)| (k.clone(), v.clone())));
            }
        };
        let mut previous: Vec<Option<&vectorcraft_doc::Effect>> = appearance.effects.iter().map(Some).collect();
        let mut matched = vec![false; list.len()];
        for (index, effect) in list.iter_mut().enumerate() {
            if let Some(at) = previous
                .iter()
                .position(|before| before.is_some_and(|before| before.id == effect.id && is_close(&given(&before.params), &given(&effect.params))))
                && let Some(before) = previous[at].take()
            {
                restore(effect, before);
                matched[index] = true;
            }
        }
        for (index, effect) in list.iter_mut().enumerate() {
            if !matched[index]
                && let Some(before) = previous.get(index).and_then(|before| *before).filter(|before| before.id == effect.id)
            {
                restore(effect, before);
            }
        }
        appearance.effects = list;
        node.appearance = appearance.into();
    }
    // The keys of `data` a script changed, each value as JSON; the others stay as they were:
    let empty = Map::new();
    let data = props.get("data").and_then(Json::as_object).unwrap_or(&empty);
    let was = before.get("data").and_then(Json::as_object).unwrap_or(&empty);
    if data != was {
        node.edit_attrs(|attrs| {
            attrs.data.retain(|(key, _)| data.contains_key(key));
            for (key, value) in data.iter().filter(|(key, value)| was.get(*key) != Some(*value)) {
                match attrs.data.iter_mut().find(|(k, _)| k == key) {
                    Some(entry) => entry.1 = value.to_string(),
                    None => attrs.data.push((key.clone(), value.to_string())),
                }
            }
        });
    }
}

/// The top fill and stroke and their order, where they differ from `before`. Paper.js doesn't draw
/// those of a clip mask, and VectorCraft does: so a script gives a mask none, and one the document
/// paints keeps its own. `bounds` are those of the object as the script left it.
fn apply_style(appearance: &mut Appearance, props: &Map<String, Json>, before: &Json, bounds: &dyn Fn() -> Rect) {
    let changed = |key: &str| {
        let now = props.get(key).unwrap_or(&Json::Null);
        (now != before.get(key).unwrap_or(&Json::Null)).then_some(now)
    };
    let is_mask = |clip_mask: Option<&Json>| clip_mask.and_then(Json::as_bool) == Some(true);
    let color = |key: &str| {
        let is_painted = is_mask(before.get("clipMask")) && before.get(key).is_some();
        props.get(key).filter(|_| is_painted || !is_mask(props.get("clipMask")))
    };
    // A colour's alpha is its layer's opacity, as the host gives it (`host::layer_color`):
    let alpha = |key: &str| color(key).filter(|color| Some(*color) != before.get(key)).and_then(alpha);
    if let Some(fill) = changed_paint(color("fillColor"), before.get("fillColor")) {
        let kept = kept_paint(fill, appearance.fill().map(|f| &f.paint), before.get("fillColor"), Some(bounds));
        appearance.set_fill(kept);
    }
    if let Some(alpha) = alpha("fillColor")
        && let Some(fill) = appearance.fill_mut()
    {
        fill.opacity = alpha;
    }
    if let Some(stroke) = changed_paint(color("strokeColor"), before.get("strokeColor")) {
        let was = appearance.stroke();
        let bounds = || was.map_or_else(bounds, |stroke| stroke.paint_bounds(bounds()));
        let kept = kept_paint(stroke, was.map(|s| &s.paint), before.get("strokeColor"), Some(&bounds));
        appearance.set_stroke(kept);
    }
    if let Some(alpha) = alpha("strokeColor")
        && let Some(stroke) = appearance.stroke_mut()
    {
        stroke.opacity = alpha;
    }
    if let Some(order) = changed("paintOrder") {
        appearance.set_stroke_first(order.as_str() == Some("stroke"));
    }
    let Some(stroke) = appearance.stroke_mut() else {
        return;
    };
    if let Some(width) = changed("strokeWidth").and_then(Json::as_f64) {
        stroke.width = width.max(0.0);
    }
    if let Some(cap) = changed("strokeCap").and_then(Json::as_str) {
        stroke.cap = match cap {
            "round" => LineCap::Round,
            "square" => LineCap::Square,
            _ => LineCap::Butt,
        };
    }
    if let Some(join) = changed("strokeJoin").and_then(Json::as_str) {
        stroke.join = match join {
            "round" => LineJoin::Round,
            "bevel" => LineJoin::Bevel,
            _ => LineJoin::Miter,
        };
    }
    if let Some(limit) = changed("miterLimit").and_then(Json::as_f64) {
        stroke.miter_limit = limit.max(1.0);
    }
    if let Some(align) = changed("strokeAlignment").and_then(Json::as_str) {
        stroke.align = match align {
            "inside" => StrokeAlign::Inside,
            "outside" => StrokeAlign::Outside,
            _ => StrokeAlign::Center,
        };
    }
    if changed("dashArray").is_some() || changed("dashOffset").is_some() || changed("dashAlignment").is_some() {
        let pattern: Vec<f64> = props
            .get("dashArray")
            .and_then(Json::as_array)
            .into_iter()
            .flatten()
            .filter_map(Json::as_f64)
            .filter(|n| n.is_finite())
            .map(|n| n.max(0.0))
            .collect();
        let offset = props.get("dashOffset").and_then(Json::as_f64).filter(|n| n.is_finite()).unwrap_or(0.0);
        let align_corners = props.get("dashAlignment").and_then(Json::as_str) == Some("corners");
        stroke.dash = (!pattern.is_empty()).then_some(Dash { pattern, offset, align_corners });
    }
}

/// The paint of a Paper.js colour `now`, when it isn't the one of `before`, the colour it was read
/// as, beyond the precision of Paper.js's JSON: what Paper.js can't show stays while it's unchanged.
/// A colour without a VectorCraft form changes nothing.
pub(crate) fn changed_paint(now: Option<&Json>, before: Option<&Json>) -> Option<Paint> {
    let read = |json: Option<&Json>| json.map_or(Some(Paint::None), paint);
    let now = read(now)?;
    let json = |paint: &Paint| serde_json::to_value(paint).unwrap_or_default();
    (!read(before).is_some_and(|before| is_close(&json(&now), &json(&before)))).then_some(now)
}

/// `now` with what Paper.js can't show kept from `was`: a gradient's stop midpoints, and the swatch
/// links, tints and process inks of stops whose colour and opacity didn't change. The gradient's own
/// swatch link stays only while the stops stay as they are. Stops are kept only where the script left
/// them at the same offset, and those of a gradient with more or fewer stops are all new. A gradient
/// that fitted its object still does while it's placed as in `before`, the colour the script was
/// given for `was`, and freeform points stay placed on each drawing while they are where an object
/// of `bounds` gets them.
pub(crate) fn kept_paint(now: Paint, was: Option<&Paint>, before: Option<&Json>, bounds: Option<&dyn Fn() -> Rect>) -> Paint {
    match (now, was) {
        (Paint::Gradient(mut new), Some(Paint::Gradient(old))) => {
            if new.gradient.kind != old.gradient.kind {
                return Paint::Gradient(new);
            }
            if let Some(freeform) = &mut new.freeform {
                let is_recolored = keep_point_colors(freeform, old, before);
                let swatch = old.swatch.clone().filter(|_| !is_recolored);
                let mut kept = GradientPaint { swatch, geom: None, ..(**old).clone() };
                kept.set_freeform(std::mem::take(freeform));
                // Points placed on each drawing stay so where they are what the object now gets:
                let json = |freeform: &Freeform| json!(freeform.points);
                if !is_recolored
                    && !old.has_freeform_points()
                    && let (Some(bounds), Some(freeform)) = (bounds, &kept.freeform)
                    && is_close(&json(freeform), &json(&old.freeform_on(bounds())))
                {
                    return Paint::Gradient(old.clone());
                }
                return Paint::Gradient(Box::new(kept));
            }
            let json = |geom: &Option<GradientGeom>| serde_json::to_value(geom).unwrap_or_default();
            if old.geom.is_none()
                && new.geom.is_some()
                && let Some(Paint::Gradient(given)) = before.and_then(paint)
                && is_close(&json(&new.geom), &json(&given.geom))
            {
                new.geom = None;
                new.angle = old.angle;
            }
            if new.gradient.stops.len() != old.gradient.stops.len() {
                return Paint::Gradient(new);
            }
            let same = |a: f32, b: f32| (a - b).abs() <= 1e-3;
            let same_color =
                |a: &Color, b: &Color| is_close(&serde_json::to_value(a).unwrap_or_default(), &serde_json::to_value(b).unwrap_or_default());
            let mut stops_changed = false;
            for (stop, was) in new.gradient.stops.iter_mut().zip(&old.gradient.stops) {
                if !same(stop.offset, was.offset) {
                    stops_changed = true;
                    continue;
                }
                stop.midpoint = was.midpoint;
                if same_color(&stop.color, &was.color) && same(stop.opacity, was.opacity) {
                    stop.swatch.clone_from(&was.swatch);
                    stop.tint = was.tint;
                    stop.plates = was.plates;
                } else {
                    stops_changed = true;
                }
            }
            if stops_changed {
                new.swatch = None;
            } else {
                new.swatch.clone_from(&old.swatch);
            }
            Paint::Gradient(new)
        }
        (paint, _) => paint,
    }
}

/// The subpaths of `path` over the paths of a compound path, `children`, as many to each as it
/// has, so they keep their ids and the anchors that didn't change; where there are more or fewer
/// than they hold, all of them go to the first.
fn write_compound(children: &mut Vec<Arc<Node>>, path: PathData) {
    let counts: Vec<usize> = children.iter().map(|c| c.path_data().map_or(0, |p| p.subpaths.len())).collect();
    let mut subpaths = path.subpaths.into_iter();
    if counts.iter().sum::<usize>() == subpaths.len() {
        for (child, count) in children.iter_mut().zip(counts) {
            let now = PathData::new(subpaths.by_ref().take(count).collect());
            if let NodeKind::Path { path, live, .. } = &mut Arc::make_mut(child).kind
                && !is_same_path(path, &now)
            {
                *path = changed_path(Some(path), now);
                *live = None;
            }
        }
    } else if let Some(first) = children.first_mut() {
        if let NodeKind::Path { path, live, .. } = &mut Arc::make_mut(first).kind {
            *path = PathData::new(subpaths.collect());
            *live = None;
        }
        children.truncate(1);
    }
}

/// Are `a` and `b` the same geometry, but for the precision of floats that went through JSON?
fn is_same_path(a: &PathData, b: &PathData) -> bool {
    a.subpaths.len() == b.subpaths.len()
        && a.subpaths.iter().zip(&b.subpaths).all(|(a, b)| {
            a.closed == b.closed && a.anchors.len() == b.anchors.len() && a.anchors.iter().zip(&b.anchors).all(|(a, b)| is_same_anchor(a, b))
        })
}

fn is_same_anchor(a: &Anchor, b: &Anchor) -> bool {
    let is_close = |a: Point, b: Point| (a.x - b.x).abs().max((a.y - b.y).abs()) <= 1e-9 * a.x.abs().max(a.y.abs()).max(1.0);
    is_close(a.p, b.p) && is_close(a.h_in, b.h_in) && is_close(a.h_out, b.h_out)
}

/// `path` as a script left it, written over `before`, the path it read: `before` where it's the
/// same, and its anchors where a subpath has as many and an anchor is the same.
pub(crate) fn changed_path(before: Option<&PathData>, mut path: PathData) -> PathData {
    let Some(before) = before else {
        return path;
    };
    if is_same_path(before, &path) {
        return before.clone();
    }
    for (subpath, old) in path.subpaths.iter_mut().zip(&before.subpaths) {
        if subpath.anchors.len() == old.anchors.len() {
            for (anchor, old) in subpath.anchors.iter_mut().zip(&old.anchors) {
                if is_same_anchor(anchor, old) {
                    *anchor = *old;
                }
            }
        }
    }
    path
}

/// Are `a` and `b` the same transform, but for the precision of floats that went through JSON?
pub(crate) fn is_same_affine(a: &Affine, b: &Affine) -> bool {
    a.as_coeffs().iter().zip(b.as_coeffs()).all(|(a, b)| (a - b).abs() <= 1e-9 * a.abs().max(1.0))
}

/// Gives the points of a script's `now` the colors they have in `old`, such as CMYK ones, where
/// they still show the color the script was given for them, and `now` the way `old` is drawn. A
/// point is that of its index in `old`, or else, as a script may add and remove some, the first one
/// of its color. Says whether the colors changed.
fn keep_point_colors(now: &mut Freeform, old: &GradientPaint, before: Option<&Json>) -> bool {
    // Points that are placed on each drawing are colored along the gradient's stops:
    let was = old.freeform.clone().filter(|freeform| !freeform.points.is_empty()).or_else(|| match before.and_then(paint) {
        Some(Paint::Gradient(given)) => given.freeform.map(|mut given| {
            given.recolor(&old.gradient);
            given
        }),
        _ => None,
    });
    now.mode = old.freeform.as_ref().map_or_else(Default::default, |freeform| freeform.mode);
    let was = was.map(|freeform| freeform.points).unwrap_or_default();
    let mut is_recolored = now.points.len() != was.len();
    for (i, point) in now.points.iter_mut().enumerate() {
        let is_shown = |was: &&FreeformPoint| {
            let shown = color(&crate::host::solid(was.color, was.opacity)).map(|(color, opacity)| json!([color, opacity]));
            shown.is_some_and(|shown| is_close(&shown, &json!([point.color, point.opacity])))
        };
        match was.get(i).filter(is_shown).or_else(|| was.iter().find(is_shown)) {
            Some(was) => (point.color, point.opacity) = (was.color, was.opacity),
            None => is_recolored = true,
        }
    }
    is_recolored
}

/// Are `a` and `b` the same, but for numbers within the precision of Paper.js's JSON?
fn is_close(a: &Json, b: &Json) -> bool {
    match (a, b) {
        (Json::Number(x), Json::Number(y)) => x.as_f64().zip(y.as_f64()).is_some_and(|(x, y)| (x - y).abs() <= 1e-4 * x.abs().max(1.0)),
        (Json::Array(x), Json::Array(y)) => x.len() == y.len() && x.iter().zip(y).all(|(x, y)| is_close(x, y)),
        (Json::Object(x), Json::Object(y)) => x.len() == y.len() && x.iter().all(|(key, x)| y.get(key).is_some_and(|y| is_close(x, y))),
        _ => a == b,
    }
}

/// The symbol and transform of a `SymbolItem`'s properties: its `definition`, `['@symbol/<name>']`,
/// and its `matrix`. None for a definition without a key, which isn't the document's.
fn instance(props: &Map<String, Json>) -> Option<(String, Affine)> {
    let symbol = match props.get("definition").and_then(Json::as_array).map(Vec::as_slice) {
        Some([Json::String(key)]) => key.strip_prefix("@symbol/")?.to_owned(),
        _ => return None,
    };
    Some((symbol, props.get("matrix").map_or(Some(Affine::IDENTITY), matrix)?))
}

/// A Paper.js matrix, `[a, b, c, d, tx, ty]`, also with its class in front.
fn matrix(json: &Json) -> Option<Affine> {
    let m: Vec<f64> = classless(json.as_array()?, "Matrix").iter().filter_map(Json::as_f64).filter(|n| n.is_finite()).collect();
    Some(Affine::new(m.try_into().ok()?))
}

/// A Paper.js colour as a paint: a solid colour, a gradient (see [`gradient`] and [`freeform`]), a
/// pattern (see [`pattern`]) or none. None when it has no VectorCraft form.
fn paint(json: &Json) -> Option<Paint> {
    match color_list(json) {
        Some(("gradient", _)) => gradient(json).map(|gradient| Paint::Gradient(Box::new(gradient))),
        Some(("freeform", components)) => freeform(components),
        Some(("pattern", components)) => pattern(components),
        _ => Some(color(json).map_or(Paint::None, |(color, _)| Paint::solid(color))),
    }
}

/// The components of a Paper.js freeform gradient, `[[{ point, color, spread }, …], lines?]`, as a
/// paint: none without points, as Paper.js then draws nothing. None for a broken point.
fn freeform(components: &[Json]) -> Option<Paint> {
    let list = |json: Option<&Json>| json.and_then(Json::as_array).cloned().unwrap_or_default();
    let points: Vec<FreeformPoint> = list(components.first())
        .iter()
        .map(|entry| {
            let (color, opacity) = color(entry.get("color")?)?;
            let spread = entry.get("spread").and_then(Json::as_f64).unwrap_or(0.0).clamp(0.0, 1.0) as f32;
            Some(FreeformPoint { opacity, spread, ..FreeformPoint::new(point(entry.get("point")?)?, color) })
        })
        .collect::<Option<_>>()?;
    if points.is_empty() {
        return Some(Paint::None);
    }
    let index = |json: &Json| json.as_u64().and_then(|i| usize::try_from(i).ok()).filter(|i| *i < points.len());
    // Paper.js doesn't draw lines through points that aren't there:
    let lines = list(components.get(1)).iter().filter_map(|line| line.as_array()?.iter().map(index).collect()).collect();
    let mut paint = GradientPaint {
        gradient: Gradient::new(GradientKind::Freeform, Vec::new()),
        geom: None,
        angle: 0.0,
        swatch: None,
        freeform: None,
        contour: None,
    };
    paint.set_freeform(Freeform { points, lines, ..Default::default() });
    Some(Paint::Gradient(Box::new(paint)))
}

/// A Paper.js point, `[x, y]`, also with its class in front.
fn point(json: &Json) -> Option<Point> {
    match classless(json.as_array()?, "Point") {
        [x, y] => Some(Point::new(x.as_f64().filter(|n| n.is_finite())?, y.as_f64().filter(|n| n.is_finite())?)),
        _ => None,
    }
}

/// The components of a Paper.js pattern colour, `[['@pattern/<name>'], matrix?]`, as a pattern
/// paint. None for a definition without a key, which isn't the document's.
fn pattern(components: &[Json]) -> Option<Paint> {
    let name = match components.first().and_then(Json::as_array).map(Vec::as_slice) {
        Some([Json::String(key)]) => key.strip_prefix("@pattern/")?.to_owned(),
        _ => return None,
    };
    let xf = components.get(1).map_or(Some(Affine::IDENTITY), matrix)?;
    Some(Paint::Pattern { pattern: name, xf })
}

/// A Paper.js gradient colour as a gradient: `['gradient', ['Gradient', stops, radial], origin,
/// destination, highlight, aspect]` placed where it is, and `['gradient', gradient, angle?]` fitted
/// to its object. Stops are `[color, offset]`, spread evenly where they have no offset.
fn gradient(json: &Json) -> Option<GradientPaint> {
    let (_, list) = color_list(json)?;
    let [gradient, points @ ..] = list else {
        return None;
    };
    let gradient = classless(gradient.as_array()?, "Gradient");
    let stops = gradient.first().and_then(Json::as_array).map(Vec::as_slice).unwrap_or_default();
    let last = stops.len().saturating_sub(1).max(1) as f64;
    let stops = stops
        .iter()
        .enumerate()
        .filter_map(|(i, stop)| {
            let stop = classless(stop.as_array()?, "GradientStop");
            let (color, opacity) = color(stop.first()?)?;
            let offset = stop.get(1).and_then(Json::as_f64).filter(|n| n.is_finite()).unwrap_or(i as f64 / last);
            Some(GradientStop { opacity, ..GradientStop::new(offset.clamp(0.0, 1.0) as f32, color) })
        })
        .collect();
    let point = |i: usize| point(points.get(i)?);
    let aspect = points.get(3).and_then(Json::as_f64).filter(|a| a.is_finite() && *a > 0.0).unwrap_or(1.0);
    let geom = match points.get(1) {
        None | Some(Json::Null) => None,
        _ => Some(GradientGeom { start: point(0)?, end: point(1)?, aspect, focal: point(2) }),
    };
    // Paper.js's angles are clockwise, and VectorCraft's counterclockwise:
    let angle = geom.map_or_else(|| 0.0 - points.first().and_then(Json::as_f64).unwrap_or(0.0), |geom| geom.angle_deg());
    let kind = if gradient.get(1).and_then(Json::as_bool) == Some(true) { GradientKind::Radial } else { GradientKind::Linear };
    Some(GradientPaint { gradient: Gradient::new(kind, stops), geom, angle, swatch: None, freeform: None, contour: None })
}

/// A Paper.js solid colour and its alpha: `[r, g, b, alpha?]` or `['gray', g, alpha?]`,
/// `['rgb', …]`, `['hsb', …]`, `['hsl', …]`.
pub(crate) fn color(json: &Json) -> Option<(Color, f32)> {
    let (kind, values) = color_list(json)?;
    let v = |i: usize| values.get(i).and_then(Json::as_f64).unwrap_or(0.0).clamp(0.0, 1.0) as f32;
    let alpha = |i: usize| values.get(i).map_or(1.0, |_| v(i));
    match kind {
        "rgb" => Some((Color::rgb(v(0), v(1), v(2)), alpha(3))),
        "gray" => Some((Color::Gray { k: 1.0 - v(0) }, alpha(1))),
        "hsb" | "hsl" => {
            let hue = values.first().and_then(Json::as_f64).unwrap_or(0.0).rem_euclid(360.0) as f32;
            let [r, g, b] = if kind == "hsb" { hsb_to_rgb(hue, v(1), v(2)) } else { hsl_to_rgb(hue, v(1), v(2)) };
            Some((Color::rgb(r, g, b), alpha(3)))
        }
        _ => None,
    }
}

/// The alpha of a Paper.js colour of any type, 1 where it has none. None for no colour.
fn alpha(json: &Json) -> Option<f32> {
    let component = |values: &[Json], i: usize| values.get(i).and_then(Json::as_f64).map_or(1.0, |alpha| alpha.clamp(0.0, 1.0) as f32);
    match color_list(json)? {
        ("gradient", values) => Some(component(values, 5)),
        ("freeform" | "pattern", values) => Some(component(values, 2)),
        _ => color(json).map(|(_, alpha)| alpha),
    }
}

/// A Paper.js colour's type and components, also with its class in front, `['Color', …]`, as text
/// runs write them. Without a type, it's RGB.
fn color_list(json: &Json) -> Option<(&str, &[Json])> {
    let list = classless(json.as_array()?, "Color");
    Some(match list.split_first() {
        Some((Json::String(kind), values)) => (kind.as_str(), values),
        _ => ("rgb", list),
    })
}

/// `list` without `class` in front.
fn classless<'a>(list: &'a [Json], class: &str) -> &'a [Json] {
    match list.split_first() {
        Some((Json::String(name), rest)) if name == class => rest,
        _ => list,
    }
}

fn hsb_to_rgb(h: f32, s: f32, b: f32) -> [f32; 3] {
    let f = |n: f32| {
        let k = (n + h / 60.0) % 6.0;
        b - b * s * k.min(4.0 - k).clamp(0.0, 1.0)
    };
    [f(5.0), f(3.0), f(1.0)]
}

fn hsl_to_rgb(h: f32, s: f32, l: f32) -> [f32; 3] {
    let a = s * l.min(1.0 - l);
    let f = |n: f32| {
        let k = (n + h / 30.0) % 12.0;
        l - a * (k - 3.0).min(9.0 - k).clamp(-1.0, 1.0)
    };
    [f(0.0), f(8.0), f(4.0)]
}

fn blend_mode(mode: &str) -> BlendMode {
    BlendMode::ALL.into_iter().find(|m| m.label().eq_ignore_ascii_case(&mode.replace('-', " "))).unwrap_or(BlendMode::Normal)
}

/// The geometry of a path or compound path's JSON. Anchors keep the kind they had in `before`
/// where the subpath has as many as before; new ones are smooth where their handles line up.
pub(crate) fn path_data(json: &Json, before: Option<&PathData>) -> Result<PathData, Error> {
    let props = json.get(1).and_then(Json::as_object).ok_or_else(|| Error::Script("not an item's JSON".into()))?;
    let subpaths: Vec<&Map<String, Json>> = match json.get(0).and_then(Json::as_str) {
        Some("CompoundPath") => props
            .get("children")
            .and_then(Json::as_array)
            .map(|children| children.iter().filter_map(|c| c.get(1).and_then(Json::as_object)).collect())
            .unwrap_or_default(),
        _ => vec![props],
    };
    let subpaths = subpaths
        .into_iter()
        .enumerate()
        .map(|(i, props)| {
            let kinds = before.and_then(|b| b.subpaths.get(i)).map(|s| s.anchors.iter().map(|a| a.kind).collect::<Vec<_>>());
            let segments = props.get("segments").and_then(Json::as_array).map(Vec::as_slice).unwrap_or_default();
            let anchors: Vec<Anchor> = segments
                .iter()
                .enumerate()
                .map(|(j, s)| {
                    let kind = kinds.as_ref().filter(|k| k.len() == segments.len()).and_then(|k| k.get(j).copied());
                    anchor(s, kind)
                })
                .collect();
            SubPath::new(anchors, props.get("closed").and_then(Json::as_bool).unwrap_or(false))
        })
        .collect();
    Ok(PathData::new(subpaths))
}

/// A segment, `[x, y]` or `[[x, y], handleIn, handleOut, selection?]` with relative handles.
fn anchor(segment: &Json, kind: Option<AnchorKind>) -> Anchor {
    let point = |v: Option<&Json>| {
        let v = v.and_then(Json::as_array);
        let c = |i: usize| v.and_then(|v| v.get(i)).and_then(Json::as_f64).filter(|n| n.is_finite()).unwrap_or(0.0);
        Point::new(c(0), c(1))
    };
    let (p, h_in, h_out) = match segment.get(0) {
        Some(Json::Array(_)) => {
            let p = point(segment.get(0));
            let (i, o) = (point(segment.get(1)), point(segment.get(2)));
            (p, Point::new(p.x + i.x, p.y + i.y), Point::new(p.x + o.x, p.y + o.y))
        }
        _ => {
            let p = point(Some(segment));
            (p, p, p)
        }
    };
    let kind = kind.unwrap_or_else(|| {
        let (a, b) = (h_in - p, h_out - p);
        let lined_up = a.hypot() > 0.0 && b.hypot() > 0.0 && (a.x * b.y - a.y * b.x).abs() <= 1e-9 * a.hypot() * b.hypot() && a.dot(b) < 0.0;
        if lined_up { AnchorKind::Smooth } else { AnchorKind::Corner }
    });
    Anchor { p, h_in, h_out, kind }
}

/// The live shape of a Paper.js `Shape`'s properties: a circle or ellipse, or a rectangle whose
/// corners are circular. Paper.js centres it on its matrix's origin.
fn live_shape(props: &Map<String, Json>) -> Option<LiveShape> {
    let pair = |json: Option<&Json>| match json {
        Some(Json::Array(v)) => Some((v.first()?.as_f64()?, v.get(1)?.as_f64()?)),
        Some(n) => n.as_f64().map(|n| (n, n)),
        None => Some((0.0, 0.0)),
    };
    let (w, h) = pair(props.get("size")).filter(|(w, h)| w.is_finite() && h.is_finite())?;
    let centred = Affine::translate((-w / 2.0, -h / 2.0));
    let mut live = match props.get("type").and_then(Json::as_str)? {
        "circle" | "ellipse" => LiveShape::Ellipse { w, h, pie: (0.0, 360.0), xf: centred, anchors: 4 },
        "rectangle" => match pair(props.get("radius"))? {
            (rx, ry) if rx == ry && rx.is_finite() => {
                LiveShape::Rectangle { w, h, radii: [rx.max(0.0); 4], kinds: Default::default(), radii_relative: false, xf: centred }
            }
            _ => return None,
        },
        _ => return None,
    };
    // Paper.js leaves out the matrix where it's the identity:
    live.transform(props.get("matrix").map_or(Some(Affine::IDENTITY), matrix)?);
    Some(live)
}

/// A new node from a Paper.js item's JSON: layers, groups, paths and compound paths.
pub fn new_node(json: &Json) -> Result<Node, Error> {
    let class = json.get(0).and_then(Json::as_str).unwrap_or_default();
    let props = json.get(1).and_then(Json::as_object).ok_or_else(|| Error::Script("not an item's JSON".into()))?;
    let children = || -> Result<Vec<Arc<Node>>, Error> {
        props.get("children").and_then(Json::as_array).into_iter().flatten().map(|c| new_node(c).map(Arc::new)).collect()
    };
    let id = NodeId(0);
    let mut node = match class {
        "Path" | "CompoundPath" => {
            let mut node = Node::path(id, path_data(json, None)?, Appearance::basic(Paint::None, Paint::None, 1.0));
            apply(&mut node, json, &Json::Null)?;
            node
        }
        "Shape" => {
            let live = live_shape(props).ok_or_else(|| Error::Script("no live shape is this shape".into()))?;
            let mut node = Node::path(id, live.to_path(), Appearance::basic(Paint::None, Paint::None, 1.0));
            if let NodeKind::Path { live: shape, .. } = &mut node.kind {
                *shape = Some(Box::new(live));
            }
            let mut appearance = (*node.appearance).clone();
            apply_style(&mut appearance, props, &Json::Null, &|| node.geometric_bounds().unwrap_or(Rect::ZERO));
            node.appearance = appearance.into();
            node
        }
        "PointText" | "AreaText" | "PathText" => {
            let (mut t, first) = text::text_object(json, None, None)?;
            let mut appearance = Appearance::default();
            text::fold(&mut t, &first, false, &mut appearance);
            let mut node = Node::new(id, NodeKind::Text(Box::new(t)));
            node.appearance = appearance.into();
            node
        }
        "SymbolItem" => {
            let (symbol, xf) = instance(props).ok_or_else(|| Error::Script("a symbol item's definition isn't the document's".into()))?;
            Node::new(id, NodeKind::SymbolInstance { symbol, xf })
        }
        "Group" => Node::group(id, children()?),
        "Layer" => {
            let mut node = Node::layer(id, props.get("name").and_then(Json::as_str).unwrap_or("Layer"), LayerColor::Preset(0));
            if let Some(children_list) = node.children_mut() {
                *children_list = children()?;
            }
            node
        }
        _ => return Err(Error::Script("VectorCraft documents don't hold these yet".into())),
    };
    apply_attributes(&mut node, props, &Json::Null);
    node.name = props.get("name").and_then(Json::as_str).map(str::to_owned).or(node.name);
    node.visible = props.get("visible").and_then(Json::as_bool).unwrap_or(true);
    node.locked = props.get("locked").and_then(Json::as_bool).unwrap_or(false);
    match &mut node.kind {
        NodeKind::Path { clipping, guide, .. } => {
            *clipping = props.get("clipMask").and_then(Json::as_bool).unwrap_or(false);
            *guide = props.get("guide").and_then(Json::as_bool).unwrap_or(false);
        }
        NodeKind::Group { clip, .. } | NodeKind::Layer { clip, .. } => *clip = is_clipped(props),
        _ => {}
    }
    Ok(node)
}

/// Whether a group's or layer's JSON clips: Paper.js leaves `clipped` out, and marks whichever
/// child it clips by with `clipMask`, wherever that child sits.
fn is_clipped(props: &Map<String, Json>) -> bool {
    props
        .get("children")
        .and_then(Json::as_array)
        .into_iter()
        .flatten()
        .any(|child| child.get(1).and_then(|p| p.get("clipMask")).and_then(Json::as_bool) == Some(true))
}
