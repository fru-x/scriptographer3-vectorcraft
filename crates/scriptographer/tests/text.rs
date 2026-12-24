#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

//! Text in scripts: point type, area type and type on a path are Paper.js's PointText, AreaText
//! and PathText, laid out by VectorCraft's text layout, and what a script changes in them goes
//! back to the document.

use craft_geom::Point;
use serde_json::{Value, json};
use vectorcraft_color::{Color, Freeform, FreeformPoint, Gradient, GradientGeom, GradientKind, GradientPaint, GradientStop, Paint};
use vectorcraft_doc::{Composer, Justify, Node, NodeId, NodeKind, TabAlign, TextObject};
use vectorcraft_engine::Session;
use vectorcraft_scriptographer::host::{Columns, flags as host_flags};
use vectorcraft_scriptographer::{Documents, Engine, Runtime};

/// Sends `params` as `document.patch` of the active document as it is now, as the app does.
fn apply_patch(s: &mut Session, params: &Value) -> vectorcraft_engine::Result<Value> {
    let params = vectorcraft_engine::cmd::patch::based(s.active().unwrap(), params.clone());
    s.execute("document.patch", &params)
}

/// A session with one layer holding a rectangle, then point type "Hello world" at 24 pt, and area
/// type that breaks into several lines.
fn document() -> (Session, NodeId, NodeId, NodeId) {
    let mut s = Session::new();
    s.execute("file.new", &json!({"width": 400, "height": 300})).unwrap();
    let id = |v: serde_json::Value| NodeId(v["id"].as_u64().unwrap());
    let rectangle = id(s.execute("shape.rectangle", &json!({"x": 200, "y": 10, "width": 30, "height": 20})).unwrap());
    let point = id(s.execute("text.create", &json!({"x": 10, "y": 50, "text": "Hello world", "size": 24})).unwrap());
    let area = id(s
        .execute(
            "text.create",
            &json!({"x": 10, "y": 100, "text": "Text in an area breaks into lines that fit it.", "size": 12,
                "area": {"width": 80, "height": 150}}),
        )
        .unwrap());
    (s, rectangle, point, area)
}

/// Runs `script` on the session's document and applies what it changed, as the app does.
fn run<E: Engine>(s: &mut Session, script: &str) -> Vec<String> {
    let st = s.active().unwrap();
    let (doc, selection) = (st.doc.clone(), st.selection.clone());
    let mut runtime = Runtime::<E>::with_documents().unwrap();
    let scope = runtime.create_scope(400.0, 300.0).unwrap();
    runtime.bind(&scope, st.uid, doc, selection).unwrap();
    runtime.execute(&scope, script).unwrap();
    for patch in runtime.take_patches().unwrap() {
        apply_patch(s, &patch.params).unwrap();
    }
    runtime.take_output()
}

fn node(s: &Session, id: NodeId) -> Node {
    s.active().unwrap().doc.node(id).unwrap().clone()
}

fn text(s: &Session, id: NodeId) -> TextObject {
    match node(s, id).kind {
        NodeKind::Text(t) => *t,
        _ => panic!("{id} isn't text"),
    }
}

fn reads_text<E: Engine>() {
    let (mut s, _, point, area) = document();
    let output = run::<E>(
        &mut s,
        &format!(
            "var point = project.getItemByKey({}), area = project.getItemByKey({})\n\
             console.log(point.className, point.content, point.fontSize, point.point)\n\
             console.log(area.className, area.textPath.className, area.textPath.bounds.width)",
            point.0, area.0
        ),
    );
    assert_eq!(output, ["PointText Hello world 24 { x: 10, y: 50 }", "AreaText Path 80"]);
}

/// The lines scripts see are those of VectorCraft's layout of the text.
fn lines_come_from_the_documents_layout<E: Engine>() {
    let (mut s, _, _, area) = document();
    let layout = vectorcraft_text::layout(vectorcraft_text::FontDb::global(), &text(&s, area));
    let plain = text(&s, area).plain_text();
    let expected: Vec<String> = layout.lines.iter().map(|line| plain.get(line.start..line.end).unwrap().trim().to_owned()).collect();
    let baselines: Vec<f64> = layout.lines.iter().map(|line| line.baseline).collect();
    assert!(expected.len() > 1, "the area breaks the text into lines");
    let output = run::<E>(
        &mut s,
        &format!(
            "var area = project.getItemByKey({})\n\
             console.log(JSON.stringify(area.lines.map(function(line) {{ return line.content.trim() }})))\n\
             console.log(JSON.stringify(area.lines.map(function(line) {{ return line.baseline.point.y }})))\n\
             console.log(area.visibleRange.end === area.content.length)",
            area.0
        ),
    );
    assert_eq!(output[0], serde_json::to_string(&expected).unwrap(), "the lines of the document's layout");
    assert_eq!(serde_json::from_str::<Vec<f64>>(&output[1]).unwrap(), baselines, "and their baselines");
    assert_eq!(output[2], "true", "all of it visible");
}

/// Text the script didn't change is laid out as the document has it, without its JSON.
fn lays_out_unchanged_text_from_the_document<E: Engine>() {
    let (mut s, _, _, area) = document();
    let lines = vectorcraft_text::layout(vectorcraft_text::FontDb::global(), &text(&s, area)).lines.len();
    let output = run::<E>(&mut s, &format!("console.log(project.host.layOut(null, 0, {}).lines.length)", area.0));
    assert_eq!(output, [lines.to_string()]);
}

