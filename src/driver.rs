//! One goal per worker. Handles, model inputs and authorization channels never
//! carry over to another goal. Neither the model nor a timer can confirm a step.
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Mutex, MutexGuard, TryLockError};
use std::thread;
use std::time::{Duration, Instant};

use objc2_app_kit::NSWorkspace;

use crate::cua::{Driver, Frame, Window};
use crate::fast::Choice;
use crate::gateway::Gateway;
use crate::goal::{Plan, feedback};
use crate::model::{Control, Rect, Services};
use crate::navigation::Target;
use crate::schedule::Source;
use crate::timing::Timing;
use crate::{commands, decide, goal, schedule};

#[path = "agent.rs"]
pub(crate) mod agent;
#[path = "bench_start.rs"]
pub(crate) mod bench_start;
#[path = "jobs.rs"]
pub(crate) mod jobs;

type Result<T> = std::result::Result<T, &'static str>;
const CANCEL: &str = "Stopped.";
const EXPIRED: &str = "The action expired. Ask again.";
const NO_MATCH: &str = "I couldn’t match that request to an available action.";

static NEXT: AtomicU64 = AtomicU64::new(1);
// A replacement can start being composed while the old worker is retiring.
// Never deliver two goals' native input at once, even during a slow AX call.
static DESKTOP: Mutex<()> = Mutex::new(());

pub struct Review {
    pub id: u64,
    pub label: String,
    pub alternate: Option<String>,
    pub point: Option<Rect>,
}

pub enum Update {
    Working(String),
    Review(Review),
    Answer(Result<String>, Option<Rect>),
}

pub struct Task {
    cancelled: Arc<AtomicBool>,
    pub events: Receiver<Update>,
    approvals: Sender<(u64, bool)>,
}

enum Output {
    Talk {
        wake: Option<rune::Waker>,
        events: Sender<Update>,
        approvals: Receiver<(u64, bool)>,
    },
    Pi(agent::Presenter),
}

struct Worker {
    cancelled: Arc<AtomicBool>,
    output: Output,
}

impl Drop for Task {
    fn drop(&mut self) {
        self.cancelled.store(true, Ordering::Release);
    }
}

impl Task {
    fn pair(wake: Option<rune::Waker>) -> (Self, Worker) {
        let cancelled = Arc::new(AtomicBool::new(false));
        let (events, rx) = mpsc::channel();
        let (approvals, arx) = mpsc::channel();
        (
            Self {
                cancelled: cancelled.clone(),
                events: rx,
                approvals,
            },
            Worker {
                cancelled,
                output: Output::Talk {
                    wake,
                    events,
                    approvals: arx,
                },
            },
        )
    }

    #[cfg(test)]
    pub(crate) fn synthetic() -> (Self, Receiver<(u64, bool)>) {
        // Capture approval events without starting a worker or touching an app.
        let (task, worker) = Self::pair(None);
        let Output::Talk { approvals, .. } = worker.output else {
            unreachable!()
        };
        (task, approvals)
    }

    pub fn start(goal: String, services: Services, wake: Option<rune::Waker>) -> Result<Self> {
        let (task, worker) = Self::pair(wake);
        thread::Builder::new()
            .name("hyprdrv goal".into())
            .spawn(move || {
                let mut point = None;
                let result = worker.run(&goal, services, &mut point);
                let _ = worker.send(Update::Answer(result, point));
            })
            .map_err(|_| "Could not start planner.")?;
        Ok(task)
    }

    pub fn confirm(&self, id: u64, alternate: bool) {
        let _ = self.approvals.send((id, alternate));
    }
}

fn foreground() -> Option<String> {
    NSWorkspace::sharedWorkspace()
        .frontmostApplication()?
        .bundleIdentifier()
        .map(|s| s.to_string())
}

// Exclude open-ended and compound tasks from the optional single-action
// classifier. In particular, "find/read/check" must reach the desktop planner.
fn shortcut_candidate(goal: &str) -> bool {
    let lower = goal.to_lowercase();
    let mut words = lower.split_whitespace();
    words.clone().count() <= 7
        && words.any(|w| {
            matches!(
                w,
                "open"
                    | "launch"
                    | "switch"
                    | "bring"
                    | "scroll"
                    | "zoom"
                    | "öffne"
                    | "starte"
                    | "wechsle"
                    | "scrolle"
            )
        })
}

