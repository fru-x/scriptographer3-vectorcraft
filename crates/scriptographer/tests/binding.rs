#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

//! Scripts on a real document: Paper.js reads it through its host interface, and what a script
//! changes goes back through `document.patch` as one undo step.

use std::sync::Arc;

use craft_geom::{Affine, FillRule, Point, Rect};
use serde_json::{Value, json};
use vectorcraft_color::{Color, Freeform, FreeformMode, FreeformPoint, Gradient, GradientGeom, GradientKind, GradientPaint, GradientStop, Paint};
use vectorcraft_doc::pattern::TileType;
use vectorcraft_doc::{AppearanceItem, FillLayer, ImageBlob, ImageObject, LinkInfo, LiveShape, Node, NodeId, NodeKind, StrokeAlign};
use vectorcraft_engine::Session;
use vectorcraft_scriptographer::overlay::{Overlay, View};
use vectorcraft_scriptographer::{DocumentFile, Documents, Effects, Engine, OpenDocument, Runtime, Scope};

/// Sends `params` as `document.patch` of the active document as it is now, as the app does.
fn apply_patch(s: &mut Session, params: &Value) -> vectorcraft_engine::Result<Value> {
    let params = vectorcraft_engine::cmd::patch::based(s.active().unwrap(), params.clone());
    s.execute("document.patch", &params)
}

/// A session with one layer holding two rectangles, a (bottom) and b.
fn document() -> (Session, NodeId, NodeId) {
    let mut s = Session::new();
    s.execute("file.new", &json!({"width": 400, "height": 300})).unwrap();
    let mut rectangle =
        |x| NodeId(s.execute("shape.rectangle", &json!({"x": x, "y": 10, "width": 30, "height": 20})).unwrap()["id"].as_u64().unwrap());
    let (a, b) = (rectangle(10), rectangle(50));
    (s, a, b)
}

/// The paints of `node`'s fill layers, in the order they are painted.
fn fills(node: &Node) -> Vec<Paint> {
    node.appearance.items.iter().filter_map(|i| if let AppearanceItem::Fill(f) = i { Some(f.paint.clone()) } else { None }).collect()
}

/// Puts `extra` under `id`'s own fill in the active document and returns that fill: the extra
/// fill under its own, which Paper.js never shows a script.
fn extra_fill_under(s: &mut Session, id: NodeId, extra: Paint) -> Paint {
    let mut rect = node(s, id);
    let top = rect.appearance.fill_paint();
    let mut appearance = (*rect.appearance).clone();
    appearance.items.insert(0, AppearanceItem::Fill(FillLayer::new(extra)));
    rect.appearance = appearance.into();
    apply_patch(s, &json!({ "replace": [rect] })).unwrap();
    top
}

/// Binds the session's document `uid` in `runtime`, as the app does for each open document.
fn bind<E: Engine>(runtime: &mut Runtime<E>, scope: &Scope<E::Handle>, s: &Session, uid: u64) {
    let st = s.documents().iter().find(|d| d.uid == uid).unwrap();
    runtime.bind(scope, uid, st.doc.clone(), st.selection.clone()).unwrap();
}

/// Applies every patch `runtime` took, each to its document, as the app does.
fn apply_patches<E: Engine>(runtime: &mut Runtime<E>, s: &mut Session) {
    for patch in runtime.take_patches().unwrap() {
        let index = s.documents().iter().position(|d| d.uid == patch.uid).unwrap();
        s.set_active(index);
        apply_patch(s, &patch.params).unwrap();
    }
}

/// The session's open documents, as the app sends them with each run.
fn open_documents(s: &Session) -> Vec<OpenDocument> {
    s.documents()
        .iter()
        .map(|st| OpenDocument {
            uid: st.uid,
            doc: st.doc.clone(),
            selection: st.selection.clone(),
            file: DocumentFile { name: st.title(), path: st.path.clone(), modified: st.is_dirty() },
        })
        .collect()
}

/// Catches the runtime up with the session's documents, the active one active, as a run does.
fn catch_up<E: Engine>(s: &Session, runtime: &mut Runtime<E>, scope: &Scope<E::Handle>) {
    let st = s.active().unwrap();
    runtime.set_documents(scope, open_documents(s)).unwrap();
    runtime.bind(scope, st.uid, st.doc.clone(), st.selection.clone()).unwrap();
}

/// Runs `script` on the session's document and applies what it changed, as the app does.
fn run<E: Engine>(s: &mut Session, script: &str) -> Vec<String> {
    run_with_pattern_tiles::<E>(s, script, true)
}

/// Runs `script` as above, with the app's Transform Pattern Tiles preference `transform_pattern_tiles`.
fn run_with_pattern_tiles<E: Engine>(s: &mut Session, script: &str, transform_pattern_tiles: bool) -> Vec<String> {
    let mut runtime = Runtime::<E>::with_documents().unwrap();
    let scope = runtime.create_scope(400.0, 300.0).unwrap();
    runtime.set_transform_pattern_tiles(&scope, transform_pattern_tiles).unwrap();
    catch_up(s, &mut runtime, &scope);
    runtime.execute(&scope, script).unwrap();
    for patch in runtime.take_patches().unwrap() {
        apply_patch(s, &patch.params).unwrap();
    }
    runtime.take_output()
}

fn node(s: &Session, id: NodeId) -> Node {
    s.active().unwrap().doc.node(id).unwrap().clone()
}

fn reads_the_document<E: Engine>() {
    let (mut s, a, b) = document();
    let output = run::<E>(
        &mut s,
        "var layer = project.activeLayer\n\
         console.log(layer.children.length, layer.firstChild.key, layer.lastChild.key)\n\
         console.log(layer.firstChild.className, layer.firstChild.segments.length, layer.firstChild.bounds)",
    );
    assert_eq!(output, [format!("2 {} {}", a.0, b.0), "Path 4 { x: 10, y: 10, width: 30, height: 20 }".to_string()]);
}

/// A regular expression literal is part of the script, not something it imports.
fn runs_scripts_with_regular_expression_literals<E: Engine>() {
    let (mut s, ..) = document();
    let output = run::<E>(&mut s, "console.log('a-x-x'.replace(/x/g, 'y'))");
    assert_eq!(output, ["a-y-y"]);
}

fn writes_changes_back_as_one_undo_step<E: Engine>() {
    let (mut s, a, b) = document();
    let before = s.execute("document.json", &json!({})).unwrap();
    run::<E>(
        &mut s,
        "var layer = project.activeLayer\n\
         layer.firstChild.fillColor = 'red'\n\
         layer.lastChild.position += [100, 0]\n\
         Path.circle({ center: [200, 150], radius: 10, fillColor: 'blue' })",
    );
    let fill = |n: &Node| n.appearance.fill_paint();
    assert_eq!(fill(&node(&s, a)), Paint::solid(Color::rgb(1.0, 0.0, 0.0)));
    assert_eq!(node(&s, b).geometric_bounds().unwrap().x0, 150.0);
    assert!(node(&s, b).live_shape().is_none(), "a moved live rectangle is a plain path, as after any path edit");
    let children = s.active().unwrap().doc.layers[0].children().unwrap().clone();
    assert_eq!(children.len(), 3, "the circle is added on top");
    let circle = children.last().unwrap();
    assert_eq!(fill(circle), Paint::solid(Color::rgb(0.0, 0.0, 1.0)));
    let bounds = circle.geometric_bounds().unwrap();
    assert!((bounds.x0 - 190.0).abs() < 1e-9 && (bounds.y1 - 160.0).abs() < 1e-9, "{bounds:?}");
    // What Paper.js can't show stays: the rectangle a keeps its stroke.
    assert_eq!(node(&s, a).appearance.stroke_paint(), Paint::solid(Color::BLACK));

    s.execute("edit.undo", &json!({})).unwrap();
    assert_eq!(s.execute("document.json", &json!({})).unwrap(), before, "one undo step undoes the script");
}

/// A change of style leaves the geometry as it was, live shape and smooth points too, also where
/// its numbers aren't round; a moved point moves only itself, the others staying exactly where
/// they were.
fn style_changes_keep_the_geometry<E: Engine>() {
    let (mut s, _, _) = document();
    let ellipse = NodeId(
        s.execute("shape.ellipse", &json!({"x": 10.123456789, "y": 20.987654321, "width": 33.333333333, "height": 17.777777777})).unwrap()["id"]
            .as_u64()
            .unwrap(),
    );
    let before = node(&s, ellipse);
    run::<E>(&mut s, "project.activeLayer.lastChild.fillColor = 'red'");
    let after = node(&s, ellipse);
    assert_eq!(after.path_data(), before.path_data(), "the geometry is exactly as it was");
    assert!(after.live_shape().is_some(), "and still a live ellipse");
    run::<E>(&mut s, "project.activeLayer.lastChild.firstSegment.point.x += 1");
    let (moved, kept) = (node(&s, ellipse), before.path_data().unwrap().subpaths[0].anchors.clone());
    let anchors = &moved.path_data().unwrap().subpaths[0].anchors;
    assert_eq!(anchors[0].p.x, kept[0].p.x + 1.0);
    assert_eq!(anchors.to_vec()[1..], kept.to_vec()[1..], "the other points, their handles and kinds are exactly as they were");
}

/// Guides and clipping paths that scripts make, of paths there or new ones, are those of the
/// document.
fn writes_guides_and_clip_masks<E: Engine>() {
    let (mut s, a, b) = document();
    run::<E>(
        &mut s,
        "var layer = project.activeLayer\n\
         layer.firstChild.clipMask = true\n\
         layer.lastChild.guide = true\n\
         new Group({ children: [new Path({ segments: [[0, 0], [50, 0], [50, 50]], closed: true, guide: true }), new Path([[0, 0], [20, 40]])], clipped: true })",
    );
    let is = |node: &Node| match node.kind {
        NodeKind::Path { clipping, guide, .. } => (clipping, guide),
        _ => panic!("not a path"),
    };
    assert_eq!((is(&node(&s, a)), is(&node(&s, b))), ((true, false), (false, true)));
    let group = |s: &Session| s.active().unwrap().doc.layers[0].children().unwrap().last().unwrap().clone();
    let clipped = |group: &Node| matches!(group.kind, NodeKind::Group { clip: true, .. });
    let (new, children) = (group(&s), group(&s).children().unwrap().to_vec());
    assert!(clipped(&new), "the new group clips");
    assert_eq!((is(&children[0]), is(&children[1])), ((true, true), (false, false)));
    run::<E>(&mut s, "project.activeLayer.lastChild.clipped = false");
    let (old, children) = (group(&s), group(&s).children().unwrap().to_vec());
    assert!(!clipped(&old), "nor does the group any longer");
    assert_eq!(is(&children[0]), (false, true));
}

/// Paper.js keeps the fill and stroke of a mask without drawing them, and VectorCraft would draw
/// them: a mask a script makes, of any kind of path, there or new, goes in without them. A mask
/// the document paints keeps its paint.
fn masks_a_script_makes_paint_nothing<E: Engine>() {
    let (mut s, a, _) = document();
    let paints = |s: &Session, id| (node(s, id).appearance.fill_paint(), node(s, id).appearance.stroke_paint());
    let was = paints(&s, a);
    assert!(!was.0.is_none() && !was.1.is_none(), "it starts with both");
    let mut runtime = Runtime::<E>::with_documents().unwrap();
    let scope = runtime.create_scope(400.0, 300.0).unwrap();
    let mut run = |s: &mut Session, code: &str| {
        catch_up(s, &mut runtime, &scope);
        runtime.execute(&scope, code).unwrap();
        for patch in runtime.take_patches().unwrap() {
            apply_patch(s, &patch.params).unwrap();
        }
    };
    run(&mut s, "project.activeLayer.firstChild.clipMask = true");
    assert_eq!(paints(&s, a), (Paint::None, Paint::None), "a mask paints nothing");
    run(&mut s, "project.activeLayer.firstChild.position.x += 5");
    assert_eq!(paints(&s, a), (Paint::None, Paint::None), "nor once it changes");
    let mut painted = node(&s, a);
    let mut appearance = (*painted.appearance).clone();
    appearance.set_fill(was.0.clone());
    painted.appearance = appearance.into();
    apply_patch(&mut s, &json!({ "replace": [painted] })).unwrap();
    run(&mut s, "project.activeLayer.firstChild.position.x += 5");
    assert_eq!(paints(&s, a), (was.0.clone(), Paint::None), "a mask painted in the document keeps its fill");
    run(
        &mut s,
        "var style = { fillColor: 'red', strokeColor: 'blue', clipMask: true }\n\
         new Group([new Path({ segments: [[0, 0], [9, 0], [9, 9]], ...style })])\n\
         new Group([Shape.circle({ center: [50, 50], radius: 9, ...style })])",
    );
    let groups = s.active().unwrap().doc.layers[0].children().unwrap()[2..].to_vec();
    assert_eq!(groups.len(), 2);
    for group in groups {
        let mask = &group.children().unwrap()[0];
        assert!(matches!(mask.kind, NodeKind::Path { clipping: true, .. }));
        assert_eq!((mask.appearance.fill_paint(), mask.appearance.stroke_paint()), (Paint::None, Paint::None), "nor do new ones");
    }
}

/// A group that clips by text, which Paper.js has no mask for, still does once a script changed the
/// group and its children.
fn a_group_clipped_by_text_stays_clipped<E: Engine>() {
    let (mut s, a, _) = document();
    let text = NodeId(s.execute("text.create", &json!({"x": 10, "y": 50, "text": "Mask", "size": 24})).unwrap()["id"].as_u64().unwrap());
    s.edit("clip", |d, _| {
        d.node_mut(text).unwrap().set_clipping_path(true);
        let id = d.alloc_id();
        d.wrap(&[a, text], |mut children| {
            children.reverse();
            Node::new(id, NodeKind::Group { children, clip: true })
        })?;
        Ok(())
    })
    .unwrap();
    let group = |s: &Session| {
        let layer = &s.active().unwrap().doc.layers[0];
        layer.children().unwrap().iter().find(|child| matches!(child.kind, NodeKind::Group { .. })).unwrap().clone()
    };
    assert!(matches!(group(&s).kind, NodeKind::Group { clip: true, .. }));
    run::<E>(
        &mut s,
        "var group = project.activeLayer.children.find(function(item) { return item.className === 'Group' })\n\
         group.name = 'Clipped'\n\
         group.addChild(new Path([[0, 0], [20, 40]]))",
    );
    let group = group(&s);
    assert_eq!((group.name.as_deref(), group.children().unwrap().len()), (Some("Clipped"), 3), "the script's changes arrived");
    assert!(matches!(group.kind, NodeKind::Group { clip: true, .. }), "and it still clips");
}

/// A clip mask on a child that isn't first clips by that child in the document, and the script's
/// layer puts it first too, so a later write of the order doesn't bring the old first child back.
fn clip_mask_on_a_later_child_clips_by_it<E: Engine>() {
    let (mut s, a, b) = document();
    run::<E>(
        &mut s,
        "var mask = new Path({ segments: [[200, 10], [230, 10], [230, 30], [200, 30]], closed: true })\n\
         mask.name = 'Mask'\n\
         mask.clipMask = true",
    );
    let layer = |s: &Session| s.active().unwrap().doc.layers[0].clone();
    let clipping = |n: &Node| match n.kind {
        NodeKind::Path { clipping, .. } => clipping,
        _ => false,
    };
    let children = layer(&s).children().unwrap().to_vec();
    assert!(matches!(layer(&s).kind, NodeKind::Layer { clip: true, .. }), "the layer clips");
    assert_eq!(children.len(), 3);
    assert!(children[0].name.as_deref() == Some("Mask") && clipping(&children[0]), "the mask clips");
    assert_eq!(children.iter().map(|c| c.id).collect::<Vec<_>>(), vec![children[0].id, a, b], "the other two keep their order");
    assert!(!clipping(&children[1]) && !clipping(&children[2]));
    // Only the marked child is a mask: `a` keeps its stroke, which `clipped = true` would clear.
    assert_eq!(node(&s, a).appearance.stroke_paint(), Paint::solid(Color::BLACK), "the first child keeps its style");
    // The next run reads the document back: the script's layer agrees on which child is first.
    let output = run::<E>(&mut s, "console.log('script', project.activeLayer.firstChild.name, project.activeLayer.firstChild.index)");
    assert_eq!(output, ["script Mask 0"]);
    // A later insert rewrites the layer's order: it must not put the old first child back.
    run::<E>(&mut s, "new Path({ segments: [[300, 10], [320, 10], [320, 30]], closed: true })");
    let children = layer(&s).children().unwrap().to_vec();
    assert_eq!(children[0].name.as_deref(), Some("Mask"), "the mask stays first");
    assert_eq!(children[1].id, a);
    assert_eq!(children[2].id, b);
    // Moving the mark to another child moves the clip with it.
    run::<E>(
        &mut s,
        "var layer = project.activeLayer\n\
         layer.children[0].clipMask = false\n\
         layer.children[1].clipMask = true",
    );
    let children = layer(&s).children().unwrap().to_vec();
    assert_eq!(children[0].id, a, "the newly marked child is first");
    assert!(clipping(&children[0]) && !clipping(&children[1]), "the old mask stops clipping");
    assert!(matches!(layer(&s).kind, NodeKind::Layer { clip: true, .. }), "the layer still clips");
    // A group the script makes: its mask, added last, goes first in the document and in the script.
    run::<E>(
        &mut s,
        "var group = new Group({ children: [\n\
             new Path({ segments: [[0, 0], [30, 0], [30, 30], [0, 30]], closed: true, fillColor: 'red' }),\n\
             new Path({ segments: [[10, 10], [40, 10], [40, 40], [10, 40]], closed: true, fillColor: 'blue' })\n\
         ]})\n\
         var mask = new Path({ segments: [[200, 10], [230, 10], [230, 30], [200, 30]], closed: true })\n\
         mask.name = 'Mask'\n\
         mask.clipMask = true\n\
         group.addChild(mask)",
    );
    let group = layer(&s).children().unwrap().last().unwrap().clone();
    let children = group.children().unwrap().to_vec();
    assert!(matches!(group.kind, NodeKind::Group { clip: true, .. }), "the new group clips");
    assert_eq!(children.len(), 3);
    assert!(children[0].name.as_deref() == Some("Mask") && clipping(&children[0]), "its mask is first and clips");
    assert!(!clipping(&children[1]) && !clipping(&children[2]), "the others don't clip");
    let output = run::<E>(
        &mut s,
        "var group = project.activeLayer.lastChild\n\
         console.log('group', group.firstChild.name, group.firstChild.index)\n\
         group.addChild(new Path({ segments: [[0, 0], [5, 0], [5, 5]], closed: true }))",
    );
    assert_eq!(output, ["group Mask 0"], "the script's group has its mask first too");
    let children = layer(&s).children().unwrap().last().unwrap().children().unwrap().to_vec();
    assert_eq!(children[0].name.as_deref(), Some("Mask"), "the mask stays first after a later insert");
}

/// A clip mask on a child that isn't a `Path` moves to the first place in the group, like it does
/// for a path: the script's group sees it first, the document's group clips by it, and the child
/// itself keeps no `clipping`, which only paths have.
fn clip_mask_on_a_child_that_is_not_a_path_moves_to_first<E: Engine>() {
    let (mut s, _, _) = document();
    run::<E>(
        &mut s,
        "var inner = new Group({ children: [new Path({ segments: [[10, 10], [40, 10], [40, 40], [10, 40]], closed: true })] })\n\
         inner.name = 'Inner'\n\
         var group = new Group({ children: [\n\
         new Path({ segments: [[0, 0], [30, 0], [30, 30], [0, 30]], closed: true }),\n\
         inner\n\
         ]})",
    );
    run::<E>(
        &mut s,
        "var group = project.activeLayer.lastChild\n\
                    group.children[1].clipMask = true",
    );
    let layer = |s: &Session| s.active().unwrap().doc.layers[0].clone();
    let group = layer(&s).children().unwrap().last().unwrap().clone();
    let children = group.children().unwrap().to_vec();
    assert!(matches!(group.kind, NodeKind::Group { clip: true, .. }), "the group clips");
    assert_eq!(children.len(), 2);
    assert!(matches!(children[0].kind, NodeKind::Group { .. }), "the marked child is a group, not a path, so it has no clipping");
    assert_eq!(children[0].name.as_deref(), Some("Inner"), "the marked child is first");
    assert!(matches!(children[1].kind, NodeKind::Path { .. }), "the other is a path, after it");
    let output = run::<E>(
        &mut s,
        "var group = project.activeLayer.lastChild\n\
         console.log('group', group.firstChild.name, group.firstChild.index)",
    );
    assert_eq!(output, ["group Inner 0"], "the script's group has the marked child first");
}

/// A `clipMask` the script sets on a child of a definition's art that isn't first puts that child
/// first in the art the document writes, so the definition clips by it, as Paper.js does.
fn clip_mask_on_a_later_child_of_a_definition_clips_by_it<E: Engine>() {
    let (mut s, a, b) = document();
    let first = node(&s, a);
    let mut second = node(&s, b);
    second.name = Some("Mask".into());
    let art = Node::group(NodeId(9000), vec![Arc::new(first.clone()), Arc::new(second.clone())]);
    symbols(&mut s, a);
    apply_patch(&mut s, &json!({ "symbols": [{ "name": "Box", "art": art }] })).unwrap();
    let before = s.active().unwrap().doc.symbol("Box").unwrap().art.clone();
    let NodeKind::Group { children, clip } = &before.kind else { panic!("the art is a group") };
    assert!(!*clip && children.len() == 2, "the art has two pieces and clips by neither before the script runs");
    run::<E>(&mut s, "project.symbolDefinitions[0].item.children[1].clipMask = true");
    let after = s.active().unwrap().doc.symbol("Box").unwrap().art.clone();
    let NodeKind::Group { children, clip } = &after.kind else { panic!("the art is still a group") };
    assert!(*clip, "the art clips");
    assert_eq!(children.len(), 2, "the art still has both pieces");
    assert_eq!(children[0].name.as_deref(), Some("Mask"), "the marked child is first");
    assert!(matches!(children[0].kind, NodeKind::Path { clipping: true, .. }), "and it is the clipping path");
    assert!(!matches!(children[1].kind, NodeKind::Path { clipping: true, .. }), "the child that was first no longer clips");
    let output = run::<E>(
        &mut s,
        "var art = project.symbolDefinitions[0].item\n\
         console.log('art', art.firstChild.name, art.firstChild.index)",
    );
    assert_eq!(output, ["art Mask 0"], "the script's group has the marked child first too");
    // A mask inside a group of the definition's art moves first there too, at any depth.
    let mut under = first.clone();
    under.id = NodeId(9001);
    under.name = Some("Under".into());
    let mut nested_mask = second;
    nested_mask.id = NodeId(9002);
    nested_mask.name = Some("Nested Mask".into());
    let nested = Node::group(NodeId(9003), vec![Arc::new(under), Arc::new(nested_mask)]);
    let outer = Node::group(NodeId(9004), vec![Arc::new(first.clone()), Arc::new(nested)]);
    apply_patch(&mut s, &json!({ "symbols": [{ "name": "Box", "art": outer }] })).unwrap();
    let before = s.active().unwrap().doc.symbol("Box").unwrap().art.clone();
    let NodeKind::Group { children, clip } = &before.kind else { panic!("the art is a group") };
    assert!(!*clip, "the root art does not clip by a mask inside its group");
    let NodeKind::Group { clip: inner_clip, .. } = &children[1].kind else { panic!("the nested art is a group") };
    assert!(!*inner_clip, "nor does the nested group before the script runs");
    run::<E>(&mut s, "project.symbolDefinitions[0].item.children[1].children[1].clipMask = true");
    let after = s.active().unwrap().doc.symbol("Box").unwrap().art.clone();
    let NodeKind::Group { children, clip } = &after.kind else { panic!("the art is still a group") };
    assert!(!*clip, "the root art still does not clip");
    let NodeKind::Group { children: inner, clip: inner_clip } = &children[1].kind else { panic!("the nested art is still a group") };
    assert!(*inner_clip, "the nested group clips");
    assert_eq!(inner.len(), 2, "the nested group still has both pieces");
    assert_eq!(inner[0].name.as_deref(), Some("Nested Mask"), "the marked child is first in the nested group");
    assert!(matches!(inner[0].kind, NodeKind::Path { clipping: true, .. }), "and it is the clipping path");
    assert!(!matches!(inner[1].kind, NodeKind::Path { clipping: true, .. }), "the nested child that was first no longer clips");
    let output = run::<E>(
        &mut s,
        "var inner = project.symbolDefinitions[0].item.children[1]\n\
         console.log('inner', inner.firstChild.name, inner.firstChild.index)",
    );
    assert_eq!(output, ["inner Nested Mask 0"], "the script's nested group has the marked child first too");
}

/// Moving a mask first in a definition's art keeps what Paper.js can't show on its siblings, as
/// ordinary groups do: a sibling with two fills keeps both.
fn moving_a_mask_in_a_definition_keeps_a_siblings_extra_fill<E: Engine>() {
    let (mut s, a, b) = document();
    let extra = Paint::solid(Color::rgb(0.0, 0.0, 1.0));
    let mut first = node(&s, a);
    let top = first.appearance.fill_paint();
    let mut appearance = (*first.appearance).clone();
    appearance.items.insert(0, AppearanceItem::Fill(FillLayer::new(extra.clone())));
    first.appearance = appearance.into();
    let mut second = node(&s, b);
    second.name = Some("Mask".into());
    let art = Node::group(NodeId(9000), vec![Arc::new(first), Arc::new(second)]);
    symbols(&mut s, a);
    apply_patch(&mut s, &json!({ "symbols": [{ "name": "Box", "art": art }] })).unwrap();
    let before = s.active().unwrap().doc.symbol("Box").unwrap().art.clone();
    let NodeKind::Group { children, .. } = &before.kind else { panic!("the art is a group") };
    assert_eq!(fills(&children[0]), [extra.clone(), top.clone()], "the first sibling starts with two fills");
    run::<E>(&mut s, "project.symbolDefinitions[0].item.children[1].clipMask = true");
    let after = s.active().unwrap().doc.symbol("Box").unwrap().art.clone();
    let NodeKind::Group { children: after_children, clip } = &after.kind else { panic!("the art is still a group") };
    assert!(*clip, "the art clips");
    assert_eq!(after_children[0].name.as_deref(), Some("Mask"), "the marked child is first");
    assert_eq!(fills(&after_children[1]), [extra, top], "the sibling keeps both fills after the mask moved past it");
}

/// A group of a definition's art that starts with an image — which Paper.js never sees — puts the
/// mask first in the document too, before the image, so the document clips by the mask.
fn moving_a_mask_in_a_definition_puts_it_before_an_image<E: Engine>() {
    let (mut s, a, b) = document();
    let image = {
        let mut png = Vec::new();
        image::RgbaImage::from_raw(2, 1, vec![255, 0, 0, 255, 0, 0, 255, 255])
            .unwrap()
            .write_to(&mut std::io::Cursor::new(&mut png), image::ImageFormat::Png)
            .unwrap();
        let blob = ImageBlob::png(png);
        let key = blob.content_key();
        s.edit("Place a test image", |d, _| {
            d.images.insert(key.clone(), blob);
            Ok(())
        })
        .unwrap();
        Node::new(
            NodeId(9000),
            NodeKind::Image(Box::new(ImageObject {
                key,
                width: 2,
                height: 1,
                xf: Affine::translate((5.0, 0.0)) * Affine::scale(5.0),
                link: None,
                placement: Default::default(),
                pixels: None,
            })),
        )
    };
    let mut first = node(&s, a);
    first.name = Some("Under".into());
    let mut second = node(&s, b);
    second.name = Some("Mask".into());
    let art = Node::group(NodeId(9001), vec![Arc::new(image), Arc::new(first), Arc::new(second)]);
    symbols(&mut s, a);
    apply_patch(&mut s, &json!({ "symbols": [{ "name": "Box", "art": art }] })).unwrap();
    let before = s.active().unwrap().doc.symbol("Box").unwrap().art.clone();
    let NodeKind::Group { children, .. } = &before.kind else { panic!("the art is a group") };
    assert!(matches!(children[0].kind, NodeKind::Image(_)), "the art starts with the image before the script runs");
    // Paper.js only sees the two paths, so the mask is its second child.
    run::<E>(&mut s, "project.symbolDefinitions[0].item.children[1].clipMask = true");
    let after = s.active().unwrap().doc.symbol("Box").unwrap().art.clone();
    let NodeKind::Group { children: after_children, clip } = &after.kind else { panic!("the art is still a group") };
    assert!(*clip, "the art clips");
    assert_eq!(after_children.len(), 3, "the image and both paths are still in the art");
    assert_eq!(after_children[0].name.as_deref(), Some("Mask"), "the mask is first, before the image");
    assert!(matches!(after_children[0].kind, NodeKind::Path { clipping: true, .. }), "and it is the clipping path");
    assert!(matches!(after_children[1].kind, NodeKind::Image(_)), "the image keeps its place after the mask");
    assert_eq!(after_children[2].name.as_deref(), Some("Under"), "and the other path follows as it was");
}

