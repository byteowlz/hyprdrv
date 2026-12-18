//! Foreground command overlay. Only a deliberately finished eaRS final can become a goal.
use std::cell::Cell;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::TryRecvError;
use std::time::{Duration, Instant};

use rune::{
    App, AppSpec, Cx, DisplayTarget, El, Key, KeyEvent, KeyPolicy, OverlayHandle, OverlayInput,
    OverlayLevel, OverlayOptions, OverlayPlacement, OverlaySpec, RunOptions, TextEdit, Tx,
    WindowSpec, el, oklch,
};

use crate::driver::agent;
use crate::driver::{self, Review, Task};
use crate::model::{Rect, Services};
use crate::voice::{LIMIT, Recording, Update};

#[path = "bar.rs"]
mod bar;
#[path = "chrome.rs"]
mod chrome;
#[path = "icons.rs"]
mod icons;
#[cfg(test)]
#[path = "paint_tests.rs"]
mod paint_tests;
#[path = "settings.rs"]
mod settings;

const SIZE: (f32, f32) = (336., 44.);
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
    // A rendered callback only belongs to the task, draft or recording that
    // created it. A replacement must never receive the old view's control.
    session: u64,
    recording: Option<Recording>,
    #[cfg(test)]
    next_recording: Option<Recording>,
    phase: Phase,
    held: bool,
    released: bool,
    focused: bool,
    // Partial speech while recording. The exact user command while running.
    transcript: String,
    level: f32,
    services: Services,
    draft: TextEdit,
    task: Option<Task>,
    #[cfg(test)]
    submitted: Option<std::sync::mpsc::Sender<String>>,
    progress: String,
    review: Option<Review>,
    agent_mode: bool,
    agent_reply: Option<agent::Approval>,
    alternate: bool,
    executing: bool,
    answer: String,
    marker: Option<OverlayHandle<()>>,
    overlay: Option<OverlayHandle<Panel>>,
    settings: settings::Editor,
    saved: Option<Instant>,
    requested_height: Cell<f32>,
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
        if self.agent_mode {
            self.visible.store(false, Ordering::Release);
            if let Some(panel) = &self.overlay {
                panel.hide();
            }
        }
        let mut draft = TextEdit::new("");
        draft.focused = true;
        *self = Self {
            session: self.session.wrapping_add(1),
            draft,
            agent_mode: self.agent_mode,
            #[cfg(test)]
            submitted: self.submitted.clone(),
            requested_height: self.requested_height.clone(),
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
            || self.agent_mode
            || self.task.is_some()
            || self.recording.is_some()
            || self.settings.open
            || self.draft.text.trim().is_empty()
        {
            return;
        }
        let goal = std::mem::take(&mut self.draft.text);
        self.begin(goal, tx);
    }

    fn begin(&mut self, goal: String, tx: &mut Tx) {
        self.clear();
        if !self.accepts_input() || self.agent_mode {
            return;
        }
        self.transcript = goal.clone();
        // UI tests must never start a live desktop operation.
        #[cfg(test)]
        if let Some(submitted) = &self.submitted {
            let _ = submitted.send(goal);
            self.task = Some(Task::synthetic().0);
            self.executing = true;
            return;
        }
        match Task::start(goal, self.services, self.wake.clone()) {
            Ok(job) => {
                self.task = Some(job);
                self.executing = true;
                self.progress = "Understanding your request…".into();
                tx.wake_after(FRAME);
            }
            Err(e) => self.phase = Phase::Error(e),
        }
    }

    fn confirm(&mut self, id: u64, alternate: bool, tx: &mut Tx) {
        if !self.accepts_input()
            || self.review.as_ref().is_none_or(|r| r.id != id)
            || self.alternate != alternate
        {
            return;
        }
        if self.agent_mode {
            if let Some(reply) = self.agent_reply.take() {
                self.clear();
                let _ = reply.send((id, alternate));
            }
        } else if let Some(task) = &self.task {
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

    fn replace_with_draft(&mut self, text: String) {
        // Drop the worker and its review channel *before* accepting edits.
        // No app grants, results or model replies belong to the replacement.
        self.clear();
        self.draft = TextEdit::new(text);
        self.draft.focused = true;
    }

    fn start(&mut self, held: bool, tx: &mut Tx) {
        if !self.accepts_input()
            || self.agent_mode
            || self.recording.is_some()
            || self.settings.open
            || !self.draft.text.is_empty()
        {
            return;
        }
        #[cfg(test)]
        let synthetic = self.next_recording.take();
        // A new push-to-talk gesture cancels the previous goal immediately,
        // even if microphone setup or the replacement's final drain fails.
        self.clear();
        let open = || Recording::start(self.wake.clone());
        #[cfg(test)]
        let open = || {
            if self.submitted.is_some() {
                synthetic.ok_or("Missing synthetic recording")
            } else {
                open()
            }
        };
        match open() {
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
        if let Some(at) = self.saved {
            let left = Duration::from_secs(2).saturating_sub(at.elapsed());
            if left.is_zero() {
                self.saved = None;
                return true;
            }
            tx.wake_after(left);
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
            self.begin(goal, tx);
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
                    self.level = (rms.sqrt() * 2.8).min(1.);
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
            Key::Command('l') if !self.agent_mode && !tx.key_repeat() => self.pick_planner(tx),
            Key::Command(',') if !self.agent_mode && !tx.key_repeat() => self.configure(tx),
            Key::Command('q') => {
                self.clear();
                tx.quit();
            }
            Key::Escape if tx.key_repeat() => {}
            Key::Escape => {
                let dismiss = matches!(self.phase, Phase::Idle)
                    && self.task.is_none()
                    && self.draft.text.is_empty()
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
            _ if self.agent_mode || self.recording.is_some() => return true,
            _ if self.task.is_some() && tx.key_repeat() => return true,
            Key::Command('e') if self.task.is_some() => {
                let goal = std::mem::take(&mut self.transcript);
                self.replace_with_draft(goal);
            }
            Key::Text(s)
                if self.draft.text.is_empty() && s == " " && event.mods == Default::default() =>
            {
                if !tx.key_repeat() {
                    self.start(true, tx);
                }
            }
            Key::Text(s)
                if self.focused && !event.mods.ctrl && !event.mods.cmd && !event.mods.alt =>
            {
                if !s.chars().any(char::is_control) {
                    if self.draft.text.is_empty() {
                        if s.trim().is_empty() {
                            return true;
                        }
                        self.clear();
                    }
                    self.draft.insert(s);
                    self.draft.focused = true;
                }
            }
            _ if self.task.is_some() => return true,
            Key::Backspace => {
                self.draft.key(event, None);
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
        // AppKit may send an initial false before the nonactivating
        // panel becomes key. Only an actual loss cancels a Pi review.
        let was_focused = self.focused;
        self.focused = focused;
        if focused && !self.settings.open {
            self.draft.focused = true;
        }
        if !focused {
            self.highlight(None);
        }
        if focused && self.accepts_input() {
            self.highlight(self.review.as_ref().and_then(|r| r.point));
        }
        if !focused && (!self.agent_mode || was_focused) && !self.executing && !self.settings.open {
            tx.instant();
            self.clear();
        }
    }
}

fn view(s: &Panel, _: &mut Cx<Panel>) -> El {
    let size = s.size();
    // Request an AppKit resize only when the visible surface changes height.
    // Repeated resize calls would wake the overlay on every frame.
    if let Some(handle) = &s.overlay
        && s.requested_height.replace(size.1) != size.1
    {
        handle.resize(size);
    }
    if !s.accepts_input() && (s.task.is_none() || s.review.is_some()) && s.message().is_none() {
        // App activation can take keys away. A click to refocus is never a Run.
        return bar::resume(s.agent_mode);
    }
    if s.agent_mode && s.review.is_none() {
        return el();
    }
    if s.settings.open {
        return settings::view(&s.settings);
    }
    let bar = bar::view(s, size.1).on_key_up(Panel::release);
    if s.agent_mode || s.task.is_none() {
        return bar;
    }
    let session = s.session;
    bar.on_paste(move |p: &mut Panel, text, tx| {
        let text = text.trim();
        if p.session == session
            && p.accepts_input()
            && p.task.is_some()
            && !text.is_empty()
            && !text.chars().any(char::is_control)
        {
            tx.instant();
            p.replace_with_draft(text.into());
        }
    })
}

pub fn run(services: Services) -> Result<(), String> {
    let chord = "ctrl+alt+space"
        .parse::<rune::Shortcut>()
        .map_err(|e| e.to_string())?;
    launch(services, Mode::Talk(chord))
}

pub(crate) fn run_agent(services: Services) -> Result<(), String> {
    match agent::first()? {
        Some(request) => launch(services, Mode::Agent(request)),
        None => Ok(()),
    }
}

enum Mode {
    Talk(rune::Shortcut),
    Agent(agent::Request),
}

fn launch(services: Services, mode: Mode) -> Result<(), String> {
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
            let visible = Arc::new(AtomicBool::new(matches!(mode, Mode::Talk(_))));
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
                    agent_mode: matches!(mode, Mode::Agent(_)),
                    marker: Some(marker),
                    visible: visible.clone(),
                    ..Panel::default()
                },
            );
            let own = panel.clone();
            panel.update(move |p, _| p.overlay = Some(own));
            let handle = host.handle();
            // Pi only gets a hidden review surface. It never owns a shortcut,
            // voice session, command field or authority to click Run.
            let chord = match mode {
                Mode::Talk(chord) => chord,
                Mode::Agent(first) => {
                    let present: agent::Presenter = Arc::new(move |item| {
                        if let Some((mut review, reply)) = item {
                            review.label.insert_str(0, "Pi · ");
                            if let Some(other) = review.alternate.as_mut() {
                                other.insert_str(0, "Pi · ");
                            }
                            panel.update(move |p, tx| {
                                p.visible.store(true, Ordering::Release);
                                p.alternate = false;
                                p.highlight(review.point);
                                p.review = Some(review);
                                p.agent_reply = Some(reply);
                                tx.instant();
                            });
                            panel.show();
                            panel.request_keys();
                        } else {
                            panel.update(|p, _| {
                                if p.agent_reply.is_some() {
                                    p.clear();
                                }
                            });
                        }
                    });
                    host.handle()
                        .update(move |_, _| agent::start(first, services, present, handle));
                    return vec![WindowSpec::from_app("hyprdrv", host)];
                }
            };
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

    fn ready() -> Panel {
        let mut p = Panel {
            focused: true,
            submitted: Some(std::sync::mpsc::channel().0),
            visible: Arc::new(AtomicBool::new(true)),
            ..Default::default()
        };
        p.clear();
        p
    }

    fn runtime(panel: Panel) -> Runtime<Panel> {
        let size = panel.size();
        let mut rt = Runtime::new(panel, view, size, Env::new(true, 2.));
        rt.on_key = Some(Panel::key);
        rt.frame(0.);
        rt
    }

    #[test]
    fn editor_keeps_spaces_and_paste_until_the_user_submits() {
        let mut rt = runtime(ready());
        for key in ["open", " ", "safari"] {
            rt.key(event(Key::Text(key.into())));
            rt.frame(0.016);
        }
        assert_eq!(rt.state.draft.text, "open safari");
        assert!(rt.state.recording.is_none());
        assert_eq!(rt.state.size(), SIZE);
        rt.key(event(Key::Escape));
        rt.frame(0.016);
        assert!(rt.state.accepts_input());
        assert!(rt.state.draft.text.is_empty());
        rt.paste("open Safari");
        rt.frame(0.016);
        assert_eq!(rt.state.draft.text, "open Safari");
        assert!(rt.state.task.is_none());
        rt.key(event(Key::Enter));
        rt.frame(0.016);
        assert!(rt.state.task.is_some());
        rt.key(event(Key::Escape));
        rt.frame(0.016);
        assert!(rt.state.task.is_none());
    }

    #[test]
    fn pi_review_survives_initial_non_key_event_but_cancels_on_blur() {
        let (send, receive) = std::sync::mpsc::channel();
        let mut panel = Panel {
            focused: false,
            agent_mode: true,
            agent_reply: Some(send),
            review: Some(Review {
                id: 97,
                label: "Pi · Example".into(),
                alternate: None,
                point: None,
            }),
            ..ready()
        };
        let mut tx = Tx::default();
        panel.focus(false, &mut tx);
        panel.confirm(97, false, &mut tx);
        assert!(panel.review.is_some());
        assert_eq!(receive.try_recv(), Err(TryRecvError::Empty));
        panel.focus(true, &mut tx);
        panel.focus(false, &mut tx);
        assert_eq!(receive.try_recv(), Err(TryRecvError::Disconnected));
        assert!(panel.review.is_none());
    }

    #[test]
    fn pi_review_consumes_only_a_current_pointer_click_and_never_takes_commands() {
        for cancel in [true, false] {
            let (send, receive) = std::sync::mpsc::channel();
            let mut rt = runtime(Panel {
                agent_mode: true,
                agent_reply: Some(send),
                review: Some(Review {
                    id: 92,
                    label: "Pi · Example".into(),
                    alternate: Some("Pi · Other".into()),
                    point: None,
                }),
                ..ready()
            });
            for key in [
                Key::Text(" ".into()),
                Key::Command(','),
                Key::Command('l'),
                Key::Command('e'),
                Key::Text("abc".into()),
                Key::Enter,
                Key::Tab,
            ] {
                rt.key(event(key));
                rt.frame(0.016);
            }
            rt.paste("replacement");
            rt.frame(0.016);
            assert!(rt.state.draft.text.is_empty());
            assert!(rt.state.recording.is_none());
            assert!(!rt.state.settings.open);
            assert!(rt.state.alternate);
            rt.state.confirm(91, true, &mut Tx::default());
            rt.state.confirm(92, false, &mut Tx::default());
            assert_eq!(receive.try_recv(), Err(TryRecvError::Empty));
            if cancel {
                rt.key(event(Key::Escape));
            } else {
                let h = rt.state.size().1;
                rt.pointer_down(260., h / 2.);
                rt.pointer_up(260., h / 2.);
            }
            rt.frame(0.016);
            assert!(!rt.state.accepts_input());
            assert!(rt.state.review.is_none());
            if !cancel {
                assert_eq!(receive.try_recv(), Ok((92, true)));
            }
            assert_eq!(receive.try_recv(), Err(TryRecvError::Disconnected));
        }
    }

    #[test]
    fn review_only_the_displayed_source_can_be_confirmed() {
        let (task, approvals) = Task::synthetic();
        let mut rt = runtime(Panel {
            review: Some(Review {
                id: 76,
                label: "First".into(),
                alternate: Some("Other".into()),
                point: None,
            }),
            task: Some(task),
            ..ready()
        });
        let h = rt.state.size().1;
        assert!(h > SIZE.1);
        rt.key(event(Key::Tab));
        rt.frame(0.016);
        assert!(rt.state.alternate);
        rt.state.confirm(76, false, &mut Tx::default());
        rt.key(event(Key::Enter));
        rt.frame(0.016);
        assert_eq!(approvals.try_recv(), Err(TryRecvError::Empty));
        rt.pointer_down(260., h / 2.);
        rt.pointer_up(260., h / 2.);
        rt.frame(0.016);
        assert_eq!(approvals.try_recv(), Ok((76, true)));
        assert_eq!(rt.state.size(), SIZE);
        assert!(rt.state.review.is_none());
        rt.state.confirm(76, true, &mut Tx::default());
        assert_eq!(approvals.try_recv(), Err(TryRecvError::Empty));
    }

    #[test]
    fn long_proposals_and_results_expand_within_a_bounded_height() {
        let mut p = ready();
        assert_eq!(p.size(), (336., 44.));
        p.review = Some(Review {
            id: 1,
            label: "Open Safari".into(),
            alternate: None,
            point: None,
        });
        assert_eq!(p.size(), SIZE);
        let label = "Share visible controls in Example Browser with the configured model via EAVS?";
        p.review.as_mut().unwrap().label = label.into();
        assert!(p.size().1 > SIZE.1 && p.size().1 < 240.);
        p.review.as_mut().unwrap().label = "w".repeat(1024);
        assert_eq!(p.size().1, 240.);
        p.clear();
        p.answer = "Meeting title\n".repeat(256);
        assert_eq!(p.size().1, 300.);
        p.clear();
        assert_eq!(p.size(), SIZE);
    }

    #[test]
    fn submitted_goal_survives_app_activation_and_escape_stops_it() {
        let (send, receive) = std::sync::mpsc::channel();
        let mut panel = Panel {
            submitted: Some(send),
            ..ready()
        };
        let mut tx = Tx::default();
        for c in "open Safari".chars() {
            panel.key(&event(Key::Text(c.to_string())), &mut tx);
        }
        assert!(receive.try_recv().is_err());
        panel.key(&event(Key::Enter), &mut tx);
        assert_eq!(receive.try_recv().unwrap(), "open Safari");
        panel.focus(false, &mut tx);
        assert!(panel.task.is_some());
        panel.focus(true, &mut tx);
        panel.key(&event(Key::Escape), &mut tx);
        assert!(panel.task.is_none());
        assert!(receive.try_recv().is_err());
    }

    fn working() -> (Runtime<Panel>, Receiver<String>, Receiver<(u64, bool)>) {
        let (send, receive) = std::sync::mpsc::channel();
        let (task, approvals) = Task::synthetic();
        let rt = runtime(Panel {
            task: Some(task),
            submitted: Some(send),
            transcript: "Find the invoice".into(),
            progress: "Working".into(),
            executing: true,
            ..ready()
        });
        (rt, receive, approvals)
    }

    #[test]
    fn push_to_talk_interrupts_before_recording_and_waits_for_the_new_final() {
        let (mut rt, submitted, old) = working();
        let (recording, release, updates) = Recording::synthetic();
        rt.state.next_recording = Some(recording);
        for key in [
            Key::Text(" ".into()),
            Key::Text("x".into()),
            Key::Command('e'),
            Key::Enter,
        ] {
            rt.repeat_key(event(key));
        }
        rt.frame(0.016);
        assert!(rt.state.task.is_some() && rt.state.recording.is_none());
        assert_eq!(old.try_recv(), Err(TryRecvError::Empty));

        rt.key(event(Key::Text(" ".into())));
        rt.frame(0.016);
        assert_eq!(old.try_recv(), Err(TryRecvError::Disconnected));
        assert!(rt.state.task.is_none() && rt.state.held);
        assert!(rt.state.transcript.is_empty());
        rt.poll = Some(Panel::poll);
        updates.send(Update::Listening).unwrap();
        updates.send(Update::Preview("tentative".into())).unwrap();
        rt.repeat_key(event(Key::Text(" ".into())));
        rt.frame(0.016);
        assert_eq!(rt.state.transcript, "tentative");
        assert_eq!(release.try_recv(), Err(TryRecvError::Empty));
        rt.key_up(event(Key::Text(" ".into())));
        rt.frame(0.016);
        assert!(release.try_recv().is_ok());
        updates
            .send(Update::Done(Ok("Check tomorrow".into())))
            .unwrap();
        rt.frame(0.016);
        assert_eq!(submitted.try_recv(), Err(TryRecvError::Empty));
        rt.frame(0.016);
        assert_eq!(submitted.try_recv().as_deref(), Ok("Check tomorrow"));
        assert!(rt.state.task.is_some());
        assert_eq!(submitted.try_recv(), Err(TryRecvError::Empty));
    }

    #[test]
    fn stopping_a_replacement_never_resumes_or_submits_either_command() {
        for blur in [true, false] {
            let (mut rt, submitted, old) = working();
            let (recording, release, updates) = Recording::synthetic();
            rt.state.next_recording = Some(recording);
            rt.pointer_down(22., 22.);
            rt.pointer_up(22., 22.);
            rt.frame(0.016);
            assert_eq!(old.try_recv(), Err(TryRecvError::Disconnected));
            assert!(rt.state.recording.is_some() && !rt.state.held);
            rt.poll = Some(Panel::poll);
            rt.state.finish();
            assert!(release.try_recv().is_ok());
            updates
                .send(Update::Done(Ok("Should never run".into())))
                .unwrap();
            if blur {
                rt.state.focus(false, &mut Tx::default());
            } else {
                rt.key(event(Key::Escape));
            }
            rt.frame(0.016);
            rt.frame(0.016);
            assert!(rt.state.recording.is_none() && rt.state.task.is_none());
            assert!(rt.state.transcript.is_empty());
            assert_eq!(submitted.try_recv(), Err(TryRecvError::Empty));
        }
    }

    #[test]
    fn editing_preserves_only_the_original_command_and_invalidates_the_review() {
        let (mut rt, submitted, old) = working();
        rt.state.executing = false;
        rt.state.review = Some(Review {
            id: 33,
            label: "Click Send?".into(),
            point: None,
            alternate: None,
        });
        rt.frame(0.016);
        rt.key(event(Key::Command('e')));
        rt.frame(0.016);
        assert_eq!(old.try_recv(), Err(TryRecvError::Disconnected));
        assert!(rt.state.review.is_none() && rt.state.task.is_none());
        assert_eq!(rt.state.draft.text, "Find the invoice");
        rt.state.confirm(33, false, &mut Tx::default());
        rt.key(event(Key::Text(" from April".into())));
        rt.frame(0.016);
        assert_eq!(submitted.try_recv(), Err(TryRecvError::Empty));
        rt.key(event(Key::Enter));
        rt.frame(0.016);
        assert_eq!(
            submitted.try_recv().as_deref(),
            Ok("Find the invoice from April")
        );
        assert!(rt.state.task.is_some() && rt.state.review.is_none());
    }

    #[test]
    fn fresh_text_and_paste_start_an_independent_draft_until_return() {
        for paste in [false, true] {
            let (mut rt, submitted, old) = working();
            if paste {
                rt.paste("Open Calendar");
            } else {
                rt.key(event(Key::Text("O".into())));
                rt.frame(0.016);
                rt.key(event(Key::Text("pen Calendar".into())));
            }
            rt.frame(0.016);
            assert_eq!(old.try_recv(), Err(TryRecvError::Disconnected));
            assert_eq!(rt.state.draft.text, "Open Calendar");
            assert!(rt.state.transcript.is_empty() && rt.state.task.is_none());
            assert_eq!(submitted.try_recv(), Err(TryRecvError::Empty));
            rt.key(event(Key::Enter));
            rt.frame(0.016);
            assert_eq!(submitted.try_recv().as_deref(), Ok("Open Calendar"));
        }
    }

    #[test]
    fn an_old_pointer_press_cannot_interrupt_a_new_task() {
        for x in [22., 314.] {
            let (mut rt, submitted, old) = working();
            rt.pointer_down(x, 22.);
            rt.frame(0.016);
            rt.key(event(Key::Text("Replacement".into())));
            rt.frame(0.016);
            rt.key(event(Key::Enter));
            rt.frame(0.016);
            assert_eq!(old.try_recv(), Err(TryRecvError::Disconnected));
            assert_eq!(submitted.try_recv().as_deref(), Ok("Replacement"));
            rt.pointer_up(x, 22.);
            rt.frame(0.016);
            assert!(rt.state.task.is_some() && rt.state.recording.is_none());
            assert_eq!(rt.state.transcript, "Replacement");
        }
    }

    #[test]
    fn a_fresh_key_in_the_submission_frame_also_stops_the_old_task() {
        let (send, receive) = std::sync::mpsc::channel();
        let mut rt = runtime(Panel {
            submitted: Some(send),
            ..ready()
        });
        rt.paste("Find a message");
        rt.frame(0.016);
        rt.key(event(Key::Enter));
        rt.key(event(Key::Text("R".into())));
        rt.frame(0.016);
        assert_eq!(receive.try_recv().as_deref(), Ok("Find a message"));
        assert!(rt.state.task.is_none());
        assert_eq!(rt.state.draft.text, "R");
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
        assert!(panel.draft.text.is_empty() && panel.task.is_none() && panel.recording.is_none());
    }

    fn active() -> (Runtime<Panel>, Receiver<Instant>, Sender<Update>) {
        let (recording, signal, tx) = Recording::synthetic();
        let panel = Panel {
            recording: Some(recording),
            phase: Phase::Starting,
            held: true,
            focused: true,
            submitted: Some(std::sync::mpsc::channel().0),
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
        let (send, receive) = std::sync::mpsc::channel();
        rt.state.submitted = Some(send);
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
        assert_eq!(receive.try_recv().unwrap(), "Open Safari");
        assert!(receive.try_recv().is_err());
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
                rt.pointer_down(314., 22.);
                rt.pointer_up(314., 22.);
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
        rt.pointer_down(314., 22.);
        rt.pointer_up(314., 22.);
        rt.frame(0.032);
        assert!(signal.try_recv().is_ok());
        tx.send(Update::Preview("discard".into())).unwrap();
        tx.send(Update::Done(Err("eaRS lost"))).unwrap();
        rt.frame(0.064);
        assert!(rt.state.transcript.is_empty());
        assert!(matches!(rt.state.phase, Phase::Error("eaRS lost")));
    }
}