struct Desktop<'a> {
    worker: &'a Worker,
    desktop: Driver,
    gateway: Gateway,
}

impl goal::Host for Desktop<'_> {
    fn status(&self, label: &str) -> Result<()> {
        self.worker.status(label)
    }
    fn alive(&self) -> Result<()> {
        self.worker.alive()
    }
    fn review(&self, label: String) -> Result<()> {
        self.worker.review(label, None, None).map(|_| ())
    }
    fn plan(
        &self,
        goal: &str,
        observations: &[String],
        current: Option<&mut Frame>,
        outcome: Option<feedback::Evidence>,
    ) -> Result<Plan> {
        self.alive()?;
        let turn = jobs::Turn::start(
            &self.gateway,
            &self.worker.cancelled,
            goal,
            observations,
            current.as_ref().and_then(|frame| frame.image.clone()),
            outcome,
        )?;
        turn.finish(|planner| self.desktop.await_reply(current, planner, || self.alive()))
    }

    fn receive(
        &self,
        current: &mut Frame,
        feed: &goal::Feed,
    ) -> Result<crate::planner::sequence::Record> {
        self.desktop
            .await_reply(Some(current), &feed.records, || self.alive())?
            .ok_or(crate::cua::STALE)?
    }

    fn controls_only(&self) -> bool {
        self.gateway.controls_only()
    }

    fn control_gate(&self) -> bool {
        self.gateway.control_gate()
    }

    fn choose_control(
        &self,
        current: &mut Frame,
        target: &str,
        controls: goal::route::Controls,
    ) -> Result<Option<usize>> {
        if self.gateway.control_model().is_none() && !self.control_gate() {
            return Ok(None);
        }
        let api = self.gateway.clone();
        let target = target.to_owned();
        let app = current.window.app.clone();
        let cancelled = self.worker.cancelled.clone();
        let rx = jobs::DECISIONS.spawn(&self.worker.cancelled, move || {
            api.select_control(&app, &target, &controls, || {
                cancelled.load(Ordering::Acquire)
            })
        })?;
        // A failed read is a hard stop, not an invitation to reuse old data.
        Ok(self
            .desktop
            .await_reply(Some(current), &rx, || self.alive())?
            .flatten())
    }
    fn end_visual(&self) {
        self.desktop.end_visual();
    }
    fn wait_for_change(&self, millis: u64, visual: Option<&Window>) {
        if !self.desktop.wait_for_change(millis, visual) {
            self.wait(millis);
        }
    }
    fn rerank(&self) -> bool {
        crate::retrieval::enabled()
    }
    fn windows(&self) -> Result<Vec<Window>> {
        self.desktop.windows()
    }
    fn observe(&self, window: &Window, vision: bool) -> Result<Frame> {
        self.desktop.observe(window, vision)
    }
    fn input(
        &self,
        frame: &Frame,
        action: &goal::Action,
        preflight: impl FnOnce() -> Result<()>,
    ) -> Result<()> {
        self.desktop.act(frame, action, preflight)
    }
    fn launch(&self, name: &str) -> Result<String> {
        // The parser accepts an application name only. Never invoke a shell,
        // pass user documents, URLs or options, or resolve arbitrary paths.
        if name.eq_ignore_ascii_case("hyprdrv") {
            return Err("Cannot operate the assistant itself.");
        }
        self.alive()?;
        let ok = Command::new("/usr/bin/open")
            .args(["-a", name])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .map_err(|_| "Could not request an app launch.")?
            .success();
        if !ok {
            return Err("Couldn’t open that application. Check the installed app name.");
        }
        let until = Instant::now() + Duration::from_secs(4);
        while Instant::now() < until {
            self.alive()?;
            if NSWorkspace::sharedWorkspace()
                .frontmostApplication()
                .and_then(|app| app.localizedName())
                .is_some_and(|s| s.to_string().eq_ignore_ascii_case(name))
            {
                return Ok(format!("{name} is in front."));
            }
            thread::sleep(Duration::from_millis(75));
        }
        Err("Launch requested. Couldn’t verify the active app.")
    }
    fn shortcut(&self, action: commands::Action) -> Result<String> {
        self.worker.shortcut(action, None)
    }
}

impl Worker {
    fn send(&self, update: Update) -> Result<()> {
        if let Output::Talk { events, wake, .. } = &self.output {
            events.send(update).map_err(|_| CANCEL)?;
            if let Some(wake) = wake {
                wake();
            }
        }
        Ok(())
    }