/// Threads the session's area type into a larger second frame beside it, after giving it more text
/// than it holds, so the story flows on into the second frame. Returns that frame.
fn threaded(s: &mut Session, area: NodeId) -> NodeId {
    let story = "Text in an area breaks into lines that fit it. ".repeat(5);
    s.execute("text.setText", &json!({"id": area.0, "text": story})).unwrap();
    NodeId(s.execute("text.thread.add", &json!({"from": area.0, "rect": [120, 100, 200, 300]})).unwrap()["id"].as_u64().unwrap())
}

/// The frames of a thread are linked text items, which share the whole story, and each one is laid
/// out from where the frame before it ends, as the document splits it.
fn threads_share_their_story<E: Engine>() {
    let (mut s, _, _, area) = document();
    let next = threaded(&mut s, area);
    let (first, rest) = (text(&s, area).plain_text(), text(&s, next).plain_text());
    assert!(!first.is_empty() && !rest.is_empty(), "the story flows across both frames");
    let story = first.clone() + &rest;
    // Touching the second frame first loads the first one into its story.
    let output = run::<E>(
        &mut s,
        &format!(
            "var next = project.getItemByKey({}), first = project.getItemByKey({})\n\
             console.log(next.isLinked(), first.story == next.story, first.nextTextItem == next, next.content.length)\n\
             console.log(first.visibleRange.start, first.visibleRange.end, next.visibleRange.start, next.visibleRange.end)\n\
             var layout = project.host.layOut(null, {}, {})\n\
             console.log(layout.lines[0].start, layout.end)",
            next.0,
            area.0,
            first.len(),
            next.0
        ),
    );
    assert_eq!(
        output,
        [
            format!("true true true {}", story.len()),
            format!("0 {} {} {}", first.len(), first.len(), story.len()),
            format!("{} {}", first.len(), story.len())
        ]
    );
}

/// A story a script changes flows across the frames of its thread again, whichever frame it was
/// changed through.
fn a_changed_story_flows_across_its_frames<E: Engine>() {
    for through in [0, 1] {
        let (mut s, _, _, area) = document();
        let next = threaded(&mut s, area);
        let story = "A story told anew, word by word. ".repeat(8);
        let key = [area, next][through];
        run::<E>(&mut s, &format!("project.getItemByKey({}).content = {:?}", key.0, story));
        let (first, rest) = (text(&s, area).plain_text(), text(&s, next).plain_text());
        assert!(!first.is_empty() && !rest.is_empty(), "flows across both frames: {first:?} {rest:?}");
        assert_eq!(first + &rest, story, "through frame {through}");
        assert_eq!(s.active().unwrap().doc.text_threads, [vec![area, next]]);
    }
}

fn threads(s: &Session) -> Vec<Vec<NodeId>> {
    s.active().unwrap().doc.text_threads.clone()
}

/// A frame of a linked story that a script moves to another document takes a copy of the whole
/// story along, unlinked there; the story flows on through the frames that stay.
fn a_moved_frame_takes_its_story_along<E: Engine>() {
    let (mut s, _, _, area) = document();
    let next = threaded(&mut s, area);
    // Each frame holds its part of the story:
    let story = text(&s, area).plain_text() + &text(&s, next).plain_text();
    s.execute("file.new", &json!({"width": 400, "height": 300})).unwrap();
    let [first, second] = [0, 1].map(|i| s.documents()[i].uid);
    let mut runtime = Runtime::<E>::with_documents().unwrap();
    let scope = runtime.create_scope(400.0, 300.0).unwrap();
    let bind = |runtime: &mut Runtime<E>, s: &Session, uid| {
        let st = s.documents().iter().find(|d| d.uid == uid).unwrap();
        runtime.bind(&scope, uid, st.doc.clone(), st.selection.clone()).unwrap();
    };
    bind(&mut runtime, &s, first);
    runtime.execute(&scope, &format!("globalThis.frame = paper.project.getItemByKey({})", next.0)).unwrap();
    bind(&mut runtime, &s, second);
    runtime.execute(&scope, "paper.project.activeLayer.addChild(frame)").unwrap();
    for patch in runtime.take_patches().unwrap() {
        let index = s.documents().iter().position(|d| d.uid == patch.uid).unwrap();
        s.set_active(index);
        apply_patch(&mut s, &patch.params).unwrap();
    }
    let (from, to) = (&s.documents()[0].doc, &s.documents()[1].doc);
    assert!(from.node(next).is_none(), "the frame left its document");
    assert!(from.text_threads.iter().all(|t| !t.contains(&area)), "the frame that stays is unlinked");
    let NodeKind::Text(stayed) = &from.node(area).unwrap().kind else { panic!("text") };
    assert_eq!(stayed.plain_text(), story, "and holds the story");
    let moved = to.layers[0].children().unwrap();
    let [moved] = moved.as_slice() else { panic!("one frame: {moved:?}") };
    let NodeKind::Text(copy) = &moved.kind else { panic!("text") };
    assert_eq!(copy.plain_text(), story, "a copy of the whole story");
    assert!(to.text_threads.is_empty(), "unlinked");
}

/// Text items a script links become a thread, its story flowing across them; an item it unlinks
/// leaves the thread, and its text stays with the story.
fn scripts_link_and_unlink_frames<E: Engine>() {
    let (mut s, _, _, area) = document();
    let other = NodeId(
        s.execute("text.create", &json!({"x": 120, "y": 100, "text": "More.", "size": 12, "area": {"width": 200, "height": 300}})).unwrap()["id"]
            .as_u64()
            .unwrap(),
    );
    s.execute("text.setText", &json!({"id": area.0, "text": "Text in an area breaks into lines that fit it. ".repeat(5)})).unwrap();
    let output =
        run::<E>(&mut s, &format!("var a = project.getItemByKey({}); a.link(project.getItemByKey({})); console.log(a.content)", area.0, other.0));
    let story = output[0].clone();
    assert_eq!(threads(&s), [vec![area, other]]);
    let (first, rest) = (text(&s, area).plain_text(), text(&s, other).plain_text());
    assert!(!rest.is_empty(), "the story flows on into the second frame");
    assert_eq!(first + &rest, story);
    run::<E>(&mut s, &format!("project.getItemByKey({}).unlink()", other.0));
    assert!(threads(&s).is_empty());
    assert_eq!((text(&s, area).plain_text(), text(&s, other).plain_text()), (story, String::new()));
}

