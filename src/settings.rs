//! EAVS settings share the command overlay. A test uses an immutable draft,
//! never a desktop task. A saved key is never loaded into the text editor.
use std::path::PathBuf;
use std::sync::mpsc::{self, Receiver};
use std::thread;

use rune::{Align, Color, El, Key, KeyEvent, TextEdit, Tx, text, text_input};

use super::{Panel, chrome, icons};
use crate::catalog::Catalog;
use crate::gateway::{self, Gateway};
use crate::preferences::{self, Preferences};

#[path = "picker.rs"]
mod picker;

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
        let result = gateway::config().and_then(|root| preferences::load(&root).map(|p| (root, p)));
        match result {
            Ok((root, p)) => Self::from_profile(root, p),
            Err(error) => Self {
                load_error: Some(error),
                ..Self::from_profile(PathBuf::new(), None)
            },
        }
    }

    fn from_profile(root: PathBuf, original: Option<Preferences>) -> Self {
        let empty = Preferences::default();
        let p = original.as_ref().unwrap_or(&empty);
        let fields = [
            TextEdit::new(&p.base_url),
            TextEdit::new("").secure(),
            TextEdit::new(&p.provider),
            TextEdit::new(&p.model),
            TextEdit::new(&p.decision_provider),
            TextEdit::new(&p.decision_model),
        ];
        let mut s = Self {
            root,
            original,
            fields,
            open: true,
            ..Self::default()
        };
        if s.original.is_none() {
            s.show(Page::Connection);
        }
        s
    }

    fn show(&mut self, page: Page) {
        self.page = page;
        self.message = None;
        self.picker = picker::Picker::default();
        for field in &mut self.fields {
            field.focused = false;
        }
        self.previous = page.fields().map(|i| {
            let previous = [self.fields[i].clone(), self.fields[i + 1].clone()];
            self.fields[i].focused = true;
            previous
        });
        if let Page::Models(i) = page {
            self.picker.search.focused = true;
            self.populate(i);
        }
    }

    fn back(&mut self) {
        if let Some(i) = self.page.fields()
            && let Some([a, b]) = self.previous.take()
        {
            self.fields[i] = a;
            self.fields[i + 1] = b;
        }
        let target = match self.page {
            Page::Manual(i) => Page::Models(i),
            _ => Page::Settings,
        };
        self.changed();
        self.show(target);
    }

    fn done(&mut self) -> Result<(), &'static str> {
        match self.page {
            Page::Connection => {
                self.connection()?;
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
        if matches!(self.page, Page::Models(_)) {
            self.picker.height()
        } else {
            SIZE_SETTINGS.1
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
        self.original
            .as_ref()
            .is_some_and(|p| !gateway::same_destination(&p.base_url, self.fields[URL].text.trim()))
    }

    fn connection(&self) -> Result<Preferences, &'static str> {
        if let Some(e) = self.load_error {
            return Err(e);
        }
        let field = |i: usize| self.fields[i].text.trim().to_owned();
        let mut p = Preferences {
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
            if self.destination_changed() {
                return Err("Enter a key for the new gateway.");
            }
            p.key.clone_from(&previous.key);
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
        if !matches!(index, URL | KEY) && self.running.as_ref().is_some_and(|job| job.fetching) {
            return;
        }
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
            .name("EAVS settings".into())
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
        let Some(test) = &self.running else {
            return false;
        };
        let result = match test.reply.try_recv() {
            Ok(result) => result,
            Err(mpsc::TryRecvError::Disconnected) => Err("Gateway request stopped."),
            Err(mpsc::TryRecvError::Empty) => {
                tx.wake_after(std::time::Duration::from_millis(32));
                return false;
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
                Ok(format!("{planners} {role} · {decisions} decision {unit}"))
            }
        }));
        true
    }

    fn save(&self) -> Result<(), &'static str> {
        preferences::save(&self.root, self.original.as_ref(), &self.draft()?)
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
        tx.instant();
    }

    fn settings_back(&mut self, tx: &mut Tx) {
        if self.settings.page == Page::Settings {
            self.clear();
        } else {
            self.settings.back();
        }
        tx.instant();
    }

    fn settings_done(&mut self, tx: &mut Tx) {
        if let Err(error) = self.settings.done() {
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
            p.settings.show(page)
        })
}