    fn alive(&self) -> Result<()> {
        if self.cancelled.load(Ordering::Acquire) {
            Err(CANCEL)
        } else {
            Ok(())
        }
    }

    fn status(&self, label: impl Into<String>) -> Result<()> {
        self.alive()?;
        self.send(Update::Working(label.into()))
    }

    fn review(
        &self,
        label: String,
        alternate: Option<String>,
        point: Option<Rect>,
    ) -> Result<bool> {
        self.alive()?;
        let id = NEXT.fetch_add(1, Ordering::Relaxed);
        let dual = alternate.is_some();
        let mut review_time = Timing::new();
        let start = Instant::now();
        let review = Review {
            id,
            label,
            alternate,
            point,
        };
        let limit = Duration::from_secs(30);
        let response = match &self.output {
            Output::Talk { approvals, .. } => {
                self.send(Update::Review(review))?;
                approvals.recv_timeout(limit)
            }
            Output::Pi(present) => {
                let (send, receive) = mpsc::channel();
                present(Some((review, send)));
                let response = receive.recv_timeout(limit);
                present(None);
                response
            }
        };
        let (approved, other) = response.map_err(|e| match e {
            mpsc::RecvTimeoutError::Disconnected => CANCEL,
            mpsc::RecvTimeoutError::Timeout => EXPIRED,
        })?;
        self.alive()?;
        if approved != id || start.elapsed() >= limit || (other && !dual) {
            return Err(EXPIRED);
        }
        review_time.mark("human_review");
        self.status("Continuing…")?;
        Ok(other)
    }