/// Text along two paths a script links becomes a thread of type on a path: the story runs along
/// the first path and on along the second.
fn scripts_link_text_on_paths<E: Engine>() {
    let (mut s, ..) = document();
    let story = "This text runs along two paths, one after the other.";
    run::<E>(
        &mut s,
        &format!(
            "var first = new PathText(Path.line([20, 300], [80, 300]))\n\
             first.content = {story:?}\n\
             first.link(new PathText(Path.line([20, 350], [380, 350])))"
        ),
    );
    let threads = threads(&s);
    let [thread] = threads.as_slice() else { panic!("one thread: {threads:?}") };
    let shares: Vec<String> = thread.iter().map(|id| text(&s, *id).plain_text()).collect();
    assert!(thread.iter().all(|id| matches!(text(&s, *id).kind, vectorcraft_doc::TextKind::OnPath { .. })));
    assert_eq!(shares.len(), 2);
    assert!(shares.iter().all(|t| !t.is_empty()), "the story runs on along the second path: {shares:?}");
    assert_eq!(shares.concat(), story);
}

/// A new text item a script links into a thread becomes a frame of it.
fn scripts_link_new_frames<E: Engine>() {
    let (mut s, _, _, area) = document();
    s.execute("text.setText", &json!({"id": area.0, "text": "Text in an area breaks into lines that fit it. ".repeat(5)})).unwrap();
    let story = text(&s, area).plain_text();
    run::<E>(&mut s, &format!("project.getItemByKey({}).link(new AreaText(new Rectangle(120, 100, 200, 300)))", area.0));
    let threads = threads(&s);
    let [thread] = threads.as_slice() else { panic!("one thread: {threads:?}") };
    let [first, new] = thread.as_slice() else { panic!("two frames: {thread:?}") };
    assert_eq!(*first, area);
    assert!(!text(&s, *new).plain_text().is_empty(), "the story flows into the new frame");
    assert_eq!(text(&s, area).plain_text() + &text(&s, *new).plain_text(), story);
}

/// A frame a script changes but not the story of keeps its share, and the story flows into its new
/// shape.
fn a_changed_frame_keeps_the_story<E: Engine>() {
    let (mut s, _, _, area) = document();
    let next = threaded(&mut s, area);
    let story = text(&s, area).plain_text() + &text(&s, next).plain_text();
    let before = text(&s, area).plain_text().len();
    run::<E>(&mut s, &format!("project.getItemByKey({}).textPath.scale(1, 0.5, [0, 100])", area.0));
    let (first, rest) = (text(&s, area).plain_text(), text(&s, next).plain_text());
    assert!(first.len() < before, "the smaller frame holds less: {} of {before}", first.len());
    assert_eq!(first + &rest, story, "and the story stays whole");
}

/// When one frame of a thread changes, scripts reload every frame of it, as each one holds the
/// whole story: also the frames whose objects didn't change.
#[test]
fn a_threads_frames_reload_together() {
    let (mut s, _, _, area) = document();
    let next = threaded(&mut s, area);
    let st = s.active().unwrap();
    let (old, selection) = (st.doc.clone(), st.selection.clone());
    let mut new = (*old).clone();
    new.node_mut(area).unwrap().name = Some("Renamed".into());
    let columns = Columns::of_changes(&old, &selection, &new, &selection);
    let flags = |id: NodeId| columns.keys.iter().position(|k| *k == id.0 as f64).map(|i| columns.flags[i]);
    assert!(flags(next).is_some_and(|f| f & host_flags::CONTENT_CHANGED != 0), "the other frame reloads: {:?}", columns.keys);
}

/// An edit of a text's content leaves its transform and its frame as they were, to the last bit.
fn a_content_edit_keeps_the_transform_and_frame<E: Engine>() {
    let (mut s, _, point, area) = document();
    // Turned in the app, its transform is as precise as floats are:
    s.execute("select.set", &json!({ "ids": [point.0, area.0] })).unwrap();
    s.execute("object.transformEach", &json!({ "rotate": 33.3 })).unwrap();
    let (xf, frame) = (text(&s, point).xf, text(&s, area).kind);
    run::<E>(&mut s, &format!("project.getItemByKey({}).content = 'Changed'\nproject.getItemByKey({}).content = 'Also changed'", point.0, area.0));
    assert_eq!(text(&s, point).runs[0].text, "Changed");
    assert_eq!(text(&s, point).xf, xf);
    assert_eq!(text(&s, area).kind, frame);
}

fn writes_text_back_as_one_undo_step<E: Engine>() {
    let (mut s, _, point, _) = document();
    let before = s.execute("document.json", &json!({})).unwrap();
    let family = text(&s, point).runs[0].style.font_family.clone();
    run::<E>(
        &mut s,
        &format!(
            "var point = project.getItemByKey({})\n\
             point.content = 'Changed'\n\
             point.fontSize = 30\n\
             point.paragraphs[0].justification = 'center'",
            point.0
        ),
    );
    let t = text(&s, point);
    assert_eq!(t.plain_text(), "Changed");
    assert_eq!(t.runs[0].style.size, 30.0);
    assert_eq!(t.para.justify, Justify::Center);
    assert_eq!(t.runs[0].style.font_family, family, "what the script didn't change stays");
    assert!(t.cached_bounds.is_some(), "laid out again");
    s.execute("edit.undo", &json!({})).unwrap();
    assert_eq!(s.execute("document.json", &json!({})).unwrap(), before, "one undo step undoes the script");
}