/// A script that marks a mask and moves it too still keeps the image behind the mask and the
/// sibling's extra fill.
fn moving_a_mask_in_a_definition_also_moving_it_keeps_its_sibling_and_the_image<E: Engine>() {
    let (mut s, a, b) = document();
    let image = {
        let mut png = Vec::new();
        image::RgbaImage::from_raw(2, 1, vec![255, 0, 0, 255, 0, 0, 255, 255])
            .unwrap()
            .write_to(&mut std::io::Cursor::new(&mut png), image::ImageFormat::Png)
            .unwrap();
        let blob = ImageBlob::png(png);
        let key = blob.content_key();
        s.edit("Place a test image", |d, _| {
            d.images.insert(key.clone(), blob);
            Ok(())
        })
        .unwrap();
        Node::new(
            NodeId(9000),
            NodeKind::Image(Box::new(ImageObject {
                key,
                width: 2,
                height: 1,
                xf: Affine::translate((5.0, 0.0)) * Affine::scale(5.0),
                link: None,
                placement: Default::default(),
                pixels: None,
            })),
        )
    };
    let extra = Paint::solid(Color::rgb(0.0, 0.0, 1.0));
    let mut under = node(&s, a);
    under.name = Some("Under".into());
    let top = under.appearance.fill_paint();
    let mut appearance = (*under.appearance).clone();
    appearance.items.insert(0, AppearanceItem::Fill(FillLayer::new(extra.clone())));
    under.appearance = appearance.into();
    let mut mask = node(&s, b);
    mask.name = Some("Mask".into());
    let art = Node::group(NodeId(9001), vec![Arc::new(image), Arc::new(under), Arc::new(mask)]);
    symbols(&mut s, a);
    apply_patch(&mut s, &json!({ "symbols": [{ "name": "Box", "art": art }] })).unwrap();
    run::<E>(
        &mut s,
        "var art = project.symbolDefinitions[0].item\n\
         art.children[1].clipMask = true\n\
         art.children[1].position.x += 5",
    );
    let after = s.active().unwrap().doc.symbol("Box").unwrap().art.clone();
    let NodeKind::Group { children, clip } = &after.kind else { panic!("the art is still a group") };
    assert!(*clip, "the art clips");
    assert_eq!(children.len(), 3, "the image and both paths are still in the art");
    assert_eq!(children[0].name.as_deref(), Some("Mask"), "the mask is first, before the image");
    assert!(matches!(children[0].kind, NodeKind::Path { clipping: true, .. }), "and it is the clipping path");
    assert!(matches!(children[1].kind, NodeKind::Image(_)), "the image follows the mask");
    assert_eq!(children[2].name.as_deref(), Some("Under"), "the sibling follows as it was");
    assert_eq!(fills(&children[2]), [extra, top], "and keeps both fills even though the mask moved");
}

/// A mask that is a copy of its sibling in the same place keeps their own fills instead of
/// swapping them: the marked piece is the mask and the sibling keeps its extra fill.
fn moving_a_mask_that_is_a_copy_of_its_sibling_keeps_their_own_fills<E: Engine>() {
    let (mut s, a, _) = document();
    let extra = Paint::solid(Color::rgb(0.0, 0.0, 1.0));
    let first = node(&s, a);
    let top = first.appearance.fill_paint();
    let mut under = first.clone();
    under.id = NodeId(9000);
    under.name = Some("Under".into());
    let mut appearance = (*under.appearance).clone();
    appearance.items.insert(0, AppearanceItem::Fill(FillLayer::new(extra.clone())));
    under.appearance = appearance.into();
    let mut mask = first;
    mask.id = NodeId(9001);
    mask.name = Some("Mask".into());
    let art = Node::group(NodeId(9002), vec![Arc::new(under), Arc::new(mask)]);
    symbols(&mut s, a);
    apply_patch(&mut s, &json!({ "symbols": [{ "name": "Box", "art": art }] })).unwrap();
    let before = s.active().unwrap().doc.symbol("Box").unwrap().art.clone();
    let NodeKind::Group { children, .. } = &before.kind else { panic!("the art is a group") };
    assert_eq!(fills(&children[0]), [extra.clone(), top.clone()], "the sibling starts with two fills");
    assert_eq!(fills(&children[1]).as_slice(), std::slice::from_ref(&top), "the copy starts with one");
    run::<E>(&mut s, "project.symbolDefinitions[0].item.children[1].clipMask = true");
    let after = s.active().unwrap().doc.symbol("Box").unwrap().art.clone();
    let NodeKind::Group { children: after_children, clip } = &after.kind else { panic!("the art is still a group") };
    assert!(*clip, "the art clips");
    assert_eq!(after_children[0].name.as_deref(), Some("Mask"), "the marked copy is first");
    assert!(matches!(after_children[0].kind, NodeKind::Path { clipping: true, .. }), "and it is the clipping path");
    assert!(
        !fills(&after_children[0]).contains(&extra),
        "the mask does not take the sibling's extra fill (it paints nothing, as a mask a script makes)"
    );
    assert_eq!(after_children[1].name.as_deref(), Some("Under"), "the sibling follows");
    assert_eq!(fills(&after_children[1]), [extra, top], "and keeps its extra fill");
}

/// Dashes scripts set are the stroke's, aligned to corners or exact, and go with an empty dash array.
fn writes_dashes<E: Engine>() {
    let (mut s, a, _) = document();
    let dash = |s: &Session| node(s, a).appearance.stroke().unwrap().dash.clone().map(|d| (d.pattern, d.offset, d.align_corners));
    run::<E>(&mut s, "var path = project.activeLayer.firstChild\npath.strokeColor = 'black'\npath.dashArray = [4, 2]\npath.dashOffset = 1");
    assert_eq!(dash(&s), Some((vec![4.0, 2.0], 1.0, false)));
    let output = run::<E>(&mut s, "var path = project.activeLayer.firstChild\nconsole.log(path.dashAlignment)\npath.dashAlignment = 'corners'");
    assert_eq!(output, ["exact"]);
    assert_eq!(dash(&s), Some((vec![4.0, 2.0], 1.0, true)));
    let output = run::<E>(&mut s, "var path = project.activeLayer.firstChild\nconsole.log(path.dashAlignment)\npath.dashAlignment = 'exact'");
    assert_eq!(output, ["corners"], "read back from the document");
    assert_eq!(dash(&s), Some((vec![4.0, 2.0], 1.0, false)));
    run::<E>(&mut s, "project.activeLayer.firstChild.dashArray = []");
    assert_eq!(dash(&s), None);
}

/// The stroke's alignment reads and writes as Paper.js's `strokeAlignment`.
fn reads_and_writes_stroke_alignment<E: Engine>() {
    let (mut s, a, _) = document();
    let align = |s: &Session| node(s, a).appearance.stroke().unwrap().align;
    let output = run::<E>(
        &mut s,
        "var path = project.activeLayer.firstChild\npath.strokeColor = 'black'\nconsole.log(path.strokeAlignment)\npath.strokeAlignment = 'inside'",
    );
    assert_eq!(output, ["center"]);
    assert_eq!(align(&s), StrokeAlign::Inside);
    let output = run::<E>(&mut s, "var path = project.activeLayer.firstChild\nconsole.log(path.strokeAlignment)\npath.strokeAlignment = 'outside'");
    assert_eq!(output, ["inside"], "read back from the document");
    assert_eq!(align(&s), StrokeAlign::Outside);
}

/// A path of several subpaths is a compound path to scripts, with all of them.
fn paths_of_several_subpaths_are_compound_paths<E: Engine>() {
    let (mut s, _, _) = document();
    run::<E>(&mut s, "new CompoundPath({ children: [Path.rectangle([0, 0], [20, 20]), Path.rectangle([5, 5], [10, 10])] })");
    let new = s.active().unwrap().doc.layers[0].children().unwrap().last().unwrap().clone();
    assert_eq!(new.path_data().map(|p| p.subpaths.len()), Some(2), "one path of two subpaths");
    let output = run::<E>(&mut s, "var path = project.activeLayer.lastChild\nconsole.log(path.className, path.children.length, path.bounds)");
    assert_eq!(output, ["CompoundPath 2 { x: 0, y: 0, width: 20, height: 20 }"]);
}

/// Fill rules go both ways, for paths there and new ones.
fn fill_rules_go_both_ways<E: Engine>() {
    let (mut s, a, _) = document();
    run::<E>(
        &mut s,
        "project.activeLayer.firstChild.fillRule = 'evenodd'\n\
         new CompoundPath({ children: [Path.rectangle([0, 0], [20, 20]), Path.rectangle([5, 5], [10, 10])], fillRule: 'evenodd' })",
    );
    let rule = |node: &Node| match node.kind {
        NodeKind::Path { rule, .. } | NodeKind::Compound { rule, .. } => rule,
        _ => panic!("not a path"),
    };
    let new = s.active().unwrap().doc.layers[0].children().unwrap().last().unwrap().clone();
    assert_eq!((rule(&node(&s, a)), rule(&new)), (FillRule::EvenOdd, FillRule::EvenOdd));
    let output = run::<E>(&mut s, "console.log(project.activeLayer.firstChild.fillRule, project.activeLayer.lastChild.fillRule)");
    assert_eq!(output, ["evenodd evenodd"]);
}

/// An item the document can't hold is left out, with a message, and the rest of the turn's changes
/// go in; later turns go on without it.
fn an_item_the_document_cant_hold_is_left_out<E: Engine>() {
    let (mut s, a, _) = document();
    let st = s.active().unwrap();
    let mut runtime = Runtime::<E>::with_documents().unwrap();
    let scope = runtime.create_scope(400.0, 300.0).unwrap();
    let turn = |s: &mut Session, runtime: &mut Runtime<E>, script: &str| {
        let st = s.active().unwrap();
        runtime.bind(&scope, st.uid, st.doc.clone(), st.selection.clone()).unwrap();
        runtime.execute(&scope, script).unwrap();
        for patch in runtime.take_patches().unwrap() {
            let result = apply_patch(s, &patch.params).unwrap();
            let st = s.active().unwrap();
            runtime.apply_ids(patch, &result, st.doc.clone(), st.selection.clone(), false).unwrap();
        }
        runtime.take_output()
    };
    runtime.bind(&scope, st.uid, st.doc.clone(), st.selection.clone()).unwrap();
    let output = turn(&mut s, &mut runtime, "new Raster({ size: [0, 0] })\nproject.activeLayer.firstChild.fillColor = 'red'");
    assert_eq!(output, ["The new Raster isn't in the document: it has no pixels"]);
    assert_eq!(node(&s, a).appearance.fill_paint(), Paint::solid(Color::rgb(1.0, 0.0, 0.0)), "the rest went in");
    let output = turn(&mut s, &mut runtime, "Path.circle({ center: [50, 50], radius: 5 })\nproject.activeLayer.lastChild.bringToFront()");
    assert_eq!(output, Vec::<String>::new(), "no message again");
    assert_eq!(s.active().unwrap().doc.layers[0].children().unwrap().len(), 3, "the circle went in, beside the two rectangles");
}

/// New items go in their places by their indices when they come in their order, and else, as when
/// the script moved or reversed items, or a layer holds an item the document can't, the layer's
/// children go whole.
fn new_items_go_in_their_places<E: Engine>() {
    let (mut s, a, b) = document();
    let st = s.active().unwrap();
    let mut runtime = Runtime::<E>::with_documents().unwrap();
    let scope = runtime.create_scope(400.0, 300.0).unwrap();
    runtime.bind(&scope, st.uid, st.doc.clone(), st.selection.clone()).unwrap();
    // Each turn's children, by name, and whether its patch listed them whole:
    let mut turn = |s: &mut Session, script: &str| {
        let st = s.active().unwrap();
        runtime.bind(&scope, st.uid, st.doc.clone(), st.selection.clone()).unwrap();
        runtime.execute(&scope, &format!("var layer = project.activeLayer\n{script}")).unwrap();
        let mut whole = false;
        for patch in runtime.take_patches().unwrap() {
            whole |= patch.params.get("order").is_some();
            let result = apply_patch(s, &patch.params).unwrap();
            let st = s.active().unwrap();
            runtime.apply_ids(patch, &result, st.doc.clone(), st.selection.clone(), false).unwrap();
        }
        let names: Vec<String> = s.active().unwrap().doc.layers[0]
            .children()
            .unwrap()
            .iter()
            .map(|n| {
                n.name.clone().unwrap_or_else(|| {
                    if n.id == a {
                        "a".into()
                    } else if n.id == b {
                        "b".into()
                    } else {
                        "?".into()
                    }
                })
            })
            .collect();
        (names, whole)
    };
    assert_eq!(turn(&mut s, "new Path({ name: 'c' })\nnew Path({ name: 'd' })"), (vec!["a".into(), "b".into(), "c".into(), "d".into()], false));
    assert_eq!(
        turn(&mut s, "layer.insertChild(1, new Path({ name: 'e' }))\nlayer.insertChild(3, new Path({ name: 'f' }))").0,
        ["a", "e", "b", "f", "c", "d"]
    );
    assert_eq!(
        turn(&mut s, "layer.insertChild(0, new Path({ name: 'g' }))\nlayer.insertChild(0, new Path({ name: 'h' }))"),
        (["h", "g", "a", "e", "b", "f", "c", "d"].map(String::from).to_vec(), true),
        "out of their order, the children go whole"
    );
    assert_eq!(turn(&mut s, "layer.insertChild(0, layer.lastChild)").0, ["d", "h", "g", "a", "e", "b", "f", "c"]);
    assert_eq!(turn(&mut s, "layer.reverseChildren()").0, ["c", "f", "b", "e", "a", "g", "h", "d"]);
    let names = turn(&mut s, "layer.insertChild(0, new Raster({ size: [0, 0] }))").0;
    assert_eq!(names[0], "c", "the raster isn't in the document");
    assert_eq!(turn(&mut s, "layer.insertChild(1, new Path({ name: 'i' }))").0[..2], ["i", "c"], "a place past it is one less in the document");
    // Wherever it goes:
    turn(&mut s, "layer.addChild(new Group({ name: 'group', children: [new Path({ name: 'k' })] }))");
    turn(&mut s, "layer.children.group.insertChild(0, layer.firstChild)");
    turn(&mut s, "layer.children.group.insertChild(1, new Path({ name: 'j' }))");
    let group = s.active().unwrap().doc.layers[0].children().unwrap().last().unwrap().clone();
    let names: Vec<_> = group.children().unwrap().iter().map(|n| n.name.clone().unwrap_or_default()).collect();
    assert_eq!(names, ["j", "k"]);
}

/// New `Shape`s are live shapes, sized and placed as the script made them; a rectangle with
/// elliptical corners, which no live shape is, a path of its outline.
fn new_shapes_are_live_shapes<E: Engine>() {
    let (mut s, _, _) = document();
    run::<E>(
        &mut s,
        "Shape.circle({ center: [100, 100], radius: 10, fillColor: 'red' })\n\
         var box = Shape.rectangle({ point: [200, 50], size: [40, 20], radius: 4 })\n\
         box.rotate(90)\n\
         Shape.rectangle({ point: [0, 200], size: [40, 20], radius: [6, 3] })",
    );
    let children = s.active().unwrap().doc.layers[0].children().unwrap().clone();
    let [circle, rectangle, elliptical] = [&children[2], &children[3], &children[4]];
    assert!(matches!(circle.live_shape(), Some(LiveShape::Ellipse { w: 20.0, h: 20.0, .. })), "{:?}", circle.live_shape());
    assert_eq!(circle.appearance.fill_paint(), Paint::solid(Color::rgb(1.0, 0.0, 0.0)));
    let close = |r: Rect, x0: f64, y0: f64, x1: f64, y1: f64| [r.x0 - x0, r.y0 - y0, r.x1 - x1, r.y1 - y1].iter().all(|d| d.abs() < 1e-9);
    assert!(close(circle.geometric_bounds().unwrap(), 90.0, 90.0, 110.0, 110.0));
    let Some(LiveShape::Rectangle { w, h, radii, .. }) = rectangle.live_shape() else { panic!("{:?}", rectangle.live_shape()) };
    assert_eq!((*w, *h, radii[0]), (40.0, 20.0, 4.0));
    let bounds = rectangle.geometric_bounds().unwrap();
    assert!(close(bounds, 210.0, 40.0, 230.0, 80.0), "turned about its centre: {bounds:?}");
    assert!(elliptical.live_shape().is_none() && elliptical.path_data().is_some(), "a path");
    assert!(close(elliptical.geometric_bounds().unwrap(), 0.0, 200.0, 40.0, 220.0));
}

/// A `Shape` the script changes later changes its live shape, and its style.
fn shapes_change_as_scripts_change_them<E: Engine>() {
    let (mut s, _, _) = document();
    let st = s.active().unwrap();
    let mut runtime = Runtime::<E>::with_documents().unwrap();
    let scope = runtime.create_scope(400.0, 300.0).unwrap();
    runtime.bind(&scope, st.uid, st.doc.clone(), st.selection.clone()).unwrap();
    for script in [
        "globalThis.circle = Shape.circle({ center: [100, 100], radius: 10 })",
        "circle.position += [50, 0]\ncircle.radius = 20\ncircle.fillColor = 'blue'",
    ] {
        let st = s.active().unwrap();
        runtime.bind(&scope, st.uid, st.doc.clone(), st.selection.clone()).unwrap();
        runtime.execute(&scope, script).unwrap();
        for patch in runtime.take_patches().unwrap() {
            let result = apply_patch(&mut s, &patch.params).unwrap();
            let st = s.active().unwrap();
            runtime.apply_ids(patch, &result, st.doc.clone(), st.selection.clone(), false).unwrap();
        }
    }
    let circle = s.active().unwrap().doc.layers[0].children().unwrap()[2].clone();
    assert!(matches!(circle.live_shape(), Some(LiveShape::Ellipse { w: 40.0, h: 40.0, .. })), "{:?}", circle.live_shape());
    let bounds = circle.geometric_bounds().unwrap();
    assert!((bounds.x0 - 130.0).abs() < 1e-9 && (bounds.y1 - 120.0).abs() < 1e-9, "{bounds:?}");
    assert_eq!(circle.appearance.fill_paint(), Paint::solid(Color::rgb(0.0, 0.0, 1.0)));
}

/// A change of a compound path's child path changes the compound, which keeps its paths and the
/// points that didn't move; a path added to it joins its geometry.
fn compound_paths_change_as_their_paths_do<E: Engine>() {
    let (mut s, a, b) = document();
    s.execute("select.set", &json!({ "ids": [a.0, b.0] })).unwrap();
    s.execute("object.compoundPath.make", &json!({})).unwrap();
    let layer = |s: &Session| s.active().unwrap().doc.layers[0].children().unwrap().clone();
    let compound = layer(&s)[0].clone();
    let NodeKind::Compound { children: before, .. } = &compound.kind else { panic!("a compound path") };
    let anchors = |n: &Node| n.path_data().unwrap().subpaths[0].anchors.clone();
    run::<E>(&mut s, "project.activeLayer.firstChild.lastChild.position += [0, 100]");
    assert_eq!(layer(&s).len(), 1, "no path of its own");
    let NodeKind::Compound { children, .. } = &layer(&s)[0].kind else { panic!("still a compound path") };
    assert_eq!(children.iter().map(|c| c.id).collect::<Vec<_>>(), before.iter().map(|c| c.id).collect::<Vec<_>>(), "with its paths");
    assert_eq!(anchors(&children[0]), anchors(&before[0]), "the one not moved as it was");
    assert_eq!(children[1].geometric_bounds().unwrap().y0, before[1].geometric_bounds().unwrap().y0 + 100.0, "the moved one moved");
    run::<E>(&mut s, "project.activeLayer.firstChild.addChild(Path.rectangle([300, 200], [10, 10]))");
    assert_eq!(layer(&s).len(), 1);
    assert_eq!(layer(&s)[0].geometric_bounds().unwrap().x1, 310.0, "the added path is part of it");
}

/// `paintOrder` is the order of the top fill and stroke, both ways.
fn paint_order_is_the_order_of_fill_and_stroke<E: Engine>() {
    let (mut s, a, _) = document();
    run::<E>(
        &mut s,
        "project.activeLayer.firstChild.paintOrder = 'stroke'\n\
         Path.circle({ center: [200, 150], radius: 10, fillColor: 'red', strokeColor: 'black', paintOrder: 'stroke' })",
    );
    let circle = s.active().unwrap().doc.layers[0].children().unwrap().last().unwrap().clone();
    assert!(node(&s, a).appearance.is_stroke_first() && circle.appearance.is_stroke_first());
    let output = run::<E>(&mut s, "var a = project.activeLayer.firstChild\nconsole.log(a.paintOrder)\na.paintOrder = 'fill'");
    assert_eq!(output, ["stroke"]);
    assert!(!node(&s, a).appearance.is_stroke_first());
    assert!(matches!(node(&s, a).appearance.items.last(), Some(vectorcraft_doc::AppearanceItem::Stroke(_))), "the stroke is back on top");
}

fn removes_and_reorders<E: Engine>() {
    let (mut s, a, b) = document();
    run::<E>(&mut s, "var layer = project.activeLayer\nlayer.firstChild.bringToFront()");
    let ids: Vec<_> = s.active().unwrap().doc.layers[0].children().unwrap().iter().map(|c| c.id).collect();
    assert_eq!(ids, [b, a]);
    run::<E>(&mut s, "project.activeLayer.lastChild.remove()");
    let ids: Vec<_> = s.active().unwrap().doc.layers[0].children().unwrap().iter().map(|c| c.id).collect();
    assert_eq!(ids, [b]);
}

fn untouched_scripts_change_nothing<E: Engine>() {
    let (mut s, _, _) = document();
    let before = s.execute("document.json", &json!({})).unwrap();
    let steps = s.active().unwrap().history.undo.len();
    run::<E>(&mut s, "console.log(project.activeLayer.bounds)");
    assert_eq!(s.execute("document.json", &json!({})).unwrap(), before);
    assert_eq!(s.active().unwrap().history.undo.len(), steps, "reading makes no undo step");
}

fn on_frame_keeps_changing_the_document<E: Engine>() {
    let (mut s, a, _) = document();
    let st = s.active().unwrap();
    let mut runtime = Runtime::<E>::with_documents().unwrap();
    // Stepped time, from the start:
    runtime.set_time(0.0);
    let scope = runtime.create_scope(400.0, 300.0).unwrap();
    runtime.bind(&scope, st.uid, st.doc.clone(), st.selection.clone()).unwrap();
    runtime.execute(&scope, "var item = project.activeLayer.firstChild\nfunction onFrame(event) { item.position += [10, 0] }").unwrap();
    assert!(runtime.is_running(), "onFrame keeps the script running");
    for now in [20.0, 40.0, 60.0] {
        frame(&mut s, &mut runtime, &scope, now);
    }
    assert_eq!(node(&s, a).geometric_bounds().unwrap().x0, 40.0, "three frames moved it by 30");
}

fn scripts_without_on_frame_stop<E: Engine>() {
    let (s, _, _) = document();
    let st = s.active().unwrap();
    let mut runtime = Runtime::<E>::with_documents().unwrap();
    // Stepped time, from the start:
    runtime.set_time(0.0);
    let scope = runtime.create_scope(400.0, 300.0).unwrap();
    runtime.bind(&scope, st.uid, st.doc.clone(), st.selection.clone()).unwrap();
    runtime.execute(&scope, "project.activeLayer.firstChild.position += [10, 0]").unwrap();
    runtime.set_time(20.0);
    runtime.run_timers().unwrap();
    assert!(!runtime.is_running(), "once the view has updated, nothing is left to run");
}

/// One frame as the app runs it: the project catches up with the document, the timers run, and
/// what they changed goes back.
fn frame<E: Engine>(s: &mut Session, runtime: &mut Runtime<E>, scope: &vectorcraft_scriptographer::Scope<E::Handle>, now: f64) {
    let st = s.active().unwrap();
    runtime.bind(scope, st.uid, st.doc.clone(), st.selection.clone()).unwrap();
    runtime.set_time(now);
    runtime.run_timers().unwrap();
    for patch in runtime.take_patches().unwrap() {
        let result = apply_patch(s, &patch.params).unwrap();
        let st = s.active().unwrap();
        runtime.apply_ids(patch, &result, st.doc.clone(), st.selection.clone(), false).unwrap();
    }
}

fn edits_made_while_a_script_runs_stay<E: Engine>() {
    let (mut s, a, b) = document();
    let st = s.active().unwrap();
    let mut runtime = Runtime::<E>::with_documents().unwrap();
    // Stepped time, from the start:
    runtime.set_time(0.0);
    let scope = runtime.create_scope(400.0, 300.0).unwrap();
    runtime.bind(&scope, st.uid, st.doc.clone(), st.selection.clone()).unwrap();
    runtime
        .execute(&scope, "var layer = project.activeLayer, item = layer.firstChild\nfunction onFrame(event) { item.position += [10, 0]; console.log(layer.children.length) }")
        .unwrap();
    frame(&mut s, &mut runtime, &scope, 20.0);
    // Edits outside the script, between frames: a's fill and size, and b removed.
    s.execute("paint.setFill", &json!({"ids": [a.0], "color": "#00ff00"})).unwrap();
    s.execute("object.transform.scale", &json!({"ids": [a.0], "uniform": 200})).unwrap_or_else(|_| {
        s.execute("path.setAnchors", &json!({"id": a.0, "subpaths": [{"anchors": [{"x": 20, "y": 10}, {"x": 80, "y": 10}, {"x": 80, "y": 50}, {"x": 20, "y": 50}], "closed": true}]})).unwrap()
    });
    s.execute("edit.clear", &json!({"ids": [b.0]})).unwrap();
    let width = node(&s, a).geometric_bounds().unwrap().width();
    let x = node(&s, a).geometric_bounds().unwrap().x0;
    frame(&mut s, &mut runtime, &scope, 40.0);
    let a_now = node(&s, a);
    assert_eq!(a_now.appearance.fill_paint(), Paint::solid(Color::rgb(0.0, 1.0, 0.0)), "the new fill stays");
    let bounds = a_now.geometric_bounds().unwrap();
    assert!((bounds.width() - width).abs() < 1e-9, "the new size stays: {bounds:?}");
    assert!((bounds.x0 - (x + 10.0)).abs() < 1e-9, "and the script still moves it: {bounds:?}");
    assert_eq!(runtime.take_output().last().map(String::as_str), Some("1"), "the script sees b removed");
}

/// A patch applied after the user edited the document meanwhile (the app went on while the script
/// worked): the user's edit stays, and the script sees it.
fn a_late_patch_leaves_what_changed_meanwhile<E: Engine>() {
    let (mut s, a, b) = document();
    let st = s.active().unwrap();
    let base = st.doc.clone();
    let mut runtime = Runtime::<E>::with_documents().unwrap();
    let scope = runtime.create_scope(400.0, 300.0).unwrap();
    runtime.bind(&scope, st.uid, base.clone(), st.selection.clone()).unwrap();
    runtime.execute(&scope, "var a = project.activeLayer.firstChild\nconsole.log(a.nextSibling.segments[0].point.x)\na.position += [10, 0]").unwrap();
    assert_eq!(runtime.take_output(), ["50"], "the script read b");
    let patch = runtime.take_patches().unwrap().remove(0);
    // Meanwhile, the user moves b.
    s.execute("object.move", &json!({"ids": [b.0], "dx": 100, "dy": 0})).unwrap();
    let mut params = patch.params.clone();
    params["keep"] = vectorcraft_engine::cmd::patch::changes_between(&base, &s.active().unwrap().doc);
    let result = apply_patch(&mut s, &params).unwrap();
    let st = s.active().unwrap();
    runtime.apply_ids(patch, &result, st.doc.clone(), st.selection.clone(), true).unwrap();
    assert_eq!(node(&s, a).geometric_bounds().unwrap().x0, 20.0, "the script's move of a applies");
    assert_eq!(node(&s, b).geometric_bounds().unwrap().x0, 150.0, "the user's move of b stays");
    runtime.execute(&scope, "console.log(project.activeLayer.lastChild.segments[0].point.x)").unwrap();
    assert_eq!(runtime.take_output(), ["150"], "and the script sees it");
}

fn selection_goes_both_ways<E: Engine>() {
    let (mut s, a, b) = document();
    s.execute("select.set", &json!({"ids": [a.0]})).unwrap();
    let st = s.active().unwrap();
    let mut runtime = Runtime::<E>::with_documents().unwrap();
    let scope = runtime.create_scope(400.0, 300.0).unwrap();
    runtime.bind(&scope, st.uid, st.doc.clone(), st.selection.clone()).unwrap();
    runtime.execute(&scope, "console.log(project.selectedItems.length, project.selectedItems[0].key)").unwrap();
    assert_eq!(runtime.take_output(), [format!("1 {}", a.0)]);
    runtime.execute(&scope, "var layer = project.activeLayer\nlayer.firstChild.selected = false\nlayer.lastChild.selected = true").unwrap();
    let selected = runtime.selected(&scope).unwrap();
    assert_eq!((selected.objects.into_iter().collect::<Vec<_>>(), selected.anchors.len()), (vec![b], 0), "b selected whole");
    // Selected segments come back as the path's selected anchors, all of them for a path selected fully:
    runtime.execute(&scope, "project.activeLayer.lastChild.selected = false\nproject.activeLayer.lastChild.segments[1].selected = true").unwrap();
    let anchors = |runtime: &mut Runtime<E>| runtime.selected(&scope).unwrap().anchors.get(&b).cloned().unwrap_or_default();
    assert_eq!(anchors(&mut runtime).into_iter().collect::<Vec<_>>(), [(0, 1)]);
    runtime.execute(&scope, "project.activeLayer.lastChild.fullySelected = true").unwrap();
    assert_eq!(anchors(&mut runtime).len(), 4);
}

/// What the user selects in the app reaches a script that runs, where nothing else changed.
fn the_apps_selection_reaches_the_script<E: Engine>() {
    let (mut s, a, b) = document();
    s.execute("select.set", &json!({"ids": [a.0]})).unwrap();
    let mut runtime = Runtime::<E>::with_documents().unwrap();
    let scope = runtime.create_scope(400.0, 300.0).unwrap();
    let mut selected = |s: &Session| {
        let st = s.active().unwrap();
        runtime.bind(&scope, st.uid, st.doc.clone(), st.selection.clone()).unwrap();
        runtime.execute(&scope, "console.log(project.selectedItems.map(item => item.key).join())").unwrap();
        runtime.take_output().join(" ")
    };
    assert_eq!(selected(&s), a.0.to_string());
    s.execute("select.all", &json!({})).unwrap();
    assert_eq!(selected(&s), format!("{},{}", a.0, b.0));
    s.execute("select.set", &json!({"ids": [b.0]})).unwrap();
    assert_eq!(selected(&s), b.0.to_string());
    // And the points selected:
    s.execute("select.anchors", &json!({"id": a.0, "anchors": [[0, 2]], "mode": "set"})).unwrap();
    let st = s.active().unwrap();
    runtime.bind(&scope, st.uid, st.doc.clone(), st.selection.clone()).unwrap();
    runtime.execute(&scope, &format!("console.log(project.getItemByKey({}).segments.map(segment => +segment.selected).join(''))", a.0)).unwrap();
    assert_eq!(runtime.take_output(), ["0010"]);
}

