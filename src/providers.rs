//! Saved, detected and manual connections share the same editor. The first
//! network request to a newly detected provider follows an explicit selection.
use std::sync::mpsc::{self, Receiver, TryRecvError};
use std::time::Duration;

use rune::{El, ScrollSpec, Tx, col, text};

use super::{Editor, KEY, Page, Panel, URL, chrome, gateway, icons};
use crate::discovery::{self, Candidate};
use crate::preferences::{self, Kind, MAX_PROFILES, Preferences, Profiles};

const ROW: f32 = 52.;
const ADD_HEIGHT: f32 = 124.;

#[derive(Default)]
pub(super) struct Book {
    disk: Option<Profiles>,
    routes: Vec<Preferences>,
    pub(super) index: Option<usize>,
    pub(super) adding: bool,
    detected: Vec<Candidate>,
    lookup: Option<Receiver<Vec<Candidate>>>,
}

fn same(a: &Preferences, kind: Kind, url: &str) -> bool {
    a.kind == kind && gateway::same_route(kind, &a.base_url, url)
}

pub(super) fn name(kind: Kind, url: &str) -> String {
    if kind == Kind::Eavs && url.is_empty() {
        return "Local EAVS".into();
    }
    url.strip_prefix("https://")
        .unwrap_or(url)
        .trim_end_matches('/')
        .to_owned()
}

impl Book {
    #[cfg(test)]
    pub(super) fn set_detected(&mut self, found: Vec<Candidate>) {
        self.detected = found;
    }

    pub(super) fn load(disk: Option<Profiles>) -> Self {
        let routes = disk
            .as_ref()
            .map(|d| {
                std::iter::once(d.active.clone())
                    .chain(d.saved.clone())
                    .collect()
            })
            .unwrap_or_default();
        Self {
            index: disk.as_ref().map(|_| 0),
            disk,
            routes,
            ..Self::default()
        }
    }

    pub(super) fn poll(&mut self, tx: &mut Tx) -> bool {
        let Some(rx) = &self.lookup else {
            return false;
        };
        match rx.try_recv() {
            Ok(found) => self.detected = found,
            Err(TryRecvError::Disconnected) => (),
            Err(TryRecvError::Empty) => {
                tx.wake_after(Duration::from_millis(32));
                return false;
            }
        }
        self.lookup = None;
        true
    }

    fn hints(&self) -> impl Iterator<Item = &Candidate> {
        self.detected
            .iter()
            .filter(|c| !self.routes.iter().any(|r| same(r, Kind::Eavs, &c.url)))
    }

    fn count(&self) -> usize {
        self.routes.len() + self.hints().count()
    }

    pub(super) fn height(&self) -> f32 {
        56. + ROW * self.count().min(5) as f32 + ADD_HEIGHT
    }

    pub(super) fn check(&self, p: &Preferences) -> Result<(), &'static str> {
        if self
            .routes
            .iter()
            .enumerate()
            .any(|(i, r)| Some(i) != self.index && same(r, p.kind, &p.base_url))
        {
            return Err("Already added. Select the saved provider to edit it.");
        }
        if self.index.is_none() && self.routes.len() >= MAX_PROFILES {
            return Err("Remove a saved provider before adding another.");
        }
        Ok(())
    }

    pub(super) fn save(
        &self,
        root: &std::path::Path,
        active: Preferences,
    ) -> Result<(), &'static str> {
        self.check(&active)?;
        let saved = self
            .routes
            .iter()
            .enumerate()
            .filter(|(i, _)| Some(*i) != self.index)
            .map(|(_, r)| r.clone())
            .collect();
        preferences::save_profiles(root, self.disk.as_ref(), &Profiles { active, saved })
    }
}

impl Editor {
    pub(super) fn discover(&mut self, tx: &mut Tx) {
        if !self.root.is_absolute() || self.load_error.is_some() {
            return;
        }
        let (send, reply) = mpsc::channel();
        let root = self.root.clone();
        if std::thread::Builder::new()
            .name("EAVS detection".into())
            .spawn(move || {
                let _ = send.send(discovery::detect(&root));
            })
            .is_ok()
        {
            self.book.lookup = Some(reply);
            tx.wake_after(super::super::FRAME);
        }
    }