/// A change to text with a run per character costs in proportion to its runs: eight times the runs
/// take about eight times as long to write back, not sixty-four. Timed against each other, as the
/// machine's load varies, with V8, as Boa's own costs would hide it.
#[cfg(all(feature = "v8", not(target_arch = "wasm32")))]
#[test]
fn many_runs_write_back_in_proportion() {
    type E = vectorcraft_scriptographer::V8;
    let time = |runs: usize| {
        let mut s = Session::new();
        s.execute("file.new", &json!({})).unwrap();
        let id = s.execute("text.create", &json!({"x": 10, "y": 50, "text": "x".repeat(runs), "size": 12})).unwrap()["id"].clone();
        run::<E>(&mut s, &format!("var t = project.getItemByKey({id})\nfor (var i = 0; i < {runs}; i += 2) t.getRange(i, i + 1).fillColor = 'red'"));
        let st = s.active().unwrap();
        let mut runtime = Runtime::<E>::with_documents().unwrap();
        let scope = runtime.create_scope(400.0, 300.0).unwrap();
        runtime.bind(&scope, st.uid, st.doc.clone(), st.selection.clone()).unwrap();
        runtime.execute(&scope, &format!("project.getItemByKey({id}).getRange(1, 2).fillColor = 'blue'")).unwrap();
        let start = std::time::Instant::now();
        assert_eq!(runtime.take_patches().unwrap().len(), 1);
        start.elapsed().as_secs_f64()
    };
    let (few, many) = (time(1000), time(8000));
    assert!(many < few * 20.0, "{few} s, then {many} s");
}

fn ranges_style_runs<E: Engine>() {
    let (mut s, _, point, _) = document();
    run::<E>(&mut s, &format!("var range = project.getItemByKey({}).getRange(0, 5)\n range.fontSize = 40\n range.fillColor = 'red'", point.0));
    let runs = text(&s, point).runs;
    let sizes: Vec<(String, f64)> = runs.iter().map(|r| (r.text.clone(), r.style.size)).collect();
    assert_eq!(sizes, [("Hello".to_owned(), 40.0), (" world".to_owned(), 24.0)]);
    assert_eq!(runs[0].style.fill, vectorcraft_color::Paint::solid(vectorcraft_color::Color::rgb(1.0, 0.0, 0.0)), "the range's colour");
}

/// A new pattern a script uses only as a run's fill in linked text becomes the document's pattern,
/// and the run paints with it: Paper.js's hosting finds new definitions through the items' own
/// styles, and a linked text item's own style holds no fill, its runs do.
fn a_new_pattern_in_linked_text_reaches_the_document<E: Engine>() {
    let (mut s, _, _, area) = document();
    threaded(&mut s, area);
    run::<E>(
        &mut s,
        &format!(
            "project.getItemByKey({}).getRange(0, 5).fillColor = {{ pattern: new PatternDefinition(Path.rectangle({{ point: [0, 0], size: [5, 5], insert: false }})) }}",
            area.0
        ),
    );
    let doc = &s.active().unwrap().doc;
    let pattern = doc.pattern("New Pattern").expect("the pattern only the text uses is the document's");
    assert_eq!(pattern.art[0].geometric_bounds().unwrap(), craft_geom::Rect::new(0.0, 0.0, 5.0, 5.0));
    assert!(doc.swatch_name_taken("New Pattern"), "it gets a swatch");
    let back = text(&s, area).xf.inverse();
    assert_eq!(
        text(&s, area).runs[0].style.fill,
        Paint::Pattern { pattern: "New Pattern".into(), xf: back },
        "the run paints with it, from the document's origin"
    );
}

/// `paintOrder: 'stroke'` on text is the stroke under its characters: the object's own, below the
/// Characters row, when its characters share it.
fn a_stroke_painted_first_goes_under_the_characters<E: Engine>() {
    let (mut s, _, point, _) = document();
    let black = vectorcraft_color::Paint::solid(vectorcraft_color::Color::BLACK);
    let under = |s: &Session| {
        let n = node(s, point);
        let (below, _) = n.appearance.split_contents();
        match below {
            [vectorcraft_doc::AppearanceItem::Stroke(stroke)] => Some((stroke.paint.clone(), stroke.width)),
            [] => None,
            other => panic!("{other:?}"),
        }
    };
    let item = format!("var t = project.getItemByKey({})\n", point.0);
    run::<E>(&mut s, &format!("{item}t.strokeColor = 'black'\nt.strokeWidth = 4\nt.paintOrder = 'stroke'"));
    assert_eq!(under(&s), Some((black.clone(), 4.0)));
    assert!(text(&s, point).runs.iter().all(|r| !r.style.has_stroke()), "the characters' own strokes go");

    // Scripts read it as the characters' stroke, painted first, and other edits keep it under them.
    let output = run::<E>(&mut s, &format!("{item}console.log(t.paintOrder, t.strokeWidth)\nt.content = 'Hello there'"));
    assert_eq!(output, ["stroke 4"]);
    assert_eq!((under(&s), text(&s, point).plain_text()), (Some((black.clone(), 4.0)), "Hello there".to_owned()));

    // Different strokes can't go under the characters together: they stay theirs, painted last.
    run::<E>(&mut s, &format!("{item}t.getRange(0, 5).strokeColor = 'red'"));
    assert_eq!(under(&s), None);
    let strokes: Vec<bool> = text(&s, point).runs.iter().map(|r| r.style.stroke == black).collect();
    assert_eq!(strokes, [false, true], "red, then black");

    run::<E>(&mut s, &format!("{item}t.strokeColor = 'black'\nt.paintOrder = 'stroke'"));
    assert_eq!(under(&s), Some((black.clone(), 4.0)));
    run::<E>(&mut s, &format!("{item}t.paintOrder = 'fill'"));
    assert_eq!(under(&s), None);
    assert!(text(&s, point).runs.iter().all(|r| r.style.stroke == black && r.style.stroke_width == 4.0), "the stroke is the characters' again");

    // Under some characters only, it would outline the others too.
    run::<E>(&mut s, &format!("{item}t.getRange(0, 5).paintOrder = 'stroke'"));
    assert_eq!(under(&s), None);
    assert!(text(&s, point).runs.iter().all(|r| r.style.stroke == black), "the characters keep their stroke");
}

