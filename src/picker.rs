//! Search the selected connection’s live catalog locally and distinguish
//! previously saved choices from models offered by this provider.
use rune::{
    Align, Color, El, GrowthSpec, Key, KeyEvent, ScrollSpec, TextEdit, Tx, col, el, text,
    text_input,
};

use super::{DECIDER, Editor, PROVIDER, Page, Panel, chrome, icons};
use crate::catalog::Model;
use crate::preferences::Kind;

const ROW: f32 = 38.;
const PAGE: usize = 6;

#[derive(Default)]
pub(super) struct Picker {
    pub(super) search: TextEdit,
    items: Vec<Model>,
    current: Option<Model>,
    missing: Vec<Model>,
    matches: Vec<usize>,
    cursor: usize,
}

impl Picker {
    pub(super) fn current_listed(&self) -> bool {
        self.current
            .as_ref()
            .is_none_or(|m| !self.missing.contains(m))
    }

    pub(super) fn height(&self) -> f32 {
        166. + ROW * self.matches.len().clamp(1, PAGE) as f32
    }

    fn filter(&mut self) {
        let q = self.search.text.to_lowercase();
        self.matches.clear();
        for (i, pair) in self.items.iter().enumerate() {
            if !q.is_empty() {
                let value = if pair.model.is_empty() {
                    "off".into()
                } else {
                    format!("{} {}", pair.provider, pair.model).to_lowercase()
                };
                if !q.split_whitespace().all(|word| value.contains(word)) {
                    continue;
                }
            }
            self.matches.push(i);
        }
        self.cursor = 0;
    }

    fn row_key(&self, index: usize) -> String {
        format!("choice-{}", self.matches[index])
    }

    fn step(&mut self, step: isize, tx: &mut Tx) {
        if self.matches.is_empty() {
            return;
        }
        self.cursor = self
            .cursor
            .saturating_add_signed(step)
            .min(self.matches.len() - 1);
        tx.scroll_into_view(self.row_key(self.cursor));
    }
}

fn pair(provider: &str, model: &str) -> Option<Model> {
    let provider = provider.trim();
    let model = model.trim();
    (!model.is_empty() && !provider.is_empty()).then(|| Model {
        provider: provider.into(),
        model: model.into(),
    })
}

impl Editor {
    pub(super) fn populate(&mut self, i: usize) {
        let mut current = pair(&self.fields[i].text, &self.fields[i + 1].text);
        let off = Model {
            provider: String::new(),
            model: String::new(),
        };
        if i == DECIDER && current.is_none() {
            current = Some(off.clone());
        }
        let mut items: Vec<_> = current.iter().cloned().collect();
        if !self.destination_changed()
            && let Some(original) = &self.original
        {
            let saved = if i == PROVIDER {
                pair(&original.provider, &original.model)
            } else {
                pair(&original.decision_provider, &original.decision_model)
            };
            if let Some(saved) = saved
                && !items.contains(&saved)
            {
                items.push(saved);
            }
        }
        self.picker.missing.clear();
        if let Some(catalog) = &self.catalog {
            let offered = if i == PROVIDER {
                &catalog.planners
            } else {
                &catalog.decisions
            };
            self.picker.missing = items
                .iter()
                .filter(|m| !m.model.is_empty() && !offered.contains(m))
                .cloned()
                .collect();
            let pinned = items.len();
            for choice in offered {
                if !items[..pinned].contains(choice) {
                    items.push(choice.clone());
                }
            }
        }
        if i == DECIDER && !items.contains(&off) {
            items.push(off);
        }
        self.picker.items = items;
        self.picker.current = current;
        self.picker.filter();
    }

    fn choose(&mut self, pair: &Model) {
        let Page::Models(i) = self.page else {
            return;
        };
        self.fields[i].replace_text(&pair.provider);
        self.fields[i + 1].replace_text(&pair.model);
        self.edited(i);
        self.show(Page::Settings);
    }
}

impl Panel {
    pub(super) fn picker_key(&mut self, event: &KeyEvent, tx: &mut Tx) -> bool {
        let picker = &mut self.settings.picker;
        match event.key {
            Key::Up => picker.step(-1, tx),
            Key::Down => picker.step(1, tx),
            Key::PageUp => picker.step(-(PAGE as isize), tx),
            Key::PageDown => picker.step(PAGE as isize, tx),
            Key::Enter if !tx.key_repeat() => {
                if let Some(&index) = picker.matches.get(picker.cursor) {
                    let choice = picker.items[index].clone();
                    self.settings.choose(&choice);
                }
            }
            Key::Enter => (),
            _ => return false,
        }
        tx.instant();
        true
    }
}

