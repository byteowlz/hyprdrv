//! Search a previously requested catalog. Opening or filtering never sends a request.
use super::{
    Color, Cursor, DECIDER, Editor, El, Key, KeyEvent, PROVIDER, Panel, TextEdit, TextStyle, Tx,
    button, el, mint, row, text, text_input,
};
use crate::catalog::Model;

const PAGE: usize = 4;

#[derive(Default)]
pub(super) struct Picker {
    field: Option<usize>,
    pinned: Vec<Model>,
    search: TextEdit,
    cursor: usize,
}

impl Picker {
    pub(super) fn open(&self) -> bool {
        self.field.is_some()
    }

    pub(super) fn reset_cursor(&mut self) {
        self.cursor = 0;
    }

    fn pin(&mut self, provider: &str, model: &str) {
        let pair = Model {
            provider: provider.trim().into(),
            model: model.trim().into(),
        };
        if !pair.provider.is_empty() && !pair.model.is_empty() && !self.pinned.contains(&pair) {
            self.pinned.push(pair);
        }
    }
}

impl Editor {
    fn matches(&self) -> Vec<&Model> {
        let picker = &self.picker;
        let offered = self.catalog.as_ref().map(|catalog| {
            if picker.field == Some(DECIDER) {
                &catalog.decisions
            } else {
                &catalog.planners
            }
        });
        let words = picker.search.text.to_lowercase();
        picker
            .pinned
            .iter()
            .chain(
                offered
                    .into_iter()
                    .flatten()
                    .filter(|m| !picker.pinned.contains(m)),
            )
            .filter(|m| {
                if words.is_empty() {
                    return true;
                }
                let pair = format!("{} {}", m.provider, m.model).to_lowercase();
                words.split_whitespace().all(|word| pair.contains(word))
            })
            .collect()
    }

    fn close_picker(&mut self) {
        if let Some(i) = self.picker.field {
            self.fields[i + 1].focused = true;
        }
        self.picker = Picker::default();
    }

    fn select(&mut self, pair: &Model) {
        if let Some(i) = self.picker.field {
            self.fields[i].replace_text(&pair.provider);
            self.fields[i + 1].replace_text(&pair.model);
            self.edited(i);
            self.close_picker();
        }
    }

    fn step(&mut self, by: isize) {
        let last = self.matches().len().saturating_sub(1);
        self.picker.cursor = self.picker.cursor.saturating_add_signed(by).min(last);
    }
}

impl Panel {
    pub(super) fn open_picker(&mut self, i: usize, tx: &mut Tx) {
        if !self.accepts_input() || !self.settings.open {
            return;
        }
        tx.instant();
        let s = &mut self.settings;
        let mut picker = Picker {
            field: Some(i),
            ..Default::default()
        };
        picker.pin(&s.fields[i].text, &s.fields[i + 1].text);
        if !s.destination_changed()
            && let Some(p) = &s.original
        {
            if i == PROVIDER {
                picker.pin(&p.provider, &p.model);
            } else {
                picker.pin(&p.decision_provider, &p.decision_model);
            }
        }
        for field in &mut s.fields {
            field.focused = false;
        }
        picker.search.focused = true;
        s.picker = picker;
    }

    pub(super) fn picker_key(&mut self, event: &KeyEvent, tx: &mut Tx) -> bool {
        let s = &mut self.settings;
        match event.key {
            Key::Escape => s.close_picker(),
            Key::Up => s.step(-1),
            Key::Down => s.step(1),
            Key::PageUp => s.step(-(PAGE as isize)),
            Key::PageDown => s.step(PAGE as isize),
            Key::Enter if !tx.key_repeat() => {
                let pair = s.matches().get(s.picker.cursor).copied().cloned();
                if let Some(pair) = pair {
                    s.select(&pair);
                }
            }
            Key::Enter | Key::Command('s') => {}
            _ => return false,
        }
        tx.instant();
        true
    }
}

pub(super) fn trigger(i: usize, y: f32) -> El {
    let label = if i == PROVIDER {
        "Choose planner model"
    } else {
        "Choose decision model"
    };
    let stroke = |x, angle| {
        el().absolute(x, 19.)
            .size(8., 1.8)
            .radius(1.)
            .fill(Color::WHITE)
            .rotate(angle)
    };
    row()
        .absolute(470., y)
        .size(40., 40.)
        .key(label)
        .label(label)
        .radius(11.)
        .cursor(Cursor::Pointer)
        .fill(Color::WHITE.alpha(0.075))
        .hover(Color::WHITE.alpha(0.16))
        .focusable(true)
        .focus_ring(1.5, 2., mint())
        .on_key(|_: &mut Panel, _, _| false)
        .child(stroke(13., 0.75))
        .child(stroke(18., -0.75))
        .on_press_tx(move |p: &mut Panel, tx| p.open_picker(i, tx))
}