fn artboards_and_the_active_one<E: Engine>() {
    let (mut s, _, _) = document();
    s.execute("artboard.new", &json!({"x": 500, "y": 0, "width": 200, "height": 100})).unwrap();
    let mut runtime = Runtime::<E>::with_documents().unwrap();
    let scope = runtime.create_scope(400.0, 300.0).unwrap();
    catch_up(&s, &mut runtime, &scope);
    runtime.set_artboard(1);
    runtime
        .execute(
            &scope,
            "project.artboards.forEach(function(a) { console.log(a.name, a.bounds) })\n\
             console.log(project.activeArtboard.name, project.activeArtboard.bounds.width)",
        )
        .unwrap();
    assert_eq!(
        runtime.take_output(),
        ["Artboard 1 { x: 0, y: 0, width: 400, height: 300 }", "Artboard 2 { x: 500, y: 0, width: 200, height: 100 }", "Artboard 2 200"]
    );
}

/// The artboards of the session's document: names and rectangles as `[x, y, width, height]`.
fn artboards(s: &Session) -> Vec<(String, [f64; 4])> {
    let doc = &s.active().unwrap().doc;
    doc.artboards.iter().map(|a| (a.name.clone(), [a.rect.x0, a.rect.y0, a.rect.width(), a.rect.height()])).collect()
}

/// A script's artboards read back as it changed them, go back as one undo step with its other
/// changes, and stay the same artboards after, which then read as the app changes them.
fn scripts_add_change_and_remove_artboards<E: Engine>() {
    let (mut s, a, _) = document();
    s.execute("artboard.new", &json!({"x": 500, "y": 0, "width": 200, "height": 100})).unwrap();
    let before = s.execute("document.json", &json!({})).unwrap();
    let mut runtime = Runtime::<E>::with_documents().unwrap();
    let scope = runtime.create_scope(400.0, 300.0).unwrap();
    let mut turn = |s: &mut Session, script: &str| {
        catch_up(s, &mut runtime, &scope);
        runtime.execute(&scope, script).unwrap();
        for patch in runtime.take_patches().unwrap() {
            let result = apply_patch(s, &patch.params).unwrap();
            let st = s.active().unwrap();
            runtime.apply_ids(patch, &result, st.doc.clone(), st.selection.clone(), false).unwrap();
        }
        runtime.take_output()
    };
    let output = turn(
        &mut s,
        &format!(
            "var [first, second] = project.artboards\n\
             first.name = 'Cover'\n\
             second.bounds = [500, 200, 200, 100]\n\
             var added = globalThis.added = project.addArtboard({{ bounds: [0, 400, 50, 50] }})\n\
             console.log(project.artboards.map(a => a.name).join(), added.index, second.bounds.y)\n\
             second.remove()\n\
             console.log(project.artboards.length, added.index)\n\
             project.getItemByKey({}).fillColor = 'red'",
            a.0
        ),
    );
    assert_eq!(output, ["Cover,Artboard 2,Artboard 3 2 200", "2 1"]);
    assert_eq!(artboards(&s), [("Cover".into(), [0.0, 0.0, 400.0, 300.0]), ("Artboard 3".into(), [0.0, 400.0, 50.0, 50.0])]);

    s.execute("artboard.setProps", &json!({"index": 1, "name": "Renamed"})).unwrap();
    assert_eq!(turn(&mut s, "console.log(added.name, added.index)"), ["Renamed 1"]);

    s.execute("edit.undo", &json!({})).unwrap();
    s.execute("edit.undo", &json!({})).unwrap();
    assert_eq!(s.execute("document.json", &json!({})).unwrap(), before, "one undo step undoes the script");
}

/// Changes taken again before the app applied their patch, as on the web, go back once.
fn artboard_changes_go_back_once<E: Engine>() {
    let (mut s, _, _) = document();
    let mut runtime = Runtime::<E>::with_documents().unwrap();
    let scope = runtime.create_scope(400.0, 300.0).unwrap();
    catch_up(&s, &mut runtime, &scope);
    runtime.execute(&scope, "project.addArtboard({ bounds: [0, 400, 50, 50] })").unwrap();
    let patches = runtime.take_patches().unwrap();
    assert_eq!(patches.len(), 1);
    runtime.execute(&scope, "project.artboards[0].name = 'Cover'").unwrap();
    let again = runtime.take_patches().unwrap();
    assert_eq!(again[0].params["artboards"], json!([{"id": s.active().unwrap().doc.artboards[0].id, "name": "Cover"}]), "only the rename");
    for patch in [&patches[0], &again[0]] {
        apply_patch(&mut s, &patch.params).unwrap();
    }
    assert_eq!(artboards(&s).iter().map(|(name, _)| name.as_str()).collect::<Vec<_>>(), ["Cover", "Artboard 2"]);
}

/// What the app keeps an artboard from: a lock, read as `locked`, and sides it can't take.
fn artboards_keep_to_the_apps_rules<E: Engine>() {
    let (mut s, _, _) = document();
    s.execute("artboard.new", &json!({"x": 500, "y": 0, "width": 200, "height": 100})).unwrap();
    s.execute("artboard.setProps", &json!({"index": 1, "locked": true})).unwrap();
    let output = run::<E>(
        &mut s,
        "var [first, second] = project.artboards\n\
         console.log(first.locked, second.locked)\n\
         try { second.bounds = [0, 0, 10, 10] } catch (e) { console.log(e.message) }\n\
         try { first.bounds = [0, 0, 1e9, 10] } catch (e) { console.log(e.message) }\n\
         second.name = 'Kept'",
    );
    assert_eq!(output[0], "false true");
    assert!(output[1].contains("locked"), "{}", output[1]);
    assert!(output[2].contains("at most"), "{}", output[2]);
    assert_eq!(artboards(&s)[1], ("Kept".into(), [500.0, 0.0, 200.0, 100.0]));
}

/// The artboard a script makes active goes to the app, by its id.
fn scripts_choose_the_active_artboard<E: Engine>() {
    let (mut s, _, _) = document();
    s.execute("artboard.new", &json!({"x": 500, "y": 0, "width": 200, "height": 100})).unwrap();
    let second = s.active().unwrap().doc.artboards[1].id;
    let mut runtime = Runtime::<E>::with_documents().unwrap();
    let scope = runtime.create_scope(400.0, 300.0).unwrap();
    catch_up(&s, &mut runtime, &scope);
    runtime.set_artboard(0);
    runtime.execute(&scope, "console.log(project.activeArtboard.index)").unwrap();
    assert_eq!(runtime.chosen_artboard(), None, "reading it chooses nothing");
    runtime.execute(&scope, "project.activeArtboard = project.artboards[1]\nconsole.log(project.activeArtboard.index)").unwrap();
    assert_eq!(runtime.take_output(), ["0", "1"]);
    assert_eq!(runtime.chosen_artboard(), Some(second));
    runtime.set_artboard(0);
    assert_eq!(runtime.chosen_artboard(), None, "until the app sets its own");
}

/// A document the app opens gets its project without deactivating the active one: only a switch to
/// it does.
fn a_new_documents_project_leaves_the_active_one_active<E: Engine>() {
    let (mut s, _, _) = document();
    let first = s.active().unwrap().uid;
    let mut runtime = Runtime::<E>::with_documents().unwrap();
    let scope = runtime.create_scope(400.0, 300.0).unwrap();
    catch_up(&s, &mut runtime, &scope);
    runtime.execute(&scope, "project.on('deactivate', () => console.log('left'))\nproject.on('activate', () => console.log('back'))").unwrap();
    s.execute("file.new", &json!({})).unwrap();
    let st = s.documents().iter().find(|st| st.uid == first).unwrap();
    runtime.set_documents(&scope, open_documents(&s)).unwrap();
    runtime.bind(&scope, first, st.doc.clone(), st.selection.clone()).unwrap();
    runtime.execute(&scope, "console.log(paper.projects.length, project.name)").unwrap();
    assert_eq!(runtime.take_output(), [format!("2 {}", st.title())]);
    catch_up(&s, &mut runtime, &scope);
    assert_eq!(runtime.take_output(), ["left"]);
}

fn projects_are_the_open_documents<E: Engine>() {
    let (mut s, _, _) = document();
    let path = std::env::temp_dir().join(format!("scriptographer-documents-{}.vectorcraft", std::process::id()));
    s.execute("file.saveAs", &json!({"path": path.to_string_lossy()})).unwrap();
    s.execute("file.new", &json!({"width": 200, "height": 100})).unwrap();
    s.execute("shape.rectangle", &json!({"x": 10, "y": 10, "width": 30, "height": 20})).unwrap();
    let names: Vec<String> = s.documents().iter().map(|st| st.title()).collect();
    let mut runtime = Runtime::<E>::with_documents().unwrap();
    let scope = runtime.create_scope(400.0, 300.0).unwrap();
    catch_up(&s, &mut runtime, &scope);
    let formats = s.execute("document.formats", &json!({})).unwrap();
    runtime.set_export_formats(std::sync::Arc::new(vectorcraft_scriptographer::export_formats(&formats))).unwrap();
    runtime
        .execute(
            &scope,
            "paper.projects.forEach(p => console.log(p.name, p.file ? p.file.path : null, p.modified, p === project))\n\
             console.log(new Project().name)\n\
             console.log(Project.exportFormats.find(f => f.format === 'svg').extensions)",
        )
        .unwrap();
    std::fs::remove_file(&path).ok();
    assert_eq!(
        runtime.take_output(),
        [
            format!("{} {} false false", names[0], path.to_string_lossy()),
            format!("{} null true true", names[1]),
            "null".to_string(),
            "['svg']".to_string(),
        ]
    );
}

fn tool_scripts_get_pointer_events<E: Engine>() {
    use vectorcraft_scriptographer::{Modifiers, MouseEvent};
    let (s, _, _) = document();
    let st = s.active().unwrap();
    let mut runtime = Runtime::<E>::with_documents().unwrap();
    let scope = runtime.create_scope(400.0, 300.0).unwrap();
    runtime.bind(&scope, st.uid, st.doc.clone(), st.selection.clone()).unwrap();
    runtime
        .execute(
            &scope,
            "tool.minDistance = 10\n\
             function onMouseDown(event) { console.log('down', event.point.x, event.modifiers.shift) }\n\
             function onMouseDrag(event) { console.log('drag', Math.round(event.velocity.x)); Path.circle({ center: event.point, radius: 2 }) }\n\
             function onMouseUp(event) { console.log('up', event.point.x, event.time, Math.round(event.elapsed * 1000)) }",
        )
        .unwrap();
    assert!(runtime.has_tool(&scope).unwrap());
    assert!(!runtime.has_key_handlers(&scope).unwrap(), "a tool for the mouse only");
    let shift = Modifiers { shift: true, ..Default::default() };
    runtime.mouse_event(&scope, MouseEvent::Down, (0.0, 0.0), shift, 0.0).unwrap();
    // Closer than minDistance: no drag event; the next one's velocity spans both moves.
    runtime.mouse_event(&scope, MouseEvent::Move, (5.0, 0.0), Modifiers::default(), 0.01).unwrap();
    runtime.mouse_event(&scope, MouseEvent::Move, (20.0, 0.0), Modifiers::default(), 0.02).unwrap();
    runtime.mouse_event(&scope, MouseEvent::Up, (20.0, 0.0), Modifiers::default(), 0.03).unwrap();
    // A move after the button went up is no drag.
    runtime.mouse_event(&scope, MouseEvent::Move, (40.0, 0.0), Modifiers::default(), 0.04).unwrap();
    // The document is larger than the view: a press outside it is a press too, also after a move
    // there.
    runtime.mouse_event(&scope, MouseEvent::Move, (-60.0, 500.0), Modifiers::default(), 0.06).unwrap();
    runtime.mouse_event(&scope, MouseEvent::Down, (-50.0, 500.0), Modifiers::default(), 0.07).unwrap();
    runtime.mouse_event(&scope, MouseEvent::Up, (-50.0, 500.0), Modifiers::default(), 0.08).unwrap();
    assert_eq!(runtime.take_output(), ["down 0 true", "drag 1000", "up 20 0.03 10", "down -50 false", "up -50 0.08 10"]);
    let patch = runtime.take_patches().unwrap().remove(0);
    assert_eq!(patch.params["insert"].as_array().unwrap().len(), 1, "one drag event drew one circle");
}

/// With `tool.eventInterval`, a held mouse goes on dragging where it is, on the runtime's timers.
fn a_held_mouse_drags_at_the_event_interval<E: Engine>() {
    use vectorcraft_scriptographer::{Modifiers, MouseEvent};
    let (s, _, _) = document();
    let st = s.active().unwrap();
    let mut runtime = Runtime::<E>::with_documents().unwrap();
    // Stepped time, from the start:
    runtime.set_time(0.0);
    let scope = runtime.create_scope(400.0, 300.0).unwrap();
    runtime.bind(&scope, st.uid, st.doc.clone(), st.selection.clone()).unwrap();
    runtime.execute(&scope, "tool.eventInterval = 10\nfunction onMouseDrag(event) { console.log('drag', event.point.x, event.count) }").unwrap();
    runtime.mouse_event(&scope, MouseEvent::Down, (5.0, 0.0), Modifiers::default(), 0.0).unwrap();
    runtime.set_time(15.0);
    runtime.run_timers().unwrap();
    runtime.set_time(30.0);
    runtime.run_timers().unwrap();
    runtime.mouse_event(&scope, MouseEvent::Up, (5.0, 0.0), Modifiers::default(), 0.03).unwrap();
    runtime.set_time(45.0);
    runtime.run_timers().unwrap();
    assert_eq!(runtime.take_output(), ["drag 5 0", "drag 5 1"], "it drags while held, and not after");
}

fn tool_scripts_get_key_events<E: Engine>() {
    use vectorcraft_scriptographer::Modifiers;
    let (s, _, _) = document();
    let st = s.active().unwrap();
    let mut runtime = Runtime::<E>::with_documents().unwrap();
    let scope = runtime.create_scope(400.0, 300.0).unwrap();
    runtime.bind(&scope, st.uid, st.doc.clone(), st.selection.clone()).unwrap();
    runtime
        .execute(
            &scope,
            "function onKeyDown(event) { console.log('down', event.key, event.character, event.modifiers.shift); return event.key != 'left' }\n\
             function onKeyUp(event) { console.log('up', event.key) }",
        )
        .unwrap();
    assert!(runtime.has_key_handlers(&scope).unwrap());
    let shift = Modifiers { shift: true, ..Default::default() };
    assert!(!runtime.key_event(&scope, true, "a", Some("A"), shift).unwrap(), "a handler that returns true leaves the key");
    assert!(!runtime.key_event(&scope, false, "a", None, shift).unwrap(), "one that returns nothing too");
    assert!(runtime.key_event(&scope, true, "left", None, Modifiers::default()).unwrap(), "one that returns false prevents it");
    assert_eq!(runtime.take_output(), ["down a A true", "up a", "down left  false"]);
}

fn scripts_without_handlers_have_no_tool<E: Engine>() {
    let (s, _, _) = document();
    let st = s.active().unwrap();
    let mut runtime = Runtime::<E>::with_documents().unwrap();
    let scope = runtime.create_scope(400.0, 300.0).unwrap();
    runtime.bind(&scope, st.uid, st.doc.clone(), st.selection.clone()).unwrap();
    runtime.execute(&scope, "console.log(project.activeLayer.children.length)").unwrap();
    assert!(!runtime.has_tool(&scope).unwrap());
}

/// Layers added, removed or reordered in the app reach a script that runs.
fn the_layer_list_reaches_the_script<E: Engine>() {
    let (mut s, _, _) = document();
    let mut runtime = Runtime::<E>::with_documents().unwrap();
    let scope = runtime.create_scope(400.0, 300.0).unwrap();
    let mut layers = |s: &Session| {
        let st = s.active().unwrap();
        runtime.bind(&scope, st.uid, st.doc.clone(), st.selection.clone()).unwrap();
        runtime.execute(&scope, "console.log(project.layers.map(layer => layer.key).join())").unwrap();
        runtime.take_output().join(" ")
    };
    let keys = |s: &Session| s.active().unwrap().doc.layers.iter().map(|l| l.id.0.to_string()).collect::<Vec<_>>().join(",");
    assert_eq!(layers(&s), keys(&s));
    s.execute("layer.new", &json!({})).unwrap();
    assert_eq!(layers(&s), keys(&s), "a new layer");
    let [bottom, top] = [0, 1].map(|i| s.active().unwrap().doc.layers[i].id.0);
    s.execute("layer.move", &json!({"ids": [bottom], "target": top, "place": "above"})).unwrap();
    assert_eq!(layers(&s), keys(&s), "a layer moved");
    s.execute("layer.delete", &json!({"ids": [top]})).unwrap();
    assert_eq!(layers(&s), keys(&s), "a layer deleted");
}

/// A path the script made and the document then gave an id is reloaded like any other when the
/// user changes it (`invalidate()` on an item that was never a shell).
fn edits_to_objects_a_script_made_reach_it<E: Engine>() {
    let (mut s, _, _) = document();
    let st = s.active().unwrap();
    let mut runtime = Runtime::<E>::with_documents().unwrap();
    // Stepped time, from the start:
    runtime.set_time(0.0);
    let scope = runtime.create_scope(400.0, 300.0).unwrap();
    runtime.bind(&scope, st.uid, st.doc.clone(), st.selection.clone()).unwrap();
    runtime
        .execute(&scope, "var circle = Path.circle({ center: [200, 150], radius: 10 })\nfunction onFrame() { circle.position += [1, 0]; console.log(circle.bounds.width) }")
        .unwrap();
    // The circle goes to the document and gets its id.
    let patch = runtime.take_patches().unwrap().remove(0);
    let result = apply_patch(&mut s, &patch.params).unwrap();
    let circle = result["ids"][0].as_u64().unwrap();
    let st = s.active().unwrap();
    runtime.apply_ids(patch, &result, st.doc.clone(), st.selection.clone(), false).unwrap();
    // The user makes it twice as wide.
    s.execute("path.setAnchors", &json!({"id": circle, "subpaths": [{"anchors": [{"x": 180, "y": 150}, {"x": 200, "y": 140}, {"x": 220, "y": 150}, {"x": 200, "y": 160}], "closed": true}]})).unwrap();
    frame(&mut s, &mut runtime, &scope, 20.0);
    assert_eq!(runtime.take_output().last().map(String::as_str), Some("40"), "the script sees the user's change");
}

/// An item already in the document that the script moves into a new group goes there, and the
/// items in the new group are the document's objects from then on: later changes reach them.
fn items_moved_into_a_new_group<E: Engine>() {
    let (mut s, a, b) = document();
    let st = s.active().unwrap();
    let mut runtime = Runtime::<E>::with_documents().unwrap();
    let scope = runtime.create_scope(400.0, 300.0).unwrap();
    runtime.bind(&scope, st.uid, st.doc.clone(), st.selection.clone()).unwrap();
    let write_back = |s: &mut Session, runtime: &mut Runtime<E>| {
        let patch = runtime.take_patches().unwrap().remove(0);
        let result = apply_patch(s, &patch.params).unwrap();
        let st = s.active().unwrap();
        runtime.apply_ids(patch, &result, st.doc.clone(), st.selection.clone(), false).unwrap();
    };
    runtime.execute(&scope, "Path.circle({ center: [200, 150], radius: 10 })").unwrap();
    write_back(&mut s, &mut runtime);
    runtime.execute(&scope, "var circle = project.activeLayer.lastChild\nvar group = new Group([circle])\ngroup.addChild(circle.clone())").unwrap();
    write_back(&mut s, &mut runtime);
    runtime.execute(&scope, "project.activeLayer.lastChild.lastChild.position += [100, 0]").unwrap();
    write_back(&mut s, &mut runtime);
    let layer = &s.active().unwrap().doc.layers[0];
    let ids: Vec<NodeId> = layer.children().unwrap().iter().map(|c| c.id).collect();
    assert_eq!(ids.len(), 3, "a, b and the group: the circle moved into it");
    assert_eq!(&ids[..2], [a, b]);
    let group = layer.children().unwrap()[2].children().unwrap();
    let left: Vec<f64> = group.iter().map(|c| c.geometric_bounds().unwrap().x0.round()).collect();
    assert_eq!(left, [190.0, 290.0], "the clone, a new item in the new group, moved later");
}

/// Gives `id` the fill `paint`, as the app's Gradient panel does.
fn fill(s: &mut Session, id: NodeId, paint: Paint) {
    let mut node = node(s, id);
    let mut appearance = (*node.appearance).clone();
    appearance.set_fill(paint);
    node.appearance = appearance.into();
    apply_patch(s, &json!({ "replace": [node] })).unwrap();
}

/// A solid colour's alpha is its fill or stroke layer's opacity, both ways, as in the other hosts;
/// the object's own opacity stays apart.
fn color_alpha_is_the_layers_opacity<E: Engine>() {
    let (mut s, a, b) = document();
    let mut node_a = node(&s, a);
    let mut appearance = (*node_a.appearance).clone();
    appearance.fill_mut().unwrap().opacity = 0.25;
    node_a.appearance = appearance.into();
    apply_patch(&mut s, &json!({ "replace": [node_a] })).unwrap();
    let output = run::<E>(
        &mut s,
        "var layer = project.activeLayer, a = layer.firstChild, b = layer.lastChild\n\
         console.log(a.fillColor.alpha, a.opacity)\n\
         b.fillColor = new Color(1, 0, 0, 0.5)\n\
         b.strokeColor = new Color(0, 0, 1, 0.75)\n\
         Path.rectangle({ point: [0, 0], size: [10, 10], fillColor: new Color(0, 1, 0, 0.4) })",
    );
    assert_eq!(output, ["0.25 1"], "the fill's opacity is the colour's alpha, apart from the object's");
    let b = node(&s, b);
    assert_eq!((b.appearance.fill().unwrap().opacity, b.appearance.stroke().unwrap().opacity), (0.5, 0.75));
    assert_eq!(b.opacity, 1.0, "the object's own opacity stays");
    let added = s.active().unwrap().doc.layers[0].children().unwrap().last().unwrap().clone();
    assert_eq!(added.appearance.fill().unwrap().opacity, 0.4, "new objects too");
}

fn gradient(kind: GradientKind, geom: Option<GradientGeom>) -> Paint {
    let mut stops = vec![GradientStop::new(0.0, Color::rgb(1.0, 0.0, 0.0)), GradientStop::new(1.0, Color::rgb(0.0, 0.0, 1.0))];
    stops[1].opacity = 0.5;
    Paint::Gradient(Box::new(GradientPaint { gradient: Gradient::new(kind, stops), geom, angle: 0.0, swatch: None, freeform: None, contour: None }))
}

/// Linear and radial gradients read as Paper.js gradient colours, placed where they are, or where
/// they fit their object.
fn reads_gradients<E: Engine>() {
    let (mut s, a, b) = document();
    fill(&mut s, a, gradient(GradientKind::Linear, None));
    let geom = GradientGeom { start: Point::new(65.0, 20.0), end: Point::new(75.0, 20.0), aspect: 0.5, focal: Some(Point::new(67.0, 21.0)) };
    fill(&mut s, b, gradient(GradientKind::Radial, Some(geom)));
    let output = run::<E>(
        &mut s,
        "for (var item of project.activeLayer.children) {\n\
             var color = item.fillColor\n\
             console.log(color.type, color.gradient.radial, color.origin, color.destination, color.highlight, color.aspect)\n\
             console.log(color.gradient.stops.map(function(stop) { return stop.color.toCss() + ' ' + stop.offset }).join(', '))\n\
         }",
    );
    assert_eq!(
        output,
        [
            "gradient false { x: 10, y: 20 } { x: 40, y: 20 } null 1",
            "rgb(255,0,0) 0, rgba(0,0,255,0.5) 1",
            "gradient true { x: 65, y: 20 } { x: 75, y: 20 } { x: 67, y: 21 } 0.5",
            "rgb(255,0,0) 0, rgba(0,0,255,0.5) 1",
        ]
    );
}

/// What Paper.js can't show stays while a script leaves a gradient alone: a gradient that fits its
/// object still fits it, and keeps its midpoints.
fn untouched_gradients_stay<E: Engine>() {
    let (mut s, a, _) = document();
    let mut paint = gradient(GradientKind::Linear, None);
    if let Paint::Gradient(g) = &mut paint {
        // A colour that Paper.js's JSON rounds:
        g.gradient.stops[0].color = Color::rgb(1.0 / 3.0, 0.0, 0.0);
        g.gradient.stops[0].midpoint = 0.3;
    }
    fill(&mut s, a, paint.clone());
    run::<E>(&mut s, "project.activeLayer.firstChild.segments[1].point.x += 20");
    assert_eq!(node(&s, a).geometric_bounds().unwrap().x1, 60.0, "the script changed the path");
    assert_eq!(node(&s, a).appearance.fill_paint(), paint);
}

/// What Paper.js can't show of a gradient stays when a script changes one of its colours: the
/// midpoint between stops, and the swatch link of a stop it didn't change. A recoloured stop loses
/// its link, tint and plates, and a gradient whose stops changed loses its own swatch; one whose
/// stops stay keeps it.
fn changed_gradient_keeps_its_midpoints<E: Engine>() {
    let (mut s, a, b) = document();
    let mut paint = gradient(GradientKind::Linear, None);
    if let Paint::Gradient(g) = &mut paint {
        g.gradient.stops[0].midpoint = 0.3;
        g.gradient.stops[0].swatch = Some("Base".into());
        g.gradient.stops[0].tint = 0.8;
        g.gradient.stops[0].plates = Some([0.1, 0.2, 0.3, 0.4]);
        g.gradient.stops[1].swatch = Some("Spot".into());
        g.gradient.stops[1].tint = 0.6;
        g.swatch = Some("Ramp".into());
    }
    fill(&mut s, a, paint.clone());
    fill(&mut s, b, paint);
    run::<E>(
        &mut s,
        "project.activeLayer.firstChild.fillColor.gradient.stops[0].color = new Color(0, 1, 0)\n\
         project.activeLayer.lastChild.fillColor.origin = [30, 20]",
    );
    let Paint::Gradient(got) = node(&s, a).appearance.fill_paint() else { panic!("a gradient") };
    assert_eq!(got.gradient.stops[0].color, Color::rgb(0.0, 1.0, 0.0), "the script changed the colour");
    assert_eq!(got.gradient.stops[0].midpoint, 0.3, "the midpoint Paper.js can't show stays");
    assert_eq!(got.gradient.stops[0].swatch, None, "the recoloured stop loses its swatch");
    assert_eq!(got.gradient.stops[0].tint, 1.0, "and its tint");
    assert_eq!(got.gradient.stops[0].plates, None, "and its process inks");
    assert_eq!(got.gradient.stops[1].swatch.as_deref(), Some("Spot"), "the unchanged stop keeps its swatch");
    assert_eq!(got.gradient.stops[1].tint, 0.6, "and its tint");
    assert_eq!(got.swatch, None, "a gradient whose stops changed loses its swatch");
    let Paint::Gradient(got) = node(&s, b).appearance.fill_paint() else { panic!("a gradient") };
    assert_eq!(got.gradient.stops[0].swatch.as_deref(), Some("Base"), "a stop left alone keeps its swatch");
    assert_eq!(got.gradient.stops[0].tint, 0.8, "and its tint");
    assert_eq!(got.gradient.stops[0].plates, Some([0.1, 0.2, 0.3, 0.4]), "and its process inks");
    assert_eq!(got.swatch.as_deref(), Some("Ramp"), "a gradient whose stops didn't change keeps its swatch");
}

/// A gradient that fits its object stays fitted when a script changes or adds a colour, and is
/// placed where the script puts it when the script sets its origin and destination.
fn changed_fitted_gradient_stays_fitted<E: Engine>() {
    let (mut s, a, b) = document();
    let mut paint = gradient(GradientKind::Linear, None);
    if let Paint::Gradient(g) = &mut paint {
        g.angle = 90.0;
        g.gradient.stops[0].midpoint = 0.3;
    }
    fill(&mut s, a, paint.clone());
    fill(&mut s, b, paint);
    run::<E>(
        &mut s,
        "var layer = project.activeLayer\n\
         layer.firstChild.fillColor.gradient.stops[0].color = new Color(0, 1, 0)\n\
         layer.lastChild.fillColor = { gradient: { stops: [['red', 0], ['blue', 1]] }, origin: [0, 0], destination: [10, 0] }",
    );
    let Paint::Gradient(got) = node(&s, a).appearance.fill_paint() else { panic!("a gradient") };
    assert_eq!(got.gradient.stops[0].color, Color::rgb(0.0, 1.0, 0.0), "the script changed the colour");
    assert_eq!(got.gradient.stops[0].midpoint, 0.3, "the midpoint Paper.js can't show stays");
    assert_eq!(got.geom, None, "still fitted to its object");
    assert_eq!(got.angle, 90.0, "still at its angle");
    let Paint::Gradient(got) = node(&s, b).appearance.fill_paint() else { panic!("a gradient") };
    assert_eq!(
        got.geom,
        Some(GradientGeom { start: Point::new(0.0, 0.0), end: Point::new(10.0, 0.0), aspect: 1.0, focal: None }),
        "placed where the script put it"
    );
    run::<E>(&mut s, "project.activeLayer.firstChild.fillColor.gradient.stops = [['red', 0], ['lime', 0.5], ['blue', 1]]");
    let Paint::Gradient(got) = node(&s, a).appearance.fill_paint() else { panic!("a gradient") };
    assert_eq!((got.gradient.stops.len(), got.geom), (3, None), "with another stop it still fits its object");
}