fn choice(p: &Panel, i: usize) -> El {
    let picker = &p.settings.picker;
    let item = picker.items[picker.matches[i]].clone();
    let selected = picker.current.as_ref() == Some(&item);
    let missing = picker.missing.contains(&item);
    let name = if item.model.is_empty() {
        "Off"
    } else {
        item.model.as_str()
    };
    let detail = if missing {
        "Not listed".to_owned()
    } else if p.settings.kind == Kind::OpenAi {
        String::new()
    } else {
        item.provider.clone()
    };
    let mut row = chrome::interactive(format!("{} {}", name, item.provider))
        .help(format!("{} · {}", item.provider, name))
        .size(316., ROW)
        .px(8.)
        .gap(9.)
        .radius(10.)
        .fill(if i == picker.cursor {
            chrome::LINE
        } else {
            Color::WHITE.alpha(0.)
        })
        .child(
            text(name.to_owned())
                .font(chrome::BODY)
                .color(chrome::FG)
                .grow(1.)
                .min_w(0.)
                .truncate(),
        )
        .child(
            text(detail)
                .font(chrome::SMALL)
                .color(chrome::MUTED)
                .max_w(106.)
                .truncate()
                .align(Align::End),
        );
    if selected && !missing {
        row = row.child(chrome::icon(&icons::CHECK, 17., chrome::GREEN));
    }
    row.on_press_tx(move |p: &mut Panel, tx| {
        tx.instant();
        p.settings.choose(&item)
    })
}

pub(super) fn view(s: &Editor, root: El, i: usize) -> El {
    let picker = &s.picker;
    let y = picker.height() - 48.;
    let fetching = s.running.as_ref().is_some_and(|job| job.fetching);
    let filter = el()
        .absolute(18., 58.)
        .size(300., 36.)
        .radius(10.)
        .border(
            1.,
            if picker.search.focused {
                chrome::MUTED
            } else {
                Color::WHITE.alpha(0.16)
            },
        )
        .fill(Color::WHITE.alpha(0.06))
        .child(chrome::icon(&icons::SEARCH, 17., chrome::MUTED).absolute(10., 9.5))
        .child(
            text_input(&picker.search, chrome::BODY)
                .key("model-search")
                .label("Search models")
                .single_line()
                .absolute(0., 0.)
                .size(300., 36.)
                .pl(35.)
                .pr(10.)
                .py(9.)
                .color(chrome::FG)
                .placeholder("Search models", chrome::MUTED)
                .caret(chrome::FG, Color::WHITE.alpha(0.22))
                .on_edit(|p: &mut Panel| &mut p.settings.picker.search)
                .on_input_change(|p: &mut Panel, tx| {
                    p.settings.picker.filter();
                    tx.scroll_to_instant("choices", 0., 0.)
                })
                .on_input_key(Panel::settings_key),
        );
    let choices = if picker.matches.is_empty() {
        let hint = if fetching {
            "Fetching models…"
        } else if s.catalog.is_none() && picker.search.text.is_empty() {
            "Fetch models or enter one manually"
        } else {
            "No matching models"
        };
        text(hint)
            .font(chrome::BODY)
            .color(chrome::MUTED)
            .absolute(18., 114.)
    } else {
        col()
            .key("choices")
            .absolute(10., 104.)
            .size(316., y - 118.)
            .scroll(ScrollSpec {
                stick_bottom: false,
            })
            .child(
                col()
                    .key("model-rows")
                    .growth(GrowthSpec::default())
                    .virtual_rows(
                        picker.matches.len(),
                        ROW,
                        |p: &Panel, idx| p.settings.picker.row_key(idx).into(),
                        choice,
                    ),
            )
    };
    let root = if s.catalog.is_some()
        && i == PROVIDER
        && s.catalog.as_ref().is_some_and(|c| c.planners.is_empty())
    {
        root.child(
            chrome::button("Providers", false)
                .key("providers")
                .absolute(140., y)
                .w(94.)
                .on_press_tx(|p: &mut Panel, tx| {
                    tx.instant();
                    p.settings.providers(tx);
                }),
        )
    } else {
        root
    };
    root.child(filter)
        .child(choices)
        .child(
            chrome::button("Enter manually", false)
                .key("manual")
                .absolute(18., y)
                .w(111.)
                .on_press_tx(move |p: &mut Panel, tx| {
                    tx.instant();
                    p.settings.show(Page::Manual(i));
                }),
        )
        .child(
            chrome::tool(
                if fetching {
                    "Dismiss fetch"
                } else {
                    "Fetch models"
                },
                if fetching {
                    &icons::STOP
                } else {
                    &icons::REFRESH
                },
            )
            .key("fetch")
            .absolute(286., y)
            .on_press_tx(|p: &mut Panel, tx| p.request(true, tx)),
        )
}
