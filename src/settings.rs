//! Provider settings share the command overlay. A test uses an immutable draft,
//! never a desktop task. A saved key is never loaded into the text editor.
use std::path::PathBuf;
use std::sync::mpsc::{self, Receiver};
use std::thread;

use rune::{Align, Color, El, Key, KeyEvent, TextEdit, Tx, text, text_input};

use super::{Panel, chrome, icons};
use crate::catalog::Catalog;
use crate::gateway::{self, Gateway};
use crate::preferences::{self, Kind, Preferences, Profiles};

#[path = "picker.rs"]
mod picker;
#[path = "providers.rs"]
mod providers;

pub(super) const SIZE_SETTINGS: (f32, f32) = (336., 250.);
const URL: usize = 0;
const KEY: usize = 1;
const PROVIDER: usize = 2;
const MODEL: usize = 3;
const DECIDER: usize = 4;
const DECISION: usize = 5;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum Page {
    #[default]
    Settings,
    Providers,
    Remove(usize),
    Connection,
    Models(usize),
    Manual(usize),
}

impl Page {
    fn fields(self) -> Option<usize> {
        match self {
            Self::Connection => Some(URL),
            Self::Manual(i) => Some(i),
            _ => None,
        }
    }
}

enum Reply {
    Tested(Vec<gateway::Probe>),
    Models(Catalog),
}

fn probe_summary(probes: Vec<gateway::Probe>) -> Result<String, String> {
    let mut lines = Vec::new();
    let mut failed = false;
    for probe in probes {
        match probe.result {
            Ok(_) => lines.push(format!("{} {} ms", probe.name, probe.ms)),
            Err(reason) => {
                failed = true;
                lines.push(format!("{} — {reason}", probe.name));
            }
        }
    }
    if failed {
        Err(lines.join("\n"))
    } else {
        Ok(format!("Connected   ·   {}", lines.join("   ·   ")))
    }
}

struct Job {
    fetching: bool,
    reply: Receiver<Result<Reply, &'static str>>,
    _stop: mpsc::Sender<()>,
}

#[derive(Default)]
pub(super) struct Editor {
    pub(super) open: bool,
    root: PathBuf,
    original: Option<Preferences>,
    book: providers::Book,
    return_index: Option<usize>,
    kind: Kind,
    fields: [TextEdit; 6],
    page: Page,
    previous: Option<[TextEdit; 2]>,
    load_error: Option<&'static str>,
    running: Option<Job>,
    catalog: Option<Catalog>,
    picker: picker::Picker,
    message: Option<Result<String, String>>,
}

impl Editor {
    fn load() -> Self {
        let result =
            gateway::config().and_then(|root| preferences::load_profiles(&root).map(|p| (root, p)));
        match result {
            Ok((root, p)) => Self::from_profiles(root, p),
            Err(error) => Self {
                load_error: Some(error),
                ..Self::from_profiles(PathBuf::new(), None)
            },
        }
    }

    fn editors(p: &Preferences) -> [TextEdit; 6] {
        [
            TextEdit::new(&p.base_url),
            TextEdit::new("").secure(),
            TextEdit::new(&p.provider),
            TextEdit::new(&p.model),
            TextEdit::new(&p.decision_provider),
            TextEdit::new(&p.decision_model),
        ]
    }

    fn from_profiles(root: PathBuf, disk: Option<Profiles>) -> Self {
        let original = disk.as_ref().map(|d| d.active.clone());
        let current = original.clone().unwrap_or_default();
        let mut s = Self {
            root,
            original,
            fields: Self::editors(&current),
            kind: current.kind,
            book: providers::Book::load(disk),
            open: true,
            ..Default::default()
        };
        if s.original.is_none() {
            s.show(Page::Providers);
        }
        s
    }

    #[cfg(test)]
    fn from_profile(root: PathBuf, original: Option<Preferences>) -> Self {
        Self::from_profiles(
            root,
            original.map(|active| Profiles {
                active,
                saved: Vec::new(),
            }),
        )
    }

    fn open_page(&mut self, page: Page, tx: &mut Tx) {
        if page == Page::Providers {
            self.providers(tx);
            return;
        }
        if matches!(page, Page::Models(_)) {
            self.changed();
        }
        self.show(page);
        if matches!(page, Page::Models(_))
            && self.catalog.is_none()
            && self.running.is_none()
            && self.root.is_absolute()
            && let Err(reason) = self.run(true, tx)
        {
            self.message = Some(Err(reason.into()));
        }
    }

    fn show(&mut self, page: Page) {
        if page == Page::Settings {
            self.changed();
            self.book.adding = false;
            self.return_index = None;
        }
        self.page = page;
        self.message = None;
        self.picker = picker::Picker::default();
        for field in &mut self.fields {
            field.focused = false;
        }
        self.previous = page.fields().map(|i| {
            let previous = [self.fields[i].clone(), self.fields[i + 1].clone()];
            let focus = if self.kind == Kind::OpenAi && i == PROVIDER {
                MODEL
            } else {
                i
            };
            self.fields[focus].focused = true;
            previous
        });
        if let Page::Models(i) = page {
            self.picker.search.focused = true;
            self.populate(i);
        }
    }

    fn back(&mut self) {
        if self.page == Page::Connection {
            self.cancel_connection();
            return;
        }
        if let Some(i) = self.page.fields()
            && let Some([a, b]) = self.previous.take()
        {
            self.fields[i] = a;
            self.fields[i + 1] = b;
        }
        let target = match self.page {
            Page::Remove(_) => Page::Providers,
            Page::Models(PROVIDER) if self.fields[MODEL].text.trim().is_empty() => Page::Connection,
            Page::Manual(i) => Page::Models(i),
            _ => Page::Settings,
        };
        self.changed();
        self.show(target);
    }