    // Stage edits while moving between providers. No disk change until Save.
    pub(super) fn providers(&mut self, tx: &mut Tx) {
        self.changed();
        if let Ok(p) = self.draft()
            && self.book.check(&p).is_ok()
        {
            match self.book.index {
                Some(i) => self.book.routes[i] = p.clone(),
                None => {
                    self.book.index = Some(self.book.routes.len());
                    self.book.routes.push(p.clone());
                }
            }
            self.original = Some(p);
            self.fields[KEY].clear();
        } else if self.book.adding || self.destination_changed() {
            self.cancel_connection();
        }
        self.show(Page::Providers);
        self.discover(tx);
    }

    fn load_route(&mut self, index: Option<usize>, kind: Kind, url: &str) {
        self.changed();
        self.catalog = None;
        self.book.index = index;
        self.original = index.map(|i| self.book.routes[i].clone());
        let p = self.original.clone().unwrap_or_else(|| Preferences {
            kind,
            base_url: url.to_owned(),
            provider: if kind == Kind::OpenAi {
                "openai".to_owned()
            } else {
                String::new()
            },
            ..Default::default()
        });
        self.kind = p.kind;
        self.fields = Self::editors(&p);
    }

    fn select(&mut self, index: usize) {
        if index >= self.book.routes.len() {
            return;
        }
        let editing = Some(index) == self.book.index;
        self.load_route(Some(index), Kind::Eavs, "");
        self.book.adding = false;
        self.show(if editing {
            Page::Connection
        } else {
            Page::Settings
        });
    }

    pub(super) fn add(&mut self, kind: Kind, url: &str) {
        if self.book.routes.len() >= MAX_PROFILES {
            self.message = Some(Err("Remove a saved provider first.".into()));
            return;
        }
        self.return_index = self.book.index;
        self.load_route(None, kind, url);
        self.book.adding = true;
        self.show(Page::Connection);
        if !url.is_empty() {
            self.fields[URL].focused = false;
            self.fields[KEY].focused = true;
        }
    }

    pub(super) fn cancel_connection(&mut self) {
        let index = if self.book.adding {
            self.return_index.take()
        } else {
            self.book.index
        };
        self.load_route(index, Kind::Eavs, "");
        self.book.adding = false;
        self.show(Page::Providers);
    }

    fn forget(&mut self, index: usize) {
        if index >= self.book.routes.len() || Some(index) == self.book.index {
            return;
        }
        self.book.routes.remove(index);
        if let Some(selected) = self.book.index.as_mut()
            && *selected > index
        {
            *selected -= 1;
        }
        self.show(Page::Providers);
        self.message = Some(Ok("Removed from draft. Save to apply.".into()));
    }
}

fn provider_row(title: String, subtitle: String, active: bool, removable: bool) -> El {
    let width = if removable { 274. } else { 310. };
    let label = format!("{title}, {subtitle}");
    chrome::interactive(label.clone())
        .key(label.clone())
        .help(label)
        .size(width, ROW - 2.)
        .px(8.)
        .radius(10.)
        .gap(10.)
        .child(chrome::icon(
            &icons::LINK,
            17.,
            if active { chrome::GREEN } else { chrome::MUTED },
        ))
        .child(
            col()
                .grow(1.)
                .min_w(0.)
                .gap(2.)
                .child(text(title).font(chrome::BODY).color(chrome::FG).truncate())
                .child(
                    text(subtitle)
                        .font(chrome::SMALL)
                        .color(chrome::MUTED)
                        .truncate(),
                ),
        )
        .child(if active {
            text("Edit").font(chrome::SMALL).color(chrome::FG)
        } else {
            chrome::icon(&icons::FORWARD, 14., chrome::MUTED)
        })
}