/// A gradient a script makes is placed where the script puts it, and one that fits its object still
/// does so once the script moved it.
fn writes_gradients<E: Engine>() {
    let (mut s, a, b) = document();
    fill(&mut s, b, gradient(GradientKind::Linear, None));
    run::<E>(
        &mut s,
        "var layer = project.activeLayer\n\
         layer.firstChild.fillColor = { gradient: { stops: [['yellow', 0.2], [new Color(0, 0, 0, 0.25), 0.8]], radial: true },\n\
             origin: [20, 20], destination: [30, 20], highlight: [22, 21] }\n\
         layer.lastChild.position += [100, 0]",
    );
    let Paint::Gradient(g) = node(&s, a).appearance.fill_paint() else { panic!("a gradient") };
    assert_eq!(g.gradient.kind, GradientKind::Radial);
    let stops: Vec<_> = g.gradient.stops.iter().map(|s| (s.offset, s.color, s.opacity)).collect();
    assert_eq!(stops, [(0.2, Color::rgb(1.0, 1.0, 0.0), 1.0), (0.8, Color::rgb(0.0, 0.0, 0.0), 0.25)]);
    let geom = GradientGeom { start: Point::new(20.0, 20.0), end: Point::new(30.0, 20.0), aspect: 1.0, focal: Some(Point::new(22.0, 21.0)) };
    assert_eq!(g.geom, Some(geom));
    let Paint::Gradient(g) = node(&s, b).appearance.fill_paint() else { panic!("a gradient") };
    assert_eq!(g.geom, None, "it moves with its object");
}

/// A gradient that a script gives no place fits its object, at its angle, also on a stroke and as
/// a swatch's. It keeps fitting an object that the script scales unevenly, and is placed where it
/// was once the script turns the object.
fn writes_fitted_gradients<E: Engine>() {
    let (mut s, a, b) = document();
    let fitted = |paint: Paint| match paint {
        Paint::Gradient(g) => (g.gradient.kind, g.geom, g.angle),
        _ => panic!("a gradient"),
    };
    run::<E>(
        &mut s,
        "var a = project.activeLayer.firstChild, b = project.activeLayer.lastChild\n\
         a.fillColor = { gradient: ['red', 'blue'], angle: 90 }\n\
         a.strokeColor = { gradient: { stops: ['red', 'blue'], radial: true } }\n\
         b.fillColor = { swatch: new SwatchDefinition({ gradient: ['red', 'blue'] }) }",
    );
    assert_eq!(fitted(node(&s, a).appearance.fill_paint()), (GradientKind::Linear, None, -90.0), "clockwise in Paper.js");
    assert_eq!(fitted(node(&s, a).appearance.stroke_paint()), (GradientKind::Radial, None, 0.0));
    assert_eq!(fitted(node(&s, b).appearance.fill_paint()), (GradientKind::Linear, None, 0.0), "a swatch's too");
    let output = run::<E>(
        &mut s,
        "var a = project.activeLayer.firstChild, b = project.activeLayer.lastChild\n\
         console.log(a.fillColor.angle, a.fillColor.origin, a.fillColor.destination)\n\
         a.scale(2, 1)\n\
         a.fillColor.angle = 45\n\
         b.rotate(90)",
    );
    assert_eq!(output, ["90 { x: 25, y: 10 } { x: 25, y: 30 }"]);
    assert_eq!(fitted(node(&s, a).appearance.fill_paint()), (GradientKind::Linear, None, -45.0), "the angle changes alone");
    let bounds = node(&s, b).geometric_bounds().unwrap();
    let geom = fitted(node(&s, b).appearance.fill_paint()).1.expect("a turned gradient is placed");
    assert!((geom.start.x - geom.end.x).abs() < 1e-9 && (geom.start.y - bounds.y0).abs() < 1e-9 && (geom.end.y - bounds.y1).abs() < 1e-9, "{geom:?}");
}

fn freeform(points: Vec<FreeformPoint>, lines: Vec<Vec<usize>>) -> Paint {
    let mut paint = GradientPaint {
        gradient: Gradient::new(GradientKind::Freeform, vec![]),
        geom: None,
        angle: 0.0,
        swatch: None,
        freeform: None,
        contour: None,
    };
    paint.set_freeform(Freeform { points, lines, mode: FreeformMode::Lines });
    Paint::Gradient(Box::new(paint))
}

fn freeform_of(paint: Paint) -> Freeform {
    match paint {
        Paint::Gradient(g) if g.gradient.kind == GradientKind::Freeform => g.freeform.expect("points"),
        _ => panic!("a freeform gradient"),
    }
}

/// Freeform gradients read as Paper.js has them: their points with color and spread, and their
/// lines. One without points of its own has those the document draws it with.
fn reads_freeform_gradients<E: Engine>() {
    let (mut s, a, b) = document();
    let mut points = vec![
        FreeformPoint::new(Point::new(12.0, 14.0), Color::rgb(1.0, 0.0, 0.0)),
        FreeformPoint::new(Point::new(30.0, 25.0), Color::rgb(0.0, 0.0, 1.0)),
    ];
    (points[1].opacity, points[1].spread) = (0.5, 0.25);
    fill(&mut s, a, freeform(points, vec![vec![0, 1]]));
    fill(&mut s, b, gradient(GradientKind::Freeform, None));
    let output = run::<E>(
        &mut s,
        "var layer = project.activeLayer, color = layer.firstChild.fillColor\n\
         console.log(color.type, JSON.stringify(color.lines))\n\
         color.points.forEach(function(p) { console.log(p.point, p.color.toCss(), p.spread) })\n\
         var item = layer.lastChild\n\
         console.log(item.fillColor.type, item.fillColor.points.length > 1)\n\
         console.log(item.fillColor.points.every(function(p) { return item.bounds.contains(p.point) }))",
    );
    assert_eq!(output, ["freeform [[0,1]]", "{ x: 12, y: 14 } rgb(255,0,0) 0", "{ x: 30, y: 25 } rgba(0,0,255,0.5) 0.25", "freeform true", "true"]);
}

/// Points go along with their object, and those a script doesn't recolor keep the document's
/// colors, which Paper.js has no form for, also while the script adds and removes others.
fn keeps_what_freeform_points_have_in_the_document<E: Engine>() {
    let (mut s, a, b) = document();
    let cyan = Color::Cmyk { c: 0.8, m: 0.1, y: 0.0, k: 0.1 };
    let green = Color::Cmyk { c: 0.7, m: 0.0, y: 0.9, k: 0.0 };
    let points = vec![FreeformPoint::new(Point::new(12.0, 14.0), cyan), FreeformPoint::new(Point::new(30.0, 25.0), green)];
    fill(&mut s, a, freeform(points.clone(), vec![vec![0, 1]]));
    let mut stops = gradient(GradientKind::Freeform, None);
    if let Paint::Gradient(g) = &mut stops {
        g.gradient.stops = vec![GradientStop::new(0.0, cyan), GradientStop::new(1.0, green)];
    }
    fill(&mut s, b, stops.clone());
    let fill_of = |s: &Session, id| freeform_of(node(s, id).appearance.fill_paint());
    run::<E>(&mut s, "project.activeLayer.children.forEach(function(item) { item.position.x += 100 })");
    let moved = fill_of(&s, a);
    assert_eq!(moved.points[0], FreeformPoint { at: Point::new(112.0, 14.0), ..points[0] });
    assert_eq!((moved.points[1].color, &moved.lines, moved.mode), (green, &vec![vec![0, 1]], FreeformMode::Lines));
    assert_eq!(node(&s, b).appearance.fill_paint(), stops, "points placed on each drawing still are");
    run::<E>(&mut s, "project.activeLayer.lastChild.rotate(30)");
    let placed = fill_of(&s, b).points;
    assert_eq!((placed.first().unwrap().color, placed.last().unwrap().color), (cyan, green), "else, they keep the stops' colors");
    run::<E>(
        &mut s,
        "var color = project.activeLayer.firstChild.fillColor, points = color.points.slice()\n\
         points.unshift({ point: [120, 20], color: 'red', spread: 0.5 })\n\
         color.points = points",
    );
    let colors: Vec<Color> = fill_of(&s, a).points.iter().map(|p| p.color).collect();
    assert_eq!(colors, [Color::rgb(1.0, 0.0, 0.0), cyan, green], "only the new point has the script's color");
}

/// Scripts give new and old objects freeform gradients, whose alpha is the layer's opacity, and
/// one without points paints nothing.
fn writes_freeform_gradients<E: Engine>() {
    let (mut s, a, b) = document();
    run::<E>(
        &mut s,
        "var points = [{ point: [12, 14], color: 'red' }, { point: [30, 25], color: new Color(0, 0, 1, 0.5), spread: 0.25 }]\n\
         var layer = project.activeLayer\n\
         layer.firstChild.fillColor = { points: points, lines: [[0, 1], [1, 7]], alpha: 0.4 }\n\
         layer.lastChild.fillColor = { points: [] }\n\
         Path.rectangle({ point: [0, 0], size: [40, 40], strokeColor: { points: points }, strokeWidth: 4 })",
    );
    let fill = node(&s, a).appearance.fill().unwrap().clone();
    let given = freeform_of(fill.paint);
    assert_eq!(given.points.iter().map(|p| p.at).collect::<Vec<_>>(), [Point::new(12.0, 14.0), Point::new(30.0, 25.0)]);
    assert_eq!((given.points[1].color, given.points[1].opacity, given.points[1].spread), (Color::rgb(0.0, 0.0, 1.0), 0.5, 0.25));
    assert_eq!(given.lines, [[0, 1]], "without the line through a point that isn't there");
    assert_eq!(fill.opacity, 0.4);
    assert!(node(&s, b).appearance.fill_paint().is_none());
    let added = s.active().unwrap().doc.layers[0].children().unwrap().last().unwrap().clone();
    assert_eq!(freeform_of(added.appearance.stroke_paint()).points, given.points, "new objects and strokes too");
}

/// The alpha of a gradient is its layer's opacity, as a plain colour's is, wherever it is placed.
fn gradient_alpha_is_the_layers_opacity<E: Engine>() {
    let (mut s, a, b) = document();
    run::<E>(
        &mut s,
        "var layer = project.activeLayer\n\
         layer.firstChild.fillColor = { gradient: ['red', 'blue'], alpha: 0.5 }\n\
         layer.lastChild.fillColor = { gradient: ['red', 'blue'], origin: [0, 0], destination: [10, 0], alpha: 0.25 }",
    );
    let opacity = |s: &Session, id| node(s, id).appearance.fill().unwrap().opacity;
    assert_eq!((opacity(&s, a), opacity(&s, b)), (0.5, 0.25));
    let output = run::<E>(
        &mut s,
        "var layer = project.activeLayer\n\
         console.log(layer.firstChild.fillColor.alpha, layer.lastChild.fillColor.alpha)\n\
         layer.firstChild.fillColor.gradient.stops[0].color = 'lime'\n\
         layer.lastChild.fillColor = { gradient: ['red', 'blue'] }",
    );
    assert_eq!(output, ["0.5 0.25"]);
    assert_eq!((opacity(&s, a), opacity(&s, b)), (0.5, 1.0), "a gradient without alpha is opaque");
}

/// A fitted gradient as the app's current fill is in `currentStyle`: a script reads it there, and
/// a path it makes without a fill takes it, still fitted to the path.
fn new_paths_take_a_current_fitted_gradient_fill<E: Engine>() {
    let (mut s, ..) = document();
    let fill = gradient(GradientKind::Linear, None);
    s.paint.fill = fill.clone();
    let mut runtime = Runtime::<E>::with_documents().unwrap();
    let scope = runtime.create_scope(400.0, 300.0).unwrap();
    catch_up(&s, &mut runtime, &scope);
    let style = vectorcraft_scriptographer::host::current_style(&s.paint.fill, &s.paint.stroke, s.paint.stroke_width, &s.new_type_style().fill);
    runtime.set_current_style(&scope, &style).unwrap();
    runtime
        .execute(
            &scope,
            "console.log(project.currentStyle.fillColor && project.currentStyle.fillColor.type)\n\
             Path.rectangle([0, 0], [10, 10])",
        )
        .unwrap();
    for patch in runtime.take_patches().unwrap() {
        apply_patch(&mut s, &patch.params).unwrap();
    }
    assert_eq!(runtime.take_output(), ["gradient"], "the fitted gradient is in currentStyle");
    let added = s.active().unwrap().doc.layers[0].children().unwrap().last().unwrap().clone();
    assert_eq!(added.appearance.fill_paint(), fill, "the new path takes it, still fitted");
}

/// The pattern "Tiles", made of a copy of `a`, its tile 40 × 20 around it, filling `a` at its place
/// and `b` moved by 3.
fn patterns(s: &mut Session, a: NodeId, b: NodeId) {
    s.execute("object.pattern.make", &json!({"ids": [a.0], "name": "Tiles", "width": 40, "height": 20, "edit": false})).unwrap();
    fill(s, a, Paint::Pattern { pattern: "Tiles".into(), xf: Affine::IDENTITY });
    fill(s, b, Paint::Pattern { pattern: "Tiles".into(), xf: Affine::translate((3.0, 0.0)) });
}

/// Patterns read as pattern colours whose definition all their objects share, its art in pattern
/// space, where its tile starts at the origin.
fn reads_patterns<E: Engine>() {
    let (mut s, a, b) = document();
    patterns(&mut s, a, b);
    let output = run::<E>(
        &mut s,
        "var a = project.activeLayer.firstChild.fillColor, b = project.activeLayer.lastChild.fillColor\n\
         console.log(a.type, a.pattern === b.pattern, a.pattern.size, a.pattern.item.firstChild.bounds)\n\
         console.log(a.matrix, b.matrix)",
    );
    assert_eq!(
        output,
        ["pattern true { width: 40, height: 20 } { x: 5, y: 0, width: 30, height: 20 }", "[[1, 0, 0], [0, 1, 0]] [[1, 0, 3], [0, 1, 0]]",]
    );
}

/// The document's patterns can be given to other objects, and move with the objects a script
/// moves. A script's own `PatternDefinition` becomes a new pattern.
fn writes_patterns<E: Engine>() {
    let (mut s, a, b) = document();
    patterns(&mut s, a, b);
    run::<E>(
        &mut s,
        "var layer = project.activeLayer, a = layer.firstChild, b = layer.lastChild\n\
         a.position += [100, 0]\n\
         Path.circle({ center: [200, 150], radius: 10, fillColor: { pattern: a.fillColor.pattern } })\n\
         b.fillColor = { pattern: new PatternDefinition(Path.rectangle({ point: [0, 0], size: [5, 5], insert: false })) }",
    );
    let pattern = |xf: Affine| Paint::Pattern { pattern: "Tiles".into(), xf };
    assert_eq!(node(&s, a).appearance.fill_paint(), pattern(Affine::translate((100.0, 0.0))));
    assert_eq!(node(&s, b).appearance.fill_paint(), Paint::Pattern { pattern: "New Pattern".into(), xf: Affine::IDENTITY });
    let circle = s.active().unwrap().doc.layers[0].children().unwrap().last().unwrap().clone();
    assert_eq!(circle.appearance.fill_paint(), pattern(Affine::IDENTITY));
    let new = s.active().unwrap().doc.pattern("New Pattern").unwrap().clone();
    assert_eq!((new.tile, new.art[0].geometric_bounds().unwrap()), (Rect::new(0.0, 0.0, 5.0, 5.0), Rect::new(0.0, 0.0, 5.0, 5.0)));
    assert!(new.size_tile_to_art, "without a size, its tile follows its art, as in Paper.js");
    assert!(s.active().unwrap().doc.swatch_name_taken("New Pattern"), "it gets a swatch");
}

/// A new pattern whose art is a `Shape` with unequal corner radii, which no live shape is, arrives
/// as a path of its outline, with its style; also when it is inside a group of the art.
fn new_pattern_art_keeps_a_shape_with_unequal_corner_radii<E: Engine>() {
    let (mut s, a, b) = document();
    run::<E>(
        &mut s,
        "var shape = Shape.rectangle({ point: [0, 0], size: [20, 10], radius: [6, 3], insert: false, fillColor: 'red' })\n\
         project.activeLayer.firstChild.fillColor = { pattern: new PatternDefinition(shape) }\n\
         var grouped = Shape.rectangle({ point: [0, 0], size: [30, 20], radius: [4, 8], insert: false, fillColor: 'blue' })\n\
         var art = new Group({ children: [new Group({ children: [grouped], insert: false })], insert: false })\n\
         project.activeLayer.lastChild.fillColor = { pattern: new PatternDefinition(art) }",
    );
    let doc = s.active().unwrap().doc.clone();
    let new = doc.pattern("New Pattern").unwrap().clone();
    assert_eq!(new.art.len(), 1, "the new pattern is the document's");
    assert!(new.art[0].live_shape().is_none() && new.art[0].path_data().is_some(), "its art is a path");
    let bounds = new.art[0].geometric_bounds().unwrap();
    assert!([bounds.x0, bounds.y0, bounds.x1 - 20.0, bounds.y1 - 10.0].iter().all(|d| d.abs() < 1e-9), "{bounds:?}");
    assert_eq!(new.art[0].appearance.fill_paint(), Paint::solid(Color::rgb(1.0, 0.0, 0.0)));
    assert_eq!(node(&s, a).appearance.fill_paint(), Paint::Pattern { pattern: "New Pattern".into(), xf: Affine::IDENTITY });
    let nested = doc.pattern("New Pattern 2").unwrap().clone();
    assert_eq!(nested.art.len(), 1, "the grouped art is a piece");
    let Some(group) = nested.art[0].children() else { panic!("the piece is the group") };
    assert_eq!(group.len(), 1);
    assert!(group[0].live_shape().is_none() && group[0].path_data().is_some(), "the shape inside the group is a path");
    let bounds = group[0].geometric_bounds().unwrap();
    assert!([bounds.x0, bounds.y0, bounds.x1 - 30.0, bounds.y1 - 20.0].iter().all(|d| d.abs() < 1e-9), "{bounds:?}");
    assert_eq!(group[0].appearance.fill_paint(), Paint::solid(Color::rgb(0.0, 0.0, 1.0)));
    assert_eq!(node(&s, b).appearance.fill_paint(), Paint::Pattern { pattern: "New Pattern 2".into(), xf: Affine::IDENTITY });
}

/// A new symbol whose art is a group holding a `Shape` with unequal corner radii, which no live
/// shape is, arrives with the shape as a path of its outline, with its style.
fn new_symbol_art_keeps_a_shape_with_unequal_corner_radii<E: Engine>() {
    let (mut s, _, _) = document();
    run::<E>(
        &mut s,
        "var shape = Shape.rectangle({ point: [0, 0], size: [20, 10], radius: [6, 3], insert: false, fillColor: 'red' })\n\
         var art = new Group({ children: [shape], insert: false })\n\
         new SymbolItem(new SymbolDefinition(art), [50, 50])",
    );
    let symbol = s.active().unwrap().doc.symbol("New Symbol").unwrap().clone();
    let NodeKind::Group { children, .. } = &symbol.art.kind else { panic!("its art is a group") };
    assert_eq!(children.len(), 1);
    assert!(children[0].live_shape().is_none() && children[0].path_data().is_some(), "its art is a path");
    let bounds = children[0].geometric_bounds().unwrap();
    assert!([bounds.x0, bounds.y0, bounds.x1 - 20.0, bounds.y1 - 10.0].iter().all(|d| d.abs() < 1e-9), "{bounds:?}");
    assert_eq!(children[0].appearance.fill_paint(), Paint::solid(Color::rgb(1.0, 0.0, 0.0)));
}

/// A swatch a script makes paints what refers to it in its color or gradient, also tinted and in a
/// gradient's stop, and the script's other changes arrive with it.
fn writes_colors_of_new_swatches<E: Engine>() {
    let (mut s, a, b) = document();
    run::<E>(
        &mut s,
        "var layer = project.activeLayer\n\
         layer.firstChild.fillColor = { swatch: new SwatchDefinition({ color: 'red', name: 'Ink' }) }\n\
         layer.lastChild.position += [100, 0]",
    );
    assert_eq!(node(&s, b).geometric_bounds().unwrap().x0, 150.0, "the script's other change arrives");
    assert_eq!(node(&s, a).appearance.fill_paint(), Paint::solid(Color::rgb(1.0, 0.0, 0.0)));
    run::<E>(
        &mut s,
        "var ink = new SwatchDefinition({ color: 'lime', name: 'Ink' })\n\
         project.activeLayer.firstChild.fillColor = { gradient: { stops: [[{ swatch: ink }, 0], ['blue', 1]] }, origin: [0, 0], destination: [10, 0] }",
    );
    let Paint::Gradient(g) = node(&s, a).appearance.fill_paint() else { panic!("a gradient") };
    let colors: Vec<_> = g.gradient.stops.iter().map(|stop| stop.color).collect();
    assert_eq!(colors, [Color::rgb(0.0, 1.0, 0.0), Color::rgb(0.0, 0.0, 1.0)]);
    run::<E>(
        &mut s,
        "var ink = new SwatchDefinition({ color: 'red' })\n\
         var fade = new SwatchDefinition({ gradient: { stops: [[{ swatch: ink }, 0], ['blue', 1]] } })\n\
         var layer = project.activeLayer\n\
         layer.firstChild.fillColor = { swatch: ink, tint: 0.5 }\n\
         layer.lastChild.fillColor = { swatch: fade, origin: [0, 0], destination: [10, 0] }",
    );
    assert_eq!(node(&s, a).appearance.fill_paint(), Paint::solid(Color::rgb(1.0, 0.5, 0.5)));
    let Paint::Gradient(g) = node(&s, b).appearance.fill_paint() else { panic!("the swatch's gradient") };
    let colors: Vec<_> = g.gradient.stops.iter().map(|stop| stop.color).collect();
    assert_eq!(colors, [Color::rgb(1.0, 0.0, 0.0), Color::rgb(0.0, 0.0, 1.0)]);
    assert_eq!(g.geom.map(|geom| geom.end), Some(Point::new(10.0, 0.0)), "placed by the color");
}

/// Moving art a script moves takes its pattern's tiles with it only when Transform Pattern Tiles
/// is on; with it off, the art moves and the tiles stay in the document, also when only its
/// opacity changes in later work, while an explicit `{ patterns: true }` still takes them along.
fn moving_art_leaves_pattern_tiles_behind_when_the_preference_is_off<E: Engine>() {
    let (mut s, a, b) = document();
    patterns(&mut s, a, b);
    // One runtime for the moves of `a`, as the worker keeps it: later work goes on from the
    // item Paper.js holds, not from a reload of the document.
    let mut runtime = Runtime::<E>::with_documents().unwrap();
    let scope = runtime.create_scope(400.0, 300.0).unwrap();
    runtime.set_transform_pattern_tiles(&scope, false).unwrap();
    catch_up(&s, &mut runtime, &scope);
    let turn = |s: &mut Session, runtime: &mut Runtime<E>, script: &str| {
        runtime.execute(&scope, script).unwrap();
        for patch in runtime.take_patches().unwrap() {
            let result = apply_patch(s, &patch.params).unwrap();
            let st = s.active().unwrap();
            runtime.apply_ids(patch, &result, st.doc.clone(), st.selection.clone(), false).unwrap();
        }
        runtime.take_output()
    };
    turn(&mut s, &mut runtime, "project.activeLayer.firstChild.position += [100, 0]");
    assert_eq!(node(&s, a).geometric_bounds().unwrap().x0, 110.0, "the art moved");
    assert_eq!(
        node(&s, a).appearance.fill_paint(),
        Paint::Pattern { pattern: "Tiles".into(), xf: Affine::IDENTITY },
        "its tiles stayed in the document"
    );
    turn(&mut s, &mut runtime, "project.activeLayer.firstChild.opacity = 0.5");
    assert_eq!(node(&s, a).opacity, 0.5, "the opacity changed");
    assert_eq!(
        node(&s, a).appearance.fill_paint(),
        Paint::Pattern { pattern: "Tiles".into(), xf: Affine::IDENTITY },
        "its tiles did not jump when only its opacity changed in later work"
    );
    turn(&mut s, &mut runtime, "project.activeLayer.firstChild.transform(new Matrix(1, 0, 0, 1, 100, 0), { patterns: true })");
    assert_eq!(node(&s, a).geometric_bounds().unwrap().x0, 210.0, "the art moved again");
    assert_eq!(
        node(&s, a).appearance.fill_paint(),
        Paint::Pattern { pattern: "Tiles".into(), xf: Affine::translate((100.0, 0.0)) },
        "an explicit patterns option takes the tiles with the art, preference off or not"
    );
    run_with_pattern_tiles::<E>(&mut s, "project.activeLayer.lastChild.position += [100, 0]", true);
    assert_eq!(
        node(&s, b).appearance.fill_paint(),
        Paint::Pattern { pattern: "Tiles".into(), xf: Affine::translate((103.0, 0.0)) },
        "with the preference on, the move takes the tiles with the art, as in `writes_patterns`"
    );
}

/// What a script changes in a pattern goes back to it: its art in pattern space, where the tile
/// keeps its origin, and the tile's new size.
fn writes_changed_patterns<E: Engine>() {
    let (mut s, a, b) = document();
    patterns(&mut s, a, b);
    let before = s.active().unwrap().doc.pattern("Tiles").unwrap().clone();
    run::<E>(
        &mut s,
        "var pattern = project.activeLayer.firstChild.fillColor.pattern\n\
         pattern.item.firstChild.fillColor = 'red'\n\
         pattern.size = [80, 40]",
    );
    let after = s.active().unwrap().doc.pattern("Tiles").unwrap().clone();
    assert_eq!(after.tile, Rect::from_origin_size(before.tile.origin(), (80.0, 40.0)));
    assert_eq!(after.art[0].geometric_bounds(), before.art[0].geometric_bounds(), "the art stays where it was");
    assert_eq!(after.art[0].appearance.fill_paint(), Paint::solid(Color::rgb(1.0, 0.0, 0.0)));
    assert_eq!(node(&s, a).appearance.fill_paint(), Paint::Pattern { pattern: "Tiles".into(), xf: Affine::IDENTITY }, "its objects keep it");
}

/// Sizing a pattern writes its definition back whole, as Paper.js has the art: the extra fill
/// under the art's own fill, which Paper.js never showed, stays as it was.
fn sizing_a_pattern_keeps_the_art_it_did_not_touch<E: Engine>() {
    let (mut s, a, b) = document();
    patterns(&mut s, a, b);
    let extra = Paint::solid(Color::rgb(0.0, 0.0, 1.0));
    let top = {
        let pattern = s.active().unwrap().doc.pattern("Tiles").unwrap().clone();
        let mut art = (*pattern.art[0]).clone();
        let top = art.appearance.fill_paint();
        let mut appearance = (*art.appearance).clone();
        appearance.items.insert(0, AppearanceItem::Fill(FillLayer::new(extra.clone())));
        art.appearance = appearance.into();
        apply_patch(&mut s, &json!({ "patterns": [{ "name": "Tiles", "art": [art] }] })).unwrap();
        top
    };
    let fills = |s: &Session| {
        s.active().unwrap().doc.pattern("Tiles").unwrap().art[0]
            .appearance
            .items
            .iter()
            .filter_map(|i| if let AppearanceItem::Fill(f) = i { Some(f.paint.clone()) } else { None })
            .collect::<Vec<_>>()
    };
    assert_eq!(fills(&s), [extra.clone(), top.clone()], "the extra fill is there before the script runs");
    let before = s.active().unwrap().doc.pattern("Tiles").unwrap().clone();
    run::<E>(&mut s, "project.activeLayer.firstChild.fillColor.pattern.size = [80, 40]");
    let after = s.active().unwrap().doc.pattern("Tiles").unwrap().clone();
    assert_eq!(after.tile, Rect::from_origin_size(before.tile.origin(), (80.0, 40.0)), "the size the script set");
    assert_eq!(fills(&s), [extra, top], "the art the script did not touch is the art it was");
}

/// Changing a piece of a pattern's art goes back to it with what Paper.js can't show kept: the
/// extra fill under the piece a script recolours stays under its new fill.
fn changing_pattern_art_keeps_the_extra_fill_paper_js_does_not_show<E: Engine>() {
    let (mut s, a, b) = document();
    patterns(&mut s, a, b);
    let extra = Paint::solid(Color::rgb(0.0, 0.0, 1.0));
    let top = {
        let pattern = s.active().unwrap().doc.pattern("Tiles").unwrap().clone();
        let mut art = (*pattern.art[0]).clone();
        let top = art.appearance.fill_paint();
        let mut appearance = (*art.appearance).clone();
        appearance.items.insert(0, AppearanceItem::Fill(FillLayer::new(extra.clone())));
        art.appearance = appearance.into();
        apply_patch(&mut s, &json!({ "patterns": [{ "name": "Tiles", "art": [art] }] })).unwrap();
        top
    };
    let fills = |s: &Session| {
        s.active().unwrap().doc.pattern("Tiles").unwrap().art[0]
            .appearance
            .items
            .iter()
            .filter_map(|i| if let AppearanceItem::Fill(f) = i { Some(f.paint.clone()) } else { None })
            .collect::<Vec<_>>()
    };
    assert_eq!(fills(&s), [extra.clone(), top], "the extra fill is there before the script runs");
    run::<E>(&mut s, "var pattern = project.activeLayer.firstChild.fillColor.pattern\npattern.item.firstChild.fillColor = 'red'");
    assert_eq!(fills(&s), [extra, Paint::solid(Color::rgb(1.0, 0.0, 0.0))], "the recoloured piece keeps its extra fill under its new fill");
}