    fn done(&mut self, tx: &mut Tx) -> Result<(), &'static str> {
        match self.page {
            Page::Connection => {
                let p = self.connection()?;
                self.book.check(&p)?;
                let replaced = self.destination_changed();
                let new_key = !self.fields[KEY].text.is_empty();
                if replaced {
                    for i in [MODEL, DECIDER, DECISION] {
                        self.fields[i].clear();
                    }
                    if self.kind == Kind::Eavs {
                        self.fields[PROVIDER].clear();
                    }
                }
                if replaced || new_key || self.fields[MODEL].text.trim().is_empty() {
                    self.open_page(Page::Models(PROVIDER), tx);
                    return Ok(());
                }
            }
            Page::Manual(i) => {
                let provider = self.fields[i].text.trim();
                let model = self.fields[i + 1].text.trim();
                if provider.is_empty()
                    || provider.len() > 120
                    || !provider
                        .bytes()
                        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'))
                {
                    return Err("Enter a valid provider.");
                }
                if model.is_empty() || model.len() > 120 || model.chars().any(char::is_control) {
                    return Err("Enter a valid model ID.");
                }
            }
            _ => return Ok(()),
        }
        self.show(Page::Settings);
        Ok(())
    }

    fn status(&self) -> Option<(&str, Color)> {
        if let Some(error) = self.load_error {
            return Some((error, chrome::ERROR));
        }
        if let Some(job) = &self.running {
            return Some((
                if job.fetching {
                    "Fetching models…"
                } else {
                    "Testing connection…"
                },
                chrome::MUTED,
            ));
        }
        self.message.as_ref().map(|m| match m {
            Ok(msg) => (msg.as_str(), chrome::MUTED),
            Err(msg) => (msg.as_str(), chrome::ERROR),
        })
    }

    fn content_height(&self) -> f32 {
        match self.page {
            Page::Providers => self.book.height(),
            Page::Remove(_) => 202.,
            Page::Models(_) => self.picker.height(),
            Page::Settings if self.kind == Kind::OpenAi => SIZE_SETTINGS.1 - 44.,
            _ => SIZE_SETTINGS.1,
        }
    }

    pub(super) fn height(&self) -> f32 {
        self.content_height()
            + match self.status() {
                None => 0.,
                Some((note, _)) => {
                    let rows: usize = note.lines().map(|line| line.len().div_ceil(40)).sum();
                    10. + 18. * rows as f32
                }
            }
    }

    fn destination_changed(&self) -> bool {
        self.original.as_ref().is_some_and(|p| {
            p.kind != self.kind
                || !gateway::same_route(self.kind, &p.base_url, self.fields[URL].text.trim())
        })
    }

    fn connection(&self) -> Result<Preferences, &'static str> {
        if let Some(e) = self.load_error {
            return Err(e);
        }
        let field = |i: usize| self.fields[i].text.trim().to_owned();
        let mut p = Preferences {
            kind: self.kind,
            base_url: field(URL),
            key: field(KEY),
            provider: field(PROVIDER),
            model: field(MODEL),
            decision_provider: field(DECIDER),
            decision_model: field(DECISION),
        };
        if p.key.is_empty()
            && let Some(previous) = &self.original
        {
            if !self.destination_changed() {
                p.key.clone_from(&previous.key);
            } else if self.kind == Kind::Eavs {
                return Err("Enter a key for the new gateway.");
            }
        }
        gateway::validate_connection(&p)?;
        Ok(p)
    }

    fn draft(&self) -> Result<Preferences, &'static str> {
        let p = self.connection()?;
        gateway::validate(&p)?;
        Ok(p)
    }

    fn changed(&mut self) {
        self.running = None;
        self.message = None;
    }

    fn edited(&mut self, index: usize) {
        self.changed();
        if index == URL {
            // A typed replacement is scoped to the destination it was entered for.
            self.fields[KEY].clear();
        }
        if matches!(index, URL | KEY) {
            self.catalog = None;
            self.picker = picker::Picker::default();
        }
    }

    fn run(&mut self, fetching: bool, tx: &mut Tx) -> Result<(), &'static str> {
        let p = if fetching {
            self.connection()?
        } else {
            self.draft()?
        };
        let root = self.root.clone();
        let (send, reply) = mpsc::channel();
        let (stop, cancelled) = mpsc::channel();
        thread::Builder::new()
            .name("provider settings".into())
            .spawn(move || {
                let stopped =
                    || matches!(cancelled.try_recv(), Err(mpsc::TryRecvError::Disconnected));
                if stopped() {
                    return;
                }
                if fetching {
                    let _ = send.send(Gateway::fetch_models(&root, &p).map(Reply::Models));
                    return;
                }
                let result =
                    Gateway::connect(&root, p).map(|api| Reply::Tested(api.probe(stopped)));
                let _ = send.send(result);
            })
            .map_err(|_| "Could not start the gateway request.")?;
        self.running = Some(Job {
            fetching,
            reply,
            _stop: stop,
        });
        self.message = None;
        tx.wake_after(super::FRAME);
        Ok(())
    }

    pub(super) fn poll(&mut self, tx: &mut Tx) -> bool {
        let discovered = self.book.poll(tx);
        let Some(test) = &self.running else {
            return discovered;
        };
        let result = match test.reply.try_recv() {
            Ok(result) => result,
            Err(mpsc::TryRecvError::Disconnected) => Err("Gateway request stopped."),
            Err(mpsc::TryRecvError::Empty) => {
                tx.wake_after(std::time::Duration::from_millis(32));
                return discovered;
            }
        };
        self.running = None;
        self.message = Some(result.map_err(str::to_owned).and_then(|reply| match reply {
            Reply::Tested(probes) => probe_summary(probes),
            Reply::Models(catalog) => {
                let planners = catalog.planners.len();
                let decisions = catalog.decisions.len();
                self.catalog = Some(catalog);
                if let Page::Models(i) = self.page {
                    self.populate(i);
                    tx.scroll_to_instant("choices", 0., 0.);
                }
                let unit = if decisions == 1 { "model" } else { "models" };
                let role = if planners == 1 { "planner" } else { "planners" };
                if planners == 0 && !matches!(self.page, Page::Models(DECIDER)) {
                    return Err(if self.kind == Kind::Eavs {
                        "No planners for this key. Check its scope or switch providers."
                    } else {
                        "No chat models listed. Enter a model ID manually."
                    }
                    .into());
                }
                if matches!(self.page, Page::Models(PROVIDER))
                    && !self.fields[MODEL].text.is_empty()
                    && !self.picker.current_listed()
                {
                    return Err("Saved model not listed. Choose an available model.".into());
                }
                if self.kind == Kind::OpenAi {
                    Ok(format!("{planners} {role}"))
                } else {
                    Ok(format!("{planners} {role} · {decisions} decision {unit}"))
                }
            }
        }));
        true
    }

    fn save(&self) -> Result<(), &'static str> {
        self.book.save(&self.root, self.draft()?)
    }
}