fn area_options_go_back<E: Engine>() {
    let (mut s, _, _, area) = document();
    run::<E>(&mut s, &format!("var area = project.getItemByKey({})\n area.columns = 2\n area.gutter = 6", area.0));
    let t = text(&s, area);
    assert_eq!((t.area.columns, t.area.gutter), (2, 6.0));
    // Paper.js leaves its defaults out of its JSON, and they still go back:
    run::<E>(&mut s, &format!("project.getItemByKey({}).columns = 1", area.0));
    assert_eq!(text(&s, area).area.columns, 1, "back to one column");
}

/// A script's `lineWrap` is the paragraph's composer: `normal` breaks lines one at a time,
/// `paragraph` over the whole paragraph, and a change keeps it Standard (not shaping complex
/// scripts) or not.
fn the_composer_keeps_its_family<E: Engine>() {
    let (mut s, _, _, area) = document();
    s.execute("text.setFormat", &json!({"ids": [area.0], "composer": "standardEveryLine"})).unwrap();
    let output = run::<E>(
        &mut s,
        &format!("var area = project.getItemByKey({})\n console.log(area.paragraphs[0].lineWrap)\n area.paragraphs[0].lineWrap = 'normal'", area.0),
    );
    assert_eq!(output, ["paragraph"]);
    assert_eq!(text(&s, area).para.composer, Composer::StandardSingleLine);
}

/// The styles a script sets go to the document under Paper.js's names, and come back from it the
/// same: the cases, OpenType features, the last line's justification and its ranges, indents, tab
/// stops and hyphenation.
fn styles_go_back_and_forth_by_their_names<E: Engine>() {
    let (mut s, _, point, area) = document();
    run::<E>(
        &mut s,
        &format!(
            "var point = project.getItemByKey({}), area = project.getItemByKey({})\n\
             point.getRange(0, 5).letterCase = 'uppercase'\n\
             point.getRange(6, 11).letterCase = 'small-caps'\n\
             point.getRange(0, 5).fontFeatures = {{ dlig: true, liga: false, salt: 2 }}\n\
             point.paragraphs[0].hyphenation = 'auto'\n\
             area.paragraphs[0].set({{ justification: 'justify', justificationLast: 'justify', indentStart: 5, indentEnd: 6,\n\
                 indentFirstLine: 7, tabStops: [{{ position: 30, alignment: 'right', leader: '.' }}],\n\
                 justificationRanges: {{ wordSpacing: {{ min: 70, max: 150 }}, glyphScaling: {{ min: 95, desired: 98, max: 102 }} }},\n\
                 hyphenation: {{ minWordLength: 8, minBefore: 2, minAfter: 4, maxLines: 3, mixedCase: false }} }})",
            point.0, area.0
        ),
    );
    let (p, a) = (text(&s, point), text(&s, area));
    let (hello, world) = (&p.runs[0].style, &p.runs.last().unwrap().style);
    assert!(hello.all_caps && hello.small_caps.is_none() && !world.all_caps && world.small_caps.is_some(), "the cases");
    let mut features = hello.features.clone();
    features.sort();
    assert_eq!(features, ["-liga", "dlig", "salt=2"]);
    assert!(p.para.hyphenate, "'auto' hyphenates");
    assert_eq!(a.para.justify, Justify::JustifyAll);
    assert_eq!((a.para.left_indent, a.para.right_indent, a.para.first_line_indent), (5.0, 6.0, 7.0));
    assert_eq!(a.para.tabs.iter().map(|tab| (tab.position, tab.align)).collect::<Vec<_>>(), [(30.0, TabAlign::Right)]);
    let j = &a.para.justification;
    assert_eq!((j.word_spacing, j.letter_spacing, j.glyph_scaling), ([70.0, 100.0, 150.0], [0.0; 3], [95.0, 98.0, 102.0]), "ranges left out stay");
    let h = &a.para.hyphenation;
    assert!(a.para.hyphenate);
    assert_eq!((h.words_longer_than, h.after_first, h.before_last, h.hyphen_limit, h.capitalized), (7, 2, 4, 3, false));
    let plain = s.execute("text.create", &json!({"x": 10, "y": 250, "text": "Plain"})).unwrap()["id"].clone();
    let output = run::<E>(
        &mut s,
        &format!(
            "var point = project.getItemByKey({}), area = project.getItemByKey({})\n\
             var range = point.getRange(0, 5), style = area.paragraphs[0]\n\
             console.log(JSON.stringify([range.letterCase, point.getRange(6, 11).letterCase, range.fontFeatures,\n\
                 style.justificationLast, style.indentStart, style.indentEnd, style.indentFirstLine, style.tabStops[0].alignment,\n\
                 style.hyphenation, project.getItemByKey({}).paragraphs[0].hyphenation, style.justificationRanges]))",
            point.0, area.0, plain
        ),
    );
    let read: serde_json::Value = serde_json::from_str(&output[0]).unwrap();
    assert_eq!(
        read,
        json!(["uppercase", "small-caps", { "dlig": true, "liga": false, "salt": 2 }, "justify", 5, 6, 7, "right",
            { "minWordLength": 8, "minBefore": 2, "minAfter": 4, "maxLines": 3, "zone": 0, "mixedCase": false }, "manual",
            { "wordSpacing": { "min": 70, "desired": 100, "max": 150 }, "letterSpacing": { "min": 0, "desired": 0, "max": 0 },
                "glyphScaling": { "min": 95, "desired": 98, "max": 102 } }])
    );
}