pub(super) fn list(s: &Editor, mut root: El) -> El {
    let book = &s.book;
    let n = book.count();
    let height = book.height() - ADD_HEIGHT - 56.;
    if n > 0 {
        let mut rows = col()
            .key("provider-choices")
            .absolute(10., 53.)
            .size(316., height)
            .scroll(ScrollSpec {
                stick_bottom: false,
            });
        for (i, p) in book.routes.iter().enumerate() {
            let active = book.index == Some(i);
            let kind = if p.kind == Kind::Eavs {
                "EAVS"
            } else {
                "OpenAI compatible"
            };
            let item = provider_row(
                name(p.kind, &p.base_url),
                format!("{kind} · {}", p.model),
                active,
                !active,
            )
            .key(format!("provider-{i}"))
            .on_press_tx(move |p: &mut Panel, tx| {
                tx.instant();
                p.settings.select(i);
            });
            let mut row = rune::row().size(316., ROW).items_center().child(item);
            if !active {
                row = row.child(
                    chrome::tool("Remove provider", &icons::CLOSE)
                        .key(format!("remove-{i}"))
                        .on_press_tx(move |p: &mut Panel, tx| {
                            tx.instant();
                            p.settings.show(Page::Remove(i));
                        }),
                );
            }
            rows = rows.child(row);
        }
        for found in book.hints() {
            let url = found.url.clone();
            let subtitle = if url.is_empty() {
                "Detected on this Mac".to_owned()
            } else {
                format!("Detected · {}", name(Kind::Eavs, &url))
            };
            rows = rows.child(
                provider_row(found.name.clone(), subtitle, false, false).on_press_tx(
                    move |p: &mut Panel, tx| {
                        tx.instant();
                        p.settings.add(Kind::Eavs, &url);
                        if p.settings.book.adding {
                            p.settings.fields[URL].focused = false;
                            p.settings.fields[KEY].focused = true;
                        }
                    },
                ),
            );
        }
        root = root.child(rows);
    }
    let y = 56. + height;
    root = root.child(
        text("Add provider")
            .font(chrome::SMALL)
            .color(chrome::MUTED)
            .absolute(18., y + 3.),
    );
    for (i, (kind, title)) in [
        (Kind::Eavs, "EAVS gateway"),
        (Kind::OpenAi, "OpenAI compatible"),
    ]
    .into_iter()
    .enumerate()
    {
        root = root.child(
            chrome::interactive(title)
                .key(title)
                .absolute(10., y + 23. + 42. * i as f32)
                .size(316., 42.)
                .radius(10.)
                .px(8.)
                .gap(10.)
                .child(chrome::icon(
                    if i == 0 {
                        &icons::BRANCH
                    } else {
                        &icons::SESSIONS
                    },
                    17.,
                    chrome::MUTED,
                ))
                .child(text(title).font(chrome::BODY).color(chrome::FG).grow(1.))
                .child(chrome::icon(&icons::FORWARD, 14., chrome::MUTED))
                .on_press_tx(move |p: &mut Panel, tx| {
                    tx.instant();
                    p.settings.add(kind, "");
                }),
        );
    }
    root
}

pub(super) fn remove(s: &Editor, root: El, index: usize) -> El {
    let Some(p) = s.book.routes.get(index) else {
        return root;
    };
    root.child(
        text(name(p.kind, &p.base_url))
            .font(chrome::BODY)
            .color(chrome::FG)
            .absolute(18., 62.)
            .w(300.)
            .truncate(),
    )
    .child(
        text("Remove this connection and its saved key from hyprdrv? Save to apply.")
            .font(chrome::BODY)
            .color(chrome::MUTED)
            .absolute(18., 90.)
            .w(300.)
            .wrap_anywhere(),
    )
    .child(
        chrome::button("Cancel", false)
            .absolute(18., 154.)
            .w(76.)
            .on_press_tx(Panel::settings_back),
    )
    .child(
        chrome::button("Remove", true)
            .absolute(230., 154.)
            .w(88.)
            .on_press_tx(move |p: &mut Panel, tx| {
                tx.instant();
                p.settings.forget(index);
            }),
    )
}