impl Panel {
    pub(super) fn can_configure(&self) -> bool {
        self.accepts_input()
            && !self.settings.open
            && self.recording.is_none()
            && self.task.is_none()
            && self.draft.text.is_empty()
    }

    pub(super) fn configure(&mut self, tx: &mut Tx) {
        if !self.can_configure() {
            return;
        }
        self.clear();
        self.settings = Editor::load();
        if self.settings.page == Page::Providers {
            self.settings.discover(tx);
        }
        tx.instant();
    }

    pub(super) fn pick_planner(&mut self, tx: &mut Tx) {
        if self.can_configure() {
            self.configure(tx);
            if self.settings.page == Page::Settings {
                self.settings.open_page(Page::Models(PROVIDER), tx);
            }
        }
    }

    fn settings_back(&mut self, tx: &mut Tx) {
        if self.settings.page == Page::Settings
            || (self.settings.page == Page::Providers
                && self.settings.book.index.is_none()
                && self.settings.fields[MODEL].text.is_empty())
        {
            self.clear();
        } else {
            self.settings.back();
        }
        tx.instant();
    }

    fn settings_done(&mut self, tx: &mut Tx) {
        if let Err(error) = self.settings.done(tx) {
            self.settings.message = Some(Err(error.into()));
        }
        tx.instant();
    }

    pub(super) fn settings_key(&mut self, event: &KeyEvent, tx: &mut Tx) -> bool {
        if !self.accepts_input() || !self.settings.open {
            return false;
        }
        match event.key {
            Key::Escape if !tx.key_repeat() => self.settings_back(tx),
            Key::Escape => (),
            Key::Command('q') => {
                self.clear();
                tx.quit();
            }
            Key::Command('s') if !tx.key_repeat() && self.settings.page == Page::Settings => {
                self.apply_settings(tx)
            }
            Key::Enter if !tx.key_repeat() && self.settings.page.fields().is_some() => {
                self.settings_done(tx)
            }
            _ if matches!(self.settings.page, Page::Models(_)) => {
                return self.picker_key(event, tx);
            }
            _ => return false,
        }
        true
    }

    fn apply_settings(&mut self, tx: &mut Tx) {
        if !self.accepts_input() || !self.settings.open {
            return;
        }
        tx.instant();
        match self.settings.save() {
            Ok(()) => {
                self.clear();
                self.saved = Some(std::time::Instant::now());
                tx.wake_after(std::time::Duration::from_secs(2));
            }
            Err(reason) => self.settings.message = Some(Err(reason.into())),
        }
    }

    fn request(&mut self, fetching: bool, tx: &mut Tx) {
        if !self.accepts_input() || !self.settings.open {
            return;
        }
        tx.instant();
        if self
            .settings
            .running
            .as_ref()
            .is_some_and(|job| job.fetching == fetching)
        {
            self.settings.changed();
        } else {
            self.settings.changed();
            if let Err(e) = self.settings.run(fetching, tx) {
                self.settings.message = Some(Err(e.into()));
            }
        }
    }
}

fn option(page: Page, label: &'static str, glyph: &'static rune::Icon, value: &str, y: f32) -> El {
    chrome::interactive(label)
        .key(label)
        .absolute(10., y)
        .size(316., 44.)
        .px(8.)
        .gap(9.)
        .items_center()
        .radius(10.)
        .child(chrome::icon(glyph, 17., chrome::MUTED))
        .child(text(label).font(chrome::BODY).color(chrome::FG))
        .child(
            text(value.to_owned())
                .font(chrome::SMALL)
                .color(chrome::MUTED)
                .grow(1.)
                .min_w(0.)
                .align(Align::End)
                .truncate(),
        )
        .child(chrome::icon(&icons::FORWARD, 14., chrome::MUTED))
        .on_press_tx(move |p: &mut Panel, tx| {
            tx.instant();
            p.settings.open_page(page, tx)
        })
}