/// A paragraph whose direction comes from its text reads as the direction it resolves to, and keeps
/// taking it from its text; its starts and ends are on the sides of that direction.
fn paragraphs_read_the_direction_of_their_text<E: Engine>() {
    let mut s = Session::new();
    s.execute("file.new", &json!({"width": 400, "height": 300})).unwrap();
    let id = NodeId(s.execute("text.create", &json!({"x": 10, "y": 50, "text": "שלום עולם", "size": 24})).unwrap()["id"].as_u64().unwrap());
    let output = run::<E>(
        &mut s,
        &format!(
            "var style = project.getItemByKey({}).paragraphs[0]\n\
             console.log(style.direction)\n\
             style.indentStart = 10\n\
             style.justification = 'end'",
            id.0
        ),
    );
    assert_eq!(output, ["rtl"]);
    let para = text(&s, id).para;
    assert_eq!(para.direction, None, "still from its text");
    assert_eq!((para.right_indent, para.left_indent), (10.0, 0.0), "its start is on the right");
    assert_eq!(para.justify, Justify::Left, "its end is on the left");
}

fn scripts_make_new_text<E: Engine>() {
    let (mut s, ..) = document();
    run::<E>(&mut s, "new PointText({ point: [20, 200], content: 'New', fontSize: 18 })");
    let layer = s.active().unwrap().doc.layers[0].clone();
    let NodeKind::Text(t) = &layer.children().unwrap().last().unwrap().kind else {
        panic!("the new item is text");
    };
    assert_eq!((t.plain_text(), t.runs[0].style.size), ("New".to_owned(), 18.0));
    assert_eq!(t.xf.translation(), craft_geom::Vec2::new(20.0, 200.0), "at its point");
    assert!(t.cached_bounds.is_some(), "laid out");
}

/// Text a script makes on a path stays out of threads, as Scriptographer's tutorial makes it.
fn scripts_make_text_on_a_path<E: Engine>() {
    let (mut s, ..) = document();
    run::<E>(&mut s, "var textItem = new PathText(Path.circle(new Point(100, 100), 25))\ntextItem.content = 'This text runs along the path.'");
    let layer = s.active().unwrap().doc.layers[0].clone();
    let texts: Vec<String> = layer
        .children()
        .unwrap()
        .iter()
        .filter_map(|n| match &n.kind {
            NodeKind::Text(t) if matches!(t.kind, vectorcraft_doc::TextKind::OnPath { .. }) => Some(t.plain_text()),
            _ => None,
        })
        .collect();
    assert_eq!(texts, ["This text runs along the path."]);
    assert!(threads(&s).is_empty());
}

fn type_on_a_path_is_path_text<E: Engine>() {
    let (mut s, ..) = document();
    let path = NodeId(s.execute("shape.ellipse", &json!({"x": 50, "y": 150, "width": 100, "height": 100})).unwrap()["id"].as_u64().unwrap());
    let on_path =
        NodeId(s.execute("text.createInPath", &json!({"path": path.0, "mode": "onPath", "text": "Around"})).unwrap()["id"].as_u64().unwrap());
    let output = run::<E>(
        &mut s,
        &format!(
            "var text = project.getItemByKey({})\n\
             console.log(text.className, text.content, text.textPath.className, text.lines.length)\n\
             text.content = 'Around and around'",
            on_path.0
        ),
    );
    assert_eq!(output, ["PathText Around Path 1"]);
    assert_eq!(text(&s, on_path).plain_text(), "Around and around");
    assert!(matches!(text(&s, on_path).kind, vectorcraft_doc::TextKind::OnPath { .. }), "still on its path");
}

fn items_wrap_text<E: Engine>() {
    let (mut s, rectangle, ..) = document();
    run::<E>(&mut s, &format!("project.getItemByKey({}).textWrap = {{ offset: 10 }}", rectangle.0));
    let wrap = node(&s, rectangle).extras().wrap.unwrap();
    assert_eq!((wrap.offset, wrap.invert), (10.0, false));
}

