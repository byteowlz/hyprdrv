//! Windowless macOS host. Each hotkey session owns its channel, window pin and
//! cancellation flag. The worker cannot present UI or carry state into a new session.
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, mpsc};
use std::thread;
use std::time::{Duration, Instant};

use rune::{
    App, AppHandle, AppSpec, Cx, DisplayTarget, El, Key, KeyEvent, KeyPolicy, OverlayHandle,
    OverlayInput, OverlayLevel, OverlayOptions, OverlayPlacement, OverlaySpec, RunOptions, Tx,
    WindowSpec, col,
};

use crate::macos::Window;
use crate::model::{Control, Problem, Rect, Search, Services, State};
use crate::view;

const MAX_AGE: Duration = Duration::from_millis(2200);
const IDLE: Duration = Duration::from_secs(30);
const REFRESH: Duration = Duration::from_millis(750);
const TICK: Duration = Duration::from_millis(50);

type Update = (Instant, Result<Vec<Control>, Problem>);
type Stop = Arc<AtomicBool>;

struct Panel {
    area: Rect,
    search: Search,
    session: Option<Session>,
}

struct Session {
    stop: Stop,
    updates: mpsc::Receiver<Update>,
    last_input: Instant,
    last_scan: Instant,
    had_keys: bool,
}

impl Session {
    fn new(stop: Stop, updates: mpsc::Receiver<Update>) -> Self {
        let now = Instant::now();
        Self {
            stop,
            updates,
            last_input: now,
            last_scan: now,
            had_keys: false,
        }
    }
    fn expired(&self, now: Instant) -> bool {
        self.stop.load(Ordering::Acquire)
            || now.duration_since(self.last_input) >= IDLE
            || (!self.had_keys && now.duration_since(self.last_input) >= Duration::from_secs(1))
            || now.duration_since(self.last_scan) >= MAX_AGE
    }
}
impl Drop for Session {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
    }
}

impl Panel {
    fn reset(&mut self) {
        self.session = None;
        self.search.fail(Problem::Cancelled);
    }
    fn dismiss(&mut self, tx: &mut Tx) {
        self.reset();
        tx.instant();
        tx.close_window();
    }
    fn view(&self, _: &mut Cx<Self>) -> El {
        let root = col().w_full().h_full().instant_changes();
        if self.session.is_none() {
            return root;
        }
        view::render(root, &self.search, self.area, false)
    }
    fn focus(&mut self, focused: bool, tx: &mut Tx) {
        if let Some(session) = &mut self.session {
            if focused {
                session.had_keys = true
            } else if session.had_keys {
                self.dismiss(tx)
            }
        }
    }
    fn key(&mut self, event: &KeyEvent, tx: &mut Tx) -> bool {
        let Some(session) = &mut self.session else {
            return false;
        };
        session.had_keys = true;
        session.last_input = Instant::now();
        tx.instant();
        if event.key == Key::Escape {
            self.dismiss(tx);
            return true;
        }
        if event.key == Key::Command('q') {
            self.reset();
            tx.quit();
            return true;
        }
        if matches!(self.search.state, State::Error(_)) {
            return true;
        }
        view::edit(&mut self.search, event)
    }
    fn poll(&mut self, _: f64, tx: &mut Tx) -> bool {
        let Some(session) = &mut self.session else {
            return false;
        };
        let now = Instant::now();
        if session.expired(now) {
            self.dismiss(tx);
            return true;
        }
        tx.wake_after(TICK);
        if matches!(self.search.state, State::Error(_)) {
            return false;
        }
        let (at, result) = match session.updates.try_recv() {
            Ok(update) => update,
            Err(mpsc::TryRecvError::Empty) => return false,
            Err(mpsc::TryRecvError::Disconnected) => {
                self.dismiss(tx);
                return true;
            }
        };
        tx.instant();
        if now.duration_since(at) >= MAX_AGE
            || matches!(result, Err(Problem::Changed | Problem::Cancelled))
        {
            self.dismiss(tx);
            return true;
        }
        session.last_scan = at;
        match result {
            Ok(items) => self.search.set_controls(on_screen(items, self.area)),
            Err(reason) => self.search.fail(reason),
        }
        true
    }
}

fn on_screen(items: Vec<Control>, screen: Rect) -> Vec<Control> {
    items
        .into_iter()
        .filter_map(|mut item| {
            if !screen.contains(item.frame.center()) {
                return None;
            }
            item.frame = item.frame.intersect(&screen)?.relative_to(screen);
            Some(item)
        })
        .collect()
}

// The single worker never sends an AX handle to the UI. A bounded mailbox
// prevents retention of old control names when the event loop stalls.
fn observe(window: Window, generation: u64, stop: &AtomicBool, out: mpsc::SyncSender<Update>) {
    let cancelled = || stop.load(Ordering::Acquire);
    while !cancelled() {
        let result = window.scan(generation, cancelled);
        let done = result.is_err() || result.as_ref().is_ok_and(Vec::is_empty);
        if cancelled() || out.try_send((Instant::now(), result)).is_err() || done {
            return;
        }
        let start = Instant::now();
        while start.elapsed() < REFRESH {
            thread::sleep(Duration::from_millis(125));
            if cancelled() {
                return;
            }
            if let Err(problem) = window.check() {
                let _ = out.try_send((Instant::now(), Err(problem)));
                return;
            }
        }
    }
}