fn settings(s: &Editor, root: El) -> El {
    let planner = s.fields[MODEL].text.trim();
    let decision = s.fields[DECISION].text.trim();
    let provider = providers::name(s.kind, s.fields[URL].text.trim());
    let y = s.content_height() - 48.;
    let mut root = root
        .child(option(
            Page::Providers,
            "Provider",
            &icons::LINK,
            if provider.is_empty() {
                "Choose"
            } else {
                &provider
            },
            56.,
        ))
        .child(option(
            Page::Models(PROVIDER),
            "Planner",
            &icons::SESSIONS,
            if planner.is_empty() {
                "Choose"
            } else {
                planner
            },
            100.,
        ));
    if s.kind == Kind::Eavs {
        root = root.child(option(
            Page::Models(DECIDER),
            "Decision",
            &icons::BRANCH,
            if decision.is_empty() { "Off" } else { decision },
            144.,
        ));
    }
    let test = if s.running.is_some() {
        "Stop test"
    } else {
        "Test connection"
    };
    root.child(
        chrome::button(test, false)
            .key("test")
            .absolute(18., y)
            .w(122.)
            .on_press_tx(|p: &mut Panel, tx| p.request(false, tx)),
    )
    .child(
        chrome::button("Save", true)
            .key("save")
            .absolute(264., y)
            .w(54.)
            .on_press_tx(Panel::apply_settings),
    )
}

fn edit(s: &Editor, mut root: El, first: usize) -> El {
    let fields = if first == URL {
        let saved =
            s.original.as_ref().is_some_and(|p| !p.key.is_empty()) && !s.destination_changed();
        let direct = s.kind == Kind::OpenAi;
        let testing = s.running.as_ref().is_some_and(|job| !job.fetching);
        if s.book.adding || s.destination_changed() {
            root = root.child(
                chrome::button("Cancel", false)
                    .key("cancel")
                    .absolute(18., 202.)
                    .w(72.)
                    .on_press_tx(Panel::settings_back),
            );
        } else {
            root = root.child(
                chrome::button(
                    if testing {
                        "Stop test"
                    } else {
                        "Test connection"
                    },
                    false,
                )
                .key("test")
                .absolute(18., 202.)
                .w(122.)
                .on_press_tx(|p: &mut Panel, tx| p.request(false, tx)),
            );
        }
        [
            if direct {
                ("API base URL", "https://api.example.com/v1")
            } else {
                ("Gateway URL", "Leave blank for local EAVS")
            },
            (
                if direct { "API key" } else { "Virtual key" },
                if saved {
                    "Saved key · Enter to replace"
                } else if direct {
                    "Optional for 127.0.0.1 or [::1]"
                } else {
                    "Paste a scoped virtual key"
                },
            ),
        ]
    } else {
        [("Provider", "Provider name"), ("Model ID", "Model ID")]
    };
    for (offset, (label, placeholder)) in fields.into_iter().enumerate() {
        let i = first + offset;
        if first == PROVIDER && s.kind == Kind::OpenAi && offset == 0 {
            root = root.child(
                text("Enter the model ID used by this provider.")
                    .font(chrome::BODY)
                    .color(chrome::MUTED)
                    .absolute(18., 70.)
                    .w(300.)
                    .wrap_anywhere(),
            );
            continue;
        }
        let y = 58. + offset as f32 * 70.;
        let field = &s.fields[i];
        root = root
            .child(
                text(label)
                    .absolute(18., y)
                    .font(chrome::SMALL)
                    .color(chrome::MUTED),
            )
            .child(
                text_input(field, chrome::BODY)
                    .key(format!("field-{i}"))
                    .label(label)
                    .single_line()
                    .absolute(18., y + 22.)
                    .size(300., 36.)
                    .px(10.)
                    .py(9.)
                    .radius(10.)
                    .fill(Color::WHITE.alpha(0.06))
                    .border(
                        1.,
                        if field.focused {
                            chrome::MUTED
                        } else {
                            Color::WHITE.alpha(0.16)
                        },
                    )
                    .color(chrome::FG)
                    .placeholder(placeholder, chrome::MUTED)
                    .caret(chrome::FG, Color::WHITE.alpha(0.22))
                    .on_edit(move |p: &mut Panel| &mut p.settings.fields[i])
                    .on_input_change(move |p: &mut Panel, _| p.settings.edited(i))
                    .on_input_key(Panel::settings_key),
            );
    }
    root.child(
        chrome::button(
            if first == URL
                && (s.book.adding
                    || s.destination_changed()
                    || !s.fields[KEY].text.is_empty()
                    || s.fields[MODEL].text.is_empty())
            {
                "Next"
            } else {
                "Done"
            },
            true,
        )
        .key("done")
        .absolute(258., 202.)
        .w(60.)
        .on_press_tx(Panel::settings_done),
    )
}

