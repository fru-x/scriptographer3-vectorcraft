//! The Scriptographer Console panel, as the original Scriptographer's console was: a multi-line
//! field on top where Return runs the line it ends as PaperScript, in the console's own project on
//! the active document (each line one undo step), and ⌘Return (Ctrl+Return) runs what is selected
//! in it, else the whole field, and under it everything scripts printed, errors
//! marked. The divider between them shares the panel's height. A click selects a line, and the
//! line's menu copies it or the selected ones; the footer clears the log.

use craft::behavior::dock::SplitSize;
use craft::behavior::{Axis, DisplayOrder, IconId, ItemSource, Selection};
use craft::theme::variant::Tone;
use craft::ui::buttons::IconButton;
use craft::ui::contract::{Bind, CollectionEvent, Props as _, ScrollAnchor, Show as _, ShowCollection as _, ShowContainer as _, SizeLimits, Sizing};
use craft::ui::docking::tree::FrameRules;
use craft::ui::docking::{SplitArea, SplitFramesCx as _};
use craft::ui::layout_components::{Row, Stack};
use craft::ui::list::{List, ListRow};
use craft::ui::menu::{Menu, MenuItem};
use craft::ui::primitives::IconSpec;
use craft::ui::primitives::SubmitKey;
use craft::ui::style::TypeRole;
use craft::ui::text::TextField;
use egui::Ui;
use serde_json::json;

use crate::VectorcraftApp;

pub const ID: &str = "scriptographerConsole";

/// The input field's share of the panel's height until the divider moves.
const INPUT_SHARE: f32 = 0.2;

/// The two parts of the panel the divider shares the height between.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum Part {
    Input,
    Log,
}

/// The log's lines as the list's rows, by their index.
struct Lines(usize);

impl DisplayOrder<usize> for Lines {
    fn len(&self) -> usize {
        self.0
    }

    fn key(&self, at: usize) -> usize {
        at
    }

    fn index_of(&self, key: &usize) -> Option<usize> {
        (*key < self.0).then_some(*key)
    }
}

impl ItemSource<usize> for Lines {}