/// Swapping two pieces of a pattern's art does not keep the extra fill of the piece that was at
/// a place under the piece that took it: each swapped piece goes back as Paper.js has it.
fn swapped_pattern_pieces_go_back_as_paper_js_has_them<E: Engine>() {
    let (mut s, a, b) = document();
    patterns(&mut s, a, b);
    fill(&mut s, b, Paint::solid(Color::rgb(0.0, 1.0, 0.0)));
    let extra = Paint::solid(Color::rgb(0.0, 0.0, 1.0));
    let with_extra = |mut piece: Node| {
        let top = piece.appearance.fill_paint();
        let mut appearance = (*piece.appearance).clone();
        appearance.items.insert(0, AppearanceItem::Fill(FillLayer::new(extra.clone())));
        piece.appearance = appearance.into();
        (piece, top)
    };
    let (first, first_top) = {
        let pattern = s.active().unwrap().doc.pattern("Tiles").unwrap().clone();
        with_extra((*pattern.art[0]).clone())
    };
    let (mut second, second_top) = with_extra(node(&s, b));
    second.id = NodeId(9100);
    apply_patch(&mut s, &json!({ "patterns": [{ "name": "Tiles", "art": [first, second] }] })).unwrap();
    let fills = |s: &Session, i: usize| {
        s.active().unwrap().doc.pattern("Tiles").unwrap().art[i]
            .appearance
            .items
            .iter()
            .filter_map(|item| if let AppearanceItem::Fill(f) = item { Some(f.paint.clone()) } else { None })
            .collect::<Vec<_>>()
    };
    let bounds = |s: &Session| {
        let art = &s.active().unwrap().doc.pattern("Tiles").unwrap().art;
        [art[0].geometric_bounds().unwrap(), art[1].geometric_bounds().unwrap()]
    };
    assert_eq!(fills(&s, 0), [extra.clone(), first_top.clone()], "both pieces have an extra fill before the script runs");
    assert_eq!(fills(&s, 1), [extra.clone(), second_top.clone()], "both pieces have an extra fill before the script runs");
    let before = bounds(&s);
    run::<E>(
        &mut s,
        "var item = project.activeLayer.firstChild.fillColor.pattern.item\n\
         var first = item.firstChild, last = item.lastChild\n\
         item.addChild(last)\n\
         item.addChild(first)",
    );
    let after = bounds(&s);
    assert_eq!((after[0], after[1]), (before[1], before[0]), "the pieces swapped places");
    assert_eq!(fills(&s, 0), [second_top], "the piece that took this place keeps no extra fill of the one that was there");
    assert_eq!(fills(&s, 1), [first_top], "the piece that took this place keeps no extra fill of the one that was there");
}

/// Swapping two groups of a pattern's art does not leave the extra fill of the group that was
/// at a place on the group that took it: each swapped group goes back as Paper.js has it.
fn swapped_pattern_groups_go_back_as_paper_js_has_them<E: Engine>() {
    let (mut s, a, b) = document();
    patterns(&mut s, a, b);
    fill(&mut s, b, Paint::solid(Color::rgb(0.0, 1.0, 0.0)));
    let extra = Paint::solid(Color::rgb(0.0, 0.0, 1.0));
    let first_child = {
        let pattern = s.active().unwrap().doc.pattern("Tiles").unwrap().clone();
        (*pattern.art[0]).clone()
    };
    let first_top = first_child.appearance.fill_paint();
    let mut second_child = node(&s, b);
    second_child.id = NodeId(9201);
    let second_top = second_child.appearance.fill_paint();
    let mut first_group = Node::group(NodeId(9200), vec![Arc::new(first_child)]);
    {
        let mut appearance = (*first_group.appearance).clone();
        appearance.items.insert(0, AppearanceItem::Fill(FillLayer::new(extra.clone())));
        first_group.appearance = appearance.into();
    }
    let second_group = Node::group(NodeId(9202), vec![Arc::new(second_child)]);
    apply_patch(&mut s, &json!({ "patterns": [{ "name": "Tiles", "art": [first_group, second_group] }] })).unwrap();
    let group_fills = |s: &Session, i: usize| {
        s.active().unwrap().doc.pattern("Tiles").unwrap().art[i]
            .appearance
            .items
            .iter()
            .filter_map(|item| if let AppearanceItem::Fill(f) = item { Some(f.paint.clone()) } else { None })
            .collect::<Vec<_>>()
    };
    let group_child_top = |s: &Session, i: usize| {
        let art = &s.active().unwrap().doc.pattern("Tiles").unwrap().art[i];
        let NodeKind::Group { children, .. } = &art.kind else { panic!("a group") };
        children[0].appearance.fill_paint()
    };
    let bounds = |s: &Session| {
        let art = &s.active().unwrap().doc.pattern("Tiles").unwrap().art;
        [art[0].geometric_bounds().unwrap(), art[1].geometric_bounds().unwrap()]
    };
    assert_eq!(group_fills(&s, 0), [extra], "the first group has an extra fill before the script runs");
    assert!(group_fills(&s, 1).is_empty(), "the second group has none before the script runs");
    let before = bounds(&s);
    run::<E>(
        &mut s,
        "var item = project.activeLayer.firstChild.fillColor.pattern.item\n\
         var first = item.firstChild, last = item.lastChild\n\
         item.addChild(last)\n\
         item.addChild(first)",
    );
    let after = bounds(&s);
    assert_eq!((after[0], after[1]), (before[1], before[0]), "the groups swapped places");
    assert_eq!(group_child_top(&s, 0), second_top, "the second group's piece is at the first place");
    assert_eq!(group_child_top(&s, 1), first_top, "the first group's piece is at the second place");
    assert!(group_fills(&s, 0).is_empty(), "no group keeps the extra fill of the group that was at its place");
    assert!(group_fills(&s, 1).is_empty(), "the group that had the extra fill goes back as Paper.js has it, without it");
}

/// Replacing a piece of a pattern's art goes back as Paper.js has the new piece, with no extra
/// fill of the piece it replaced under it.
fn a_replaced_pattern_piece_keeps_no_extra_fill<E: Engine>() {
    let (mut s, a, b) = document();
    patterns(&mut s, a, b);
    let extra = Paint::solid(Color::rgb(0.0, 0.0, 1.0));
    {
        let pattern = s.active().unwrap().doc.pattern("Tiles").unwrap().clone();
        let mut art = (*pattern.art[0]).clone();
        let mut appearance = (*art.appearance).clone();
        appearance.items.insert(0, AppearanceItem::Fill(FillLayer::new(extra)));
        art.appearance = appearance.into();
        apply_patch(&mut s, &json!({ "patterns": [{ "name": "Tiles", "art": [art] }] })).unwrap();
    }
    run::<E>(
        &mut s,
        "var pattern = project.activeLayer.firstChild.fillColor.pattern\n\
         pattern.item.firstChild.remove()\n\
         pattern.item.addChild(new Path({ segments: [[0, 0], [20, 0], [10, 15]], closed: true, fillColor: 'lime' }))",
    );
    let art = &s.active().unwrap().doc.pattern("Tiles").unwrap().art[0];
    assert_eq!(art.appearance.fill_paint(), Paint::solid(Color::rgb(0.0, 1.0, 0.0)), "the new piece's fill");
    assert_eq!(fills(art), [Paint::solid(Color::rgb(0.0, 1.0, 0.0))], "the replaced piece's extra fill is not under it");
    let bounds = art.geometric_bounds().unwrap();
    assert_eq!((bounds.width(), bounds.height()), (20.0, 15.0), "the new piece where the script put it");
}

/// Changing a piece of a symbol's art goes back to it with what Paper.js can't show kept: the
/// extra fill under the piece a script recolours stays under its new fill.
fn changing_a_symbol_piece_keeps_the_extra_fill_paper_js_does_not_show<E: Engine>() {
    let (mut s, a, _) = document();
    symbols(&mut s, a);
    let extra = Paint::solid(Color::rgb(0.0, 0.0, 1.0));
    let mut art = (*s.active().unwrap().doc.symbol("Box").unwrap().art).clone();
    let top = art.appearance.fill_paint();
    {
        let mut appearance = (*art.appearance).clone();
        appearance.items.insert(0, AppearanceItem::Fill(FillLayer::new(extra.clone())));
        art.appearance = appearance.into();
    }
    apply_patch(&mut s, &json!({ "symbols": [{ "name": "Box", "art": art }] })).unwrap();
    assert_eq!(fills(&s.active().unwrap().doc.symbol("Box").unwrap().art), [extra.clone(), top], "the extra fill is there before the script runs");
    run::<E>(&mut s, "project.symbolDefinitions[0].item.fillColor = 'red'");
    assert_eq!(
        fills(&s.active().unwrap().doc.symbol("Box").unwrap().art),
        [extra, Paint::solid(Color::rgb(1.0, 0.0, 0.0))],
        "the recoloured piece keeps its extra fill under its new fill"
    );
}

/// Sizing a pattern writes its definition back whole, as Paper.js has the art: an image in the
/// tile, which Paper.js never showed, stays as it was.
fn sizing_a_pattern_keeps_the_image_it_did_not_touch<E: Engine>() {
    let (mut s, a, b) = document();
    patterns(&mut s, a, b);
    {
        let mut png = Vec::new();
        image::RgbaImage::from_raw(2, 1, vec![255, 0, 0, 255, 0, 0, 255, 255])
            .unwrap()
            .write_to(&mut std::io::Cursor::new(&mut png), image::ImageFormat::Png)
            .unwrap();
        let blob = ImageBlob::png(png);
        let key = blob.content_key();
        s.edit("Place a test image", |d, _| {
            d.images.insert(key.clone(), blob);
            Ok(())
        })
        .unwrap();
        let pattern = s.active().unwrap().doc.pattern("Tiles").unwrap().clone();
        let art = (*pattern.art[0]).clone();
        let image = Node::new(
            NodeId(9000),
            NodeKind::Image(Box::new(ImageObject {
                key,
                width: 2,
                height: 1,
                xf: Affine::translate((5.0, 0.0)) * Affine::scale(5.0),
                link: None,
                placement: Default::default(),
                pixels: None,
            })),
        );
        apply_patch(&mut s, &json!({ "patterns": [{ "name": "Tiles", "art": [art, image] }] })).unwrap();
    }
    let before = s.active().unwrap().doc.pattern("Tiles").unwrap().clone();
    assert_eq!(before.art.len(), 2, "the image is in the tile before the script runs");
    run::<E>(&mut s, "project.activeLayer.firstChild.fillColor.pattern.size = [80, 40]");
    let after = s.active().unwrap().doc.pattern("Tiles").unwrap().clone();
    assert_eq!(after.tile, Rect::from_origin_size(before.tile.origin(), (80.0, 40.0)), "the size the script set");
    assert_eq!(after.art.len(), 2, "the image the script did not touch is still in the tile");
    let NodeKind::Image(im) = &after.art[1].kind else { panic!("the second piece is the image") };
    assert_eq!((im.width, im.height), (2, 1), "the image it was");
    assert_eq!(im.xf, Affine::translate((5.0, 0.0)) * Affine::scale(5.0), "where it was");
}

/// A symbol whose art is an image — a piece Paper.js has no class for, served to it as an
/// empty group — keeps the image when a script touches the definition without touching the
/// art: setting the opacity of the item Paper.js holds for it.
fn touching_a_symbol_keeps_the_image_its_art_is<E: Engine>() {
    let (mut s, a, _) = document();
    symbols(&mut s, a);
    {
        let mut png = Vec::new();
        image::RgbaImage::from_raw(2, 1, vec![255, 0, 0, 255, 0, 0, 255, 255])
            .unwrap()
            .write_to(&mut std::io::Cursor::new(&mut png), image::ImageFormat::Png)
            .unwrap();
        let blob = ImageBlob::png(png);
        let key = blob.content_key();
        s.edit("Place a test image", |d, _| {
            d.images.insert(key.clone(), blob);
            Ok(())
        })
        .unwrap();
        let image = Node::new(
            NodeId(9000),
            NodeKind::Image(Box::new(ImageObject {
                key,
                width: 2,
                height: 1,
                xf: Affine::translate((5.0, 0.0)) * Affine::scale(5.0),
                link: None,
                placement: Default::default(),
                pixels: None,
            })),
        );
        apply_patch(&mut s, &json!({ "symbols": [{ "name": "Box", "art": image }] })).unwrap();
    }
    let before = s.active().unwrap().doc.symbol("Box").unwrap().art.clone();
    assert!(matches!(&before.kind, NodeKind::Image(_)), "the image is the symbol's art before the script runs");
    run::<E>(&mut s, "project.symbolDefinitions[0].item.opacity = 0.5");
    let after = s.active().unwrap().doc.symbol("Box").unwrap().art.clone();
    let NodeKind::Image(im) = &after.kind else { panic!("the art is still the image") };
    assert_eq!((im.width, im.height), (2, 1), "the image it was");
    assert_eq!(im.xf, Affine::translate((5.0, 0.0)) * Affine::scale(5.0), "where it was");
    assert_eq!(after.opacity, 0.5, "the opacity the script set");
}

/// A pattern that changes in the document changes in the definition the script holds.
fn changed_patterns_reload<E: Engine>() {
    let (mut s, a, b) = document();
    patterns(&mut s, a, b);
    let st = s.active().unwrap();
    let mut runtime = Runtime::<E>::with_documents().unwrap();
    let scope = runtime.create_scope(400.0, 300.0).unwrap();
    runtime.bind(&scope, st.uid, st.doc.clone(), st.selection.clone()).unwrap();
    runtime.execute(&scope, "globalThis.pattern = project.activeLayer.firstChild.fillColor.pattern").unwrap();
    let mut doc = (*st.doc).clone();
    doc.patterns[0].tile = craft_geom::Rect::new(0.0, 0.0, 50.0, 25.0);
    runtime.bind(&scope, st.uid, Arc::new(doc), st.selection.clone()).unwrap();
    runtime.execute(&scope, "console.log(pattern === project.activeLayer.firstChild.fillColor.pattern, pattern.size)").unwrap();
    assert_eq!(runtime.take_output(), ["true { width: 50, height: 25 }"]);
}

/// What `document.patch` leaves out because it changed since the script's copy — the pattern
/// "Tiles" here, reported as `skippedPatterns` — reloads in the script's project when the patch
/// is answered without `behind` (applied beneath an interaction), so the script goes on from
/// what the user made of it, not from what it wrote.
fn skipped_patterns_reload<E: Engine>() {
    let (mut s, a, b) = document();
    patterns(&mut s, a, b);
    let base = s.active().unwrap().doc.clone();
    let st = s.active().unwrap();
    let mut runtime = Runtime::<E>::with_documents().unwrap();
    let scope = runtime.create_scope(400.0, 300.0).unwrap();
    runtime.bind(&scope, st.uid, base, st.selection.clone()).unwrap();
    runtime.execute(&scope, "globalThis.tiles = project.activeLayer.firstChild.fillColor.pattern\ntiles.item.firstChild.fillColor = 'red'").unwrap();
    // Meanwhile, the user makes the tile's art blue:
    let mut art = (*s.active().unwrap().doc.pattern("Tiles").unwrap().art[0]).clone();
    let mut appearance = (*art.appearance).clone();
    appearance.set_fill(Paint::solid(Color::rgb(0.0, 0.0, 1.0)));
    art.appearance = appearance.into();
    apply_patch(&mut s, &json!({"patterns": [{"name": "Tiles", "art": [art]}]})).unwrap();
    let patch = runtime.take_patches().unwrap().remove(0);
    let mut params = patch.params.clone();
    params["keep"] = json!({"patterns": ["Tiles"]});
    let result = apply_patch(&mut s, &params).unwrap();
    assert_eq!(result["skippedPatterns"], json!(["Tiles"]));
    assert_eq!(
        s.active().unwrap().doc.pattern("Tiles").unwrap().art[0].appearance.fill_paint(),
        Paint::solid(Color::rgb(0.0, 0.0, 1.0)),
        "the user's blue stays"
    );
    let st = s.active().unwrap();
    runtime.apply_ids(patch, &result, st.doc.clone(), st.selection.clone(), false).unwrap();
    runtime.execute(&scope, "console.log(tiles.item.firstChild.fillColor.toCss())").unwrap();
    assert_eq!(runtime.take_output(), ["rgb(0,0,255)"], "and the script reads it");
}

/// The symbol "Box" made of `a`, which becomes its instance, and a second instance at 200, 150.
fn symbols(s: &mut Session, a: NodeId) -> (NodeId, NodeId) {
    let id = |v: serde_json::Value| NodeId(v["id"].as_u64().unwrap());
    let first = id(s.execute("symbol.new", &json!({"name": "Box", "ids": [a.0]})).unwrap());
    let second = id(s.execute("symbol.place", &json!({"name": "Box", "x": 200, "y": 150})).unwrap());
    (first, second)
}

/// Symbol instances are `SymbolItem`s, measured by their symbol's art with its strokes, as
/// Paper.js measures them, whose definition all its instances share.
fn reads_symbols<E: Engine>() {
    let (mut s, a, _) = document();
    let (first, second) = symbols(&mut s, a);
    let output = run::<E>(
        &mut s,
        &format!(
            "var first = project.getItemByKey({}), second = project.getItemByKey({})\n\
             console.log(first.className, first.definition === second.definition, first.definition.item.className)\n\
             console.log(first.bounds, second.bounds.center)",
            first.0, second.0
        ),
    );
    assert_eq!(
        output,
        // The art of 20 × 20 with its stroke of 1, stretched to the rectangle's 30 × 20:
        ["SymbolItem true Path", "{ x: 9.25, y: 9.5, width: 31.5, height: 21 } { x: 200, y: 150 }"]
    );
}

/// What a script does to an instance goes back to it, and new instances of the document's symbols
/// are added to it. A transform the script leaves alone stays exactly as it was.
fn writes_symbols<E: Engine>() {
    let (mut s, a, _) = document();
    let (first, second) = symbols(&mut s, a);
    let mut turned = node(&s, second);
    let xf = Affine::rotate(0.123456789).then_translate((200.0, 150.0).into());
    turned.kind = NodeKind::SymbolInstance { symbol: "Box".into(), xf };
    apply_patch(&mut s, &json!({ "replace": [turned] })).unwrap();
    run::<E>(
        &mut s,
        &format!(
            "var first = project.getItemByKey({}), second = project.getItemByKey({})\n\
             first.position += [100, 0]\n\
             second.opacity = 0.5\n\
             new SymbolItem(first.definition, [50, 200])",
            first.0, second.0
        ),
    );
    assert_eq!(node(&s, first).geometric_bounds().unwrap().x0, 110.0);
    assert_eq!(node(&s, second).kind, NodeKind::SymbolInstance { symbol: "Box".into(), xf });
    assert_eq!(node(&s, second).opacity, 0.5);
    let added = s.active().unwrap().doc.layers[0].children().unwrap().last().unwrap().clone();
    let NodeKind::SymbolInstance { symbol, xf } = &added.kind else { panic!("an instance") };
    assert_eq!((symbol.as_str(), xf.translation()), ("Box", (50.0, 200.0).into()));
}

/// Moving one path of a symbol's art writes the symbol back as Paper.js has it, but the path it
/// did not touch keeps its extra fill, which Paper.js never showed.
fn moving_a_symbol_path_keeps_the_other_paths_extra_fill<E: Engine>() {
    let (mut s, a, b) = document();
    let (first_path, second_path) = (node(&s, a), node(&s, b));
    symbols(&mut s, a);
    let extra = Paint::solid(Color::rgb(0.0, 0.0, 1.0));
    let with_extra = |mut path: Node| {
        let top = path.appearance.fill_paint();
        let mut appearance = (*path.appearance).clone();
        appearance.items.insert(0, AppearanceItem::Fill(FillLayer::new(extra.clone())));
        path.appearance = appearance.into();
        (path, top)
    };
    let ((first_path, first_top), (second_path, second_top)) = (with_extra(first_path), with_extra(second_path));
    let art = Node::group(NodeId(9100), vec![Arc::new(first_path), Arc::new(second_path)]);
    apply_patch(&mut s, &json!({ "symbols": [{ "name": "Box", "art": art }] })).unwrap();
    let fills = |path: &Arc<Node>| {
        path.appearance.items.iter().filter_map(|i| if let AppearanceItem::Fill(f) = i { Some(f.paint.clone()) } else { None }).collect::<Vec<_>>()
    };
    let before = s.active().unwrap().doc.symbol("Box").unwrap().art.clone();
    let NodeKind::Group { children: before_children, .. } = &before.kind else { panic!("a group") };
    assert_eq!(fills(&before_children[0]), [extra.clone(), first_top.clone()], "both paths have an extra fill");
    assert_eq!(fills(&before_children[1]), [extra.clone(), second_top.clone()], "both paths have an extra fill");
    let moved_x0 = before_children[0].geometric_bounds().unwrap().x0;
    run::<E>(&mut s, "project.symbolDefinitions[0].item.firstChild.position += [10, 0]");
    let after = s.active().unwrap().doc.symbol("Box").unwrap().art.clone();
    let NodeKind::Group { children, .. } = &after.kind else { panic!("a group") };
    assert_eq!(children.len(), 2, "both paths are still the symbol's art");
    assert_eq!(children[0].geometric_bounds().unwrap().x0, moved_x0 + 10.0, "the path the script moved");
    assert_eq!(fills(&children[0]), [first_top], "the moved path as Paper.js has it");
    assert_eq!(fills(&children[1]), [extra, second_top], "the path it did not touch is the art it was");
}

/// A 2 × 1 image placed in the session's document: a red pixel, then a half transparent blue one.
fn image(s: &mut Session) -> NodeId {
    let mut png = Vec::new();
    let pixels = image::RgbaImage::from_raw(2, 1, vec![255, 0, 0, 255, 0, 0, 255, 128]).unwrap();
    pixels.write_to(&mut std::io::Cursor::new(&mut png), image::ImageFormat::Png).unwrap();
    let placed = s.execute("file.place", &json!({"name": "pixels.png", "dataBase64": vectorcraft_format::base64_encode(&png)})).unwrap();
    NodeId(placed["ids"][0].as_u64().unwrap())
}

/// Images are `Raster`s, of their size and where the document has them, whose pixels scripts read.
fn reads_images<E: Engine>() {
    let (mut s, ..) = document();
    let id = image(&mut s);
    let bounds = node(&s, id).geometric_bounds().unwrap();
    let output = run::<E>(
        &mut s,
        &format!(
            "var raster = project.getItemByKey({})\n\
             console.log(raster.className, raster.width, raster.height)\n\
             console.log([raster.bounds.x, raster.bounds.y, raster.bounds.width, raster.bounds.height].join(' '))\n\
             console.log(raster.getPixel(0, 0), raster.getPixel(1, 0))",
            id.0
        ),
    );
    assert_eq!(
        output,
        [
            "Raster 2 1".to_string(),
            format!("{} {} {} {}", bounds.x0, bounds.y0, bounds.width(), bounds.height()),
            "{ red: 1, green: 0, blue: 0, alpha: 1 } { red: 0, green: 0, blue: 1, alpha: 0.50196 }".to_string(),
        ]
    );
}

/// What a script does to a raster goes back to its image, which keeps its pixels. A transform the
/// script leaves alone stays exactly as it was.
fn writes_images<E: Engine>() {
    let (mut s, ..) = document();
    let (moved, kept) = (image(&mut s), image(&mut s));
    let mut turned = node(&s, kept);
    let NodeKind::Image(image) = &mut turned.kind else { panic!("an image") };
    image.xf = Affine::rotate(0.123456789).then_translate((200.0, 150.0).into());
    let (xf, key) = (image.xf, image.key.clone());
    apply_patch(&mut s, &json!({ "replace": [turned] })).unwrap();
    let before = node(&s, moved).geometric_bounds().unwrap();
    run::<E>(
        &mut s,
        &format!(
            "var moved = project.getItemByKey({}), kept = project.getItemByKey({})\n\
             moved.scale(2)\n\
             moved.position += [100, 50]\n\
             kept.opacity = 0.5",
            moved.0, kept.0
        ),
    );
    let after = node(&s, moved).geometric_bounds().unwrap();
    assert_eq!((after.width(), after.height()), (before.width() * 2.0, before.height() * 2.0));
    assert_eq!(after.center(), before.center() + craft_geom::Vec2::new(100.0, 50.0));
    let NodeKind::Image(image) = &node(&s, kept).kind else { panic!("an image") };
    assert_eq!((image.xf, &image.key), (xf, &key));
    assert_eq!(node(&s, kept).opacity, 0.5);
}

/// A linked image is a raster linked to its file's URL, whose pixels scripts read but can't write
/// until they embed it. Its clones link to the file too; embedding keeps the pixels.
fn links_images<E: Engine>() {
    let (mut s, ..) = document();
    let id = image(&mut s);
    let mut linked = node(&s, id);
    let NodeKind::Image(image) = &mut linked.kind else { panic!("an image") };
    image.link = Some(LinkInfo::new("/Users/Jürg/Linked Files/pixels.png"));
    apply_patch(&mut s, &json!({ "replace": [linked] })).unwrap();
    let output = run::<E>(
        &mut s,
        &format!(
            "var raster = project.getItemByKey({})\n\
             console.log(raster.linked)\n\
             try {{ raster.setPixel(0, 0, 'blue') }} catch (e) {{ console.log(e.message) }}\n\
             raster.clone().position += [10, 0]\n\
             raster.embed()",
            id.0
        ),
    );
    assert_eq!(output, ["file:///Users/J%C3%BCrg/Linked%20Files/pixels.png", "Unable to change an image linked to a file: call embed() first."]);
    let link = |node: &Node| match &node.kind {
        NodeKind::Image(image) => image.link.as_ref().map(|link| link.path.clone()),
        _ => panic!("an image"),
    };
    assert_eq!(link(&node(&s, id)), None, "embedded");
    assert_eq!(pixels(&s, id), [[255, 0, 0, 255], [0, 0, 255, 128]]);
    let layer = s.active().unwrap().doc.layers[0].children().unwrap().to_vec();
    let clone = layer.iter().find(|node| node.id != id && matches!(node.kind, NodeKind::Image(_))).unwrap();
    assert_eq!(link(clone).as_deref(), Some("/Users/Jürg/Linked Files/pixels.png"));
}

/// The pixels of the image `id` shows, as `[r, g, b, a]` by row.
fn pixels(s: &Session, id: NodeId) -> Vec<[u8; 4]> {
    let NodeKind::Image(image) = &node(s, id).kind else { panic!("an image") };
    let blob = &s.active().unwrap().doc.images[&image.key];
    image::load_from_memory(&blob.bytes).unwrap().into_rgba8().pixels().map(|p| p.0).collect()
}

/// Pixels a script changes go back to the image, embedded in the document, which stays where it is.
fn writes_pixels<E: Engine>() {
    let (mut s, ..) = document();
    let id = image(&mut s);
    let NodeKind::Image(before) = node(&s, id).kind else { panic!("an image") };
    run::<E>(&mut s, &format!("project.getItemByKey({}).setPixel(1, 0, '#00ff00')", id.0));
    let NodeKind::Image(after) = node(&s, id).kind else { panic!("an image") };
    assert_ne!(after.key, before.key);
    assert_eq!((after.width, after.height, after.xf), (before.width, before.height, before.xf));
    assert_eq!(pixels(&s, id), [[255, 0, 0, 255], [0, 255, 0, 255]]);
    s.execute("edit.undo", &json!({})).unwrap();
    assert_eq!(pixels(&s, id), [[255, 0, 0, 255], [0, 0, 255, 128]], "one undo step");
}

/// New rasters go in as images of their pixels, where the script puts them.
fn new_rasters_go_in<E: Engine>() {
    let (mut s, ..) = document();
    run::<E>(&mut s, "var raster = new Raster({ size: [3, 2], position: [100, 50] })\nraster.setPixel(0, 0, 'blue')\nraster.opacity = 0.5");
    let added = s.active().unwrap().doc.layers[0].children().unwrap().last().unwrap().clone();
    assert!(matches!(&added.kind, NodeKind::Image(image) if (image.width, image.height) == (3, 2)), "{:?}", added.kind);
    assert_eq!(added.geometric_bounds().unwrap(), Rect::new(98.5, 49.0, 101.5, 51.0));
    assert_eq!(added.opacity, 0.5);
    assert_eq!(pixels(&s, added.id)[..2], [[0, 0, 255, 255], [0, 0, 0, 0]]);
}

/// A pattern sized to its art stays so when a script changes only its art: the tile follows it.
fn patterns_sized_to_art_follow_it<E: Engine>() {
    let (mut s, a, b) = document();
    patterns(&mut s, a, b);
    s.execute("pattern.options", &json!({"name": "Tiles", "sizeTileToArt": true})).unwrap();
    run::<E>(&mut s, "project.activeLayer.firstChild.fillColor.pattern.item.firstChild.scale(2)");
    let pattern = s.active().unwrap().doc.pattern("Tiles").unwrap().clone();
    assert!(pattern.size_tile_to_art);
    assert_eq!(pattern.tile.size(), pattern.art[0].geometric_bounds().unwrap().size());
    run::<E>(&mut s, "project.activeLayer.firstChild.fillColor.pattern.size = [50, 50]");
    let pattern = s.active().unwrap().doc.pattern("Tiles").unwrap().clone();
    assert!(!pattern.size_tile_to_art, "a size of the script's own is the tile's");
    assert_eq!(pattern.tile.size(), (50.0, 50.0).into());
}

/// Patterns read with their tiling: their tile type as the pitch and shift of their tiles, their
/// overlap, and the spacing around their art when their tile follows it.
fn reads_pattern_tilings<E: Engine>() {
    let (mut s, a, b) = document();
    patterns(&mut s, a, b);
    let options = json!({"name": "Tiles", "tileType": "hexByRow", "overlap": {"h": "right"}});
    s.execute("pattern.options", &options).unwrap();
    let script = "var pattern = project.activeLayer.firstChild.fillColor.pattern\n\
                  console.log(pattern.pitch, pattern.shift, pattern.rightInFront, pattern.bottomInFront, pattern.size, pattern.spacing)";
    let output = run::<E>(&mut s, script);
    assert_eq!(output, ["{ width: 1, height: 0.75 } { x: 0.5, y: 0 } true false { width: 40, height: 20 } null"]);
    s.execute("pattern.options", &json!({"name": "Tiles", "sizeTileToArt": true, "hSpacing": 4})).unwrap();
    let output = run::<E>(&mut s, script);
    assert_eq!(output, ["{ width: 1, height: 0.75 } { x: 0.5, y: 0 } true false { width: 30, height: 20 } { width: 4, height: 0 }"]);
}