pub(super) fn view(s: &Editor) -> El {
    let title = match s.page {
        Page::Settings => "Settings",
        Page::Providers => "Providers",
        Page::Remove(_) => "Remove provider?",
        Page::Connection if s.kind == Kind::OpenAi => "OpenAI compatible",
        Page::Connection => "EAVS gateway",
        Page::Models(PROVIDER) | Page::Manual(PROVIDER) => "Planner",
        Page::Models(_) | Page::Manual(_) => "Decision",
    };
    let mut root = chrome::sheet().size(SIZE_SETTINGS.0, s.height());
    let back = !(s.page == Page::Settings
        || (s.page == Page::Providers
            && s.book.index.is_none()
            && s.fields[MODEL].text.is_empty()));
    if back {
        root = root.child(
            chrome::tool("Back", &icons::BACK)
                .key("back")
                .absolute(10., 14.)
                .on_press_tx(Panel::settings_back),
        );
    }
    root = root
        .child(
            text(title)
                .font(chrome::TITLE)
                .color(chrome::FG)
                .absolute(if back { 46. } else { 18. }, 20.),
        )
        .child(
            chrome::tool("Close", &icons::CLOSE)
                .key("settings-close")
                .absolute(292., 14.)
                .on_press_tx(|p: &mut Panel, tx| {
                    p.clear();
                    tx.instant();
                }),
        );
    root = match s.page {
        Page::Settings => settings(s, root),
        Page::Providers => providers::list(s, root),
        Page::Remove(i) => providers::remove(s, root, i),
        Page::Connection => edit(s, root, URL),
        Page::Manual(i) => edit(s, root, i),
        Page::Models(i) => picker::view(s, root, i),
    };
    if let Some((note, ink)) = s.status() {
        root = root.child(
            text(note.to_owned())
                .key("settings-status")
                .role("status")
                .absolute(18., s.content_height() - 4.)
                .w(300.)
                .wrap_anywhere()
                .font(chrome::SMALL)
                .color(ink),
        );
    }
    root
}
#[cfg(test)]
mod tests {
    use super::*;
    use crate::catalog::Model;
    use rune::{Env, Runtime};
    use std::sync::Arc;
    use std::sync::atomic::AtomicBool;

    fn profile() -> Preferences {
        Preferences {
            provider: "planner".into(),
            model: "model".into(),
            key: format!("eavs-{}", "x".repeat(34)),
            base_url: "https://first.example.org".into(),
            ..Default::default()
        }
    }

    fn key(key: Key) -> KeyEvent {
        KeyEvent {
            key,
            mods: Default::default(),
        }
    }

    #[test]
    fn stored_key_is_never_an_editable_value_or_reused_on_another_host() {
        let mut editor = Editor::from_profile(PathBuf::new(), Some(profile()));
        assert!(editor.fields[KEY].text.is_empty() && editor.fields[KEY].is_secure());
        assert!(editor.draft().unwrap() == profile());
        editor.fields[URL].replace_text("https://first.example.org/");
        assert!(editor.draft().is_ok());
        editor.fields[URL].replace_text("https://other.example.org");
        assert!(editor.draft().is_err());
        editor.fields[KEY].replace_text(format!("eavs-{}", "y".repeat(34)));
        assert!(editor.draft().is_ok());
        editor.fields[DECIDER].replace_text("my-provider");
        assert!(editor.draft().is_err());
        editor.fields[DECISION].replace_text("vllm-sr/d3-lite");
        assert!(editor.draft().is_ok());
        editor.fields[URL].replace_text("http://other.example.org");
        assert!(editor.draft().is_err());
    }

    fn panel(profile: Option<Preferences>) -> Panel {
        Panel {
            settings: Editor::from_profile(PathBuf::new(), profile),
            visible: Arc::new(AtomicBool::new(true)),
            focused: true,
            ..Default::default()
        }
    }

    fn runtime(panel: Panel) -> Runtime<Panel> {
        let mut rt = Runtime::new(
            panel,
            super::super::view,
            (SIZE_SETTINGS.0, 480.),
            Env::new(true, 2.),
        );
        rt.on_key = Some(Panel::key);
        rt.poll = Some(Panel::poll);
        rt.frame(0.);
        rt
    }

    fn active() -> Runtime<Panel> {
        let mut p = panel(None);
        p.settings.add(Kind::Eavs, "");
        runtime(p)
    }

    #[test]
    #[ignore = "requires an offscreen renderer and HYPRDRV_RENDER_DIR"]
    fn capture_settings_pages() {
        for (page, name) in [
            (Page::Settings, "settings"),
            (Page::Providers, "providers"),
            (Page::Providers, "detected"),
            (Page::Connection, "direct"),
            (Page::Models(PROVIDER), "missing"),
            (Page::Models(PROVIDER), "planner"),
            (Page::Connection, "connection"),
            (Page::Connection, "unavailable"),
            (Page::Manual(PROVIDER), "manual"),
        ] {
            let mut p = panel(Some(Preferences {
                provider: "studio".into(),
                model: "qwen4".into(),
                decision_provider: "local".into(),
                decision_model: "d3-lite".into(),
                base_url: "https://eavs.example.org".into(),
                ..profile()
            }));
            p.settings.catalog = Some(Catalog {
                planners: vec![Model {
                    provider: "local".into(),
                    model: "qwen4-small".into(),
                }],
                ..Default::default()
            });
            if name == "providers" || name == "detected" {
                p.settings.book.set_detected(vec![
                    crate::discovery::Candidate {
                        name: "Local EAVS".into(),
                        url: String::new(),
                    },
                    crate::discovery::Candidate {
                        name: "Studio".into(),
                        url: "https://studio.example.com".into(),
                    },
                ]);
                if name == "detected" {
                    p = panel(None);
                    p.settings
                        .book
                        .set_detected(vec![crate::discovery::Candidate {
                            name: "Local EAVS".into(),
                            url: String::new(),
                        }]);
                }
            }
            if name == "direct" {
                p.settings.add(Kind::OpenAi, "");
            }
            if name == "missing" {
                p.settings.catalog = Some(Catalog::default());
            }
            p.settings.show(page);
            if name == "missing" {
                p.settings.message = Some(Err(
                    "No planners for this key. Check its scope or switch providers.".into(),
                ));
            }
            if name == "unavailable" {
                p.settings.message = Some(probe_summary(mixed_results()));
            }
            super::super::paint_tests::capture(p, name);
        }
    }

    fn mixed_results() -> Vec<gateway::Probe> {
        vec![
            gateway::Probe {
                name: "Decision",
                ms: 175,
                result: Ok("schedule.today"),
            },
            gateway::Probe {
                name: "Planner",
                ms: 4,
                result: Err("Model unavailable."),
            },
        ]
    }

