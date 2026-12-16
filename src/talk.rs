//! Foreground command overlay. Only a deliberately finished eaRS final can become a goal.
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::TryRecvError;
use std::time::{Duration, Instant};

use rune::{
    App, AppSpec, Color, Cursor, Cx, DisplayTarget, El, Key, KeyEvent, KeyPolicy, OverlayHandle,
    OverlayInput, OverlayLevel, OverlayOptions, OverlayPlacement, OverlaySpec, RunOptions,
    ScrollSpec, Tx, WindowSpec, el, oklch, row, text, tok::TextStyle,
};

use crate::driver::{self, Review, Task};
use crate::model::{Rect, Services};
use crate::voice::{LIMIT, Recording, Update};

#[path = "settings.rs"]
mod settings;

const SIZE: (f32, f32) = (536., 256.);
const FRAME: Duration = Duration::from_millis(16);

#[derive(Default)]
enum Phase {
    #[default]
    Idle,
    Starting,
    Live(Instant),
    Finishing,
    Finalized,
    Error(&'static str),
}

#[derive(Default)]
struct Panel {
    recording: Option<Recording>,
    phase: Phase,
    held: bool,
    released: bool,
    focused: bool,
    transcript: String,
    levels: [f32; 24],
    services: Services,
    draft: String,
    task: Option<Task>,
    progress: String,
    review: Option<Review>,
    alternate: bool,
    executing: bool,
    answer: String,
    marker: Option<OverlayHandle<()>>,
    overlay: Option<OverlayHandle<Panel>>,
    settings: settings::Editor,
    saved: bool,
    visible: Arc<AtomicBool>,
    wake: Option<rune::Waker>,
}

impl Panel {
    fn accepts_input(&self) -> bool {
        self.focused && self.visible.load(Ordering::Acquire)
    }

    fn highlight(&self, point: Option<Rect>) {
        let point = point.filter(|_| self.accepts_input());
        if let Some(marker) = &self.marker {
            if let Some(r) = point {
                marker.set_placement(Some(OverlayPlacement::Rect {
                    x: r.x as f32 - 5.,
                    y: r.y as f32 - 5.,
                    width: r.w as f32 + 10.,
                    height: r.h as f32 + 10.,
                }));
                marker.show();
            } else {
                marker.hide();
            }
        }
    }

    fn clear(&mut self) {
        self.highlight(None);
        self.reset_size();
        *self = Self {
            overlay: self.overlay.clone(),
            focused: self.focused,
            visible: self.visible.clone(),
            wake: self.wake.clone(),
            services: self.services,
            marker: self.marker.clone(),
            ..Self::default()
        };
    }

    fn submit(&mut self, tx: &mut Tx) {
        if !self.accepts_input()
            || self.task.is_some()
            || self.recording.is_some()
            || self.draft.trim().is_empty()
        {
            return;
        }
        let goal = std::mem::take(&mut self.draft);
        self.begin(goal, false, tx);
    }

    fn begin(&mut self, goal: String, spoken: bool, tx: &mut Tx) {
        self.clear();
        if !self.accepts_input() {
            return;
        }
        if spoken {
            self.transcript = goal.clone();
        }
        match Task::start(goal, self.services, self.wake.clone()) {
            Ok(job) => {
                self.task = Some(job);
                self.progress = "Understanding your request…".into();
                tx.wake_after(FRAME);
            }
            Err(e) => self.phase = Phase::Error(e),
        }
    }

    fn confirm(&mut self, id: u64, alternate: bool, tx: &mut Tx) {
        if self.accepts_input()
            && self.review.as_ref().is_some_and(|r| r.id == id)
            && self.alternate == alternate
            && let Some(task) = &self.task
        {
            self.review = None;
            self.highlight(None);
            self.executing = true;
            self.progress = "Running…".into();
            task.confirm(id, alternate);
            tx.wake_after(FRAME);
        }
    }