struct Screen {
    area: Rect,
    panel: OverlayHandle<Panel>,
}

#[derive(Default)]
struct Host {
    screens: Vec<Screen>,
    generation: u64,
    active: Option<Stop>,
    worker: Option<thread::JoinHandle<()>>,
    services: Services,
}

fn display_for(frame: Rect, areas: impl Iterator<Item = Rect>) -> Option<usize> {
    areas
        .enumerate()
        .filter_map(|(i, a)| {
            let part = frame.intersect(&a)?;
            Some((i, part.w * part.h))
        })
        .max_by(|a, b| a.1.total_cmp(&b.1))
        .map(|(i, _)| i)
}

impl Host {
    fn toggle(&mut self, app: &AppHandle<Self>) {
        if let Some(stop) = self.active.take()
            && !stop.swap(true, Ordering::AcqRel)
        {
            for screen in &self.screens {
                screen.panel.update(|p, _| p.reset());
                screen.panel.hide();
            }
            return;
        }
        let stop = Arc::new(AtomicBool::new(false));
        self.active = Some(stop.clone());
        self.generation += 1;
        let generation = self.generation;
        let (out, updates) = mpsc::sync_channel(1);
        let pid = Window::front_pid();
        if self.worker.as_ref().is_some_and(|t| !t.is_finished()) || pid.is_err() {
            let _ = out.try_send((Instant::now(), Err(pid.err().unwrap_or(Problem::Busy))));
            self.present(0, Session::new(stop, updates));
            return;
        }
        let app = app.clone();
        let check = self.services.check_focus;
        let started = Instant::now();
        let worker = thread::Builder::new().name("guide".into()).spawn(move || {
            if stop.load(Ordering::Acquire) {
                return;
            }
            let opened = pid.and_then(|pid| Window::open(pid, check));
            let frame = opened.as_ref().ok().map(Window::frame);
            let session = Session::new(stop.clone(), updates);
            app.update(move |host, _| {
                if !session.stop.load(Ordering::Acquire)
                    && generation == host.generation
                    && started.elapsed() < MAX_AGE
                {
                    let i = frame
                        .and_then(|f| display_for(f, host.screens.iter().map(|s| s.area)))
                        .unwrap_or(0);
                    host.present(i, session);
                }
            });
            match opened {
                Ok(window) => observe(window, generation, &stop, out),
                Err(problem) => {
                    let _ = out.try_send((Instant::now(), Err(problem)));
                }
            }
        });
        match worker {
            Ok(handle) => self.worker = Some(handle),
            Err(_) => {
                self.active = None;
                eprintln!("hyprdrv: could not start the window reader");
            }
        }
    }
    fn present(&self, i: usize, session: Session) {
        let Some(screen) = self.screens.get(i) else {
            return;
        };
        let rank = self.services.rank;
        screen.panel.update(move |panel, tx| {
            panel.search = Search::new(rank);
            panel.session = Some(session);
            tx.instant();
            tx.wake_after(TICK);
        });
        screen.panel.show();
        screen.panel.request_keys();
    }
}

pub fn run(services: Services, hotkey: &str, check: bool) -> Result<(), String> {
    let chord = hotkey
        .parse::<rune::Shortcut>()
        .map_err(|e| e.to_string())?;
    let access = if check && macos_accessibility_client::accessibility::application_is_trusted() {
        "granted"
    } else {
        "not granted"
    };
    let (sender, ready) = mpsc::channel();
    rune::tooling::try_run_windows_with_args(
        RunOptions { accessory: true },
        Vec::new(),
        move |displays| {
            let mut app = App::new(AppSpec::new("hyprdrv", (1., 1.), Host::default, |_, _| {
                col()
            }))
            .windowless();
            let mut screens = Vec::new();
            for d in displays {
                let [x, y, w, h] = d.native_bounds();
                let area = Rect::new(x, y, w, h);
                let options = OverlayOptions {
                    display: d
                        .id
                        .clone()
                        .map_or(DisplayTarget::Primary, DisplayTarget::Id),
                    placement: Some(OverlayPlacement::FullScreen),
                    input: OverlayInput::None,
                    keys: KeyPolicy::OnDemand,
                    level: OverlayLevel::AboveStatus,
                    exclude_from_capture: true,
                    prewarm: true,
                    ..Default::default()
                };
                let panel = app.overlay(
                    OverlaySpec::new("hyprdrv guide", (w as f32, h as f32), Panel::view)
                        .options(options)
                        .on_key(Panel::key)
                        .on_focus(Panel::focus)
                        .poll(Panel::poll),
                    Panel {
                        area,
                        search: Search::new(services.rank),
                        session: None,
                    },
                );
                screens.push(Screen { area, panel });
            }
            let handle = app.handle();
            app.handle().update(move |host, tx| {
                host.services = services;
                host.screens = screens;
                let name = chord.to_string();
                let ctl = handle.clone();
                let result = if host.screens.is_empty() {
                    Err("no connected display".to_string())
                } else {
                    handle
                        .register_shortcut(chord, move |host, _| {
                            if !check {
                                host.toggle(&ctl)
                            }
                        })
                        .map(|_| ())
                        .map_err(|e| format!("{name}: {e}"))
                };
                if result.is_ok() {
                    if check {
                        eprintln!(
                            "hyprdrv: registered {name}. Accessibility {access}. No window read."
                        )
                    } else {
                        eprintln!(
                            "hyprdrv: {name} opens the guide. Esc closes it. Ctrl-C here quits."
                        )
                    }
                }
                if result.is_err() || check {
                    tx.quit();
                }
                let _ = sender.send(result);
            });
            vec![WindowSpec::from_app("guide-host", app)]
        },
    )?;
    ready
        .try_recv()
        .map_err(|_| "guide ended before shortcut registration")?
}