    #[test]
    fn failed_planner_keeps_the_decision_timing_visible() {
        assert_eq!(
            probe_summary(mixed_results()),
            Err("Decision 175 ms\nPlanner — Model unavailable.".into())
        );
    }

    fn catalog() -> Catalog {
        Catalog {
            planners: (0..7)
                .map(|i| Model {
                    provider: "inference".into(),
                    model: format!("model-{i}"),
                })
                .collect(),
            decisions: vec![Model {
                provider: "local".into(),
                model: "vllm-sr/d3-lite".into(),
            }],
        }
    }

    fn click(rt: &mut Runtime<Panel>, x: f32, y: f32) {
        rt.pointer_down(x, y);
        rt.pointer_up(x, y);
        rt.frame(0.016);
    }

    fn press(rt: &mut Runtime<Panel>, event: Key) {
        rt.key(key(event));
        rt.frame(0.016);
    }

    #[test]
    fn fetch_needs_only_a_connection_and_edits_invalidate_results_and_keys() {
        let mut rt = active();
        let p = profile();
        rt.paste(p.base_url);
        rt.frame(0.016);
        press(&mut rt, Key::Tab);
        rt.paste(p.key);
        rt.frame(0.016);
        assert!(rt.state.settings.connection().is_ok());
        assert!(rt.state.settings.draft().is_err());
        rt.state.settings.catalog = Some(catalog());
        press(&mut rt, Key::Text("x".into()));
        assert!(rt.state.settings.catalog.is_none());
        rt.state.settings.catalog = Some(catalog());
        click(&mut rt, 190., 98.);
        press(&mut rt, Key::Text("x".into()));
        assert!(rt.state.settings.catalog.is_none());
        assert!(rt.state.settings.fields[KEY].text.is_empty());
        assert!(rt.state.settings.connection().is_err());
        assert!(rt.state.settings.running.is_none());
    }

    #[test]
    fn search_arrows_enter_and_escape_do_not_route_or_send_anything() {
        let mut p = panel(Some(profile()));
        p.settings.catalog = Some(catalog());
        let mut rt = runtime(p);
        click(&mut rt, 84., 122.);
        assert_eq!(rt.state.settings.page, Page::Models(PROVIDER));
        press(&mut rt, Key::PageDown);
        press(&mut rt, Key::Down);
        press(&mut rt, Key::Enter);
        assert_eq!(rt.state.settings.fields[MODEL].text, "model-6");
        click(&mut rt, 84., 122.);
        rt.paste("MODEL-1 INFERENCE");
        rt.frame(0.016);
        press(&mut rt, Key::Enter);
        assert_eq!(rt.state.settings.fields[PROVIDER].text, "inference");
        assert_eq!(rt.state.settings.fields[MODEL].text, "model-1");
        click(&mut rt, 80., 164.);
        press(&mut rt, Key::Escape);
        assert_eq!(rt.state.settings.page, Page::Settings);
        click(&mut rt, 80., 164.);
        click(&mut rt, 80., 160.);
        assert_eq!(rt.state.settings.fields[DECIDER].text, "local");
        assert_eq!(rt.state.settings.fields[DECISION].text, "vllm-sr/d3-lite");
        click(&mut rt, 80., 164.);
        rt.paste("off");
        rt.frame(0.016);
        press(&mut rt, Key::Enter);
        assert!(rt.state.settings.fields[DECIDER].text.is_empty());
        assert!(rt.state.settings.fields[DECISION].text.is_empty());
        assert!(rt.state.settings.running.is_none());
        assert!(rt.state.draft.text.is_empty() && rt.state.task.is_none());
    }

    #[test]
    fn configured_route_is_selectable_even_if_catalog_omits_it() {
        let mut p = panel(Some(profile()));
        p.settings.fields[MODEL].replace_text("other");
        p.settings.catalog = Some(catalog());
        let mut rt = runtime(p);
        click(&mut rt, 84., 122.);
        press(&mut rt, Key::Down);
        press(&mut rt, Key::Enter);
        assert!(rt.state.settings.draft().unwrap() == profile());
    }

    #[test]
    fn new_connection_then_manual_entry_without_any_network() {
        let mut rt = active();
        let p = profile();
        rt.paste(p.base_url);
        rt.frame(0.016);
        press(&mut rt, Key::Tab);
        rt.paste(p.key);
        rt.frame(0.016);
        click(&mut rt, 282., 215.);
        assert_eq!(rt.state.settings.page, Page::Models(PROVIDER));
        assert!(rt.state.settings.connection().is_ok());
        assert!(rt.state.settings.draft().is_err());
        click(&mut rt, 80., 170.);
        assert_eq!(rt.state.settings.page, Page::Manual(PROVIDER));
        rt.paste("discard");
        rt.frame(0.016);
        press(&mut rt, Key::Escape);
        assert_eq!(rt.state.settings.page, Page::Models(PROVIDER));
        assert!(rt.state.settings.fields[PROVIDER].text.is_empty());
        click(&mut rt, 80., 170.);
        rt.paste(p.provider);
        rt.frame(0.016);
        press(&mut rt, Key::Tab);
        rt.paste(p.model);
        rt.frame(0.016);
        press(&mut rt, Key::Enter);
        assert_eq!(rt.state.settings.page, Page::Settings);
        assert!(rt.state.settings.draft().unwrap() == profile());
        assert!(rt.state.settings.running.is_none());
        assert!(rt.state.draft.text.is_empty());
    }