    fn poll_task(&mut self, tx: &mut Tx) -> bool {
        let mut changed = false;
        while let Some(task) = &self.task {
            let item = match task.events.try_recv() {
                Ok(v) => v,
                Err(TryRecvError::Empty) => {
                    tx.wake_after(if self.wake.is_some() {
                        Duration::from_secs(1)
                    } else if self.review.is_some() {
                        Duration::from_millis(160)
                    } else {
                        FRAME
                    });
                    break;
                }
                Err(TryRecvError::Disconnected) => {
                    driver::Update::Answer(Err("Planner stopped."), None)
                }
            };
            changed = true;
            tx.instant();
            match item {
                driver::Update::Working(state) => {
                    self.progress = state;
                }
                driver::Update::Review(review) => {
                    self.executing = false;
                    self.highlight(review.point);
                    self.alternate = false;
                    self.review = Some(review);
                }
                driver::Update::Answer(result, point) => {
                    self.clear();
                    self.highlight(point);
                    match result {
                        Ok(answer) => self.answer = answer,
                        Err(e) => self.phase = Phase::Error(e),
                    }
                }
            }
        }
        changed
    }

    fn start(&mut self, held: bool, tx: &mut Tx) {
        if !self.accepts_input()
            || self.recording.is_some()
            || self.task.is_some()
            || !self.draft.is_empty()
        {
            return;
        }
        self.clear();
        match Recording::start() {
            Ok(recording) => {
                self.held = held;
                self.recording = Some(recording);
                self.phase = Phase::Starting;
                tx.wake_after(FRAME);
            }
            Err(reason) => self.phase = Phase::Error(reason),
        }
    }

    fn finish(&mut self) {
        self.held = false;
        if let Some(recording) = &self.recording
            && !matches!(self.phase, Phase::Finishing | Phase::Finalized)
        {
            self.released = true;
            recording.finish();
            self.phase = Phase::Finishing;
        }
    }

    fn poll(&mut self, _: f64, tx: &mut Tx) -> bool {
        if self.settings.open {
            return self.settings.poll(tx);
        }
        if self.task.is_some() {
            return self.poll_task(tx);
        }
        if self.recording.is_none() {
            return false;
        }
        tx.instant();
        if matches!(self.phase, Phase::Finalized) {
            let goal = std::mem::take(&mut self.transcript);
            self.begin(goal, true, tx);
            return true;
        }
        let mut changed = false;
        while let Some(recording) = &self.recording {
            let update = match recording.updates.try_recv() {
                Ok(update) => update,
                Err(TryRecvError::Empty) => {
                    tx.wake_after(FRAME);
                    break;
                }
                Err(TryRecvError::Disconnected) => Update::Done(Err("Audio worker stopped")),
            };
            changed = true;
            match update {
                Update::Listening if matches!(self.phase, Phase::Starting) => {
                    self.phase = Phase::Live(Instant::now());
                }
                Update::Listening => {}
                Update::Meter(rms) => {
                    self.levels.rotate_left(1);
                    self.levels[23] = (rms.sqrt() * 2.8).min(1.);
                }
                Update::Preview(t) => self.transcript = t,
                Update::Finishing => {
                    self.held = false;
                    self.phase = Phase::Finishing;
                }
                Update::Done(result) => {
                    match result {
                        Ok(t) if self.released && !t.trim().is_empty() && self.accepts_input() => {
                            // Rune polls before queued keys and focus changes. Keep
                            // Cancel active until this frame's input has run.
                            self.transcript = t;
                            self.phase = Phase::Finalized;
                            tx.wake_after(Duration::ZERO);
                        }
                        other => {
                            self.clear();
                            self.phase = Phase::Error(
                                other
                                    .err()
                                    .unwrap_or("No complete command. Hold Space and try again."),
                            );
                        }
                    }
                    break;
                }
            }
        }
        changed
    }

    fn key(&mut self, event: &KeyEvent, tx: &mut Tx) -> bool {
        tx.instant();
        if !self.accepts_input() {
            return false;
        }
        if self.settings.open {
            return self.settings_key(event, tx);
        }
        match &event.key {
            Key::Command(',') if !tx.key_repeat() => self.configure(tx),
            Key::Command('q') => {
                self.clear();
                tx.quit();
            }
            Key::Escape => {
                let dismiss = matches!(self.phase, Phase::Idle)
                    && self.task.is_none()
                    && self.draft.is_empty()
                    && self.answer.is_empty();
                self.clear();
                if dismiss {
                    self.visible.store(false, Ordering::Release);
                    tx.close_window();
                }
            }
            Key::Tab if self.review.as_ref().is_some_and(|r| r.alternate.is_some()) => {
                self.alternate = !self.alternate
            }
            _ if self.recording.is_some() || self.task.is_some() => return true,
            Key::Text(s)
                if self.draft.is_empty() && s == " " && event.mods == Default::default() =>
            {
                if !tx.key_repeat() {
                    self.start(true, tx);
                }
            }
            Key::Text(s)
                if self.focused && !event.mods.ctrl && !event.mods.cmd && !event.mods.alt =>
            {
                if self.draft.is_empty() {
                    self.clear();
                }
                if self.draft.len() + s.len() <= 512 && !s.chars().any(char::is_control) {
                    self.draft.push_str(s);
                }
            }
            Key::Backspace => {
                self.draft.pop();
            }
            Key::Enter if !tx.key_repeat() => self.submit(tx),
            _ => return false,
        }
        true
    }

