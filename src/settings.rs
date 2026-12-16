//! EAVS settings share the command overlay. A test uses an immutable draft,
//! never a desktop task. A saved key is never loaded into the text editor.
use std::path::PathBuf;
use std::sync::mpsc::{self, Receiver};
use std::thread;

use rune::{
    Color, Cursor, El, Key, KeyEvent, TextEdit, Tx, el, oklch, row, text, text_input,
    tok::TextStyle,
};

use super::{Panel, SIZE};
use crate::catalog::Catalog;
use crate::gateway::{self, Gateway};
use crate::preferences::{self, Preferences};

#[path = "picker.rs"]
mod picker;

pub(super) const SIZE_SETTINGS: (f32, f32) = (536., 470.);
const URL: usize = 0;
const KEY: usize = 1;
const PROVIDER: usize = 2;
const MODEL: usize = 3;
const DECIDER: usize = 4;
const DECISION: usize = 5;

enum Reply {
    Connected(String),
    Models(Catalog),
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
    load_error: Option<&'static str>,
    running: Option<Job>,
    catalog: Option<Catalog>,
    picker: picker::Picker,
    message: Option<Result<String, &'static str>>,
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
        let mut fields = [
            TextEdit::new(&p.base_url),
            TextEdit::new("").secure(),
            TextEdit::new(&p.provider),
            TextEdit::new(&p.model),
            TextEdit::new(&p.decision_provider),
            TextEdit::new(&p.decision_model),
        ];
        fields[URL].focused = true;
        Self {
            root,
            original,
            fields,
            open: true,
            ..Self::default()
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
                let result = Gateway::connect(&root, p).and_then(|api| {
                    let mut summary = Vec::new();
                    for probe in api.probe(stopped) {
                        probe.result?;
                        summary.push(format!("{} {} ms", probe.name, probe.ms));
                    }
                    Ok(Reply::Connected(format!(
                        "Connected   ·   {}",
                        summary.join("   ·   ")
                    )))
                });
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
        self.message = Some(result.map(|reply| match reply {
            Reply::Connected(summary) => summary,
            Reply::Models(catalog) => {
                let planners = catalog.planners.len();
                let decisions = catalog.decisions.len();
                let summary = if decisions == 0 {
                    format!("Planner models · {planners}     Decision models · 0     Manual entry available")
                } else {
                    format!("Available models    Planner · {planners}    Decision · {decisions}")
                };
                self.catalog = Some(catalog);
                self.picker.reset_cursor();
                summary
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
            && self.draft.is_empty()
    }

    pub(super) fn configure(&mut self, tx: &mut Tx) {
        if !self.can_configure() {
            return;
        }
        self.clear();
        self.settings = Editor::load();
        if let Some(overlay) = &self.overlay {
            overlay.resize(SIZE_SETTINGS);
        }
        tx.instant();
    }

    pub(super) fn reset_size(&self) {
        if self.settings.open
            && let Some(overlay) = &self.overlay
        {
            overlay.resize(SIZE);
        }
    }

    pub(super) fn settings_key(&mut self, event: &KeyEvent, tx: &mut Tx) -> bool {
        if self.settings.picker.open() && event.key != Key::Command('q') {
            return self.picker_key(event, tx);
        }
        match event.key {
            Key::Escape => {
                self.clear();
                tx.instant();
            }
            Key::Command('q') => {
                self.clear();
                tx.quit();
            }
            Key::Command('s') if !tx.key_repeat() => self.apply_settings(tx),
            Key::Down if !tx.key_repeat() => {
                let Some(i) = (PROVIDER..=DECISION).find(|&i| self.settings.fields[i].focused)
                else {
                    return false;
                };
                self.open_picker(if i <= MODEL { PROVIDER } else { DECIDER }, tx);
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
                self.saved = true;
            }
            Err(reason) => self.settings.message = Some(Err(reason)),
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
                self.settings.message = Some(Err(e));
            }
        }
    }
}

fn mint() -> Color {
    oklch(0.90, 0.156, 164.)
}
fn bg() -> Color {
    oklch(0.177, 0.013, 233.)
}

pub(super) fn entry() -> El {
    let mut symbol = el().size(16., 16.);
    for (x, y) in [(4., 3.), (11., 8.), (6., 13.)] {
        symbol = symbol
            .child(
                el().absolute(0., y - 0.7)
                    .size(16., 1.4)
                    .radius(0.7)
                    .fill(Color::WHITE.alpha(0.78)),
            )
            .child(
                el().absolute(x - 2., y - 2.)
                    .size(4., 4.)
                    .radius(2.)
                    .fill(Color::WHITE),
            );
    }
    row()
        .key("settings")
        .label("Settings")
        .absolute(406., 10.)
        .size(104., 32.)
        .center()
        .gap(8.)
        .fill(Color::WHITE.alpha(0.075))
        .hover(Color::WHITE.alpha(0.15))
        .radius(9.)
        .cursor(Cursor::Pointer)
        .child(symbol)
        .child(
            text("Settings")
                .font(TextStyle::new(13., 560.))
                .color(Color::WHITE),
        )
        .on_press_tx(Panel::configure)
}

fn field(
    s: &Editor,
    index: usize,
    label: &'static str,
    placeholder: &str,
    x: f32,
    y: f32,
    width: f32,
) -> El {
    let edit = &s.fields[index];
    text_input(edit, TextStyle::new(14., 490.))
        .key(format!("field-{index}"))
        .label(label)
        .single_line()
        .absolute(x, y)
        .size(width, 40.)
        .px(11.)
        .py(10.)
        .radius(9.)
        .fill(Color::WHITE.alpha(0.07))
        .border(
            1.,
            if edit.focused {
                mint()
            } else {
                Color::WHITE.alpha(0.16)
            },
        )
        .focus_ring(1., 0., mint())
        .color(Color::WHITE)
        .placeholder(placeholder, Color::WHITE.alpha(0.58))
        .caret(mint(), mint().alpha(0.25))
        .on_edit(move |p: &mut Panel| &mut p.settings.fields[index])
        .on_input_change(move |p: &mut Panel, _| p.settings.edited(index))
        .on_input_key(Panel::settings_key)
}

fn caption(label: &str, x: f32, y: f32) -> El {
    text(label.to_owned())
        .absolute(x, y)
        .font(TextStyle::new(14., 550.))
        .color(Color::WHITE.alpha(0.87))
}

fn button(
    label: &'static str,
    x: f32,
    y: f32,
    width: f32,
    primary: bool,
    action: impl Fn(&mut Panel, &mut Tx) + 'static,
) -> El {
    let white = Color::WHITE;
    row()
        .absolute(x, y)
        .size(width, 40.)
        .center()
        .key(label)
        .label(label)
        .radius(11.)
        .cursor(Cursor::Pointer)
        .fill(if primary { mint() } else { white.alpha(0.075) })
        .hover(if primary { white } else { white.alpha(0.16) })
        .focusable(true)
        .focus_ring(1.5, 2., mint())
        .on_key(|_: &mut Panel, _, _| false)
        .child(
            text(label)
                .font(TextStyle::new(14., 620.))
                .color(if primary { bg() } else { white }),
        )
        .on_press_tx(action)
}

pub(super) fn view(s: &Editor) -> El {
    let white = Color::WHITE;
    let muted = white.alpha(0.67);
    let muted_font = TextStyle::new(13., 470.);
    let line = |y| el().absolute(26., y).size(484., 1.).fill(white.alpha(0.13));
    let key_hint = if s.original.is_none() || s.destination_changed() {
        "Paste a scoped virtual key"
    } else {
        "Saved key  ·  Enter a new key to replace"
    };
    let fetching = s.running.as_ref().is_some_and(|job| job.fetching);
    let (status, ink) = match (s.load_error, s.running.is_some(), &s.message) {
        (Some(e), _, _) => (e, oklch(0.84, 0.13, 55.)),
        (_, _, Some(Err(e))) => (*e, oklch(0.84, 0.13, 55.)),
        (_, true, _) if fetching => ("Fetching models from EAVS…", muted),
        (_, true, _) => ("Testing the configured models…", muted),
        (_, _, Some(Ok(summary))) => (summary.as_str(), mint()),
        _ => (
            "Fetch with just a URL and key. Test sends a fixed question.",
            muted,
        ),
    };
    let form = el()
        .fill(bg())
        .radius(21.)
        .border(1., white.alpha(0.14))
        .child(
            text("EAVS settings")
                .absolute(26., 20.)
                .font(TextStyle::new(23., 650.))
                .color(white),
        )
        .child(line(63.))
        .child(caption("Gateway URL", 26., 92.))
        .child(field(
            s,
            URL,
            "Gateway URL",
            "Leave blank for local EAVS",
            144.,
            80.,
            366.,
        ))
        .child(caption("Virtual key", 26., 144.))
        .child(field(s, KEY, "Virtual key", key_hint, 144., 132., 366.))
        .child(button(
            if fetching {
                "Dismiss fetch"
            } else if s.catalog.is_some() {
                "Refresh models"
            } else {
                "Fetch models"
            },
            366.,
            12.,
            144.,
            false,
            |p, tx| p.request(true, tx),
        ))
        .child(line(192.))
        .child(
            text("Provider")
                .absolute(144., 210.)
                .font(muted_font)
                .color(muted),
        )
        .child(
            text("Model ID")
                .absolute(286., 210.)
                .font(muted_font)
                .color(muted),
        )
        .child(caption("Planner", 26., 245.))
        .child(field(
            s,
            PROVIDER,
            "Planner provider",
            "Provider name",
            144.,
            233.,
            130.,
        ))
        .child(field(
            s,
            MODEL,
            "Planner model ID",
            "Model ID",
            286.,
            233.,
            174.,
        ))
        .child(picker::trigger(PROVIDER, 233.))
        .child(caption("Decision", 26., 286.))
        .child(
            text("Optional")
                .absolute(26., 305.)
                .font(muted_font)
                .color(muted),
        )
        .child(field(
            s,
            DECIDER,
            "Decision provider",
            "Provider name",
            144.,
            285.,
            130.,
        ))
        .child(field(
            s,
            DECISION,
            "Decision model ID",
            "Model ID",
            286.,
            285.,
            174.,
        ))
        .child(picker::trigger(DECIDER, 285.))
        .child(line(345.))
        .child(
            text(status.to_owned())
                .absolute(26., 359.)
                .w(484.)
                .wrap_anywhere()
                .font(muted_font)
                .color(ink),
        )
        .child(button(
            if s.running.is_some() && !fetching {
                "Stop test"
            } else {
                "Test connection"
            },
            26.,
            405.,
            157.,
            false,
            |p, tx| p.request(false, tx),
        ))
        .child(button("Cancel", 297., 405., 96., false, |p, tx| {
            p.clear();
            tx.instant();
        }))
        .child(button(
            "Save",
            405.,
            405.,
            105.,
            true,
            Panel::apply_settings,
        ));
    if s.picker.open() {
        form.child(picker::view(s))
    } else {
        form
    }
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

    fn active() -> Runtime<Panel> {
        let panel = Panel {
            settings: Editor::from_profile(PathBuf::new(), None),
            visible: Arc::new(AtomicBool::new(true)),
            focused: true,
            ..Default::default()
        };
        let mut rt = Runtime::new(panel, super::super::view, SIZE_SETTINGS, Env::new(true, 2.));
        rt.on_key = Some(Panel::key);
        rt.poll = Some(Panel::poll);
        rt.frame(0.);
        rt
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
        let mut rt = active();
        rt.update(|p, _| p.settings.catalog = Some(catalog()));
        click(&mut rt, 486., 250.);
        assert!(rt.state.settings.picker.open());
        press(&mut rt, Key::PageDown);
        press(&mut rt, Key::Down);
        press(&mut rt, Key::Enter);
        assert_eq!(rt.state.settings.fields[MODEL].text, "model-5");
        press(&mut rt, Key::Down);
        assert!(rt.state.settings.picker.open());
        rt.paste("MODEL-1 INFERENCE");
        rt.frame(0.016);
        press(&mut rt, Key::Enter);
        assert_eq!(rt.state.settings.fields[PROVIDER].text, "inference");
        assert_eq!(rt.state.settings.fields[MODEL].text, "model-1");
        click(&mut rt, 486., 300.);
        press(&mut rt, Key::Escape);
        assert!(!rt.state.settings.picker.open() && rt.state.settings.open);
        assert!(rt.state.settings.fields[DECISION].text.is_empty());
        click(&mut rt, 486., 300.);
        click(&mut rt, 220., 240.);
        assert_eq!(rt.state.settings.fields[DECIDER].text, "local");
        assert_eq!(rt.state.settings.fields[DECISION].text, "vllm-sr/d3-lite");
        click(&mut rt, 486., 300.);
        click(&mut rt, 120., 418.);
        assert!(rt.state.settings.fields[DECISION].text.is_empty());
        assert!(rt.state.settings.fields[DECIDER].text.is_empty());
        assert!(rt.state.draft.is_empty() && rt.state.task.is_none());
        assert!(rt.state.settings.running.is_none());
    }

    #[test]
    fn configured_route_is_selectable_even_if_catalog_omits_it() {
        let mut rt = active();
        rt.update(|p, _| {
            p.settings = Editor::from_profile(PathBuf::new(), Some(profile()));
            p.settings.fields[MODEL].replace_text("other");
            p.settings.catalog = Some(catalog());
        });
        rt.frame(0.016);
        click(&mut rt, 486., 250.);
        press(&mut rt, Key::Down);
        press(&mut rt, Key::Enter);
        assert!(rt.state.settings.draft().unwrap() == profile());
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
    fn tab_paste_and_escape_keep_input_out_of_the_command_router() {
        let mut rt = active();
        rt.pointer_down(201., 97.);
        rt.pointer_up(201., 97.);
        rt.frame(0.016);
        rt.paste("https://first.example.org");
        rt.frame(0.016);
        assert_eq!(
            rt.state.settings.fields[URL].text,
            "https://first.example.org"
        );
        rt.key(key(Key::Tab));
        rt.frame(0.016);
        rt.paste("placeholder");
        rt.frame(0.016);
        assert_eq!(rt.state.settings.fields[KEY].text, "placeholder");
        assert!(rt.state.draft.is_empty());
        rt.state.focus(false, &mut Tx::default());
        rt.state.focus(true, &mut Tx::default());
        assert_eq!(rt.state.settings.fields[KEY].text, "placeholder");
        rt.key(key(Key::Escape));
        rt.frame(0.016);
        assert!(!rt.state.settings.open);
        assert!(rt.state.settings.fields[KEY].text.is_empty());
        assert!(rt.state.task.is_none() && rt.state.recording.is_none());
    }

    #[test]
    fn empty_form_cannot_save_or_test_and_cancel_discards_it() {
        let mut rt = active();
        for x in [80., 462.] {
            rt.pointer_down(x, 424.);
            rt.pointer_up(x, 424.);
            rt.frame(0.016);
            assert!(rt.state.settings.running.is_none());
            assert!(matches!(rt.state.settings.message, Some(Err(_))));
            assert!(rt.state.settings.open);
        }
        rt.pointer_down(355., 424.);
        rt.pointer_up(355., 424.);
        rt.frame(0.016);
        assert!(!rt.state.settings.open);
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
        assert!(tx.send(Ok(Reply::Connected("Connected".into()))).is_err());
        assert!(rt.state.settings.message.is_none());
    }
}