fn settings(s: &Editor, root: El) -> El {
    let planner = s.fields[MODEL].text.trim();
    let decision = s.fields[DECISION].text.trim();
    let fetching = s.running.as_ref().is_some_and(|job| job.fetching);
    let fetch = if fetching { "Dismiss" } else { "Fetch models" };
    root.child(option(
        Page::Models(PROVIDER),
        "Planner",
        &icons::SESSIONS,
        if planner.is_empty() {
            "Choose"
        } else {
            planner
        },
        56.,
    ))
    .child(option(
        Page::Models(DECIDER),
        "Decision",
        &icons::BRANCH,
        if decision.is_empty() { "Off" } else { decision },
        100.,
    ))
    .child(option(
        Page::Connection,
        "Connection",
        &icons::LINK,
        "EAVS",
        144.,
    ))
    .child(
        chrome::interactive(fetch)
            .key("fetch")
            .absolute(18., 202.)
            .size(127., 32.)
            .center()
            .gap(7.)
            .radius(16.)
            .fill(Color::WHITE.alpha(0.06))
            .child(chrome::icon(
                if fetching {
                    &icons::STOP
                } else {
                    &icons::REFRESH
                },
                17.,
                chrome::FG,
            ))
            .child(text(fetch).font(chrome::SMALL).color(chrome::FG))
            .on_press_tx(|p: &mut Panel, tx| p.request(true, tx)),
    )
    .child(
        chrome::button("Save", true)
            .key("save")
            .absolute(264., 202.)
            .w(54.)
            .on_press_tx(Panel::apply_settings),
    )
}

fn edit(s: &Editor, mut root: El, first: usize) -> El {
    let fields = if first == URL {
        let saved = s.original.is_some() && !s.destination_changed();
        let testing = s.running.as_ref().is_some_and(|job| !job.fetching);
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
        [
            ("Gateway URL", "Leave blank for local EAVS"),
            (
                "Virtual key",
                if saved {
                    "Saved key · Enter to replace"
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
        chrome::button("Done", true)
            .key("done")
            .absolute(258., 202.)
            .w(60.)
            .on_press_tx(Panel::settings_done),
    )
}

pub(super) fn view(s: &Editor) -> El {
    let title = match s.page {
        Page::Settings => "Settings",
        Page::Connection => "Connection",
        Page::Models(PROVIDER) | Page::Manual(PROVIDER) => "Planner",
        Page::Models(_) | Page::Manual(_) => "Decision",
    };
    let mut root = chrome::sheet().size(SIZE_SETTINGS.0, s.height());
    let back = s.page != Page::Settings;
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
        runtime(panel(None))
    }

    #[test]
    #[ignore = "requires an offscreen renderer and HYPRDRV_RENDER_DIR"]
    fn capture_settings_pages() {
        for (page, name) in [
            (Page::Settings, "settings"),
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
            p.settings.show(page);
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
        click(&mut rt, 84., 78.);
        assert_eq!(rt.state.settings.page, Page::Models(PROVIDER));
        press(&mut rt, Key::PageDown);
        press(&mut rt, Key::Down);
        press(&mut rt, Key::Enter);
        assert_eq!(rt.state.settings.fields[MODEL].text, "model-6");
        click(&mut rt, 84., 78.);
        rt.paste("MODEL-1 INFERENCE");
        rt.frame(0.016);
        press(&mut rt, Key::Enter);
        assert_eq!(rt.state.settings.fields[PROVIDER].text, "inference");
        assert_eq!(rt.state.settings.fields[MODEL].text, "model-1");
        click(&mut rt, 80., 122.);
        press(&mut rt, Key::Escape);
        assert_eq!(rt.state.settings.page, Page::Settings);
        click(&mut rt, 80., 122.);
        click(&mut rt, 80., 160.);
        assert_eq!(rt.state.settings.fields[DECIDER].text, "local");
        assert_eq!(rt.state.settings.fields[DECISION].text, "vllm-sr/d3-lite");
        click(&mut rt, 80., 122.);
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
        click(&mut rt, 84., 78.);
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
        assert_eq!(rt.state.settings.page, Page::Settings);
        assert!(rt.state.settings.connection().is_ok());
        assert!(rt.state.settings.draft().is_err());
        click(&mut rt, 80., 78.);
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
        assert_eq!(rt.state.settings.page, Page::Settings);
        assert!(rt.state.settings.fields[KEY].text.is_empty());
        press(&mut rt, Key::Escape);
        assert!(!rt.state.settings.open);
        assert!(rt.state.draft.text.is_empty());
        assert!(rt.state.task.is_none() && rt.state.recording.is_none());
    }

    #[test]
    fn empty_form_cannot_save_or_test_and_close_discards_it() {
        let mut rt = active();
        for x in [80., 282.] {
            click(&mut rt, x, 214.);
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
        click(&mut rt, 80., 165.);
        assert_eq!(rt.state.settings.page, Page::Connection);
        press(&mut rt, Key::Text("x".into()));
        assert!(rt.state.settings.connection().is_err());
        press(&mut rt, Key::Tab);
        rt.paste(format!("eavs-{}", "z".repeat(34)));
        rt.frame(0.016);
        click(&mut rt, 24., 30.);
        assert_eq!(rt.state.settings.page, Page::Settings);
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
}