    fn release(&mut self, event: &KeyEvent, tx: &mut Tx) -> bool {
        let space = matches!(&event.key, Key::Text(s) if s == " ")
            || tx.physical_key() == Some(rune::PhysicalKeyCode::Space);
        if self.held && space {
            tx.instant();
            self.finish();
            return true;
        }
        false
    }

    fn focus(&mut self, focused: bool, tx: &mut Tx) {
        self.focused = focused;
        if !focused {
            self.highlight(None);
        }
        if focused && self.accepts_input() {
            self.highlight(self.review.as_ref().and_then(|r| r.point));
        }
        if !focused && !self.executing && !self.settings.open {
            tx.instant();
            self.clear();
        }
    }
}

#[derive(Clone, Copy)]
enum Intent {
    Start,
    Finish,
    Stop,
    Submit,
    Run(u64, bool),
    Clear,
}

fn view(s: &Panel, _: &mut Cx<Panel>) -> El {
    let bg = oklch(0.177, 0.013, 233.);
    let white = Color::WHITE;
    let mint = oklch(0.90, 0.156, 164.);
    let muted = white.alpha(0.66);
    // App activation can take keys away. A click to refocus is never a Run.
    if !s.accepts_input() {
        return el()
            .fill(bg)
            .radius(21.)
            .center()
            .child(
                text("Click to resume hyprdrv")
                    .font(TextStyle::new(19., 550.))
                    .color(white),
            )
            .child(
                text("Control + Option + Space stops the session")
                    .font(TextStyle::new(13., 470.))
                    .color(muted),
            )
            .child(
                el().key("resume")
                    .absolute(0., 0.)
                    .size(SIZE.0, SIZE.1)
                    .on_press::<Panel>(|_| {}),
            );
    }
    if s.settings.open {
        return settings::view(&s.settings);
    }
    let mut body = String::new();
    let mut hint = "Hold Space to talk, or type a goal";
    let mut foot = "Release to submit   ·   Esc cancels";
    let mut command = ("Mic", Intent::Start);
    let mut state = if s.saved { "Saved" } else { "Ready" }.to_owned();
    let mut ink = white;
    let mut size = 22.;
    if let Some(review) = &s.review {
        body = if s.alternate {
            review.alternate.as_ref().unwrap_or(&review.label)
        } else {
            &review.label
        }
        .clone();
        state = "Review".into();
        hint = if review.alternate.is_some() {
            "Tab switches calendars"
        } else {
            "Check this step before running it"
        };
        foot = "Esc stops the task";
        command = ("Run", Intent::Run(review.id, s.alternate));
    } else if s.task.is_some() {
        state = "Working".into();
        body = s.progress.clone();
        hint = "Esc stops the task";
        foot = "";
        command = ("Stop", Intent::Stop);
    } else if !s.answer.is_empty() {
        state = "Result".into();
        body = s.answer.clone();
        size = 17.;
        hint = "Type another goal or press Esc";
        foot = "";
        command = ("Clear", Intent::Clear);
    } else if !s.draft.is_empty() {
        state = "Goal".into();
        body = s.draft.clone();
        hint = "Return submits your goal";
        foot = "Uses your configured planner";
        command = ("Ask", Intent::Submit);
    } else if s.recording.is_some() {
        state = match s.phase {
            Phase::Starting => "Connecting".into(),
            Phase::Live(t) => format!("Listening  0:{:02}", t.elapsed().as_secs().min(LIMIT)),
            _ => "Finishing".into(),
        };
        body = if s.transcript.is_empty() {
            format!("{state}…")
        } else {
            s.transcript.clone()
        };
        command = if matches!(s.phase, Phase::Finishing | Phase::Finalized) {
            ("Cancel", Intent::Stop)
        } else {
            ("Finish", Intent::Finish)
        };
        hint = if s.held {
            "Release Space to submit"
        } else {
            "Esc cancels and clears"
        };
        foot = "eaRS   ·   Only final text goes to the planner";
    } else {
        match s.phase {
            Phase::Idle => {
                body = "What can I do for you?".into();
                size = 26.;
            }
            Phase::Error(e) => {
                body = e.into();
                state = "Stopped".into();
                ink = oklch(0.83, 0.13, 69.);
                size = 17.;
                command = ("Clear", Intent::Clear);
            }
            _ => {}
        }
    }
    if s.task.is_some() && !s.transcript.is_empty() {
        foot = &s.transcript;
    }
    let (label, intent) = command;
    let mut root = el()
        .fill(bg)
        .radius(21.)
        .border(1., white.alpha(0.14))
        .on_key_up(Panel::release)
        .child(
            text("hyprdrv")
                .absolute(26., 16.)
                .font(TextStyle::new(17., 680.))
                .color(mint),
        )
        .child(
            text("Ctrl  +  Option  +  Space")
                .absolute(118., 19.)
                .font(TextStyle::new(12., 500.))
                .color(muted),
        )
        .child(
            row()
                .absolute(if s.can_configure() { 295. } else { 353. }, 13.)
                .size(if s.can_configure() { 103. } else { 153. }, 26.)
                .center()
                .gap(8.)
                .child(el().size(7., 7.).radius(4.).fill(mint))
                .child(
                    text(state)
                        .key("status")
                        .font(TextStyle::new(13., 540.))
                        .color(white),
                ),
        )
        .child(
            el().absolute(26., 52.)
                .size(484., 1.)
                .fill(white.alpha(0.13)),
        )
        .child(
            el().key("words")
                .absolute(26., 65.)
                .size(484., 91.)
                .scroll(ScrollSpec {
                    stick_bottom: s.answer.is_empty() && s.review.is_none(),
                })
                .child(
                    text(body)
                        .key("transcript")
                        .w(472.)
                        .wrap_anywhere()
                        .font(TextStyle::new(size, 510.))
                        .color(ink),
                ),
        )
        .child(
            text(hint)
                .absolute(26., 176.)
                .font(TextStyle::new(14., 520.))
                .color(white),
        )
        .child(
            text(foot.to_owned())
                .w(348.)
                .truncate()
                .absolute(26., 204.)
                .font(TextStyle::new(13., 480.))
                .color(muted),
        );
    if s.can_configure() {
        root = root.child(settings::entry());
    }
    if matches!(s.phase, Phase::Live(_)) {
        for (i, level) in s.levels.iter().enumerate() {
            let h = 3. + level * 17.;
            root = root.child(
                el().absolute(269. + i as f32 * 3.4, 26. - h / 2.)
                    .size(2., h)
                    .radius(1.)
                    .fill(mint),
            );
        }
    }
    let key = if let Intent::Run(id, alt) = intent {
        format!("review-{id}-{alt}")
    } else {
        label.to_string()
    };
    root.child(
        row()
            .key(key)
            .label(label)
            .absolute(392., 171.)
            .size(118., 50.)
            .radius(25.)
            .center()
            .gap(9.)
            .fill(mint)
            .hover(white)
            .cursor(Cursor::Pointer)
            .child(text(label).font(TextStyle::new(16., 640.)).color(bg))
            .on_press_tx(move |s: &mut Panel, tx| {
                tx.instant();
                match intent {
                    Intent::Start => s.start(false, tx),
                    Intent::Finish => s.finish(),
                    Intent::Stop | Intent::Clear => s.clear(),
                    Intent::Submit => s.submit(tx),
                    Intent::Run(id, alt) => s.confirm(id, alt, tx),
                }
            }),
    )
}

pub fn run(services: Services) -> Result<(), String> {
    let chord = "ctrl+alt+space"
        .parse::<rune::Shortcut>()
        .map_err(|e| e.to_string())?;
    rune::tooling::try_run_windows_with_args(
        RunOptions { accessory: true },
        Vec::new(),
        move |_| {
            let mut host =
                App::new(AppSpec::new("hyprdrv", (1., 1.), || (), |_, _| el())).windowless();
            let marker = host.overlay(
                OverlaySpec::new("hyprdrv target", (32., 32.), |_: &(), _| {
                    el().w_full()
                        .h_full()
                        .radius(10.)
                        .border(3., oklch(0.82, 0.185, 164.))
                })
                .options(OverlayOptions {
                    input: OverlayInput::None,
                    exclude_from_capture: true,
                    ..Default::default()
                }),
                (),
            );
            let visible = Arc::new(AtomicBool::new(true));
            let mut spec = OverlaySpec::new("hyprdrv", SIZE, view);
            spec.margin = 50.;
            let panel = host.overlay(
                spec.options(OverlayOptions {
                    input: OverlayInput::All,
                    level: OverlayLevel::AboveStatus,
                    keys: KeyPolicy::OnDemand,
                    display: DisplayTarget::UnderPointer,
                    exclude_from_capture: true,
                    prewarm: true,
                    ..Default::default()
                })
                .on_key(Panel::key)
                .setup(|p, wake| p.wake = Some(wake))
                .on_focus(Panel::focus)
                .poll(Panel::poll),
                Panel {
                    services,
                    marker: Some(marker),
                    visible: visible.clone(),
                    ..Panel::default()
                },
            );
            let own = panel.clone();
            panel.update(move |p, _| p.overlay = Some(own));
            let handle = host.handle();
            host.handle().update(move |_, _| {
                panel.show();
                panel.request_keys();
                let trigger = panel.clone();
                if handle
                    .register_shortcut(chord, move |_, _| {
                        if visible.fetch_xor(true, Ordering::AcqRel) {
                            trigger.update(|p, _| {
                                p.clear();
                            });
                            trigger.hide();
                        } else {
                            trigger.show();
                            trigger.request_keys();
                        }
                    })
                    .is_err()
                {
                    panel.update(|p, _| {
                        p.phase = Phase::Error(
                            "Shortcut in use. Quit the other hyprdrv session and restart.",
                        )
                    });
                }
            });
            vec![WindowSpec::from_app("hyprdrv", host)]
        },
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use rune::{Env, Runtime};
    use std::sync::mpsc::{Receiver, Sender};

    fn event(key: Key) -> KeyEvent {
        KeyEvent {
            key,
            mods: Default::default(),
        }
    }

    #[test]
    fn typed_goal_proposes_no_effect_then_escape_cancels() {
        let mut panel = Panel {
            focused: true,
            visible: Arc::new(AtomicBool::new(true)),
            ..Default::default()
        };
        let mut tx = Tx::default();
        for c in "open Safari".chars() {
            panel.key(&event(Key::Text(c.to_string())), &mut tx);
        }
        assert_eq!(panel.draft, "open Safari");
        panel.key(&event(Key::Enter), &mut tx);
        let deadline = Instant::now() + Duration::from_secs(2);
        while panel.review.is_none() && Instant::now() < deadline {
            panel.poll_task(&mut tx);
            std::thread::sleep(Duration::from_millis(1));
        }
        let review = panel.review.as_ref().unwrap();
        assert_eq!(review.label, "Open Safari");
        let id = review.id;
        panel.confirm(id + 1, false, &mut tx);
        panel.key(&event(Key::Enter), &mut tx);
        assert!(panel.review.is_some());
        panel.key(&event(Key::Escape), &mut tx);
        assert!(panel.task.is_none());
        assert!(panel.review.is_none());
    }

    #[test]
    fn unrequested_finish_or_timeout_never_submits_a_goal() {
        let (mut rt, _, tx) = active();
        tx.send(Update::Finishing).unwrap();
        tx.send(Update::Done(Ok("open Safari".into()))).unwrap();
        rt.frame(0.032);
        assert!(rt.state.task.is_none());
        assert!(rt.state.transcript.is_empty());
    }

    #[test]
    fn hidden_panel_rejects_input_even_if_macos_skips_blur() {
        let mut panel = Panel {
            focused: true,
            ..Default::default()
        };
        let mut tx = Tx::default();
        for key in [
            Key::Text("open Safari".into()),
            Key::Enter,
            Key::Text(" ".into()),
        ] {
            assert!(!panel.key(&event(key), &mut tx));
        }
        assert!(panel.draft.is_empty() && panel.task.is_none() && panel.recording.is_none());
    }

    fn active() -> (Runtime<Panel>, Receiver<Instant>, Sender<Update>) {
        let (recording, signal, tx) = Recording::synthetic();
        let panel = Panel {
            recording: Some(recording),
            phase: Phase::Starting,
            held: true,
            focused: true,
            visible: Arc::new(AtomicBool::new(true)),
            ..Default::default()
        };
        let mut rt = Runtime::new(panel, view, SIZE, Env::new(true, 2.));
        rt.on_key = Some(Panel::key);
        rt.poll = Some(Panel::poll);
        rt.frame(0.);
        (rt, signal, tx)
    }

    #[test]
    fn release_finalizes_once_and_escape_clears_text() {
        let (mut rt, signal, tx) = active();
        tx.send(Update::Listening).unwrap();
        tx.send(Update::Preview("first".into())).unwrap();
        rt.frame(0.032);
        assert!(matches!(rt.state.phase, Phase::Live(_)));
        assert_eq!(rt.state.transcript, "first");
        rt.key_up(event(Key::Text(" ".into())));
        rt.frame(0.001);
        assert!(signal.try_recv().is_ok());
        assert!(matches!(rt.state.phase, Phase::Finishing));
        tx.send(Update::Done(Ok("Open Safari".into()))).unwrap();
        rt.frame(0.001);
        assert_eq!(rt.state.transcript, "Open Safari");
        assert!(rt.state.task.is_none());
        assert!(matches!(rt.state.phase, Phase::Finalized));
        rt.frame(0.001);
        assert!(rt.state.task.is_some());
        let deadline = Instant::now() + Duration::from_secs(2);
        while rt.state.review.is_none() && Instant::now() < deadline {
            rt.state.poll_task(&mut Tx::default());
            std::thread::sleep(Duration::from_millis(1));
        }
        assert_eq!(rt.state.review.as_ref().unwrap().label, "Open Safari");
        assert!(rt.state.recording.is_none());
        assert_eq!(signal.try_recv(), Err(TryRecvError::Disconnected));
        rt.key(event(Key::Escape));
        rt.frame(0.128);
        assert!(rt.state.transcript.is_empty());
    }

    #[test]
    fn cancellation_queued_with_a_final_wins_before_routing() {
        for click in [false, true] {
            let (mut rt, signal, tx) = active();
            rt.key_up(event(Key::Text(" ".into())));
            rt.frame(0.032);
            assert!(signal.try_recv().is_ok());
            tx.send(Update::Done(Ok("Open Safari".into()))).unwrap();
            if click {
                rt.pointer_down(440., 190.);
                rt.pointer_up(440., 190.);
            } else {
                rt.key(event(Key::Escape));
            }
            rt.frame(0.001);
            rt.frame(0.001);
            assert!(rt.state.transcript.is_empty());
            assert!(matches!(rt.state.phase, Phase::Idle));
            assert!(rt.state.recording.is_none() && rt.state.task.is_none());
        }
    }

    #[test]
    fn cancel_during_drain_and_blur_discard_late_results() {
        for blur in [true, false] {
            let (mut rt, signal, tx) = active();
            rt.state.transcript = "temporary".into();
            if blur {
                rt.state.focus(false, &mut Tx::default());
                assert!(!rt.state.focused);
                rt.key(event(Key::Text(" ".into())));
            } else {
                rt.state.finish();
                assert!(signal.try_recv().is_ok());
                rt.key(event(Key::Escape));
            }
            rt.frame(0.032);
            assert!(rt.state.transcript.is_empty());
            assert!(matches!(rt.state.phase, Phase::Idle));
            assert!(tx.send(Update::Done(Ok("late".into()))).is_err());
            assert_eq!(signal.try_recv(), Err(TryRecvError::Disconnected));
        }
    }

    #[test]
    fn finish_click_stops_recording_and_failure_removes_preview() {
        let (mut rt, signal, tx) = active();
        rt.state.held = false;
        rt.pointer_down(440., 190.);
        rt.pointer_up(440., 190.);
        rt.frame(0.032);
        assert!(signal.try_recv().is_ok());
        tx.send(Update::Preview("discard".into())).unwrap();
        tx.send(Update::Done(Err("eaRS lost"))).unwrap();
        rt.frame(0.064);
        assert!(rt.state.transcript.is_empty());
        assert!(matches!(rt.state.phase, Phase::Error("eaRS lost")));
    }
}