#[cfg(test)]
mod tests {
    use super::*;
    fn panel() -> (Panel, mpsc::SyncSender<Update>, Stop) {
        let stop = Arc::new(AtomicBool::new(false));
        let (sender, rx) = mpsc::sync_channel(1);
        let mut panel = Panel {
            area: Rect::new(0., 0., 840., 464.),
            search: Search::new(Services::default().rank),
            session: Some(Session::new(stop.clone(), rx)),
        };
        panel.search.type_text("export");
        panel.focus(true, &mut Tx::default());
        (panel, sender, stop)
    }
    #[test]
    fn typing_while_loading_then_blur_drops_the_query_and_targets() {
        let (mut panel, sender, stop) = panel();
        let mut tx = Tx::default();
        sender
            .send((Instant::now(), Ok(crate::fixture::controls())))
            .unwrap();
        assert!(panel.poll(0., &mut tx));
        assert_eq!(panel.search.status(), "1 match");
        panel.focus(false, &mut tx);
        assert!(stop.load(Ordering::Acquire));
        assert!(panel.search.query.is_empty());
        assert_eq!(panel.search.targets().count(), 0);
    }
    #[test]
    fn a_late_frame_or_lost_window_closes_the_panel() {
        for update in [
            (Instant::now() - MAX_AGE, Ok(crate::fixture::controls())),
            (Instant::now(), Err(Problem::Changed)),
        ] {
            let (mut panel, sender, stop) = panel();
            sender.send(update).unwrap();
            assert!(panel.poll(0., &mut Tx::default()));
            assert!(stop.load(Ordering::Acquire));
            assert!(panel.session.is_none());
            assert_eq!(panel.search.targets().count(), 0);
        }
    }
    #[test]
    fn permission_failure_clears_input_and_escape_cancels() {
        let (mut panel, sender, stop) = panel();
        let mut tx = Tx::default();
        sender
            .send((Instant::now(), Err(Problem::Permission)))
            .unwrap();
        assert!(panel.poll(0., &mut tx));
        assert!(panel.search.query.is_empty());
        assert_eq!(panel.search.state, State::Error(Problem::Permission));
        panel.key(
            &KeyEvent {
                key: Key::Escape,
                mods: Default::default(),
            },
            &mut tx,
        );
        assert!(stop.load(Ordering::Acquire));
    }
    #[test]
    fn cancelled_session_drops_pending_results() {
        let stop = Arc::new(AtomicBool::new(false));
        let (tx, rx) = mpsc::sync_channel(1);
        let s = Session::new(stop.clone(), rx);
        tx.try_send((Instant::now(), Ok(crate::fixture::controls())))
            .unwrap();
        drop(s);
        assert!(stop.load(Ordering::Acquire));
        assert!(tx.try_send((Instant::now(), Ok(vec![]))).is_err());
    }
    #[test]
    fn expires_without_keys_fresh_scans_or_input() {
        let stop = Arc::new(AtomicBool::new(false));
        let (_tx, rx) = mpsc::sync_channel(1);
        let mut s = Session::new(stop, rx);
        assert!(s.expired(s.last_input + Duration::from_secs(1)));
        s.had_keys = true;
        assert!(!s.expired(s.last_input + Duration::from_secs(1)));
        assert!(s.expired(s.last_scan + MAX_AGE));
        s.last_scan += IDLE;
        assert!(s.expired(s.last_scan));
    }
    #[test]
    fn window_crossing_displays_uses_larger_visible_part() {
        let left = Rect::new(-1000., 0., 1000., 600.);
        let right = Rect::new(0., 0., 1200., 900.);
        assert_eq!(
            display_for(Rect::new(-30., 120., 160., 80.), [left, right].into_iter()),
            Some(1)
        );
        let mut controls = crate::fixture::controls();
        controls[0].frame = Rect::new(-100., 80., 30., 20.);
        let projected = on_screen(controls, left);
        assert_eq!(projected.len(), 1);
        assert_eq!(projected[0].frame.x, 900.);
    }
}