    #[test]
    fn escape_rolls_back_a_connection_then_drops_the_draft() {
        let mut rt = active();
        press(&mut rt, Key::Tab);
        rt.paste("placeholder");
        rt.frame(0.016);
        assert_eq!(rt.state.settings.fields[KEY].text, "placeholder");
        rt.state.focus(false, &mut Tx::default());
        rt.state.focus(true, &mut Tx::default());
        assert_eq!(rt.state.settings.fields[KEY].text, "placeholder");
        press(&mut rt, Key::Escape);
        assert_eq!(rt.state.settings.page, Page::Providers);
        assert!(rt.state.settings.fields[KEY].text.is_empty());
        press(&mut rt, Key::Escape);
        assert!(!rt.state.settings.open);
        assert!(rt.state.draft.text.is_empty());
        assert!(rt.state.task.is_none() && rt.state.recording.is_none());
    }

    #[test]
    fn empty_form_cannot_save_or_test_and_close_discards_it() {
        let mut rt = active();
        {
            click(&mut rt, 282., 214.);
            assert!(rt.state.settings.running.is_none());
            assert!(matches!(rt.state.settings.message, Some(Err(_))));
            assert_eq!(rt.state.settings.page, Page::Connection);
        }
        click(&mut rt, 305., 30.);
        assert!(!rt.state.settings.open);
    }

    #[test]
    fn changing_the_key_discards_a_late_catalog() {
        let mut rt = active();
        let (send, reply) = mpsc::channel();
        let (stop, _) = mpsc::channel();
        rt.state.settings.running = Some(Job {
            fetching: true,
            reply,
            _stop: stop,
        });
        press(&mut rt, Key::Tab);
        rt.paste("replacement");
        rt.frame(0.016);
        assert!(send.send(Ok(Reply::Models(catalog()))).is_err());
        assert!(rt.state.settings.catalog.is_none());
    }

    #[test]
    fn explicitly_requested_catalog_refresh_preserves_an_active_search() {
        let mut p = panel(Some(profile()));
        assert_eq!(p.settings.height(), 250.);
        p.settings.show(Page::Models(PROVIDER));
        assert_eq!(p.settings.height(), 204.);
        let mut rt = runtime(p);
        rt.paste("model-2");
        rt.frame(0.016);
        let (send, reply) = mpsc::channel();
        let (stop, _) = mpsc::channel();
        rt.state.settings.running = Some(Job {
            fetching: true,
            reply,
            _stop: stop,
        });
        send.send(Ok(Reply::Models(catalog()))).unwrap();
        rt.frame(0.016);
        assert!(rt.state.settings.running.is_none());
        assert!(rt.state.settings.height() > 204.);
        press(&mut rt, Key::Enter);
        assert_eq!(rt.state.settings.fields[MODEL].text, "model-2");
        assert_eq!(rt.state.settings.height(), 250.);
    }

    #[test]
    fn backing_out_of_an_edited_connection_restores_only_the_matching_secret() {
        let mut rt = runtime(panel(Some(profile())));
        click(&mut rt, 80., 78.);
        click(&mut rt, 80., 76.);
        assert_eq!(rt.state.settings.page, Page::Connection);
        press(&mut rt, Key::Text("x".into()));
        assert!(rt.state.settings.connection().is_err());
        press(&mut rt, Key::Tab);
        rt.paste(format!("eavs-{}", "z".repeat(34)));
        rt.frame(0.016);
        click(&mut rt, 24., 30.);
        assert_eq!(rt.state.settings.page, Page::Providers);
        assert!(rt.state.settings.fields[KEY].text.is_empty());
        assert!(rt.state.settings.draft().unwrap() == profile());
        assert!(rt.state.draft.text.is_empty());
    }

    #[test]
    fn edits_discard_old_connection_results() {
        let mut rt = active();
        let (tx, reply) = mpsc::channel();
        let (stop, cancelled) = mpsc::channel();
        rt.state.settings.running = Some(Job {
            fetching: false,
            reply,
            _stop: stop,
        });
        rt.pointer_down(185., 98.);
        rt.pointer_up(185., 98.);
        rt.frame(0.016);
        rt.key(key(Key::Text("x".into())));
        rt.frame(0.016);
        assert!(
            cancelled
                .try_recv()
                .is_err_and(|e| e == mpsc::TryRecvError::Disconnected)
        );
        assert!(tx.send(Ok(Reply::Tested(Vec::new()))).is_err());
        assert!(rt.state.settings.message.is_none());
    }

    #[test]
    fn detected_gateway_focuses_key_and_retry_restores_original_provider() {
        let mut p = panel(Some(profile()));
        p.settings.book.set_detected(vec![
            crate::discovery::Candidate {
                name: "Duplicate".into(),
                url: "https://first.example.org:443/".into(),
            },
            crate::discovery::Candidate {
                name: "Second".into(),
                url: "https://second.example.org".into(),
            },
            crate::discovery::Candidate {
                name: "Local".into(),
                url: String::new(),
            },
        ]);
        let mut rt = runtime(p);
        click(&mut rt, 80., 78.);
        click(&mut rt, 80., 130.);
        assert_eq!(rt.state.settings.page, Page::Connection);
        assert_eq!(
            rt.state.settings.fields[URL].text,
            "https://second.example.org"
        );
        assert!(rt.state.settings.connection().is_err());
        rt.paste(format!("eavs-{}", "z".repeat(34)));
        rt.frame(0.016);
        press(&mut rt, Key::Enter);
        assert_eq!(rt.state.settings.page, Page::Models(PROVIDER));
        assert!(rt.state.settings.fields[MODEL].text.is_empty());
        press(&mut rt, Key::Escape);
        assert_eq!(rt.state.settings.page, Page::Connection);
        press(&mut rt, Key::Escape);
        assert_eq!(rt.state.settings.page, Page::Providers);
        assert!(rt.state.settings.draft().unwrap() == profile());
        click(&mut rt, 80., 182.);
        rt.paste("local-key");
        rt.frame(0.016);
        assert!(rt.state.settings.fields[URL].text.is_empty());
        assert_eq!(rt.state.settings.fields[KEY].text, "local-key");
        assert!(rt.state.settings.running.is_none());
    }