pub fn show(app: &mut VectorcraftApp, ui: &mut Ui) {
    let count = app.scripts.log().len();
    let selection = &mut app.ui.scriptographer_console_selection;
    selection.items.retain(|i| *i < count);
    let share = app.ui.scriptographer_console_share.unwrap_or(INPUT_SHARE);
    let mut input = app.ui.scriptographer_console_input.clone();
    let (mut clear, mut copy, mut edited, mut shared, mut submitted) = (false, None, None, None, None);
    let footer = |ui: &mut Ui, _: &mut craft::ui::contract::BodyCx<'_>| {
        Row::new().fill_width().show(ui, |ui, _| {
            // Scriptographer's console cleared with its refresh arrows.
            let label = tl!("Clear Console");
            clear = IconButton::new(IconId::new("refresh-cw")).label(label).tooltip(label).enabled(count > 0).show(ui).clicked();
        });
    };
    let log = app.scripts.log();
    Stack::new().fill().footer(footer).show(ui, |ui, _| {
        let limits = |_: &Part| SizeLimits::default();
        let rules = FrameRules::new(&limits);
        let split = SplitArea::pair(tl!("Console"), Axis::Y, (Part::Input, Part::Log), SplitSize::Ratio(share), rules, 0)
            .divider_label(tl!("Console Input Height"))
            .show(ui, |ui, body| {
                for (part, rect) in body.group_frames::<Part>() {
                    Stack::new().show_at(ui, rect, |ui, _| match part {
                        // A multi-line field, as Scriptographer's: Return goes to a new line as
                        // usual, and runs the line it ends. The text stays, to run lines again.
                        Part::Input => {
                            let lines = (rect.height() / ui.text_style_height(&egui::TextStyle::Monospace)).floor().max(1.0) as usize;
                            // As wide and high as its part of the panel.
                            let field = TextField::new(tl!("Console Input"), Bind::given(input.clone())).mono().lines(lines).sizing(Sizing::Fill);
                            let out = field.submits().submit_key(SubmitKey::CommandEnter).show(ui);
                            edited = out.events.value().cloned();
                            // ⌘Return runs what is selected in the field, else all of it.
                            if out.submitted {
                                submitted = Some(selected(ui.ctx(), &input).filter(|s| !s.trim().is_empty()));
                            }
                        }
                        Part::Log => {
                            let out = List::<usize>::new(tl!("Console"))
                                .row_menu()
                                .sizing(Sizing::Fill)
                                .scroll_anchor(ScrollAnchor::End)
                                .selection(Bind::bound(&mut *selection))
                                .show_items(ui, &Lines(count), &mut |key, icx| {
                                    let Some(line) = log.get(*key) else { return ListRow::new(String::new()) };
                                    let row = ListRow::new(line.text.clone()).role(TypeRole::Mono).state(icx.row.clone());
                                    if line.error { row.icon(IconSpec::svg(IconId::new("error"))).tone(Tone::Bad) } else { row }
                                });
                            if let Some(line) = out.menu.map(|request| request.key).filter(|k| *k < count) {
                                // The row's More button can open the menu without a selection gesture.
                                if out.events.iter().any(|e| matches!(e, CollectionEvent::ContextMenu(_))) && !selection.items.contains(&line) {
                                    *selection = Selection::single(line);
                                }
                                Menu::context(tl!("Console"), &out.response).show(ui, |ui, _| {
                                    if MenuItem::new(tl!("Copy Line")).show(ui).ran {
                                        copy = Some(vec![line]);
                                    }
                                    if MenuItem::new(tl!("Copy Selected")).enabled(!selection.items.is_empty()).show(ui).ran {
                                        copy = Some(selection.items.to_vec());
                                    }
                                });
                            }
                        }
                    });
                }
            });
        // The divider keeps the input's share of the height, as it was given.
        if let Some(SplitSize::Ratio(share)) = split.output.pair_size().value().copied() {
            shared = Some(share);
        }
    });
    if let Some(share) = shared {
        app.ui.scriptographer_console_share = Some(share);
    }
    if let Some(text) = edited {
        if let Some(line) = ended_line(&input, &text).filter(|l| !l.is_empty())
            && let Err(e) = app.run("ui.scriptographerEvaluate", json!({ "code": line }))
        {
            app.status(e);
        }
        input = text;
    }
    if let Some(selection) = submitted {
        let code = selection.unwrap_or_else(|| input.clone());
        if !code.trim().is_empty()
            && let Err(e) = app.run("ui.scriptographerEvaluate", json!({ "code": code.trim() }))
        {
            app.status(e);
        }
    }
    app.ui.scriptographer_console_input = input;
    if let Some(mut lines) = copy {
        lines.sort_unstable();
        let text: Vec<&str> = lines.iter().filter_map(|i| app.scripts.log().get(*i)).map(|l| l.text.as_str()).collect();
        app.clipboard_out = Some(text.join("\n"));
    }
    if clear {
        app.scripts.clear_log();
        app.ui.scriptographer_console_selection = Selection::default();
    }
}

/// The part of `text` selected in the focused text field, if it has a selection. The framework's
/// field reports none, so it is read from the field's own editing state.
fn selected(ctx: &egui::Context, text: &str) -> Option<String> {
    let id = ctx.memory(|m| m.focused())?;
    let range = egui::TextEdit::load_state(ctx, id)?.cursor.char_range()?;
    let (p, q): (usize, usize) = (range.primary.index.into(), range.secondary.index.into());
    let (a, b) = (p.min(q), p.max(q));
    (a < b).then(|| text.chars().skip(a).take(b - a).collect())
}

/// The line the newline typed in `before`, giving `after`, ended, trimmed: `None` when the edit
/// was anything but one newline typed. The field reports no caret, so the newline is where the
/// two texts first differ; one typed next to another can't be told from it, and ends the line
/// before them.
fn ended_line(before: &str, after: &str) -> Option<String> {
    let at = before.char_indices().zip(after.chars()).find(|((_, a), b)| a != b).map_or(before.len(), |((i, _), _)| i);
    let rest = after.get(at..)?;
    (rest.strip_prefix('\n')? == &before[at..]).then(|| {
        let head = &before[..at];
        head.strip_suffix('\n').unwrap_or(head).rsplit('\n').next().unwrap_or_default().trim().to_owned()
    })
}

#[cfg(test)]
#[test]
fn return_runs_the_line_it_ends() {
    assert_eq!(ended_line("a = 1\nb = 2", "a = 1\nb = 2\n").as_deref(), Some("b = 2"));
    assert_eq!(ended_line("a = 1\nb = 2", "a = 1\n\nb = 2").as_deref(), Some("a = 1"), "a line in the middle, its newline just typed");
    assert_eq!(ended_line("", "\n").as_deref(), Some(""), "an empty line runs nothing");
    assert_eq!(ended_line("a = 1", "a = 12"), None, "a character typed is no newline");
    assert_eq!(ended_line("a\nb", "a\nb\nc\n"), None, "a paste is no newline typed");
}