    fn exclusive(&self) -> Result<MutexGuard<'static, ()>> {
        loop {
            self.alive()?;
            match DESKTOP.try_lock() {
                Ok(guard) => {
                    self.alive()?;
                    return Ok(guard);
                }
                Err(TryLockError::WouldBlock) => thread::sleep(Duration::from_millis(8)),
                Err(TryLockError::Poisoned(_)) => return Err("Restart hyprdrv before continuing."),
            }
        }
    }

    fn route(&self, api: &Gateway, goal: &str) -> Result<Choice> {
        let api = api.clone();
        let text = goal.to_owned();
        let rx = jobs::DECISIONS.spawn(&self.cancelled, move || api.decide(&text))?;
        loop {
            self.alive()?;
            match rx.recv_timeout(Duration::from_millis(24)) {
                Ok(proposal) => return Ok(proposal.unwrap_or(Choice::Plan)),
                Err(mpsc::RecvTimeoutError::Disconnected) => return Err(CANCEL),
                Err(mpsc::RecvTimeoutError::Timeout) => continue,
            }
        }
    }

    fn run(&self, goal: &str, services: Services, point: &mut Option<Rect>) -> Result<String> {
        let _exclusive = self.exclusive()?;
        let goal = goal.trim();
        self.alive()?;
        if goal.is_empty() || goal.len() > 512 || !goal::plain(goal) {
            return Err(NO_MATCH);
        }
        let mut timing = Timing::new();
        // A bare "find" can require a multi-app search. Reserve only an
        // explicit control highlight for the local guide.
        if let Some(q) = goal
            .strip_prefix("highlight ")
            .or_else(|| goal.strip_prefix("Highlight "))
        {
            let target = Target::pin(services.check_focus)?.with_cancel(self.cancelled.clone());
            let controls = target.snapshot()?;
            let c = (services.rank)(&controls, q)
                .first()
                .and_then(|i| controls.get(*i))
                .ok_or("No visible control matched.")?;
            target.verify()?;
            *point = c.frame.intersect(&target.frame());
            return Ok(format!("Found “{}” in {}.", c.name, target.app_name()));
        }
        let mut shortcut = commands::resolve(goal);
        timing.mark("grammar");
        let gateway = if shortcut.is_none() {
            Gateway::load()?
        } else {
            None
        };
        let routing = shortcut.is_none() && commands::eligible(goal) && shortcut_candidate(goal);
        // Bind the window before a decision can block. Offline ballots offer
        // every movement. A failed pin matters only if a movement wins.
        let may_move = shortcut.is_some_and(|a| a.movement().is_some())
            || (routing && (gateway.is_none() || crate::fast::offers_movement(goal)));
        let anchor = may_move.then(|| Target::pin(services.check_focus));
        if routing {
            self.status("Routing…")?;
            if let Some(api) = &gateway {
                match self.route(api, goal)? {
                    Choice::Plan => {}
                    Choice::Refuse => return Err(NO_MATCH),
                    Choice::Act(a) => shortcut = Some(a),
                }
            } else {
                shortcut = decide::propose(goal, || self.alive().is_err())?;
            }
            timing.mark("decision");
        }
        self.alive()?;
        let mut initial = None;
        if let Some(action) = shortcut {
            if action.is_schedule() {
                let first = *schedule::sources()
                    .first()
                    .ok_or("No calendar available.")?;
                self.status("Checking today’s schedule…")?;
                let agenda = first.check(&|| self.alive().is_err())?;
                if agenda.read {
                    return Ok(agenda.text);
                }
                // A browser-only calendar is an observation task, not a result.
                initial = Some(agenda.text);
            } else {
                return self.shortcut(action, anchor);
            }
        }
        let gateway = match gateway {
            Some(api) => api,
            None => match Gateway::load()? {
                Some(api) => api,
                None if initial.is_none() && goal::route::quick_target(goal).is_some() => {
                    Gateway::local_controls()?
                        .ok_or("Choose a planner in Settings for desktop goals.")?
                }
                None => {
                    return initial.ok_or("Choose a planner in Settings for desktop goals.");
                }
            },
        };
        let talk = matches!(&self.output, Output::Talk { .. });
        if talk && gateway.controls_only() {
            self.review(format!("Run local navigation? Share the target, app name and navigation labels with local models. Allow one verified click.\n\n{goal}"),None,None)?;
        } else if talk {
            let extra = if crate::retrieval::enabled() {
                " and local vqtrs"
            } else {
                ""
            };
            let prefix = if initial.is_some() {
                "Calendar opened. "
            } else {
                ""
            };
            let controls = gateway
                .control_model()
                .map(|m| format!(" Share the goal, titles and navigation labels with {m}."))
                .unwrap_or_default();
            let gate = if gateway.control_gate() {
                " Local Kinglet can choose navigation controls."
            } else {
                ""
            };
            self.review(format!(
                "{prefix}Run automatically? Share app names and window text with {} via {}{extra}.{controls}{gate} Allow navigation, clicks and typing.\n\n{goal}",
                gateway.model(),gateway.destination()
            ),None,None)?;
        }
        self.status("Connecting to the desktop…")?;
        // The native prompt is only appropriate after an explicit goal
        // approval. Discovery and check-desktop are entirely non-interactive.
        if !macos_accessibility_client::accessibility::application_is_trusted_with_prompt() {
            return Err("Allow hyprdrv under Privacy & Security → Accessibility, then reopen it.");
        }
        let desktop = Driver::new(self.cancelled.clone())?;
        let host = Desktop {
            worker: self,
            desktop,
            gateway,
        };
        goal::execute(&host, goal, initial)
    }

    fn shortcut(&self, action: commands::Action, anchor: Option<Result<Target>>) -> Result<String> {
        self.status(action.label)?;
        if action.is_schedule() {
            let source = *schedule::sources()
                .first()
                .ok_or("No calendar available.")?;
            return Ok(source.check(&|| self.alive().is_err())?.text);
        }
        if let Some(movement) = action.movement() {
            let target = anchor
                .ok_or("Navigation requires a pinned window.")??
                .with_cancel(self.cancelled.clone());
            target.verify()?;
            target.available(movement)?;
            let before = target.snapshot()?;
            self.alive()?;
            target.perform(movement)?;
            self.verify_change(&target, &before)
        } else {
            self.launch_fixed(action)
        }
    }

    fn press(
        &self,
        target: &Target,
        controls: &[Control],
        c: &Control,
        until: Option<Instant>,
    ) -> Result<String> {
        target.prepare_button(c)?;
        self.review(
            format!("Press “{}” in {}", c.name, target.app_name()),
            None,
            Some(c.frame),
        )?;
        self.alive()?;
        target.press_button(until)?;
        self.verify_change(target, controls)
    }

    fn navigate(
        &self,
        target: &Target,
        movement: crate::navigation::Move,
        label: &str,
    ) -> Result<String> {
        target.available(movement)?;
        let before = target.snapshot()?;
        self.review(format!("{label} in {}", target.app_name()), None, None)?;
        self.alive()?;
        target.perform(movement)?;
        self.verify_change(target, &before)
    }

    fn open(&self, a: commands::Action) -> Result<String> {
        self.review(a.label.into(), None, None)?;
        self.launch_fixed(a)
    }

    fn launch_fixed(&self, a: commands::Action) -> Result<String> {
        self.alive()?;
        a.run()?;
        if let Some(bundle) = a.bundle() {
            let until = Instant::now() + Duration::from_secs(3);
            while foreground().as_deref() != Some(bundle) {
                self.alive()?;
                if Instant::now() >= until {
                    return Err("Launch requested. Couldn’t verify the active app.");
                }
                thread::sleep(Duration::from_millis(75));
            }
            Ok(format!("{} · Verified in front.", a.label))
        } else {
            Ok(format!("{} · Sent to macOS. Contents unverified.", a.label))
        }
    }

    fn verify_change(&self, target: &Target, before: &[Control]) -> Result<String> {
        let start = Instant::now();
        for ms in [20, 75, 200, 525] {
            self.alive()?;
            let wait = Duration::from_millis(ms).saturating_sub(start.elapsed());
            if wait.is_zero() && ms != 20 {
                continue;
            }
            thread::sleep(wait);
            if target
                .snapshot()
                .map_err(|_| "Action sent. Could not verify the original window.")?
                != before
            {
                return Ok("The app accepted the action and its visible controls changed.".into());
            }
        }
        Err("Action sent. No visible change confirmed, so I stopped.")
    }

    fn agenda(&self) -> Result<schedule::Agenda> {
        let sources = schedule::sources();
        let first = *sources.first().ok_or("No calendar available.")?;
        let other = sources.get(1).copied();
        let describe = |source: Source| match self.output {
            Output::Pi(_) => format!("Share today’s events with Pi. {}", source.label()),
            Output::Talk { .. } => source.label().to_owned(),
        };
        let alternate = self.review(describe(first), other.map(describe), None)?;
        let source: Source = if alternate {
            other.ok_or(EXPIRED)?
        } else {
            first
        };
        self.status("Checking today’s schedule…")?;
        source.check(&|| self.alive().is_err())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn obsolete_goals_cannot_dispatch_after_waiting_for_the_previous_worker() {
        let (task, first) = Task::pair(None);
        let lock = first.exclusive().unwrap();
        let (superseded, next) = Task::pair(None);
        let worker = thread::spawn(move || next.exclusive().map(|_| ()));
        drop(superseded);
        drop(lock);
        assert_eq!(worker.join().unwrap(), Err(CANCEL));
        drop(task);
    }

    #[test]
    fn movement_must_have_a_target_from_before_inference() {
        assert!(crate::fast::offers_movement("scroll down a little"));
        assert!(!crate::fast::offers_movement("bring up mail"));
        let (_task, worker) = Task::pair(None);
        let action = commands::resolve("Scroll down").unwrap();
        assert_eq!(
            worker.shortcut(action, None),
            Err("Navigation requires a pinned window.")
        );
        assert_eq!(
            worker.shortcut(action, Some(Err("changed"))),
            Err("changed")
        );
    }

    #[test]
    fn search_and_compound_goals_reach_the_planner() {
        for goal in [
            "Find yesterday’s invoice in Mail",
            "Read my newest email",
            "Open Safari and find the renewal date",
            "Check my calendar tomorrow",
        ] {
            assert!(commands::resolve(goal).is_none());
            assert!(!(commands::eligible(goal) && shortcut_candidate(goal)));
        }
        assert!(shortcut_candidate("Bring up my inbox"));
    }

    #[test]
    fn only_a_current_review_can_authorize_the_named_choice() {
        for correct in [true, false] {
            let (task, worker) = Task::pair(None);
            let join = thread::spawn(move || {
                worker.review("action".into(), Some("alternative".into()), None)
            });
            let Update::Review(item) = task.events.recv().unwrap() else {
                panic!()
            };
            task.confirm(if correct { item.id } else { item.id + 1 }, true);
            let r = join.join().unwrap();
            assert_eq!(r, if correct { Ok(true) } else { Err(EXPIRED) });
        }
    }

    #[test]
    fn cancellation_closes_the_outstanding_review() {
        let (task, worker) = Task::pair(None);
        let join = thread::spawn(move || worker.review("action".into(), None, None));
        let _ = task.events.recv().unwrap();
        drop(task);
        assert!(join.join().unwrap().is_err());
    }
}