/// Gradients in text are in the document for scripts, as those of other items, and in the text's
/// own space in the document, as its runs paint them: they turn with the text, and one that fits
/// the text still fits it while a script leaves it alone.
fn text_gradients_go_along_with_the_text<E: Engine>() {
    let (mut s, _, point, _) = document();
    let mut stops = vec![GradientStop::new(0.0, Color::rgb(1.0, 0.0, 0.0)), GradientStop::new(1.0, Color::rgb(0.0, 0.0, 1.0))];
    stops[0].midpoint = 0.3;
    let fitted = Paint::Gradient(Box::new(GradientPaint {
        gradient: Gradient::new(GradientKind::Linear, stops),
        geom: None,
        angle: 0.0,
        swatch: None,
        freeform: None,
        contour: None,
    }));
    let mut n = node(&s, point);
    if let NodeKind::Text(t) = &mut n.kind {
        for run in &mut t.runs {
            run.style.fill = fitted.clone();
        }
    }
    apply_patch(&mut s, &json!({ "replace": [n] })).unwrap();
    let (bounds, before) = (text(&s, point).local_bounds(), text(&s, point).xf.translation());
    let output = run::<E>(
        &mut s,
        &format!(
            "var text = project.getItemByKey({})\nvar round = function(x) {{ return Math.round(x * 1e3) / 1e3 }}\nconsole.log(round(text.fillColor.origin.x), round(text.fillColor.destination.x))\ntext.rotate(90)\n\
             text.getRange(0, 5).fillColor = {{ gradient: {{ stops: ['white', 'black'] }}, origin: [0, 0], destination: [50, 0] }}",
            point.0
        ),
    );
    let round = |x: f64| (x * 1e3).round() / 1e3;
    assert_eq!(output, [format!("{} {}", round(before.x + bounds.x0), round(before.x + bounds.x1))]);
    let t = text(&s, point);
    assert_eq!(t.xf.as_coeffs()[..4], [0.0, 1.0, -1.0, 0.0], "the text turned");
    let Paint::Gradient(g) = &t.runs[0].style.fill else { panic!("a gradient") };
    let geom = g.geom.expect("a placed gradient");
    let is_at = |p: Point, x: f64, y: f64| (t.xf * p).distance(Point::new(x, y)) < 1e-6;
    assert!(is_at(geom.start, 0.0, 0.0) && is_at(geom.end, 50.0, 0.0), "where the script put it in the document: {geom:?}");
    assert_eq!(g.gradient.stops[0].midpoint, 0.3, "the midpoint Paper.js can't show stays");
    assert_eq!(t.runs.last().unwrap().style.fill, fitted, "the rest still fits the text");
}

/// A freeform gradient in text goes along with it too: the points stay where they are in the text's
/// own space, with the document's colors.
fn freeform_gradients_go_along_with_the_text<E: Engine>() {
    let (mut s, _, point, _) = document();
    let cyan = Color::Cmyk { c: 0.8, m: 0.1, y: 0.0, k: 0.1 };
    let points = [(5.0, -10.0), (60.0, -4.0)].map(|(x, y)| FreeformPoint::new(Point::new(x, y), cyan)).to_vec();
    let mut paint = GradientPaint {
        gradient: Gradient::new(GradientKind::Freeform, vec![]),
        geom: None,
        angle: 0.0,
        swatch: None,
        freeform: None,
        contour: None,
    };
    paint.set_freeform(Freeform { points: points.clone(), ..Default::default() });
    let mut n = node(&s, point);
    if let NodeKind::Text(t) = &mut n.kind {
        for run in &mut t.runs {
            run.style.fill = Paint::Gradient(Box::new(paint.clone()));
        }
    }
    apply_patch(&mut s, &json!({ "replace": [n] })).unwrap();
    let at = text(&s, point).xf * points[0].at;
    let output = run::<E>(
        &mut s,
        &format!(
            "var text = project.getItemByKey({})\nvar at = text.fillColor.points[0].point\n\
             console.log(Math.round(at.x * 1e3), Math.round(at.y * 1e3))\ntext.rotate(90)",
            point.0
        ),
    );
    assert_eq!(output, [format!("{} {}", (at.x * 1e3).round(), (at.y * 1e3).round())], "in the document for scripts");
    let t = text(&s, point);
    assert_eq!(t.xf.as_coeffs()[..4], [0.0, 1.0, -1.0, 0.0], "the text turned");
    let Paint::Gradient(g) = &t.runs[0].style.fill else { panic!("a gradient") };
    for (now, was) in g.freeform.as_ref().unwrap().points.iter().zip(&points) {
        assert!(now.at.distance(was.at) < 1e-6 && now.color == cyan, "{now:?}");
    }
}

/// The colors of linked text go along with its first frame: whichever frame a script turns, the
/// story keeps its text and its gradients, and each frame its share.
fn gradients_of_linked_text_stay_when_a_frame_turns<E: Engine>() {
    let (mut s, _, _, area) = document();
    let stops = vec![GradientStop::new(0.0, Color::rgb(1.0, 0.0, 0.0)), GradientStop::new(1.0, Color::rgb(0.0, 0.0, 1.0))];
    let geom = GradientGeom { start: Point::new(0.0, 0.0), end: Point::new(40.0, 10.0), aspect: 1.0, focal: None };
    let mut n = node(&s, area);
    if let NodeKind::Text(t) = &mut n.kind {
        for run in &mut t.runs {
            run.style.fill = Paint::Gradient(Box::new(GradientPaint {
                gradient: Gradient::new(GradientKind::Linear, stops.clone()),
                geom: Some(geom),
                angle: geom.angle_deg(),
                swatch: None,
                freeform: None,
                contour: None,
            }));
        }
    }
    apply_patch(&mut s, &json!({ "replace": [n] })).unwrap();
    let next = threaded(&mut s, area);
    for turned in [next, area] {
        let was = [area, next].map(|id| text(&s, id).runs);
        assert!(was.iter().all(|runs| runs.iter().any(|run| !run.text.is_empty())), "each frame shows a part");
        let xf = text(&s, turned).xf;
        run::<E>(&mut s, &format!("project.getItemByKey({}).rotate(30)", turned.0));
        assert_ne!(text(&s, turned).xf, xf, "the frame turned");
        assert_eq!([area, next].map(|id| text(&s, id).runs), was);
    }
}