/// The tiling a script gives a pattern goes back to it; one VectorCraft has no tile type for
/// fails, and the pattern stays as it was.
fn writes_pattern_tilings<E: Engine>() {
    let (mut s, a, b) = document();
    patterns(&mut s, a, b);
    let before = s.active().unwrap().doc.pattern("Tiles").unwrap().clone();
    run::<E>(
        &mut s,
        "var pattern = project.activeLayer.firstChild.fillColor.pattern\n\
         pattern.shift = [0, 0.25]\n\
         pattern.bottomInFront = true\n\
         pattern.spacing = [2, 4]",
    );
    let after = s.active().unwrap().doc.pattern("Tiles").unwrap().clone();
    assert_eq!(after.tile_type, TileType::BrickByColumn { offset: 0.25 });
    assert!(after.overlap.bottom_in_front && !after.overlap.right_in_front);
    assert_eq!(after.tile, Rect::from_origin_size(before.tile.origin(), (42.0, 24.0)), "the tile takes the spacing");
    let st = s.active().unwrap();
    let mut runtime = Runtime::<E>::with_documents().unwrap();
    let scope = runtime.create_scope(400.0, 300.0).unwrap();
    runtime.bind(&scope, st.uid, st.doc.clone(), st.selection.clone()).unwrap();
    runtime.execute(&scope, "project.activeLayer.firstChild.fillColor.pattern.pitch = [0.5, 1]").unwrap();
    assert!(runtime.take_patches().is_err());
}

/// What a script changes in a symbol's art goes back to it, in the symbol's space: its instances
/// keep their transforms.
fn writes_changed_symbols<E: Engine>() {
    let (mut s, a, _) = document();
    let (first, second) = symbols(&mut s, a);
    let xfs = |s: &Session| [first, second].map(|id| node(s, id).kind);
    let before = xfs(&s);
    run::<E>(&mut s, "var item = project.symbolDefinitions[0].item\nitem.scale(2, [0, 0])\nitem.position += [5, 0]");
    let art = s.active().unwrap().doc.symbol("Box").unwrap().art.geometric_bounds().unwrap();
    // The symbol's art, the 20 × 20 square around its origin, doubled and moved:
    assert_eq!(art, Rect::new(-15.0, -20.0, 25.0, 20.0));
    assert_eq!(xfs(&s), before);
    let output = run::<E>(&mut s, "console.log(project.symbolDefinitions[0].item.bounds)");
    assert_eq!(output, ["{ x: -15, y: -20, width: 40, height: 40 }"], "read again, it stays where it is");
}

/// A script's own symbols become the document's, named as the script names them, else "New
/// Symbol", numbered where the document has the name.
fn writes_new_symbols<E: Engine>() {
    let (mut s, a, _) = document();
    symbols(&mut s, a);
    run::<E>(
        &mut s,
        "var brick = new SymbolDefinition(Path.rectangle({ point: [10, 10], size: [20, 10], fillColor: 'red' }))\n\
         brick.name = 'Box'\n\
         new SymbolItem(brick, [200, 50])\n\
         new SymbolItem(new SymbolDefinition(Path.circle([0, 0], 5)), [50, 50])",
    );
    let doc = &s.active().unwrap().doc;
    let names: Vec<&str> = doc.symbols.iter().map(|s| s.name.as_str()).collect();
    assert_eq!(names, ["Box", "Box 2", "New Symbol"]);
    assert_eq!(doc.symbol("Box 2").unwrap().art.geometric_bounds().unwrap(), Rect::new(10.0, 10.0, 30.0, 20.0), "Paper.js keeps it in place");
    let added: Vec<_> = doc.layers[0].children().unwrap().iter().rev().take(2).map(|n| n.kind.clone()).collect();
    assert_eq!(
        added,
        [
            NodeKind::SymbolInstance { symbol: "New Symbol".into(), xf: Affine::translate((50.0, 50.0)) },
            NodeKind::SymbolInstance { symbol: "Box 2".into(), xf: Affine::translate((200.0, 50.0)) },
        ]
    );
}

/// A symbol's clip group, guides and locked objects stay what they are as scripts read its art and change it.
fn symbol_art_keeps_its_flags<E: Engine>() {
    let (mut s, _, _) = document();
    run::<E>(
        &mut s,
        "var art = new Group({ children: [Path.rectangle({ point: [0, 0], size: [10, 10], locked: true }), Path.circle({ center: [5, 5], radius: 8, guide: true })], clipped: true })\n\
         new SymbolItem(new SymbolDefinition(art), [50, 50])",
    );
    let output = run::<E>(
        &mut s,
        "var art = project.symbolDefinitions[0].item\n\
         console.log(art.clipped, art.lastChild.guide)\n\
         art.lastChild.fillColor = 'red'",
    );
    assert_eq!(output, ["true true"]);
    let art = s.active().unwrap().doc.symbols[0].art.clone();
    let NodeKind::Group { clip, children } = &art.kind else { panic!("a group") };
    assert!(*clip, "it still clips");
    assert!(matches!(children[1].kind, NodeKind::Path { guide: true, .. }), "a guide still");
    assert!(children[0].locked, "locked still");
}

/// `project.symbolDefinitions` and `project.patternDefinitions` list the document's definitions,
/// and the script's own that its items use.
fn lists_definitions<E: Engine>() {
    let (mut s, a, b) = document();
    patterns(&mut s, a, b);
    symbols(&mut s, b);
    let output = run::<E>(
        &mut s,
        "new SymbolItem(new SymbolDefinition(Path.circle([0, 0], 5)), [50, 50])\n\
         console.log(project.symbolDefinitions.map(d => d.key + ' ' + d.name).join(), project.patternDefinitions.map(d => d.name).join())",
    );
    assert_eq!(output, ["symbol/Box Box,null null Tiles"]);
}

/// A new definition whose patch failed reloads from the document, which doesn't have it: it's
/// empty, as a new item of a failed patch is gone.
fn failed_new_definitions_reload<E: Engine>() {
    let (s, ..) = document();
    let st = s.active().unwrap();
    let mut runtime = Runtime::<E>::with_documents().unwrap();
    let scope = runtime.create_scope(400.0, 300.0).unwrap();
    runtime.bind(&scope, st.uid, st.doc.clone(), st.selection.clone()).unwrap();
    runtime.execute(&scope, "globalThis.definition = new SymbolDefinition(Path.circle([0, 0], 5))\nnew SymbolItem(definition, [50, 50])").unwrap();
    let patch = runtime.take_patches().unwrap().remove(0);
    runtime.apply_ids(patch, &json!({}), st.doc.clone(), st.selection.clone(), true).unwrap();
    runtime.execute(&scope, "console.log(definition.key, definition.item.isEmpty())").unwrap();
    assert_eq!(runtime.take_output(), ["symbol/New Symbol true"]);
}

/// Gives `id` the effect `effect` with `params`, its own, or on its appearance item `item`.
fn effect(s: &mut Session, id: NodeId, effect: &str, params: serde_json::Value, item: Option<u64>) {
    s.execute("effect.apply", &json!({ "effect": effect, "params": params, "ids": [id.0], "item": item })).unwrap();
}