    #[test]
    fn switch_providers_and_remove_only_from_the_draft() {
        let mut saved = profile();
        saved.decision_provider = "fast".into();
        saved.decision_model = "d3".into();
        let mut rt = runtime(panel(Some(saved.clone())));
        click(&mut rt, 80., 78.);
        click(&mut rt, 80., 194.);
        assert_eq!(rt.state.settings.kind, Kind::OpenAi);
        rt.paste("http://127.0.0.1:8080");
        rt.frame(0.016);
        press(&mut rt, Key::Enter);
        assert_eq!(rt.state.settings.page, Page::Models(PROVIDER));
        click(&mut rt, 80., 170.);
        rt.paste("local-chat");
        rt.frame(0.016);
        press(&mut rt, Key::Enter);
        let direct = rt.state.settings.draft().unwrap();
        assert_eq!(direct.model, "local-chat");
        assert!(direct.key.is_empty() && direct.decision_model.is_empty());
        click(&mut rt, 80., 78.);
        click(&mut rt, 80., 78.);
        assert!(rt.state.settings.draft().unwrap() == saved);
        assert!(rt.state.settings.fields[KEY].text.is_empty());
        click(&mut rt, 80., 78.);
        click(&mut rt, 80., 130.);
        assert!(rt.state.settings.draft().unwrap() == direct);
        click(&mut rt, 80., 78.);
        click(&mut rt, 289., 78.);
        assert_eq!(rt.state.settings.page, Page::Remove(0));
        click(&mut rt, 270., 170.);
        assert_eq!(rt.state.settings.page, Page::Providers);
        assert_eq!(rt.state.settings.book.index, Some(0));
        assert!(rt.state.settings.draft().unwrap() == direct);
        press(&mut rt, Key::Escape);
        press(&mut rt, Key::Escape);
        assert!(!rt.state.settings.open && rt.state.task.is_none());
    }

    #[test]
    fn first_run_fetches_only_the_model_list_and_saves_selection() {
        use std::io::{BufRead, BufReader, Write};
        use std::net::TcpListener;
        use std::time::{Duration, Instant};

        let server = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}", server.local_addr().unwrap());
        let serve = thread::spawn(move || {
            let (mut client, _) = server.accept().unwrap();
            client
                .set_read_timeout(Some(Duration::from_secs(3)))
                .unwrap();
            let mut reader = BufReader::new(&client);
            let mut head = String::new();
            while !head.ends_with("\r\n\r\n") {
                assert!(reader.read_line(&mut head).unwrap() > 0);
            }
            assert!(head.starts_with("GET /v1/models HTTP/1.1\r\n"));
            assert!(!head.to_lowercase().contains("authorization:"));
            let body = r#"{"data":[{"id":"local-chat"}]}"#;
            write!(
                client,
                "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                body.len(),
                body
            )
            .unwrap();
        });
        let mut rt = runtime(panel(None));
        assert_eq!(rt.state.settings.page, Page::Providers);
        click(&mut rt, 80., 142.);
        assert_eq!(rt.state.settings.kind, Kind::OpenAi);
        let root = std::env::temp_dir().join(format!("hyprdrv-picker-test-{}", std::process::id()));
        std::fs::create_dir(&root).unwrap();
        rt.state.settings.root = root.clone();
        rt.paste(&url);
        rt.frame(0.016);
        assert!(rt.state.settings.running.is_none());
        press(&mut rt, Key::Enter);
        let limit = Instant::now() + Duration::from_secs(5);
        while rt.state.settings.running.is_some() {
            assert!(Instant::now() < limit);
            thread::sleep(Duration::from_millis(2));
            rt.frame(0.016);
        }
        assert_eq!(rt.state.settings.page, Page::Models(PROVIDER));
        assert_eq!(
            rt.state.settings.catalog.as_ref().unwrap().planners.len(),
            1
        );
        serve.join().unwrap();
        press(&mut rt, Key::Enter);
        assert_eq!(rt.state.settings.page, Page::Settings);
        assert!(preferences::load(&root).unwrap().is_none());
        press(&mut rt, Key::Command('s'));
        let chosen = preferences::load(&root).unwrap().unwrap();
        assert_eq!(chosen.kind, Kind::OpenAi);
        assert_eq!(chosen.base_url, url);
        assert_eq!(chosen.model, "local-chat");
        assert!(chosen.key.is_empty() && rt.state.task.is_none());
        std::fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn choosing_a_saved_model_dismisses_inflight_lookup_without_probing() {
        let mut p = panel(Some(profile()));
        p.settings.show(Page::Models(PROVIDER));
        let (send, reply) = mpsc::channel();
        let (stop, _) = mpsc::channel();
        p.settings.running = Some(Job {
            fetching: true,
            reply,
            _stop: stop,
        });
        let mut rt = runtime(p);
        press(&mut rt, Key::Enter);
        assert_eq!(rt.state.settings.page, Page::Settings);
        assert!(send.send(Ok(Reply::Models(catalog()))).is_err());
        assert!(rt.state.settings.running.is_none());
    }
}