macro_rules! engine_tests {
    ($module:ident, $engine:ty) => {
        mod $module {
            #[test]
            fn a_moved_frame_takes_its_story_along() {
                super::a_moved_frame_takes_its_story_along::<$engine>();
            }

            #[test]
            fn reads_text() {
                super::reads_text::<$engine>();
            }

            #[test]
            fn text_gradients_go_along_with_the_text() {
                super::text_gradients_go_along_with_the_text::<$engine>();
            }

            #[test]
            fn freeform_gradients_go_along_with_the_text() {
                super::freeform_gradients_go_along_with_the_text::<$engine>();
            }

            #[test]
            fn gradients_of_linked_text_stay_when_a_frame_turns() {
                super::gradients_of_linked_text_stay_when_a_frame_turns::<$engine>();
            }

            #[test]
            fn lines_come_from_the_documents_layout() {
                super::lines_come_from_the_documents_layout::<$engine>();
            }

            #[test]
            fn lays_out_unchanged_text_from_the_document() {
                super::lays_out_unchanged_text_from_the_document::<$engine>();
            }

            #[test]
            fn threads_share_their_story() {
                super::threads_share_their_story::<$engine>();
            }

            #[test]
            fn a_changed_story_flows_across_its_frames() {
                super::a_changed_story_flows_across_its_frames::<$engine>();
            }

            #[test]
            fn scripts_link_and_unlink_frames() {
                super::scripts_link_and_unlink_frames::<$engine>();
            }

            #[test]
            fn scripts_link_text_on_paths() {
                super::scripts_link_text_on_paths::<$engine>();
            }

            #[test]
            fn scripts_link_new_frames() {
                super::scripts_link_new_frames::<$engine>();
            }

            #[test]
            fn a_changed_frame_keeps_the_story() {
                super::a_changed_frame_keeps_the_story::<$engine>();
            }

            #[test]
            fn a_content_edit_keeps_the_transform_and_frame() {
                super::a_content_edit_keeps_the_transform_and_frame::<$engine>();
            }

            #[test]
            fn writes_text_back_as_one_undo_step() {
                super::writes_text_back_as_one_undo_step::<$engine>();
            }

            #[test]
            fn ranges_style_runs() {
                super::ranges_style_runs::<$engine>();
            }

            #[test]
            fn a_new_pattern_in_linked_text_reaches_the_document() {
                super::a_new_pattern_in_linked_text_reaches_the_document::<$engine>();
            }

            #[test]
            fn a_stroke_painted_first_goes_under_the_characters() {
                super::a_stroke_painted_first_goes_under_the_characters::<$engine>();
            }

            #[test]
            fn area_options_go_back() {
                super::area_options_go_back::<$engine>();
            }

            #[test]
            fn scripts_make_new_text() {
                super::scripts_make_new_text::<$engine>();
            }

            #[test]
            fn scripts_make_text_on_a_path() {
                super::scripts_make_text_on_a_path::<$engine>();
            }

            #[test]
            fn type_on_a_path_is_path_text() {
                super::type_on_a_path_is_path_text::<$engine>();
            }

            #[test]
            fn the_composer_keeps_its_family() {
                super::the_composer_keeps_its_family::<$engine>();
            }

            #[test]
            fn styles_go_back_and_forth_by_their_names() {
                super::styles_go_back_and_forth_by_their_names::<$engine>();
            }

            #[test]
            fn paragraphs_read_the_direction_of_their_text() {
                super::paragraphs_read_the_direction_of_their_text::<$engine>();
            }

            #[test]
            fn items_wrap_text() {
                super::items_wrap_text::<$engine>();
            }
        }
    };
}

/// Canvas text in no family the canvases find is in the app's default family, as the document's
/// text is.
#[cfg(all(feature = "v8", not(target_arch = "wasm32")))]
#[test]
fn canvas_text_falls_back_to_the_default_family() {
    let (mut s, ..) = document();
    let family = vectorcraft_doc::CharStyle::default().font_family;
    let output = run::<vectorcraft_scriptographer::V8>(
        &mut s,
        &format!(
            "const ctx = new OffscreenCanvas(1, 1).getContext('2d')\n\
             const width = font => {{ ctx.font = font; return ctx.measureText('Hello World').width }}\n\
             console.log(width('20px \"No Such Font\"') === width('20px {family:?}'))"
        ),
    );
    assert_eq!(output, ["true"]);
}

/// A font a script adds is one the text it lays out in the same turn may be in: the app's font
/// database has it by then.
#[cfg(all(feature = "v8", not(target_arch = "wasm32")))]
#[test]
fn text_is_laid_out_in_the_fonts_scripts_add() {
    use vectorcraft_text::test_fonts::{VERTICAL_FAMILY, vertical_font};
    let file = std::env::temp_dir().join(format!("scriptographer-text-font-{}.ttf", std::process::id()));
    std::fs::write(&file, vertical_font(false).unwrap()).unwrap();
    let known = || vectorcraft_text::FontDb::global().families().iter().any(|family| family == VERTICAL_FAMILY);
    assert!(!known(), "not before");
    let (mut s, ..) = document();
    let output = run::<vectorcraft_scriptographer::V8>(
        &mut s,
        &format!(
            "fonts.add(await new FontFace('Mine', await new LocalFile({:?}).arrayBuffer()).load())\n\
             console.log(new PointText({{ point: [0, 0], content: 'Hi', fontFamily: {VERTICAL_FAMILY:?} }}).bounds.width > 0)",
            file.to_string_lossy()
        ),
    );
    std::fs::remove_file(&file).unwrap();
    assert_eq!(output, ["true"]);
    assert!(known(), "the layout had it");
}

#[cfg(feature = "boa")]
engine_tests!(boa, vectorcraft_scriptographer::Boa);
#[cfg(all(feature = "v8", not(target_arch = "wasm32")))]
engine_tests!(v8, vectorcraft_scriptographer::V8);