/// An object's own effects are its item's: Offset Path and Outline Stroke as Paper.js's types, with
/// all their parameters, the others by their ids.
fn reads_effects<E: Engine>() {
    let (mut s, a, _) = document();
    effect(&mut s, a, "path.offsetPath", json!({ "offset": 5 }), None);
    effect(&mut s, a, "distort.zigZag", json!({ "size": 3, "ridges": 2 }), None);
    let output = run::<E>(
        &mut s,
        &format!(
            "var effects = project.getItemByKey({}).effects\n\
             effects.forEach(function(effect) {{ console.log(effect.type, JSON.stringify(effect.parameters), effect.visible) }})",
            a.0
        ),
    );
    assert_eq!(output[0], r#"offset {"distance":5,"join":"miter","miterLimit":4} true"#);
    assert_eq!(output[1].split(' ').next(), Some("distort.zigZag"));
}

/// `previewBounds` measures what the app's geometry effects draw, those Paper.js doesn't have
/// too, and leaves raster effects out.
fn preview_bounds_follow_the_apps_effects<E: Engine>() {
    let (mut s, a, b) = document();
    effect(&mut s, a, "path.offsetPath", json!({ "offset": 5 }), None);
    effect(&mut s, b, "distort.transform", json!({ "moveH": 10 }), None);
    effect(&mut s, b, "stylize.dropShadow", json!({}), None);
    let output = run::<E>(
        &mut s,
        &format!("console.log(project.getItemByKey({}).previewBounds)\nconsole.log(project.getItemByKey({}).previewBounds)", a.0, b.0),
    );
    // Both with the half of their 1 pt stroke outside:
    assert_eq!(output, ["{ x: 4.5, y: 4.5, width: 41, height: 31 }", "{ x: 59.5, y: 9.5, width: 31, height: 21 }"]);
}

/// Objects Paper.js has no class for, such as blends, are measured with their effects too.
fn preview_bounds_of_objects_without_a_class<E: Engine>() {
    let (mut s, a, b) = document();
    let blend = NodeId(s.execute("object.blend.make", &json!({ "ids": [a.0, b.0], "steps": 2 })).unwrap()["id"].as_u64().unwrap());
    effect(&mut s, blend, "distort.transform", json!({ "moveH": 10 }), None);
    let output = run::<E>(
        &mut s,
        &format!("var item = project.getItemByKey({})\nconsole.log(item.className, item.strokeBounds, item.previewBounds)", blend.0),
    );
    assert_eq!(output, ["HostItem { x: 9.5, y: 9.5, width: 71, height: 21 } { x: 19.5, y: 9.5, width: 71, height: 21 }"]);
}

/// Installed effect plug-ins draw what scripts' effects draw too.
fn preview_bounds_of_plugin_effects<E: Engine>() {
    let (mut s, a, _) = document();
    // An effect that draws a 30 × 20 triangle at the origin:
    let path =
        craft_geom::PathData::single(craft_geom::SubPath::polyline(&[Point::new(0.0, 0.0), Point::new(30.0, 0.0), Point::new(15.0, 20.0)], true));
    let triangle = json!({ "objects": [{ "path": path }] });
    let manifest = vectorcraft_plugins::wat::manifest("test.scripts.triangle", "effect", "{}");
    let wasm = wat::parse_str(vectorcraft_plugins::wat::returning(&manifest, &triangle.to_string())).unwrap();
    s.execute("plugin.install", &json!({ "dataBase64": vectorcraft_format::base64_encode(&wasm) })).unwrap();
    effect(&mut s, a, "plugin.test.scripts.triangle", json!({}), None);
    let output = run::<E>(&mut s, &format!("var bounds = project.getItemByKey({}).previewBounds\nconsole.log(bounds.width, bounds.height)", a.0));
    // As the app measures it with Use Preview Bounds, the triangle's stroke and its miters included:
    let app = vectorcraft_effects::preview::bounds_of(&s.active().unwrap().doc, &[a], true).unwrap();
    let measured: Vec<f64> = output[0].split(' ').map(|n| n.parse().unwrap()).collect();
    assert!((measured[0] - app.width()).abs() < 1e-3 && (measured[1] - app.height()).abs() < 1e-3, "{measured:?} {app:?}");
}

/// Effects a script changes, adds or removes go back as the object's own, by the app's names, and
/// the effects on its fills and strokes stay.
fn writes_effects<E: Engine>() {
    let (mut s, a, _) = document();
    effect(&mut s, a, "path.offsetPath", json!({ "offset": 5 }), None);
    effect(&mut s, a, "distort.roughen", json!({ "size": 2 }), Some(0));
    run::<E>(
        &mut s,
        &format!(
            "var item = project.getItemByKey({})\n\
             item.effects[0].parameters.distance = 8\n\
             item.addEffect({{ type: 'distort.transform', parameters: {{ moveH: 3 }} }})",
            a.0
        ),
    );
    let n = node(&s, a);
    let own: Vec<_> = n.appearance.effects.iter().map(|e| (e.id.as_str(), e.params.clone())).collect();
    assert_eq!(own[0], ("path.offsetPath", json!({ "offset": 8, "joins": "miter", "miterLimit": 4 })));
    // A new effect has the app's defaults for what the script doesn't set:
    assert_eq!((own[1].0, &own[1].1["moveH"], &own[1].1["scaleH"]), ("distort.transform", &json!(3), &json!(100)));
    let item = n.appearance.items.iter().find(|item| !item_effects(item).is_empty()).expect("the fill keeps its effect");
    assert_eq!(item_effects(item)[0].id, "distort.roughen");
}

fn item_effects(item: &vectorcraft_doc::AppearanceItem) -> &[vectorcraft_doc::Effect] {
    match item {
        vectorcraft_doc::AppearanceItem::Fill(f) => &f.effects,
        vectorcraft_doc::AppearanceItem::Stroke(s) => &s.effects,
    }
}

/// A script's effect is its type, without what the script keeps in it, which stays when the script
/// changes the object's effects.
fn script_effects_keep_what_they_drew<E: Engine>() {
    let (mut s, a, _) = document();
    let mut object = s.execute("document.node", &json!({ "id": a.0 })).unwrap();
    object["appearance"]["effects"] =
        json!([{ "id": "script.wobble", "params": { "amount": 3, "_input": "kept", "_output": { "subpaths": [] } }, "visible": true }]);
    apply_patch(&mut s, &json!({ "replace": [object] })).unwrap();
    let output = run::<E>(
        &mut s,
        &format!(
            "var item = project.getItemByKey({})\n\
             console.log(item.effects[0].type, Object.keys(item.effects[0].parameters).join())\n\
             item.effects[0].parameters.amount = 4\n\
             item.addEffect({{ type: 'offset', parameters: {{ distance: 2 }} }})",
            a.0
        ),
    );
    assert_eq!(output, ["wobble amount"]);
    let effects = node(&s, a).appearance.effects.clone();
    assert_eq!((effects[0].id.as_str(), &effects[0].params["amount"], &effects[0].params["_input"]), ("script.wobble", &json!(4), &json!("kept")));
    assert_eq!(effects[1].id, "path.offsetPath");
}

/// Reordering an item's script effects keeps what each one drew with it: the private
/// `_input`/`_output` follow the effect to its new place, not the place it had.
fn reordered_script_effects_keep_what_they_drew<E: Engine>() {
    let (mut s, a, _) = document();
    let drawn = |x: f64| {
        serde_json::to_value(craft_geom::PathData::single(craft_geom::SubPath::polyline(
            &[Point::new(0.0, 0.0), Point::new(x, 0.0), Point::new(0.0, x)],
            true,
        )))
        .unwrap()
    };
    let (first_input, first_output) = ("first-input", drawn(10.0));
    let (second_input, second_output) = ("second-input", drawn(20.0));
    let mut object = s.execute("document.node", &json!({ "id": a.0 })).unwrap();
    object["appearance"]["effects"] = json!([
        { "id": "script.first", "params": { "amount": 1, "_input": first_input, "_output": first_output.clone() }, "visible": true },
        { "id": "script.second", "params": { "amount": 2, "_input": second_input, "_output": second_output.clone() }, "visible": true },
    ]);
    apply_patch(&mut s, &json!({ "replace": [object] })).unwrap();
    let output = run::<E>(
        &mut s,
        &format!(
            "var item = project.getItemByKey({})\n\
             var effects = item.effects\n\
             item.effects = [effects[1], effects[0]]\n\
             console.log(item.effects[0].type, item.effects[1].type)",
            a.0
        ),
    );
    assert_eq!(output, ["second first"], "the script sees its effects reordered");
    let effects = node(&s, a).appearance.effects.clone();
    assert_eq!(effects.len(), 2);
    assert_eq!(
        (effects[0].id.as_str(), &effects[0].params["amount"], &effects[0].params["_input"], &effects[0].params["_output"]),
        ("script.second", &json!(2), &json!(second_input), &second_output)
    );
    assert_eq!(
        (effects[1].id.as_str(), &effects[1].params["amount"], &effects[1].params["_input"], &effects[1].params["_output"]),
        ("script.first", &json!(1), &json!(first_input), &first_output)
    );
}

/// Reversing the returned `item.effects` list itself, instead of setting `item.effects`,
/// reorders the effects in the document too, each keeping what it drew with it.
fn reversing_the_effects_list_in_place_reorders_them_in_the_document<E: Engine>() {
    let (mut s, a, _) = document();
    let drawn = |x: f64| {
        serde_json::to_value(craft_geom::PathData::single(craft_geom::SubPath::polyline(
            &[Point::new(0.0, 0.0), Point::new(x, 0.0), Point::new(0.0, x)],
            true,
        )))
        .unwrap()
    };
    let (first_input, first_output) = ("first-input", drawn(10.0));
    let (second_input, second_output) = ("second-input", drawn(20.0));
    let mut object = s.execute("document.node", &json!({ "id": a.0 })).unwrap();
    object["appearance"]["effects"] = json!([
        { "id": "script.first", "params": { "amount": 1, "_input": first_input, "_output": first_output.clone() }, "visible": true },
        { "id": "script.second", "params": { "amount": 2, "_input": second_input, "_output": second_output.clone() }, "visible": true },
    ]);
    apply_patch(&mut s, &json!({ "replace": [object] })).unwrap();
    let output = run::<E>(
        &mut s,
        &format!(
            "var item = project.getItemByKey({})\n\
             item.effects.reverse()\n\
             console.log(item.effects[0].type, item.effects[1].type)",
            a.0
        ),
    );
    assert_eq!(output, ["second first"], "the script sees its effects reversed");
    let effects = node(&s, a).appearance.effects.clone();
    assert_eq!(effects.len(), 2);
    assert_eq!(
        (effects[0].id.as_str(), &effects[0].params["amount"], &effects[0].params["_input"], &effects[0].params["_output"]),
        ("script.second", &json!(2), &json!(second_input), &second_output)
    );
    assert_eq!(
        (effects[1].id.as_str(), &effects[1].params["amount"], &effects[1].params["_input"], &effects[1].params["_output"]),
        ("script.first", &json!(1), &json!(first_input), &first_output)
    );
}

/// Two effects of the same type share its id: swapping them keeps each one's cache with
/// its own parameters, not with the other effect of the type.
fn reordered_effects_of_the_same_type_keep_what_they_drew<E: Engine>() {
    let (mut s, a, _) = document();
    let drawn = |x: f64| {
        serde_json::to_value(craft_geom::PathData::single(craft_geom::SubPath::polyline(
            &[Point::new(0.0, 0.0), Point::new(x, 0.0), Point::new(0.0, x)],
            true,
        )))
        .unwrap()
    };
    let (first_output, second_output) = (drawn(10.0), drawn(20.0));
    let mut object = s.execute("document.node", &json!({ "id": a.0 })).unwrap();
    object["appearance"]["effects"] = json!([
        { "id": "script.wobble", "params": { "amount": 1, "_input": "one", "_output": first_output.clone() }, "visible": true },
        { "id": "script.wobble", "params": { "amount": 2, "_input": "two", "_output": second_output.clone() }, "visible": true },
    ]);
    apply_patch(&mut s, &json!({ "replace": [object] })).unwrap();
    let output = run::<E>(
        &mut s,
        &format!(
            "var item = project.getItemByKey({})\n\
             var effects = item.effects\n\
             item.effects = [effects[1], effects[0]]\n\
             console.log(item.effects[0].parameters.amount, item.effects[1].parameters.amount)",
            a.0
        ),
    );
    assert_eq!(output, ["2 1"], "the script sees its effects swapped");
    let effects = node(&s, a).appearance.effects.clone();
    assert_eq!(
        (effects[0].id.as_str(), &effects[0].params["amount"], &effects[0].params["_input"], &effects[0].params["_output"]),
        ("script.wobble", &json!(2), &json!("two"), &second_output)
    );
    assert_eq!(
        (effects[1].id.as_str(), &effects[1].params["amount"], &effects[1].params["_input"], &effects[1].params["_output"]),
        ("script.wobble", &json!(1), &json!("one"), &first_output)
    );
}

/// An effect whose parameters changed and that then swaps places doesn't take what a later
/// effect matches exactly: that effect keeps its own `_input` and `_output`.
fn changing_an_effect_and_swapping_keeps_the_other_effects_cache<E: Engine>() {
    let (mut s, a, _) = document();
    let drawn = |x: f64| {
        serde_json::to_value(craft_geom::PathData::single(craft_geom::SubPath::polyline(
            &[Point::new(0.0, 0.0), Point::new(x, 0.0), Point::new(0.0, x)],
            true,
        )))
        .unwrap()
    };
    let (first_output, second_output) = (drawn(10.0), drawn(20.0));
    let mut object = s.execute("document.node", &json!({ "id": a.0 })).unwrap();
    object["appearance"]["effects"] = json!([
        { "id": "script.wobble", "params": { "amount": 1, "_input": "one", "_output": first_output.clone() }, "visible": true },
        { "id": "script.wobble", "params": { "amount": 2, "_input": "two", "_output": second_output.clone() }, "visible": true },
    ]);
    apply_patch(&mut s, &json!({ "replace": [object] })).unwrap();
    let output = run::<E>(
        &mut s,
        &format!(
            "var item = project.getItemByKey({})\n\
             item.effects[1].parameters.amount = 5\n\
             var effects = item.effects\n\
             item.effects = [effects[1], effects[0]]\n\
             console.log(item.effects[0].parameters.amount, item.effects[1].parameters.amount)",
            a.0
        ),
    );
    assert_eq!(output, ["5 1"], "the script sees its effects swapped");
    let effects = node(&s, a).appearance.effects.clone();
    assert_eq!(
        (effects[1].id.as_str(), &effects[1].params["amount"], &effects[1].params["_input"], &effects[1].params["_output"]),
        ("script.wobble", &json!(1), &json!("one"), &first_output)
    );
    assert_eq!((effects[0].id.as_str(), &effects[0].params["amount"], &effects[0].params["_input"]), ("script.wobble", &json!(5), &json!(null)));
}

/// Swapping a script effect with a raster effect keeps what the script effect drew: the
/// raster doesn't change its input, so while its fingerprint is what it drew from, the app
/// still draws its `_output`, also once no script runs to draw it again.
fn swapping_a_script_effect_with_a_raster_effect_keeps_what_it_drew<E: Engine>() {
    let (mut s, a, _) = document();
    let triangle =
        craft_geom::PathData::single(craft_geom::SubPath::polyline(&[Point::new(0.0, 0.0), Point::new(10.0, 0.0), Point::new(0.0, 10.0)], true));
    let output = serde_json::to_value(&triangle).unwrap();
    let give = |s: &mut Session, effects: Value| {
        let mut object = s.execute("document.node", &json!({ "id": a.0 })).unwrap();
        object["appearance"]["effects"] = effects;
        apply_patch(s, &json!({ "replace": [object] })).unwrap();
    };
    give(&mut s, json!([{ "id": "script.wobble", "params": { "amount": 1, "_output": output.clone() }, "visible": true }]));
    let inputs = vectorcraft_effects::script::inputs(&node(&s, a));
    assert_eq!(inputs.len(), 1, "the wobble has an input");
    let input = inputs[0].fingerprint.clone();
    give(&mut s, json!([{ "id": "script.wobble", "params": { "amount": 1, "_input": input.clone(), "_output": output.clone() }, "visible": true }]));
    effect(&mut s, a, "stylize.dropShadow", json!({}), None);
    let swapped = run::<E>(
        &mut s,
        &format!(
            "var item = project.getItemByKey({})\n\
             var effects = item.effects\n\
             item.effects = [effects[1], effects[0]]\n\
             console.log(item.effects[0].type, item.effects[1].type)",
            a.0
        ),
    );
    assert_eq!(swapped, ["stylize.dropShadow wobble"], "the script sees the effects swapped");
    let n = node(&s, a);
    let effects = n.appearance.effects.clone();
    assert_eq!(effects.iter().map(|e| e.id.as_str()).collect::<Vec<_>>(), ["stylize.dropShadow", "script.wobble"]);
    assert_eq!(effects[1].params["_input"], json!(input), "the wobble keeps the fingerprint it drew from");
    assert_eq!(effects[1].params["_output"], output, "and what it drew");
    let drawn = vectorcraft_effects::preview::drawn_art(&s.active().unwrap().doc.symbol_boxes(), &n).expect("the wobble still draws");
    assert_eq!(drawn.geometric_bounds(), triangle.bounds(), "the object draws what the wobble drew");
}

/// A script effect's colour parameter reaches its `onApply()` as a colour Paper.js can set as a
/// fill, whether it is the default (a hex string, or a Paper.js `Color`), a stored hex string or
/// a stored colour object: the art's fill after the assignment is the colour drawn.
fn script_effect_colours_reach_on_apply<E: Engine>() {
    let (mut s, a, b) = document();
    let st = s.active().unwrap();
    let mut runtime = Runtime::<E>::with_documents().unwrap();
    let scope = runtime.create_scope(400.0, 300.0).unwrap();
    runtime.bind(&scope, st.uid, st.doc.clone(), st.selection.clone()).unwrap();
    runtime
        .execute(
            &scope,
            "new Effect({ type: 'tintdefault', label: 'Tint', parameters: { tint: { type: 'color', value: '#ff0000' } }, onApply: function(event) { event.art.fillColor = this.parameters.tint; console.log('default', event.art.fillColor.red, event.art.fillColor.green, event.art.fillColor.blue); return event.art; } })\n\
             new Effect({ type: 'tintpaper', label: 'Tint', parameters: { tint: { type: 'color', value: new Color(0, 1, 0) } }, onApply: function(event) { event.art.fillColor = this.parameters.tint; console.log('paper', event.art.fillColor.red, event.art.fillColor.green, event.art.fillColor.blue); return event.art; } })",
        )
        .unwrap();
    let give = |s: &mut Session, id: NodeId, effect: &str, params: serde_json::Value| {
        let mut object = s.execute("document.node", &json!({ "id": id.0 })).unwrap();
        object["appearance"]["effects"] = json!([{ "id": effect, "params": params, "visible": true }]);
        apply_patch(s, &json!({ "replace": [object] })).unwrap();
    };
    // Neither object has a stored tint: each draws with its effect's default.
    give(&mut s, a, "script.tintdefault", json!({}));
    give(&mut s, b, "script.tintpaper", json!({}));
    let st = s.active().unwrap();
    runtime.bind(&scope, st.uid, st.doc.clone(), st.selection.clone()).unwrap();
    assert!(runtime.effect_outputs(&scope).unwrap().is_some(), "the effects draw with their defaults");
    assert_eq!(runtime.take_output(), ["default 1 0 0", "paper 0 1 0"]);
    // Stored values, as a hex string and as a colour object: still colours Paper.js can set.
    give(&mut s, a, "script.tintdefault", json!({ "tint": "#0000ff" }));
    give(&mut s, b, "script.tintpaper", json!({ "tint": { "model": "rgb", "r": 1, "g": 0, "b": 0 } }));
    let st = s.active().unwrap();
    runtime.bind(&scope, st.uid, st.doc.clone(), st.selection.clone()).unwrap();
    assert!(runtime.effect_outputs(&scope).unwrap().is_some(), "the effects draw again with their stored colours");
    assert_eq!(runtime.take_output(), ["default 0 0 1", "paper 1 0 0"]);
}

/// Groups' effects go back too, which Paper.js doesn't export with their content.
fn writes_effects_of_groups<E: Engine>() {
    let (mut s, a, b) = document();
    s.execute("select.set", &json!({ "ids": [a.0, b.0] })).unwrap();
    let group = NodeId(s.execute("object.group", &json!({})).unwrap()["id"].as_u64().unwrap());
    run::<E>(&mut s, &format!("project.getItemByKey({}).addEffect({{ type: 'offset', parameters: {{ distance: 3 }} }})", group.0));
    let effects: Vec<_> = node(&s, group).appearance.effects.iter().map(|e| (e.id.clone(), e.params["offset"].clone())).collect();
    assert_eq!(effects, [("path.offsetPath".to_string(), json!(3))]);
}

/// Effects a script doesn't change stay as they are, parameters of any name included, when it
/// changes something else of their object.
fn untouched_effects_stay<E: Engine>() {
    let (mut s, a, _) = document();
    effect(&mut s, a, "path.offsetPath", json!({ "offset": 5 }), None);
    effect(&mut s, a, "pixelate.mezzotint", json!({ "type": "coarseDots" }), None);
    let before = node(&s, a).appearance.effects.clone();
    run::<E>(&mut s, &format!("var item = project.getItemByKey({})\nitem.opacity = 0.5\nitem.effects[1].visible = true", a.0));
    let n = node(&s, a);
    assert_eq!(n.opacity, 0.5);
    assert_eq!(n.appearance.effects, before);
}

/// What scripts keep in `item.data` goes into the object's data, each value as JSON, and comes back
/// to them, also when they change it in place. The values they didn't change stay as they were, so
/// an SVG's data-* attributes read as strings and stay text.
fn data_goes_both_ways<E: Engine>() {
    let (mut s, a, _) = document();
    s.execute("select.set", &json!({"ids": [a.0]})).unwrap();
    s.execute("object.setProps", &json!({"data": {"pivot": "60,100", "z": "3"}})).unwrap();
    let data = |s: &Session, id: NodeId| node(s, id).extras().attrs.as_deref().map(|a| a.data.clone()).unwrap_or_default();
    let pair = |k: &str, v: &str| (k.to_string(), v.to_string());
    let output = run::<E>(
        &mut s,
        &format!(
            "var item = project.getItemByKey({})\n\
             console.log(typeof item.data.pivot, typeof item.data.z)\n\
             item.data.profile = {{ width: 3, stops: [0, 1] }}\n\
             delete item.data.z\n\
             new Group({{ data: {{ outlineOf: {} }} }})",
            a.0, a.0
        ),
    );
    assert_eq!(output, ["string number"]);
    assert_eq!(data(&s, a), [pair("pivot", "60,100"), pair("profile", r#"{"stops":[0,1],"width":3}"#)]);
    let group = s.active().unwrap().doc.layers[0].children().unwrap().last().unwrap().id;
    assert_eq!(data(&s, group), [pair("outlineOf", &a.0.to_string())]);
    let output = run::<E>(&mut s, &format!("console.log(project.getItemByKey({}).data.profile.stops[1])", a.0));
    assert_eq!(output, ["1"], "read again");
}

/// A change of what the document doesn't keep, a path's stroke profile, is no change: the script
/// has no patch to send, so its effects draw in that turn.
fn changes_the_document_cant_keep_change_nothing<E: Engine>() {
    let (s, a, _) = document();
    let st = s.active().unwrap();
    let mut runtime = Runtime::<E>::with_documents().unwrap();
    let scope = runtime.create_scope(400.0, 300.0).unwrap();
    runtime.bind(&scope, st.uid, st.doc.clone(), st.selection.clone()).unwrap();
    runtime.execute(&scope, &format!("project.getItemByKey({}).strokeProfile = [{{ offset: 10, width: 2 }}]", a.0)).unwrap();
    assert!(runtime.take_patches().unwrap().is_empty());
}

/// A script's new items take their effects into the document.
fn new_items_have_effects<E: Engine>() {
    let (mut s, ..) = document();
    run::<E>(
        &mut s,
        "Path.rectangle({ point: [0, 0], size: [10, 10], fillColor: 'red', effects: [{ type: 'offset', parameters: { distance: 2 } }] })",
    );
    let doc = &s.active().unwrap().doc;
    let added = doc.layers[0].children().unwrap().last().unwrap();
    let effects: Vec<_> = added.appearance.effects.iter().map(|e| (e.id.as_str(), e.params.clone())).collect();
    assert_eq!(effects, [("path.offsetPath", json!({ "offset": 2, "joins": "miter", "miterLimit": 4 }))]);
}

/// A symbol whose art changes in the document changes in the definition the script holds, and its
/// instances and what holds them are measured again.
fn changed_symbols_reload<E: Engine>() {
    let (mut s, a, _) = document();
    let (first, _) = symbols(&mut s, a);
    let st = s.active().unwrap();
    let mut runtime = Runtime::<E>::with_documents().unwrap();
    let scope = runtime.create_scope(400.0, 300.0).unwrap();
    runtime.bind(&scope, st.uid, st.doc.clone(), st.selection.clone()).unwrap();
    runtime.execute(&scope, &format!("globalThis.first = project.getItemByKey({})\nglobalThis.definition = first.definition", first.0)).unwrap();
    let mut doc = (*st.doc).clone();
    let mut art = (*doc.symbols[0].art).clone();
    art.transform(Affine::scale(2.0), false);
    doc.symbols[0].art = Arc::new(art);
    runtime.bind(&scope, st.uid, Arc::new(doc), st.selection.clone()).unwrap();
    runtime
        .execute(&scope, "console.log(definition === first.definition, first.bounds.width, first.bounds.height, project.activeLayer.bounds)")
        .unwrap();
    // The art of 40 × 40 with its stroke of 1, stretched by 1.5, and the layer measured again
    // around both instances, now 60 × 40 (without strokes) at their centres, 25, 20 and 200, 150:
    assert_eq!(runtime.take_output(), ["true 61.5 41 { x: -5, y: 0, width: 235, height: 170 }"]);
}

/// Two documents in one runtime: each is a project of the scope, the active one `paper.project`.
/// An item of the first reads the first document after the second became active, and the changes
/// in each go back as a patch of their own document.
fn each_document_is_a_project<E: Engine>() {
    let (mut s, a, _) = document();
    s.execute("file.new", &json!({"width": 400, "height": 300})).unwrap();
    s.execute("shape.ellipse", &json!({"x": 10, "y": 10, "width": 30, "height": 30})).unwrap();
    let [first, second] = [0, 1].map(|i| s.documents()[i].uid);
    let mut runtime = Runtime::<E>::with_documents().unwrap();
    let scope = runtime.create_scope(400.0, 300.0).unwrap();
    let bind = |runtime: &mut Runtime<E>, s: &Session, uid| {
        let st = s.documents().iter().find(|d| d.uid == uid).unwrap();
        runtime.bind(&scope, uid, st.doc.clone(), st.selection.clone()).unwrap();
    };
    bind(&mut runtime, &s, first);
    runtime
        .execute(&scope, "globalThis.layer = paper.project.activeLayer\nglobalThis.current = function() { return [project === paper.project, view === paper.view] }")
        .unwrap();
    bind(&mut runtime, &s, second);
    runtime
        .execute(
            &scope,
            "console.log(paper.projects.length, paper.project === layer.project, paper.project.activeLayer.children.length, layer.children.length)\n\
             layer.firstChild.position += [10, 0]\n\
             paper.project.activeLayer.firstChild.remove()",
        )
        .unwrap();
    assert_eq!(runtime.take_output(), ["2 false 1 2"], "the first document's layer reads the first document");
    runtime.execute(&scope, "console.log(current().join(' '))").unwrap();
    assert_eq!(runtime.take_output(), ["true true"], "the script's `project` and `view` are the active ones, also in code it ran before");
    let patches = runtime.take_patches().unwrap();
    assert_eq!(patches.iter().map(|p| p.uid).collect::<Vec<_>>(), [second, first], "the active document's patch comes first");
    for patch in patches {
        let index = s.documents().iter().position(|d| d.uid == patch.uid).unwrap();
        s.set_active(index);
        apply_patch(&mut s, &patch.params).unwrap();
    }
    assert!(s.documents()[1].doc.layers[0].children().unwrap().is_empty(), "the ellipse went from the second document");
    let moved = s.documents()[0].doc.node(a).unwrap().geometric_bounds().unwrap();
    assert_eq!(moved.x0, 20.0, "the rectangle moved in the first");
}

/// Switching documents tells their projects, and a turn in the same document doesn't.
fn a_switch_tells_the_projects<E: Engine>() {
    let (mut s, _, _) = document();
    s.execute("file.new", &json!({"width": 400, "height": 300})).unwrap();
    let [first, second] = [0, 1].map(|i| s.documents()[i].uid);
    let mut runtime = Runtime::<E>::with_documents().unwrap();
    let scope = runtime.create_scope(400.0, 300.0).unwrap();
    let bind = |runtime: &mut Runtime<E>, s: &Session, uid| {
        let st = s.documents().iter().find(|d| d.uid == uid).unwrap();
        runtime.bind(&scope, uid, st.doc.clone(), st.selection.clone()).unwrap();
    };
    bind(&mut runtime, &s, first);
    bind(&mut runtime, &s, second);
    runtime
        .execute(
            &scope,
            "paper.projects.forEach(function(project, i) {\n\
             project.onActivate = function(previous) { console.log('activate', i, paper.projects.indexOf(previous)) }\n\
             project.onDeactivate = function() { console.log('deactivate', i) }\n\
             })",
        )
        .unwrap();
    bind(&mut runtime, &s, second);
    assert!(runtime.take_output().is_empty(), "the active document's next turn switches nothing");
    bind(&mut runtime, &s, first);
    assert_eq!(runtime.take_output(), ["deactivate 1", "activate 0 1"]);
}

/// An item a script moves to another document's project leaves its own document and is new in
/// the other, where no other object changes.
fn items_move_between_documents<E: Engine>() {
    let (mut s, a, _b) = document();
    s.execute("file.new", &json!({"width": 400, "height": 300})).unwrap();
    s.execute("shape.ellipse", &json!({"x": 10, "y": 10, "width": 30, "height": 30})).unwrap();
    let [first, second] = [0, 1].map(|i| s.documents()[i].uid);
    let before = s.documents()[1].doc.layers[0].children().unwrap().clone();
    let mut runtime = Runtime::<E>::with_documents().unwrap();
    let scope = runtime.create_scope(400.0, 300.0).unwrap();
    let bind = |runtime: &mut Runtime<E>, s: &Session, uid| {
        let st = s.documents().iter().find(|d| d.uid == uid).unwrap();
        runtime.bind(&scope, uid, st.doc.clone(), st.selection.clone()).unwrap();
    };
    bind(&mut runtime, &s, first);
    runtime.execute(&scope, "globalThis.rectangle = paper.project.activeLayer.lastChild").unwrap();
    bind(&mut runtime, &s, second);
    runtime.execute(&scope, "paper.project.activeLayer.addChild(rectangle)").unwrap();
    for patch in runtime.take_patches().unwrap() {
        let index = s.documents().iter().position(|d| d.uid == patch.uid).unwrap();
        s.set_active(index);
        apply_patch(&mut s, &patch.params).unwrap();
    }
    let layer = |s: &Session, i: usize| s.documents()[i].doc.layers[0].children().unwrap().clone();
    assert_eq!(layer(&s, 0).iter().map(|n| n.id).collect::<Vec<_>>(), [a], "the rectangle left the first document");
    let moved = layer(&s, 1);
    assert_eq!(moved.len(), 2);
    assert_eq!(moved[0], before[0], "the ellipse is as it was");
    assert_ne!(moved[1].id, before[0].id, "the rectangle is new in the second document");
    let bounds = moved[1].geometric_bounds().unwrap();
    assert_eq!((bounds.x0, bounds.y0, bounds.width(), bounds.height()), (50.0, 10.0, 30.0, 20.0), "where it was: {bounds:?}");
}

/// An item a script moves to another document without touching it arrives there as it was: the
/// extra fill under its own, which Paper.js never showed, stays.
fn an_item_moved_to_another_document_keeps_its_extra_fill<E: Engine>() {
    let (mut s, a, b) = document();
    let extra = Paint::solid(Color::rgb(0.0, 0.0, 1.0));
    let top = extra_fill_under(&mut s, b, extra.clone());
    assert_eq!(fills(&node(&s, b)), [extra.clone(), top.clone()], "the extra fill is there before the script runs");
    s.execute("file.new", &json!({"width": 400, "height": 300})).unwrap();
    s.execute("shape.ellipse", &json!({"x": 10, "y": 10, "width": 30, "height": 30})).unwrap();
    let [first, second] = [0, 1].map(|i| s.documents()[i].uid);
    let before = s.documents()[1].doc.layers[0].children().unwrap().clone();
    let mut runtime = Runtime::<E>::with_documents().unwrap();
    let scope = runtime.create_scope(400.0, 300.0).unwrap();
    bind(&mut runtime, &scope, &s, first);
    runtime.execute(&scope, "globalThis.rectangle = paper.project.activeLayer.lastChild").unwrap();
    bind(&mut runtime, &scope, &s, second);
    runtime.execute(&scope, "paper.project.activeLayer.addChild(rectangle)").unwrap();
    apply_patches(&mut runtime, &mut s);
    let layer = |s: &Session, i: usize| s.documents()[i].doc.layers[0].children().unwrap().clone();
    assert_eq!(layer(&s, 0).iter().map(|n| n.id).collect::<Vec<_>>(), [a], "the rectangle left the first document");
    let moved = layer(&s, 1);
    assert_eq!(moved.len(), 2);
    assert_eq!(moved[0], before[0], "the ellipse is as it was");
    assert_ne!(moved[1].id, before[0].id, "the rectangle is new in the second document");
    assert_eq!(fills(&moved[1]), [extra, top], "the extra fill under its own is still there");
    let bounds = moved[1].geometric_bounds().unwrap();
    assert_eq!((bounds.x0, bounds.y0, bounds.width(), bounds.height()), (50.0, 10.0, 30.0, 20.0), "where it was: {bounds:?}");
}

/// An item moved unchanged keeps its extra fill even when another object in its document looks
/// exactly like it as Paper.js shows it.
fn an_item_moved_unchanged_keeps_its_extra_fill_beside_a_twin<E: Engine>() {
    let (mut s, a, b) = document();
    let twin = NodeId(s.execute("shape.rectangle", &json!({"x": 50, "y": 10, "width": 30, "height": 20})).unwrap()["id"].as_u64().unwrap());
    let extra = Paint::solid(Color::rgb(0.0, 0.0, 1.0));
    let top = extra_fill_under(&mut s, b, extra.clone());
    assert_eq!(fills(&node(&s, b)), [extra.clone(), top.clone()], "the extra fill is there before the script runs");
    let twin_fills = fills(&node(&s, twin));
    assert_eq!(twin_fills.len(), 1, "the twin has only its own fill");
    assert_eq!(twin_fills[0], top, "the twin has only its own fill");
    s.execute("file.new", &json!({"width": 400, "height": 300})).unwrap();
    s.execute("shape.ellipse", &json!({"x": 10, "y": 10, "width": 30, "height": 30})).unwrap();
    let [first, second] = [0, 1].map(|i| s.documents()[i].uid);
    let mut runtime = Runtime::<E>::with_documents().unwrap();
    let scope = runtime.create_scope(400.0, 300.0).unwrap();
    bind(&mut runtime, &scope, &s, first);
    runtime.execute(&scope, &format!("globalThis.rectangle = paper.project.getItemByKey({})", b.0)).unwrap();
    bind(&mut runtime, &scope, &s, second);
    runtime.execute(&scope, "paper.project.activeLayer.addChild(rectangle)").unwrap();
    apply_patches(&mut runtime, &mut s);
    let layer = |s: &Session, i: usize| s.documents()[i].doc.layers[0].children().unwrap().clone();
    assert_eq!(layer(&s, 0).iter().map(|n| n.id).collect::<Vec<_>>(), [a, twin], "the twin stayed in the first document");
    let moved = layer(&s, 1);
    assert_eq!(moved.len(), 2);
    assert_eq!(fills(moved.last().unwrap()), [extra, top], "the extra fill under its own is still there");
}

/// An item a script makes in a document by importing another document's item as Paper.js has it
/// does not take that item's extra fill: it never was that item.
fn an_item_created_from_another_documents_item_does_not_take_its_extra_fill<E: Engine>() {
    let (mut s, _a, b) = document();
    let extra = Paint::solid(Color::rgb(0.0, 0.0, 1.0));
    let top = extra_fill_under(&mut s, b, extra.clone());
    s.execute("file.new", &json!({"width": 400, "height": 300})).unwrap();
    s.execute("shape.ellipse", &json!({"x": 10, "y": 10, "width": 30, "height": 30})).unwrap();
    let [first, second] = [0, 1].map(|i| s.documents()[i].uid);
    let mut runtime = Runtime::<E>::with_documents().unwrap();
    let scope = runtime.create_scope(400.0, 300.0).unwrap();
    bind(&mut runtime, &scope, &s, first);
    runtime.execute(&scope, "globalThis.rectangle = paper.project.activeLayer.lastChild").unwrap();
    bind(&mut runtime, &scope, &s, second);
    runtime.execute(&scope, "paper.project.activeLayer.importJson(rectangle.exportJson())").unwrap();
    apply_patches(&mut runtime, &mut s);
    let layer = s.documents()[1].doc.layers[0].children().unwrap().clone();
    assert_eq!(layer.len(), 2, "the import is new in the second document");
    let created_fills = fills(layer.last().unwrap());
    assert_eq!(created_fills.len(), 1, "only its own fill, not the original's extra one");
    assert_eq!(created_fills[0], top, "only its own fill, not the original's extra one");
    assert_eq!(fills(s.documents()[0].doc.node(b).unwrap()), [extra, top], "the original keeps its extra fill where it is");
}

/// An item moved unchanged whose extra fill is a pattern of its own document does not carry that
/// fill to the other document, where a different pattern of the same name waits: it goes in as
/// Paper.js has it, without the extra fill.
fn a_moved_item_with_a_pattern_extra_fill_does_not_take_the_targets_pattern<E: Engine>() {
    let (mut s, a, b) = document();
    s.execute("object.pattern.make", &json!({"ids": [a.0], "name": "Dots", "width": 40, "height": 20, "edit": false})).unwrap();
    let pattern = Paint::Pattern { pattern: "Dots".into(), xf: Affine::IDENTITY };
    let top = extra_fill_under(&mut s, b, pattern.clone());
    assert_eq!(fills(&node(&s, b)), [pattern, top.clone()], "the pattern fill is under its own before the script runs");
    s.execute("file.new", &json!({"width": 400, "height": 300})).unwrap();
    let ellipse = NodeId(s.execute("shape.ellipse", &json!({"x": 10, "y": 10, "width": 30, "height": 30})).unwrap()["id"].as_u64().unwrap());
    s.execute("object.pattern.make", &json!({"ids": [ellipse.0], "name": "Dots", "width": 40, "height": 20, "edit": false})).unwrap();
    let dots = |i: usize| s.documents()[i].doc.pattern("Dots").unwrap().art[0].geometric_bounds().unwrap();
    assert_ne!(dots(0), dots(1), "the same name is a different pattern in each document");
    let [first, second] = [0, 1].map(|i| s.documents()[i].uid);
    let mut runtime = Runtime::<E>::with_documents().unwrap();
    let scope = runtime.create_scope(400.0, 300.0).unwrap();
    bind(&mut runtime, &scope, &s, first);
    runtime.execute(&scope, &format!("globalThis.rectangle = paper.project.getItemByKey({})", b.0)).unwrap();
    bind(&mut runtime, &scope, &s, second);
    runtime.execute(&scope, "paper.project.activeLayer.addChild(rectangle)").unwrap();
    apply_patches(&mut runtime, &mut s);
    assert_eq!(s.documents()[0].doc.layers[0].children().unwrap().len(), 1, "the rectangle left the first document");
    let moved = s.documents()[1].doc.layers[0].children().unwrap().last().unwrap();
    let moved_fills = fills(moved);
    assert_eq!(moved_fills.len(), 1, "only its own fill, not the first document's pattern under it");
    assert_eq!(moved_fills[0], top, "only its own fill, not the first document's pattern under it");
}

/// A raster a script makes of an image from the web goes in once the image has loaded, in a later
/// turn, as it arrives after the turn the raster is made in.
fn rasters_go_in_once_their_images_load<E: Engine>() {
    let (mut s, ..) = document();
    let mut png = Vec::new();
    let rgba = image::RgbaImage::from_raw(2, 1, vec![255, 0, 0, 255, 0, 0, 255, 255]).unwrap();
    rgba.write_to(&mut std::io::Cursor::new(&mut png), image::ImageFormat::Png).unwrap();
    // A server for the one request, which answers once it has read it:
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let address = format!("http://{}", listener.local_addr().unwrap());
    std::thread::spawn(move || {
        use std::io::{BufRead, Write};
        let mut stream = listener.incoming().next().unwrap().unwrap();
        let mut reader = std::io::BufReader::new(stream.try_clone().unwrap());
        let mut line = String::new();
        while reader.read_line(&mut line).unwrap() > 2 {
            line.clear();
        }
        write!(stream, "HTTP/1.1 200 OK\r\ncontent-type: image/png\r\ncontent-length: {}\r\n\r\n", png.len()).unwrap();
        stream.write_all(&png).unwrap();
    });
    let st = s.active().unwrap();
    let mut runtime = Runtime::<E>::with_documents().unwrap();
    let scope = runtime.create_scope(400.0, 300.0).unwrap();
    runtime.bind(&scope, st.uid, st.doc.clone(), st.selection.clone()).unwrap();
    runtime.execute(&scope, &format!("new Raster('{address}/photo.png', [100, 50])")).unwrap();
    let turn = |s: &mut Session, runtime: &mut Runtime<E>| {
        for patch in runtime.take_patches().unwrap() {
            let result = apply_patch(s, &patch.params).unwrap();
            let st = s.active().unwrap();
            runtime.apply_ids(patch, &result, st.doc.clone(), st.selection.clone(), false).unwrap();
        }
        s.active().unwrap().doc.layers[0].children().unwrap().len()
    };
    assert_eq!(turn(&mut s, &mut runtime), 2, "not yet, while it loads");
    let start = std::time::Instant::now();
    while turn(&mut s, &mut runtime) < 3 && start.elapsed() < std::time::Duration::from_secs(2) {
        std::thread::sleep(std::time::Duration::from_millis(5));
        runtime.run_timers().unwrap();
    }
    assert_eq!(runtime.take_output(), Vec::<String>::new());
    let added = s.active().unwrap().doc.layers[0].children().unwrap().last().unwrap().clone();
    assert_eq!(added.geometric_bounds().unwrap(), Rect::new(99.0, 49.5, 101.0, 50.5));
    assert_eq!(pixels(&s, added.id), [[255, 0, 0, 255], [0, 0, 255, 255]]);
}

/// An image a script moves to another document takes its pixels along, where it was.
fn images_move_between_documents<E: Engine>() {
    let (mut s, ..) = document();
    let id = image(&mut s);
    let (bounds, before) = (node(&s, id).geometric_bounds().unwrap(), pixels(&s, id));
    s.execute("file.new", &json!({"width": 400, "height": 300})).unwrap();
    let [first, second] = [0, 1].map(|i| s.documents()[i].uid);
    let mut runtime = Runtime::<E>::with_documents().unwrap();
    let scope = runtime.create_scope(400.0, 300.0).unwrap();
    let bind = |runtime: &mut Runtime<E>, s: &Session, uid| {
        let st = s.documents().iter().find(|d| d.uid == uid).unwrap();
        runtime.bind(&scope, uid, st.doc.clone(), st.selection.clone()).unwrap();
    };
    bind(&mut runtime, &s, first);
    runtime.execute(&scope, &format!("globalThis.raster = paper.project.getItemByKey({})", id.0)).unwrap();
    bind(&mut runtime, &s, second);
    runtime.execute(&scope, "paper.project.activeLayer.addChild(raster)").unwrap();
    for patch in runtime.take_patches().unwrap() {
        let index = s.documents().iter().position(|d| d.uid == patch.uid).unwrap();
        s.set_active(index);
        apply_patch(&mut s, &patch.params).unwrap();
    }
    s.set_active(1);
    let moved = s.active().unwrap().doc.layers[0].children().unwrap()[0].clone();
    assert_eq!(moved.geometric_bounds().unwrap(), bounds);
    assert_eq!(pixels(&s, moved.id), before);
}

/// A symbol instance a script moves to another document takes a copy of its symbol along, a new
/// symbol there; its own document keeps the symbol and its other instances as they were.
/// Items that use one symbol, moved to another document in two operations, each take a copy of it
/// along, named apart; moved in one, they share one.
fn separate_moves_take_separate_copies<E: Engine>() {
    let (mut s, a, _) = document();
    let (first, second) = symbols(&mut s, a);
    s.execute("file.new", &json!({"width": 400, "height": 300})).unwrap();
    let [one, two] = [0, 1].map(|i| s.documents()[i].uid);
    let mut runtime = Runtime::<E>::with_documents().unwrap();
    let scope = runtime.create_scope(400.0, 300.0).unwrap();
    let bind = |runtime: &mut Runtime<E>, s: &Session, uid| {
        let st = s.documents().iter().find(|d| d.uid == uid).unwrap();
        runtime.bind(&scope, uid, st.doc.clone(), st.selection.clone()).unwrap();
    };
    bind(&mut runtime, &s, one);
    runtime.execute(&scope, &format!("globalThis.instances = [{}, {}].map(key => paper.project.getItemByKey(key))", first.0, second.0)).unwrap();
    bind(&mut runtime, &s, two);
    runtime.execute(&scope, "paper.project.activeLayer.addChild(instances[0])\npaper.project.activeLayer.addChild(instances[1])").unwrap();
    for patch in runtime.take_patches().unwrap() {
        let index = s.documents().iter().position(|d| d.uid == patch.uid).unwrap();
        s.set_active(index);
        apply_patch(&mut s, &patch.params).unwrap();
    }
    let to = &s.documents()[1].doc;
    let names: Vec<&str> = to.symbols.iter().map(|s| s.name.as_str()).collect();
    assert_eq!(names.len(), 2, "two copies: {names:?}");
    assert_ne!(names[0], names[1]);
    let used: Vec<String> = to.layers[0]
        .children()
        .unwrap()
        .iter()
        .map(|n| match &n.kind {
            NodeKind::SymbolInstance { symbol, .. } => symbol.clone(),
            _ => panic!("an instance"),
        })
        .collect();
    assert_eq!(used, names, "each instance its own");
}

fn moved_items_take_their_symbols_along<E: Engine>() {
    let (mut s, a, _) = document();
    let (first, second) = symbols(&mut s, a);
    s.execute("file.new", &json!({"width": 400, "height": 300})).unwrap();
    let [one, two] = [0, 1].map(|i| s.documents()[i].uid);
    let symbol_before = s.documents()[0].doc.symbol("Box").unwrap().clone();
    let mut runtime = Runtime::<E>::with_documents().unwrap();
    let scope = runtime.create_scope(400.0, 300.0).unwrap();
    let bind = |runtime: &mut Runtime<E>, s: &Session, uid| {
        let st = s.documents().iter().find(|d| d.uid == uid).unwrap();
        runtime.bind(&scope, uid, st.doc.clone(), st.selection.clone()).unwrap();
    };
    bind(&mut runtime, &s, one);
    runtime.execute(&scope, &format!("globalThis.instance = paper.project.getItemByKey({})", first.0)).unwrap();
    bind(&mut runtime, &s, two);
    runtime.execute(&scope, "paper.project.activeLayer.addChild(instance)").unwrap();
    for patch in runtime.take_patches().unwrap() {
        let index = s.documents().iter().position(|d| d.uid == patch.uid).unwrap();
        s.set_active(index);
        apply_patch(&mut s, &patch.params).unwrap();
    }
    let (from, to) = (&s.documents()[0].doc, &s.documents()[1].doc);
    assert!(from.node(first).is_none(), "the instance left its document");
    assert!(from.node(second).is_some(), "the other one stayed");
    assert_eq!(from.symbols, std::slice::from_ref(&symbol_before), "with the symbol as it was");
    assert_eq!(to.symbols.len(), 1, "a copy of the symbol: {:?}", to.symbols.iter().map(|s| &s.name).collect::<Vec<_>>());
    assert_eq!(to.symbols[0].name, "Box", "named after its symbol");
    let moved = to.layers[0].children().unwrap();
    let [moved] = moved.as_slice() else { panic!("one instance: {moved:?}") };
    let NodeKind::SymbolInstance { symbol, .. } = &moved.kind else { panic!("an instance") };
    assert_eq!(symbol, &to.symbols[0].name, "of the copy");
    let (copy, original) = (to.symbols[0].art.geometric_bounds().unwrap(), symbol_before.art.geometric_bounds().unwrap());
    let corners = |r: Rect| [r.x0, r.y0, r.x1, r.y1];
    assert!(corners(copy).iter().zip(corners(original)).all(|(a, b)| (a - b).abs() < 1e-9), "the same art: {copy:?} {original:?}");
    // The symbol stays its document's own: a change of it is that document's, not the copy's.
    bind(&mut runtime, &s, one);
    runtime.execute(&scope, "paper.project.symbolDefinitions[0].item.scale(2)").unwrap();
    for patch in runtime.take_patches().unwrap() {
        let index = s.documents().iter().position(|d| d.uid == patch.uid).unwrap();
        s.set_active(index);
        apply_patch(&mut s, &patch.params).unwrap();
    }
    let width = |i: usize| s.documents()[i].doc.symbols[0].art.geometric_bounds().unwrap().width();
    assert_eq!((width(0), width(1)), (40.0, 20.0), "scaled in its own document only");
}

/// A copy a script makes in another document takes a copy of its symbol along too; an object the
/// other document can't take from this one (a blend, which scripts see only as a `HostItem`)
/// stays where it is, with an error.
fn copies_take_their_symbols_along_and_host_items_stay<E: Engine>() {
    let (mut s, a, b) = document();
    let (first, _) = symbols(&mut s, a);
    let c = s.execute("shape.rectangle", &json!({"x": 300, "y": 200, "width": 10, "height": 10})).unwrap()["id"].as_u64().unwrap();
    s.execute("select.set", &json!({ "ids": [b.0, c] })).unwrap();
    let blend = NodeId(s.execute("object.blend.make", &json!({})).unwrap()["id"].as_u64().unwrap());
    s.execute("file.new", &json!({"width": 400, "height": 300})).unwrap();
    let [one, two] = [0, 1].map(|i| s.documents()[i].uid);
    let mut runtime = Runtime::<E>::with_documents().unwrap();
    let scope = runtime.create_scope(400.0, 300.0).unwrap();
    let bind = |runtime: &mut Runtime<E>, s: &Session, uid| {
        let st = s.documents().iter().find(|d| d.uid == uid).unwrap();
        runtime.bind(&scope, uid, st.doc.clone(), st.selection.clone()).unwrap();
    };
    bind(&mut runtime, &s, one);
    runtime
        .execute(
            &scope,
            &format!("globalThis.instance = paper.project.getItemByKey({})\nglobalThis.blend = paper.project.getItemByKey({})", first.0, blend.0),
        )
        .unwrap();
    bind(&mut runtime, &s, two);
    runtime
        .execute(
            &scope,
            "instance.copyTo(paper.project.activeLayer)\n\
             try { paper.project.activeLayer.addChild(blend) } catch (e) { console.log(e.message) }",
        )
        .unwrap();
    assert_eq!(runtime.take_output(), ["Unable to add host items to the project of another host."]);
    for patch in runtime.take_patches().unwrap() {
        let index = s.documents().iter().position(|d| d.uid == patch.uid).unwrap();
        s.set_active(index);
        apply_patch(&mut s, &patch.params).unwrap();
    }
    let (from, to) = (&s.documents()[0].doc, &s.documents()[1].doc);
    assert!(from.node(first).is_some() && from.node(blend).is_some(), "the instance and the blend stay");
    assert_eq!(to.symbols.iter().map(|s| s.name.as_str()).collect::<Vec<_>>(), ["Box"], "the copy has its own symbol");
    let copies = to.layers[0].children().unwrap();
    assert!(matches!(copies.as_slice(), [copy] if matches!(&copy.kind, NodeKind::SymbolInstance { symbol, .. } if symbol == "Box")), "{copies:?}");
}

/// A class handler hears every project's switch, the first `activate` of a document's new project
/// too, which comes before a script can know that project.
fn every_switch_reaches_the_project_class<E: Engine>() {
    let (mut s, _, _) = document();
    s.execute("file.new", &json!({"width": 400, "height": 300})).unwrap();
    let [first, second] = [0, 1].map(|i| s.documents()[i].uid);
    let mut runtime = Runtime::<E>::with_documents().unwrap();
    let scope = runtime.create_scope(400.0, 300.0).unwrap();
    let bind = |runtime: &mut Runtime<E>, s: &Session, uid| {
        let st = s.documents().iter().find(|d| d.uid == uid).unwrap();
        runtime.bind(&scope, uid, st.doc.clone(), st.selection.clone()).unwrap();
    };
    bind(&mut runtime, &s, first);
    runtime
        .execute(
            &scope,
            "Project.onActivate = function(previous) { console.log('activate', this.index, previous && previous.index) }\n\
             Project.onDeactivate = function() { console.log('deactivate', this.index) }",
        )
        .unwrap();
    bind(&mut runtime, &s, second);
    bind(&mut runtime, &s, first);
    assert_eq!(runtime.take_output(), ["deactivate 0", "activate 1 0", "deactivate 1", "activate 0 1"]);
}

/// A document that closes takes its project with it; the script goes on with the others.
fn a_closed_documents_project_goes<E: Engine>() {
    let (mut s, _, _) = document();
    s.execute("file.new", &json!({"width": 400, "height": 300})).unwrap();
    let [first, second] = [0, 1].map(|i| s.documents()[i].uid);
    let mut runtime = Runtime::<E>::with_documents().unwrap();
    let scope = runtime.create_scope(400.0, 300.0).unwrap();
    for uid in [first, second] {
        let st = s.documents().iter().find(|d| d.uid == uid).unwrap();
        runtime.bind(&scope, uid, st.doc.clone(), st.selection.clone()).unwrap();
    }
    runtime.execute(&scope, "paper.projects[0].activeLayer.firstChild.remove()").unwrap();
    let patch = runtime.take_patches().unwrap().remove(0);
    runtime.unbind(first).unwrap();
    runtime.execute(&scope, "console.log(paper.projects.length, paper.project.activeLayer.children.length)").unwrap();
    assert_eq!(runtime.take_output(), ["1 0"]);
    // Its patch's result comes after it closed, and the script takes nothing of it:
    let st = s.active().unwrap();
    runtime.apply_ids(patch, &json!({}), st.doc.clone(), st.selection.clone(), true).unwrap();
}

/// What a script changes later, in a timer or a tool's handlers, asks for no frame: the projects'
/// views don't draw, the app does.
fn later_changes_leave_nothing_running<E: Engine>() {
    let (s, _, _) = document();
    let st = s.active().unwrap();
    let mut runtime = Runtime::<E>::with_documents().unwrap();
    // Stepped time, from the start:
    runtime.set_time(0.0);
    let scope = runtime.create_scope(400.0, 300.0).unwrap();
    runtime.bind(&scope, st.uid, st.doc.clone(), st.selection.clone()).unwrap();
    runtime.execute(&scope, "setTimeout(() => project.activeLayer.firstChild.fillColor = 'red', 20)").unwrap();
    // The frame Paper.js asks for after each run:
    runtime.set_time(17.0);
    runtime.run_timers().unwrap();
    runtime.set_time(20.0);
    runtime.run_timers().unwrap();
    assert!(!runtime.is_running());
}

/// What the active document's draw handlers draw for `view`.
fn draw_overlay<E: Engine>(runtime: &mut Runtime<E>, view: View) -> Option<Overlay> {
    let project = runtime.active_project().unwrap();
    runtime.draw_overlay(&project, view).unwrap()
}

/// The red in an overlay at the device pixel (x, y).
fn red(overlay: &Overlay, x: u16, y: u16) -> u8 {
    overlay.pixel(x, y)[0]
}

/// The items' draw handlers draw over the document where the view shows it, in the items'
/// coordinates: an item's own, and its class's for each item of it, in an overlay of only the
/// area they drew. Without handlers, or when they draw nothing, there's none.
fn draw_handlers_draw_where_the_view_shows_the_items<E: Engine>() {
    let (s, _, _) = document();
    let st = s.active().unwrap();
    let mut runtime = Runtime::<E>::with_documents().unwrap();
    let scope = runtime.create_scope(400.0, 300.0).unwrap();
    runtime.bind(&scope, st.uid, st.doc.clone(), st.selection.clone()).unwrap();
    // Zoomed to 200%, on a screen of two device pixels per point:
    let view = View { width: 200.0, height: 100.0, pixel_ratio: 2.0, matrix: [2.0, 0.0, 0.0, 2.0, 0.0, 0.0] };
    assert!(draw_overlay(&mut runtime, view).is_none());
    let mark = "event => { event.context.fillStyle = 'red'; const { x, y } = event.item.bounds; event.context.fillRect(x, y, 4, 4) }";
    runtime.execute(&scope, &format!("project.activeLayer.firstChild.onDraw = {mark}")).unwrap();
    let overlay = draw_overlay(&mut runtime, view).unwrap();
    assert!(overlay.width() < 100 && overlay.height() < 100, "the area drawn, not the view");
    // a, at (10, 10), is at (40, 40) in device pixels; b, at (50, 10), has no handler:
    assert_eq!((red(&overlay, 44, 44), red(&overlay, 36, 44), red(&overlay, 204, 44)), (255, 0, 0));
    runtime.execute(&scope, &format!("project.activeLayer.firstChild.onDraw = null; Path.prototype.onDraw = {mark}")).unwrap();
    let overlay = draw_overlay(&mut runtime, view).unwrap();
    assert_eq!((red(&overlay, 44, 44), red(&overlay, 204, 44)), (255, 255));
    runtime.execute(&scope, "Path.prototype.onDraw = () => {}").unwrap();
    assert!(draw_overlay(&mut runtime, view).is_none(), "nothing drawn");
    runtime.execute(&scope, "Path.prototype.onDraw = null").unwrap();
    assert!(draw_overlay(&mut runtime, view).is_none());
}

/// What the draw handlers draw comes as commands in the view's points too: colours and gradients
/// as vectors, with strokes scaled by the view, a shadow or a gradient blended in Oklab as the
/// pixels it covers, and all of it as pixels when a handler composites other than over what's
/// there.
fn draw_handlers_record_vectors<E: Engine>() {
    use vectorcraft_scriptographer::overlay::kurbo::Shape as _;
    use vectorcraft_scriptographer::overlay::{Command, Gradient, Paint, Point, Rect, Stop};
    let (s, _, _) = document();
    let st = s.active().unwrap();
    let mut runtime = Runtime::<E>::with_documents().unwrap();
    let scope = runtime.create_scope(400.0, 300.0).unwrap();
    runtime.bind(&scope, st.uid, st.doc.clone(), st.selection.clone()).unwrap();
    // Zoomed to 200%, on a screen of two device pixels per point:
    let view = View { width: 200.0, height: 100.0, pixel_ratio: 2.0, matrix: [2.0, 0.0, 0.0, 2.0, 0.0, 0.0] };
    let record = |runtime: &mut Runtime<E>, draw: &str| {
        runtime
            .execute(
                &scope,
                &format!("project.activeLayer.firstChild.onDraw = ({{ context: ctx, item }}) => {{ const {{ x, y }} = item.bounds; {draw} }}"),
            )
            .unwrap();
        let project = runtime.active_project().unwrap();
        runtime.record_overlay(&project, view).unwrap().map(|r| r.commands).unwrap_or_default()
    };
    let commands = record(&mut runtime, "ctx.fillStyle = 'red'; ctx.globalAlpha = 0.5; ctx.fillRect(x, y, 4, 4)");
    let [Command::Fill { path, paint: Paint::Solid(color), even_odd: false }] = commands.as_slice() else { panic!("{commands:?}") };
    // a, at (10, 10), is at (20, 20) in the view's points:
    assert_eq!((path.bounding_box(), *color), (Rect::new(20.0, 20.0, 28.0, 28.0), [1.0, 0.0, 0.0, 0.5]));
    let commands = record(&mut runtime, "ctx.lineWidth = 1.5; ctx.setLineDash([2, 1]); ctx.strokeRect(x, y, 4, 4)");
    let [Command::Stroke { width, dash, .. }] = commands.as_slice() else { panic!("{commands:?}") };
    assert_eq!((*width, dash.as_slice()), (3.0, [4.0, 2.0].as_slice()), "as wide as the view shows it");
    let gradient = |end: &str| {
        format!("const g = ctx.createLinearGradient(x, y, x + 4, y); g.addColorStop(0, 'red'); g.addColorStop(1, '{end}'); ctx.fillStyle = g")
    };
    let commands = record(&mut runtime, &format!("{}; ctx.fillRect(x, y, 4, 4)", gradient("blue")));
    let [Command::Fill { paint: Paint::Gradient { kind: Gradient::Linear { start, end }, stops, transform, fallback }, .. }] = commands.as_slice()
    else {
        panic!("{commands:?}")
    };
    assert_eq!((*transform * *start, *transform * *end), (Point::new(20.0, 20.0), Point::new(28.0, 20.0)), "its line in the view");
    assert_eq!(stops.as_slice(), [Stop { offset: 0.0, color: [1.0, 0.0, 0.0, 1.0] }, Stop { offset: 1.0, color: [0.0, 0.0, 1.0, 1.0] }]);
    // With the drawing's pixels, for a host that can't draw it:
    assert!(fallback.rect.contains_rect(Rect::new(20.0, 20.0, 28.0, 28.0)) && fallback.rect.width() < 12.0, "{:?}", fallback.rect);
    let size = (f64::from(fallback.image.width()), f64::from(fallback.image.height()));
    assert_eq!(size, (fallback.rect.width() * 2.0, fallback.rect.height() * 2.0), "at the screen's pixels");
    // A colour in a syntax other than the legacy one blends the gradient in Oklab, which vectors don't:
    let commands = record(
        &mut runtime,
        &format!("{}; ctx.fillRect(x, y, 4, 4); ctx.fillStyle = 'red'; ctx.fillRect(x, y, 1, 1)", gradient("color(srgb 0 0 1)")),
    );
    assert!(matches!(commands.as_slice(), [Command::Image { .. }, Command::Fill { .. }]), "{commands:?}");
    let commands = record(&mut runtime, "ctx.shadowColor = 'black'; ctx.shadowBlur = 2; ctx.fillRect(x, y, 4, 4)");
    assert!(matches!(commands.as_slice(), [Command::Image { .. }]), "{commands:?}");
    let commands = record(&mut runtime, "ctx.fillRect(x, y, 4, 4); ctx.globalCompositeOperation = 'destination-out'; ctx.fillRect(x, y, 2, 2)");
    assert!(matches!(commands.as_slice(), [Command::Image { .. }]), "{commands:?}");
    assert!(record(&mut runtime, "").is_empty(), "nothing drawn");
}

/// `onDrawSelection` draws for the selected items only, with the view's matrix, and the
/// selection draws nothing else.
fn draw_selection_handlers_draw_the_selected_items<E: Engine>() {
    let (s, _, _) = document();
    let st = s.active().unwrap();
    let mut runtime = Runtime::<E>::with_documents().unwrap();
    let scope = runtime.create_scope(400.0, 300.0).unwrap();
    runtime.bind(&scope, st.uid, st.doc.clone(), st.selection.clone()).unwrap();
    let view = View { width: 200.0, height: 100.0, pixel_ratio: 1.0, matrix: [1.0, 0.0, 0.0, 1.0, 0.0, 0.0] };
    runtime
        .execute(
            &scope,
            "Path.prototype.onDrawSelection = event => {
                const { x, y } = event.matrix.transform(event.item.bounds.center)
                event.context.fillStyle = 'red'
                event.context.fillRect(x - 2, y - 2, 4, 4)
            }
            project.deselectAll()",
        )
        .unwrap();
    assert!(draw_overlay(&mut runtime, view).is_none());
    runtime.execute(&scope, "project.activeLayer.lastChild.selected = true").unwrap();
    let overlay = draw_overlay(&mut runtime, view).unwrap();
    // b's center is (65, 20), a's (25, 20); b's corner, where a selection draws a handle, stays clear:
    assert_eq!((red(&overlay, 65, 20), red(&overlay, 25, 20), red(&overlay, 50, 10)), (255, 0, 0));
}

macro_rules! engine_tests {
    ($module:ident, $engine:ty) => {
        mod $module {
            #[test]
            fn runs_scripts_with_regular_expression_literals() {
                super::runs_scripts_with_regular_expression_literals::<$engine>();
            }

            #[test]
            fn later_changes_leave_nothing_running() {
                super::later_changes_leave_nothing_running::<$engine>();
            }

            #[test]
            fn draw_handlers_draw_where_the_view_shows_the_items() {
                super::draw_handlers_draw_where_the_view_shows_the_items::<$engine>();
            }

            #[test]
            fn draw_handlers_record_vectors() {
                super::draw_handlers_record_vectors::<$engine>();
            }

            #[test]
            fn draw_selection_handlers_draw_the_selected_items() {
                super::draw_selection_handlers_draw_the_selected_items::<$engine>();
            }

            #[test]
            fn reads_the_document() {
                super::reads_the_document::<$engine>();
            }

            #[test]
            fn reads_gradients() {
                super::reads_gradients::<$engine>();
            }

            #[test]
            fn untouched_gradients_stay() {
                super::untouched_gradients_stay::<$engine>();
            }

            #[test]
            fn changed_gradient_keeps_its_midpoints() {
                super::changed_gradient_keeps_its_midpoints::<$engine>();
            }

            #[test]
            fn changed_fitted_gradient_stays_fitted() {
                super::changed_fitted_gradient_stays_fitted::<$engine>();
            }

            #[test]
            fn writes_gradients() {
                super::writes_gradients::<$engine>();
            }

            #[test]
            fn new_paths_take_a_current_fitted_gradient_fill() {
                super::new_paths_take_a_current_fitted_gradient_fill::<$engine>();
            }

            #[test]
            fn writes_fitted_gradients() {
                super::writes_fitted_gradients::<$engine>();
            }

            #[test]
            fn color_alpha_is_the_layers_opacity() {
                super::color_alpha_is_the_layers_opacity::<$engine>();
            }

            #[test]
            fn reads_freeform_gradients() {
                super::reads_freeform_gradients::<$engine>();
            }

            #[test]
            fn keeps_what_freeform_points_have_in_the_document() {
                super::keeps_what_freeform_points_have_in_the_document::<$engine>();
            }

            #[test]
            fn writes_freeform_gradients() {
                super::writes_freeform_gradients::<$engine>();
            }

            #[test]
            fn gradient_alpha_is_the_layers_opacity() {
                super::gradient_alpha_is_the_layers_opacity::<$engine>();
            }

            #[test]
            fn reads_patterns() {
                super::reads_patterns::<$engine>();
            }

            #[test]
            fn writes_patterns() {
                super::writes_patterns::<$engine>();
            }

            #[test]
            fn new_pattern_art_keeps_a_shape_with_unequal_corner_radii() {
                super::new_pattern_art_keeps_a_shape_with_unequal_corner_radii::<$engine>();
            }

            #[test]
            fn new_symbol_art_keeps_a_shape_with_unequal_corner_radii() {
                super::new_symbol_art_keeps_a_shape_with_unequal_corner_radii::<$engine>();
            }

            #[test]
            fn writes_colors_of_new_swatches() {
                super::writes_colors_of_new_swatches::<$engine>();
            }

            #[test]
            fn moving_art_leaves_pattern_tiles_behind_when_the_preference_is_off() {
                super::moving_art_leaves_pattern_tiles_behind_when_the_preference_is_off::<$engine>();
            }

            #[test]
            fn changed_patterns_reload() {
                super::changed_patterns_reload::<$engine>();
            }

            #[test]
            fn skipped_patterns_reload() {
                super::skipped_patterns_reload::<$engine>();
            }

            #[test]
            fn reads_symbols() {
                super::reads_symbols::<$engine>();
            }

            #[test]
            fn writes_symbols() {
                super::writes_symbols::<$engine>();
            }

            #[test]
            fn moving_a_symbol_path_keeps_the_other_paths_extra_fill() {
                super::moving_a_symbol_path_keeps_the_other_paths_extra_fill::<$engine>();
            }

            #[test]
            fn reads_images() {
                super::reads_images::<$engine>();
            }

            #[test]
            fn writes_images() {
                super::writes_images::<$engine>();
            }

            #[test]
            fn links_images() {
                super::links_images::<$engine>();
            }

            #[test]
            fn writes_pixels() {
                super::writes_pixels::<$engine>();
            }

            #[test]
            fn new_rasters_go_in() {
                super::new_rasters_go_in::<$engine>();
            }

            #[test]
            fn rasters_go_in_once_their_images_load() {
                super::rasters_go_in_once_their_images_load::<$engine>();
            }

            #[test]
            fn images_move_between_documents() {
                super::images_move_between_documents::<$engine>();
            }

            #[test]
            fn changed_symbols_reload() {
                super::changed_symbols_reload::<$engine>();
            }

            #[test]
            fn writes_changed_patterns() {
                super::writes_changed_patterns::<$engine>();
            }

            #[test]
            fn sizing_a_pattern_keeps_the_art_it_did_not_touch() {
                super::sizing_a_pattern_keeps_the_art_it_did_not_touch::<$engine>();
            }

            #[test]
            fn changing_pattern_art_keeps_the_extra_fill_paper_js_does_not_show() {
                super::changing_pattern_art_keeps_the_extra_fill_paper_js_does_not_show::<$engine>();
            }

            #[test]
            fn swapped_pattern_pieces_go_back_as_paper_js_has_them() {
                super::swapped_pattern_pieces_go_back_as_paper_js_has_them::<$engine>();
            }

            #[test]
            fn swapped_pattern_groups_go_back_as_paper_js_has_them() {
                super::swapped_pattern_groups_go_back_as_paper_js_has_them::<$engine>();
            }

            #[test]
            fn a_replaced_pattern_piece_keeps_no_extra_fill() {
                super::a_replaced_pattern_piece_keeps_no_extra_fill::<$engine>();
            }

            #[test]
            fn changing_a_symbol_piece_keeps_the_extra_fill_paper_js_does_not_show() {
                super::changing_a_symbol_piece_keeps_the_extra_fill_paper_js_does_not_show::<$engine>();
            }

            #[test]
            fn sizing_a_pattern_keeps_the_image_it_did_not_touch() {
                super::sizing_a_pattern_keeps_the_image_it_did_not_touch::<$engine>();
            }

            #[test]
            fn touching_a_symbol_keeps_the_image_its_art_is() {
                super::touching_a_symbol_keeps_the_image_its_art_is::<$engine>();
            }

            #[test]
            fn patterns_sized_to_art_follow_it() {
                super::patterns_sized_to_art_follow_it::<$engine>();
            }

            #[test]
            fn reads_pattern_tilings() {
                super::reads_pattern_tilings::<$engine>();
            }

            #[test]
            fn writes_pattern_tilings() {
                super::writes_pattern_tilings::<$engine>();
            }

            #[test]
            fn writes_changed_symbols() {
                super::writes_changed_symbols::<$engine>();
            }

            #[test]
            fn symbol_art_keeps_its_flags() {
                super::symbol_art_keeps_its_flags::<$engine>();
            }

            #[test]
            fn writes_new_symbols() {
                super::writes_new_symbols::<$engine>();
            }

            #[test]
            fn reads_effects() {
                super::reads_effects::<$engine>();
            }

            #[test]
            fn preview_bounds_follow_the_apps_effects() {
                super::preview_bounds_follow_the_apps_effects::<$engine>();
            }

            #[test]
            fn preview_bounds_of_objects_without_a_class() {
                super::preview_bounds_of_objects_without_a_class::<$engine>();
            }

            #[test]
            fn preview_bounds_of_plugin_effects() {
                super::preview_bounds_of_plugin_effects::<$engine>();
            }

            #[test]
            fn writes_effects() {
                super::writes_effects::<$engine>();
            }

            #[test]
            fn script_effects_keep_what_they_drew() {
                super::script_effects_keep_what_they_drew::<$engine>();
            }

            #[test]
            fn reordered_script_effects_keep_what_they_drew() {
                super::reordered_script_effects_keep_what_they_drew::<$engine>();
            }

            #[test]
            fn reversing_the_effects_list_in_place_reorders_them_in_the_document() {
                super::reversing_the_effects_list_in_place_reorders_them_in_the_document::<$engine>();
            }

            #[test]
            fn reordered_effects_of_the_same_type_keep_what_they_drew() {
                super::reordered_effects_of_the_same_type_keep_what_they_drew::<$engine>();
            }

            #[test]
            fn changing_an_effect_and_swapping_keeps_the_other_effects_cache() {
                super::changing_an_effect_and_swapping_keeps_the_other_effects_cache::<$engine>();
            }

            #[test]
            fn swapping_a_script_effect_with_a_raster_effect_keeps_what_it_drew() {
                super::swapping_a_script_effect_with_a_raster_effect_keeps_what_it_drew::<$engine>();
            }

            #[test]
            fn script_effect_colours_reach_on_apply() {
                super::script_effect_colours_reach_on_apply::<$engine>();
            }

            #[test]
            fn writes_effects_of_groups() {
                super::writes_effects_of_groups::<$engine>();
            }

            #[test]
            fn untouched_effects_stay() {
                super::untouched_effects_stay::<$engine>();
            }

            #[test]
            fn changes_the_document_cant_keep_change_nothing() {
                super::changes_the_document_cant_keep_change_nothing::<$engine>();
            }

            #[test]
            fn data_goes_both_ways() {
                super::data_goes_both_ways::<$engine>();
            }

            #[test]
            fn new_items_have_effects() {
                super::new_items_have_effects::<$engine>();
            }

            #[test]
            fn lists_definitions() {
                super::lists_definitions::<$engine>();
            }

            #[test]
            fn failed_new_definitions_reload() {
                super::failed_new_definitions_reload::<$engine>();
            }

            #[test]
            fn writes_changes_back_as_one_undo_step() {
                super::writes_changes_back_as_one_undo_step::<$engine>();
            }

            #[test]
            fn style_changes_keep_the_geometry() {
                super::style_changes_keep_the_geometry::<$engine>();
            }

            #[test]
            fn writes_guides_and_clip_masks() {
                super::writes_guides_and_clip_masks::<$engine>();
            }

            #[test]
            fn masks_a_script_makes_paint_nothing() {
                super::masks_a_script_makes_paint_nothing::<$engine>();
            }

            #[test]
            fn a_group_clipped_by_text_stays_clipped() {
                super::a_group_clipped_by_text_stays_clipped::<$engine>();
            }

            #[test]
            fn clip_mask_on_a_later_child_clips_by_it() {
                super::clip_mask_on_a_later_child_clips_by_it::<$engine>();
            }

            #[test]
            fn clip_mask_on_a_child_that_is_not_a_path_moves_to_first() {
                super::clip_mask_on_a_child_that_is_not_a_path_moves_to_first::<$engine>();
            }

            #[test]
            fn clip_mask_on_a_later_child_of_a_definition_clips_by_it() {
                super::clip_mask_on_a_later_child_of_a_definition_clips_by_it::<$engine>();
            }

            #[test]
            fn moving_a_mask_in_a_definition_keeps_a_siblings_extra_fill() {
                super::moving_a_mask_in_a_definition_keeps_a_siblings_extra_fill::<$engine>();
            }

            #[test]
            fn moving_a_mask_in_a_definition_puts_it_before_an_image() {
                super::moving_a_mask_in_a_definition_puts_it_before_an_image::<$engine>();
            }

            #[test]
            fn moving_a_mask_in_a_definition_also_moving_it_keeps_its_sibling_and_the_image() {
                super::moving_a_mask_in_a_definition_also_moving_it_keeps_its_sibling_and_the_image::<$engine>();
            }

            #[test]
            fn moving_a_mask_that_is_a_copy_of_its_sibling_keeps_their_own_fills() {
                super::moving_a_mask_that_is_a_copy_of_its_sibling_keeps_their_own_fills::<$engine>();
            }

            #[test]
            fn writes_dashes() {
                super::writes_dashes::<$engine>();
            }

            #[test]
            fn reads_and_writes_stroke_alignment() {
                super::reads_and_writes_stroke_alignment::<$engine>();
            }

            #[test]
            fn paths_of_several_subpaths_are_compound_paths() {
                super::paths_of_several_subpaths_are_compound_paths::<$engine>();
            }

            #[test]
            fn fill_rules_go_both_ways() {
                super::fill_rules_go_both_ways::<$engine>();
            }

            #[test]
            fn an_item_the_document_cant_hold_is_left_out() {
                super::an_item_the_document_cant_hold_is_left_out::<$engine>();
            }

            #[test]
            fn new_items_go_in_their_places() {
                super::new_items_go_in_their_places::<$engine>();
            }

            #[test]
            fn new_shapes_are_live_shapes() {
                super::new_shapes_are_live_shapes::<$engine>();
            }

            #[test]
            fn shapes_change_as_scripts_change_them() {
                super::shapes_change_as_scripts_change_them::<$engine>();
            }

            #[test]
            fn compound_paths_change_as_their_paths_do() {
                super::compound_paths_change_as_their_paths_do::<$engine>();
            }

            #[test]
            fn paint_order_is_the_order_of_fill_and_stroke() {
                super::paint_order_is_the_order_of_fill_and_stroke::<$engine>();
            }

            #[test]
            fn removes_and_reorders() {
                super::removes_and_reorders::<$engine>();
            }

            #[test]
            fn on_frame_keeps_changing_the_document() {
                super::on_frame_keeps_changing_the_document::<$engine>();
            }

            #[test]
            fn a_late_patch_leaves_what_changed_meanwhile() {
                super::a_late_patch_leaves_what_changed_meanwhile::<$engine>();
            }

            #[test]
            fn scripts_without_on_frame_stop() {
                super::scripts_without_on_frame_stop::<$engine>();
            }

            #[test]
            fn edits_made_while_a_script_runs_stay() {
                super::edits_made_while_a_script_runs_stay::<$engine>();
            }

            #[test]
            fn selection_goes_both_ways() {
                super::selection_goes_both_ways::<$engine>();
            }

            #[test]
            fn the_apps_selection_reaches_the_script() {
                super::the_apps_selection_reaches_the_script::<$engine>();
            }

            #[test]
            fn artboards_and_the_active_one() {
                super::artboards_and_the_active_one::<$engine>();
            }

            #[test]
            fn scripts_add_change_and_remove_artboards() {
                super::scripts_add_change_and_remove_artboards::<$engine>();
            }

            #[test]
            fn artboard_changes_go_back_once() {
                super::artboard_changes_go_back_once::<$engine>();
            }

            #[test]
            fn artboards_keep_to_the_apps_rules() {
                super::artboards_keep_to_the_apps_rules::<$engine>();
            }

            #[test]
            fn scripts_choose_the_active_artboard() {
                super::scripts_choose_the_active_artboard::<$engine>();
            }

            #[test]
            fn a_new_documents_project_leaves_the_active_one_active() {
                super::a_new_documents_project_leaves_the_active_one_active::<$engine>();
            }

            #[test]
            fn projects_are_the_open_documents() {
                super::projects_are_the_open_documents::<$engine>();
            }

            #[test]
            fn tool_scripts_get_pointer_events() {
                super::tool_scripts_get_pointer_events::<$engine>();
            }

            #[test]
            fn items_moved_into_a_new_group() {
                super::items_moved_into_a_new_group::<$engine>();
            }

            #[test]
            fn a_held_mouse_drags_at_the_event_interval() {
                super::a_held_mouse_drags_at_the_event_interval::<$engine>();
            }

            #[test]
            fn tool_scripts_get_key_events() {
                super::tool_scripts_get_key_events::<$engine>();
            }

            #[test]
            fn scripts_without_handlers_have_no_tool() {
                super::scripts_without_handlers_have_no_tool::<$engine>();
            }

            #[test]
            fn the_layer_list_reaches_the_script() {
                super::the_layer_list_reaches_the_script::<$engine>();
            }

            #[test]
            fn edits_to_objects_a_script_made_reach_it() {
                super::edits_to_objects_a_script_made_reach_it::<$engine>();
            }

            #[test]
            fn untouched_scripts_change_nothing() {
                super::untouched_scripts_change_nothing::<$engine>();
            }

            #[test]
            fn each_document_is_a_project() {
                super::each_document_is_a_project::<$engine>();
            }

            #[test]
            fn a_switch_tells_the_projects() {
                super::a_switch_tells_the_projects::<$engine>();
            }

            #[test]
            fn items_move_between_documents() {
                super::items_move_between_documents::<$engine>();
            }

            #[test]
            fn an_item_moved_to_another_document_keeps_its_extra_fill() {
                super::an_item_moved_to_another_document_keeps_its_extra_fill::<$engine>();
            }

            #[test]
            fn an_item_moved_unchanged_keeps_its_extra_fill_beside_a_twin() {
                super::an_item_moved_unchanged_keeps_its_extra_fill_beside_a_twin::<$engine>();
            }

            #[test]
            fn an_item_created_from_another_documents_item_does_not_take_its_extra_fill() {
                super::an_item_created_from_another_documents_item_does_not_take_its_extra_fill::<$engine>();
            }

            #[test]
            fn a_moved_item_with_a_pattern_extra_fill_does_not_take_the_targets_pattern() {
                super::a_moved_item_with_a_pattern_extra_fill_does_not_take_the_targets_pattern::<$engine>();
            }

            #[test]
            fn separate_moves_take_separate_copies() {
                super::separate_moves_take_separate_copies::<$engine>();
            }

            #[test]
            fn moved_items_take_their_symbols_along() {
                super::moved_items_take_their_symbols_along::<$engine>();
            }

            #[test]
            fn copies_take_their_symbols_along_and_host_items_stay() {
                super::copies_take_their_symbols_along_and_host_items_stay::<$engine>();
            }

            #[test]
            fn every_switch_reaches_the_project_class() {
                super::every_switch_reaches_the_project_class::<$engine>();
            }

            #[test]
            fn a_closed_documents_project_goes() {
                super::a_closed_documents_project_goes::<$engine>();
            }
        }
    };
}

#[cfg(feature = "boa")]
engine_tests!(boa, vectorcraft_scriptographer::Boa);
#[cfg(all(feature = "v8", not(target_arch = "wasm32")))]
engine_tests!(v8, vectorcraft_scriptographer::V8);