pub(super) fn view(s: &Editor) -> El {
    let picker = &s.picker;
    let decision = picker.field == Some(DECIDER);
    let rows = s.matches();
    let first = picker.cursor / PAGE * PAGE;
    let white = Color::WHITE;
    let muted = white.alpha(0.7);
    let mut menu = el()
        .key("model-picker")
        .absolute(66., if decision { 162. } else { 110. })
        .size(444., 288.)
        .fill(rune::oklch(0.238, 0.015, 233.))
        .border(1., white.alpha(0.25))
        .radius(15.)
        .modal(true, |p: &mut Panel| p.settings.close_picker())
        .child(
            text_input(&picker.search, TextStyle::new(14., 490.))
                .key("model-search")
                .label("Search models")
                .single_line()
                .absolute(12., 12.)
                .size(336., 40.)
                .px(10.)
                .py(10.)
                .radius(9.)
                .fill(white.alpha(0.07))
                .border(1., mint())
                .color(white)
                .caret(mint(), mint().alpha(0.25))
                .placeholder(
                    if decision {
                        "Search decision models"
                    } else {
                        "Search planner models"
                    },
                    muted,
                )
                .on_edit(|p: &mut Panel| &mut p.settings.picker.search)
                .on_input_change(|p: &mut Panel, _| p.settings.picker.reset_cursor())
                .on_input_key(Panel::settings_key),
        )
        .child(button("Back", 356., 12., 76., false, |p, tx| {
            tx.instant();
            p.settings.close_picker()
        }));
    if rows.is_empty() {
        let hint = if s.running.as_ref().is_some_and(|job| job.fetching) {
            "Fetching models…"
        } else if s.catalog.is_none() {
            "Go back and fetch models, or enter an ID manually."
        } else {
            "No matching models. Try a different search."
        };
        menu = menu.child(
            text(hint)
                .absolute(22., 110.)
                .w(400.)
                .font(TextStyle::new(14., 470.))
                .color(muted),
        );
    }
    for (index, &pair) in rows.iter().enumerate().skip(first).take(PAGE) {
        let selected = picker.cursor == index;
        let choice = pair.clone();
        menu = menu.child(
            row()
                .key(format!("model-row-{index}"))
                .label(format!("{} {}", pair.provider, pair.model))
                .absolute(12., 61. + 43. * (index - first) as f32)
                .size(420., 40.)
                .radius(8.)
                .px(10.)
                .gap(12.)
                .center()
                .fill(if selected {
                    mint().alpha(0.15)
                } else {
                    white.alpha(0.035)
                })
                .hover(white.alpha(0.13))
                .cursor(Cursor::Pointer)
                .child(
                    text(pair.provider.clone())
                        .w(111.)
                        .truncate()
                        .font(TextStyle::new(13., 500.))
                        .color(muted),
                )
                .child(
                    text(pair.model.clone())
                        .w(276.)
                        .truncate()
                        .font(TextStyle::new(14., 560.))
                        .color(if selected { mint() } else { white }),
                )
                .on_press_tx(move |p: &mut Panel, tx| {
                    tx.instant();
                    p.settings.select(&choice)
                }),
        );
    }
    let count = rows.len();
    if decision {
        menu = menu.child(button("No decision", 12., 236., 115., false, |p, tx| {
            tx.instant();
            p.settings.select(&Model {
                provider: String::new(),
                model: String::new(),
            });
        }));
    }
    if count > 0 {
        menu = menu.child(
            text(format!(
                "{}–{} of {count}",
                first + 1,
                (first + PAGE).min(count)
            ))
            .absolute(141., 247.)
            .font(TextStyle::new(13., 480.))
            .color(muted),
        );
    }
    if first > 0 {
        menu = menu.child(button("Prev", 284., 236., 70., false, |p, _| {
            p.settings.step(-(PAGE as isize))
        }));
    }
    if first + PAGE < count {
        menu = menu.child(button("Next", 362., 236., 70., false, |p, _| {
            p.settings.step(PAGE as isize)
        }));
    }
    menu
}
