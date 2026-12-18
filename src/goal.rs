//! A goal owns all of its observations, app grants and progress. One proposal
//! consumes one frame. A receipt is evidence for the next turn, never a macro.
use std::collections::VecDeque;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::Receiver;
use std::time::{Duration, Instant};

use serde::Deserialize;
use serde_json::json;

use crate::commands;
use crate::cua::{Frame, Window};
use crate::planner::Step;
use crate::planner::sequence::{Command, Record};
use crate::retrieval;
use crate::timing::Timing;

#[path = "feedback.rs"]
pub(crate) mod feedback;
#[path = "policy.rs"]
mod policy;
#[path = "route.rs"]
pub(crate) mod route;
pub(crate) use policy::plain;
#[cfg(test)]
#[path = "goal_tests.rs"]
mod tests;

type Result<T> = std::result::Result<T, &'static str>;
const MAX_TURNS: usize = 32;
const MAX_TIME: Duration = Duration::from_secs(300);
const NO_FRAME: &str = "The planner needs a fresh window observation first.";
const NO_PROGRESS: &str = "No progress confirmed. Stopped to avoid repeating the action.";
const EXPIRED: &str = "The goal reached its five-minute limit.";

#[derive(Debug, Clone, Deserialize, PartialEq, Eq)]
#[serde(tag = "kind", rename_all = "lowercase", deny_unknown_fields)]
pub(crate) enum Action {
    Click {
        index: usize,
    },
    Type {
        text: String,
    },
    Key {
        key: String,
        modifiers: Vec<String>,
    },
    Scroll {
        direction: String,
        amount: u32,
    },
    Pixel {
        x: u32,
        y: u32,
    },
    Drag {
        from_x: u32,
        from_y: u32,
        to_x: u32,
        to_y: u32,
    },
}

/// A response is usable only for the exact evidence the planner saw.
pub(crate) enum Plan {
    Changed,
    Ready(Step, Option<feedback::Hint>),
    Sequence(Command, Option<feedback::Hint>, Option<Feed>),
}

// One consumer on the desktop worker. A failed tail also revokes earlier
// records that are still queued or waiting on a fresh window check.
pub(crate) struct Feed {
    pub records: Receiver<Result<Record>>,
    pub failed: Arc<AtomicBool>,
}

const INTERRUPTED: &str = "The planner stream stopped. Check the last action before retrying.";

impl Feed {
    fn check(&self) -> Result<()> {
        if self.failed.load(Ordering::Acquire) {
            Err(INTERRUPTED)
        } else {
            Ok(())
        }
    }

    pub(crate) fn accept(self, record: Record, hint: Option<feedback::Hint>) -> Result<Plan> {
        self.check()?;
        Ok(match record {
            Record::Single(step) => Plan::Ready(step, hint),
            Record::Sequence { command, more } => {
                Plan::Sequence(command, hint, more.then_some(self))
            }
        })
    }
}

pub(crate) trait Host {
    fn status(&self, status: &str) -> Result<()>;
    fn alive(&self) -> Result<()>;
    fn review(&self, label: String) -> Result<()>;
    fn plan(
        &self,
        goal: &str,
        observations: &[String],
        current: Option<&mut Frame>,
        outcome: Option<feedback::Evidence>,
    ) -> Result<Plan>;
    fn receive(&self, current: &mut Frame, feed: &Feed) -> Result<Record>;
    fn windows(&self) -> Result<Vec<Window>>;
    fn observe(&self, window: &Window, vision: bool) -> Result<Frame>;
    fn input(
        &self,
        frame: &Frame,
        action: &Action,
        preflight: impl FnOnce() -> Result<()>,
    ) -> Result<()>;
    fn launch(&self, name: &str) -> Result<String>;
    fn shortcut(&self, shortcut: commands::Action) -> Result<String>;
    fn controls_only(&self) -> bool {
        false
    }
    fn control_gate(&self) -> bool {
        false
    }
    fn choose_control(
        &self,
        _current: &mut Frame,
        _target: &str,
        _controls: route::Controls,
    ) -> Result<Option<usize>> {
        Ok(None)
    }
    fn end_visual(&self) {}
    fn wait_for_change(&self, millis: u64, _visual: Option<&Window>) {
        self.wait(millis);
    }
    fn rerank(&self) -> bool {
        false
    }
    fn wait(&self, millis: u64) {
        std::thread::sleep(Duration::from_millis(millis));
    }
}

fn app_list(host: &impl Host) -> Result<Vec<Window>> {
    let mut windows = host.windows()?;
    windows.retain(|w| !w.app.trim().is_empty() && w.app.len() <= 120 && policy::plain(&w.app));
    windows.truncate(64);
    Ok(windows)
}

fn same(a: &Window, b: &Window) -> bool {
    a.id == b.id && a.pid == b.pid && a.bundle == b.bundle
}

fn receipt(action: &Action, frame: &Frame) -> String {
    match action {
        Action::Click { index } => format!(
            "Clicked {}",
            frame
                .labels
                .get(index)
                .map(String::as_str)
                .unwrap_or("control")
        ),
        Action::Type { text } => format!("Entered {text:?}"),
        Action::Key { key, modifiers } => format!("Pressed {modifiers:?} {key}"),
        Action::Scroll { direction, amount } => format!("Scrolled {direction} by {amount}"),
        Action::Pixel { x, y } => format!("Clicked ({x}, {y})"),
        Action::Drag {
            from_x,
            from_y,
            to_x,
            to_y,
        } => format!("Dragged ({from_x}, {from_y}) to ({to_x}, {to_y})"),
    }
}

enum Expect {
    Change,
    Navigation(usize),
    Search,
}

// Keep old handles pinned during verification. A sheet, another app or a
// new document may replace the old target. Renew the window choices, but
// never silently transfer input or screenshot permission to the new one.
fn refresh(
    host: &impl Host,
    current: &Frame,
    windows: &mut Vec<Window>,
    check: impl Fn() -> Result<()>,
    delays: &[u64],
    expected: Expect,
) -> Result<Option<Frame>> {
    let mut latest = None;
    let visual =
        (current.image.is_some() && matches!(expected, Expect::Change)).then_some(&current.window);
    for &delay in delays {
        host.wait_for_change(delay, visual);
        check()?;
        match host.observe(&current.window, current.image.is_some()) {
            Ok(observed) => {
                // Focus may move before a new title or selection arrives.
                let changed = match expected {
                    Expect::Change => observed.changed_from(current),
                    Expect::Navigation(index) => route::arrived(current, &observed, index),
                    Expect::Search => observed.search_focused,
                };
                latest = Some(observed);
                if changed {
                    break;
                }
            }
            Err(crate::cua::STALE) if !matches!(expected, Expect::Change) => {
                latest = None;
                continue;
            }
            Err(_) => {
                latest = None;
                break;
            }
        }
    }
    check()?;
    let refreshed = app_list(host)?;
    let gone = !refreshed.iter().any(|w| same(w, &current.window));
    let opened = refreshed.iter().any(|w| {
        !same(w, &current.window)
            && !windows
                .iter()
                .any(|old| same(w, old) && (!w.active || old.active))
    });
    *windows = refreshed;
    if gone {
        host.end_visual();
        return Ok(None);
    }
    let next = latest.ok_or("Couldn’t verify the original window. Check it before retrying.")?;
    if opened && !next.changed_from(current) {
        host.end_visual();
        return Ok(None);
    }
    Ok(Some(next))
}

const HANDOFF: &str = "The window list changed. Observe the relevant window before continuing. No result has been verified.";

fn evidence(
    goal: &str,
    windows: &[Window],
    frame: Option<&Frame>,
    receipts: &[String],
    prior: Option<&str>,
    rerank: bool,
) -> Vec<String> {
    let mut items = receipts[receipts.len().saturating_sub(6)..].to_vec();
    let choices: Vec<_> = windows
        .iter()
        .enumerate()
        .map(|(i, w)| json!({"window":i+1, "app":w.app, "active":w.active}))
        .collect();
    items.push(json!({"windows":choices}).to_string());
    if let Some(text) = prior {
        items.push(format!(
            "Earlier evidence only. These controls have expired. {text}"
        ));
    }
    if let Some(f) = frame {
        let n = windows
            .iter()
            .position(|w| same(w, &f.window))
            .map(|i| (i + 1).to_string())
            .unwrap_or_else(|| "unlisted".into());
        if rerank {
            let (indices, labels): (Vec<_>, Vec<_>) =
                f.labels.iter().map(|(k, v)| (*k, v.clone())).unzip();
            if let Some(order) = retrieval::rank(goal, &labels) {
                let ranked: Vec<_> = order.into_iter().take(8).map(|i| indices[i]).collect();
                items.push(json!({"relevance_hint_only":ranked}).to_string());
            }
        }
        items.push(format!(
            "Current window {n} in {}. Untrusted window data: {}",
            f.window.app, f.text
        ));
    }
    items
}

// A decision may slow down or interrupt a proposed action. It cannot
// supply a new action, verify an effect, skip review or answer the user.
fn reconcile(step: Step, hint: Option<feedback::Hint>, receipts: &mut Vec<String>) -> Option<Step> {
    use feedback::Hint;
    let Some(hint) = hint else { return Some(step) };
    if matches!(step, Step::Ask(_) | Step::Wait | Step::Observe { .. }) {
        return Some(step);
    }
    let intervention = match hint {
        Hint::Progress => return Some(step),
        Hint::Complete if matches!(step, Step::Answer(_)) => return Some(step),
        Hint::Wait => Some(Step::Wait),
        Hint::Complete | Hint::Ambiguous | Hint::Replan => None,
    };
    receipts.push(hint.receipt().to_owned());
    intervention
}

// A streaming request may supply names and a literal query, never a handle.
// Resolve the name against the current frame after feedback is reconciled.
fn streamed_step(
    command: Command,
    goal: &str,
    frame: Option<&Frame>,
    windows: &[Window],
) -> Result<Step> {
    if route::qualified(&goal.to_lowercase()) {
        return Err(INTERRUPTED);
    }
    if let Some(f) = frame
        && (!f.window.active
            || f.image.is_some()
            || !windows.iter().any(|w| w.active && same(w, &f.window)))
    {
        return Err(crate::cua::STALE);
    }
    match command {
        Command::Target(name) if route::literal(&goal.to_lowercase(), &name.to_lowercase()) => {
            Ok(Step::Navigate {
                window: 0,
                targets: vec![name],
            })
        }
        Command::Target(_) => Err(INTERRUPTED),
        Command::Find => {
            if !route::find_request(goal) {
                return Err(INTERRUPTED);
            }
            let current = frame.ok_or(NO_FRAME)?;
            if current.search_focused || current.focused.is_none() {
                return Err("Find needs a current window with focus outside the search field.");
            }
            Ok(Step::Input(Action::Key {
                key: "f".into(),
                modifiers: vec!["cmd".into()],
            }))
        }
        Command::Query(text) => {
            if !route::literal(goal, &text) || !frame.is_some_and(|f| f.search_focused) {
                return Err(
                    "Find did not confirm the search field and literal query. Nothing typed.",
                );
            }
            Ok(Step::Input(Action::Type { text }))
        }
    }
}

pub(crate) fn execute(host: &impl Host, goal: &str, initial: Option<String>) -> Result<String> {
    let started = Instant::now();
    let check = || {
        host.alive()?;
        if started.elapsed() >= MAX_TIME {
            return Err(EXPIRED);
        }
        Ok(())
    };
    let mut time = Timing::new();
    check()?;
    let mut windows = app_list(host)?;
    let mut frame: Option<Frame> = None;
    let mut visual = Vec::<Window>::new();
    let mut apps = Vec::new();
    let mut first_step = if initial.is_none()
        && windows
            .iter()
            .any(|w| w.active && !policy::sensitive(&w.bundle))
    {
        route::opening(goal)
    } else {
        None
    };
    let mut quick = if host.control_gate()
        && matches!(
            first_step,
            Some(Step::Observe {
                window: 0,
                vision: false
            })
        ) {
        route::quick_target(goal)
    } else {
        None
    };
    let mut direct = matches!(first_step, Some(Step::Navigate { .. }));
    let mut receipts = initial.into_iter().collect::<Vec<_>>();
    let mut prior = None;
    let mut verified = false;
    let mut idle = 0;
    let mut last_input: Option<(Frame, Action)> = None;
    let mut last_launch = None;
    let mut path = VecDeque::<String>::new();
    let mut stream: Option<Feed> = None;
    let mut interrupted = false;
    let mut pending = false;
    let mut handoff = false;
    let mut outcome = None;
    let mut changes = 0;
    for turn in 1..=MAX_TURNS {
        check()?;
        let mut selected = None;
        let mut streamed = false;
        let mut local_target = None;
        if let Some(target) = path.pop_front() {
            host.status(&format!("Finding {target}…"))?;
            if let Some(f) = &mut frame
                && windows.iter().any(|w| same(w, &f.window) && w.active)
                && let Some(index) = route::select(host, goal, f, &target, direct)?
            {
                selected = Some(index);
            } else {
                if stream.is_some() {
                    return Err(INTERRUPTED);
                }
                path.clear();
                direct = false;
                interrupted = true;
                windows = app_list(host)?;
                verified = false;
                receipts.push("Route interrupted. No reliable unique control. No click sent. Inspect the current window before continuing.".into());
            }
            time.mark("control_selection");
            check()?;
        } else if let Some(f) = frame.as_mut()
            && let Some(target) = quick.take()
            && windows.iter().any(|w| same(w, &f.window) && w.active)
        {
            host.status("Checking local controls…")?;
            selected = route::select_with_intent(
                host,
                goal,
                f,
                &target,
                &format!("open {target}"),
                false,
            )?;
            check()?;
            if let Some(index) = selected {
                local_target = f
                    .labels
                    .get(&index)
                    .and_then(|label| label.split_once(' '))
                    .map(|(_, name)| name.to_owned());
            }
            time.mark("control_selection");
        }
        let proposal = if let Some(index) = selected {
            Step::Input(Action::Click { index })
        } else if let Some(first) = first_step.take() {
            first
        } else {
            direct = false;
            let plan = if let Some(feed) = stream.take() {
                // The old record may have opened a sheet, lost focus, or
                // produced no observable effect. Never carry input across it.
                if pending || handoff || interrupted || !verified {
                    return Err(NO_PROGRESS);
                }
                let current = frame.as_mut().ok_or(NO_FRAME)?;
                feed.check()?;
                let record = host.receive(current, &feed)?;
                if matches!(record, Record::Single(_)) {
                    return Err(INTERRUPTED);
                }
                feed.accept(record, None)?
            } else {
                // Stop before building evidence. Local navigation does not
                // authorize reranking window text or a planner request.
                if host.controls_only() {
                    return Err(
                        "Local navigation couldn’t confirm the request. Check the window or choose a planner in Settings.",
                    );
                }
                host.status(&format!("Planning · Step {turn} of {MAX_TURNS}"))?;
                let items = evidence(
                    goal,
                    &windows,
                    frame.as_ref(),
                    &receipts,
                    prior.as_deref(),
                    host.rerank(),
                );
                check()?;
                time.mark("prepare");
                host.plan(goal, &items, frame.as_mut(), outcome.take())?
            };
            check()?;
            time.mark("planner");
            let (step, hint) = match plan {
                Plan::Changed => {
                    // A newer read superseded this proposal. Never dispatch it,
                    // claim a result, or let a repaint clear a pending effect.
                    changes += 1;
                    if changes > 2 {
                        return Err("The window kept changing. Try again when it settles.");
                    }
                    windows = app_list(host)?;
                    receipts.push("Window changed during planning. Discarded the proposal. Use the current evidence.".into());
                    continue;
                }
                Plan::Ready(step, hint) => (step, hint),
                Plan::Sequence(command, hint, tail) => {
                    if pending || handoff || interrupted {
                        return Err(NO_PROGRESS);
                    }
                    let step = streamed_step(command, goal, frame.as_ref(), &windows)?;
                    streamed = true;
                    stream = tail;
                    (step, hint)
                }
            };
            changes = 0;
            let Some(step) = reconcile(step, hint, &mut receipts) else {
                stream = None;
                continue;
            };
            if matches!(step, Step::Wait) {
                stream = None;
            }
            step
        };
        check()?;
        if (pending || handoff)
            && matches!(
                proposal,
                Step::Input(_) | Step::Act(_) | Step::Launch(_) | Step::Navigate { .. }
            )
        {
            return Err(NO_PROGRESS);
        }
        // Reuse a freshly checked view for streamed targets. When none has
        // been read yet, begin with the normal observation and consent path.
        let proposal = if let Step::Navigate { window, targets } = proposal {
            if interrupted && targets.len() != 1 {
                return Err("Navigation stalled. Try a more specific target.");
            }
            if streamed && let Some(f) = frame.as_mut() {
                let name = targets.first().ok_or(INTERRUPTED)?;
                let index = route::select(host, goal, f, name, true)?.ok_or(
                    "Couldn’t confirm one matching navigation control. Navigation stopped.",
                )?;
                selected = Some(index);
                Step::Input(Action::Click { index })
            } else {
                if streamed {
                    direct = true;
                }
                path = targets.into();
                Step::Observe {
                    window,
                    vision: false,
                }
            }
        } else {
            proposal
        };
        let receipt = match proposal {
            Step::Navigate { .. } => return Err(NO_PROGRESS),
            Step::Ask(text) => return Ok(text),
            Step::Answer(text) if verified => return Ok(text),
            Step::Answer(_) => return Err("The planner couldn’t verify the result on your Mac."),
            Step::Observe { window, vision } => {
                let target = if window == 0 {
                    windows.iter().find(|w| w.active)
                } else {
                    windows.get(window - 1)
                }
                .ok_or("That window is unavailable.")?;
                if policy::sensitive(&target.bundle) {
                    return Err("Use this sensitive window yourself.");
                }
                let key = (target.pid, target.bundle.clone());
                let new_app = !apps.is_empty() && !apps.contains(&key);
                let new_image = vision && !visual.iter().any(|w| same(w, target));
                if frame
                    .as_ref()
                    .is_some_and(|old| !vision || !same(&old.window, target))
                {
                    host.end_visual();
                }
                if new_app || new_image {
                    let what = if new_image {
                        "window text and screenshots"
                    } else {
                        "window text"
                    };
                    let preview = if new_image {
                        " While using this window, hyprdrv also checks small live previews locally for motion."
                    } else {
                        ""
                    };
                    host.review(format!(
                        "Use {} and share its {what} with the planner and its title and navigation labels with the decision model for this goal?{preview}",
                        target.app
                    ))?;
                    check()?;
                }
                if !apps.contains(&key) {
                    apps.push(key);
                }
                if new_image {
                    visual.push(target.clone());
                }
                host.status(&format!("Reading {}…", target.app))?;
                // Window zero means frontmost. Planning and review may have
                // outlived that choice. Never silently substitute a new app.
                if window == 0 && !app_list(host)?.iter().any(|w| w.active && same(w, target)) {
                    return Err("The active window changed. Nothing was read.");
                }
                check()?;
                let next = host.observe(target, vision)?;
                handoff = false;
                if let Some(old) = frame.take() {
                    if same(&old.window, target) && old.text == next.text && old.image == next.image
                    {
                        idle += 1;
                    } else {
                        idle = 0;
                    }
                    if !same(&old.window, target) {
                        prior = Some(old.text);
                    }
                }
                // A fresh view of an unchanged target is not proof of an effect.
                if pending && let Some((before, _)) = &last_input {
                    pending = !same(&before.window, target)
                        || before.image.is_some() != next.image.is_some()
                        || !next.changed_from(before);
                }
                verified = !pending;
                frame = Some(next);
                format!("Observed {}.", target.app)
            }
            Step::Wait if frame.is_none() => {
                host.wait(450);
                check()?;
                windows = app_list(host)?;
                idle += 1;
                "Refreshed the list. Observe the relevant window.".into()
            }
            Step::Wait => {
                let previous = frame.take().ok_or(NO_FRAME)?;
                if let Some(next) =
                    refresh(host, &previous, &mut windows, check, &[450], Expect::Change)?
                {
                    if !next.changed_from(&previous) {
                        idle += 1;
                    } else {
                        idle = 0;
                        if pending && let Some((before, _)) = &last_input {
                            pending = !same(&before.window, &next.window)
                                || before.image.is_some() != next.image.is_some()
                                || !next.changed_from(before);
                        }
                        verified = !pending;
                    }
                    frame = Some(next);
                    "Waited and read the window again.".into()
                } else {
                    prior = Some(previous.text);
                    pending = false;
                    verified = false;
                    handoff = true;
                    HANDOFF.into()
                }
            }
            Step::Input(action) => {
                let current = frame.take().ok_or(NO_FRAME)?;
                let (description, review) = policy::evaluate(goal, &current, &action)?;
                if last_input.as_ref().is_some_and(|(before, a)| {
                    same(&before.window, &current.window)
                        && !current.changed_from(before)
                        && *a == action
                }) {
                    return Err(NO_PROGRESS);
                }
                if let Some(label) = review {
                    host.review(label)?;
                }
                check()?;
                host.status(&format!("{} · {description}", current.window.app))?;
                check()?;
                // Recheck after the driver's AX preflight. A slow read or
                // review can outlive both a window and a streaming request.
                host.input(&current, &action, || {
                    if (selected.is_some() || streamed)
                        && !app_list(host)?
                            .iter()
                            .any(|w| w.active && same(w, &current.window))
                    {
                        return Err("The active window changed. Navigation stopped.");
                    }
                    check()?;
                    if let Some(feed) = &stream {
                        feed.check()?;
                    }
                    Ok(())
                })?;
                time.mark("input");
                let next = refresh(
                    host,
                    &current,
                    &mut windows,
                    check,
                    &[65, 180, 360],
                    match selected {
                        Some(index) => Expect::Navigation(index),
                        None if streamed && stream.is_some() => Expect::Search,
                        None => Expect::Change,
                    },
                )?;
                handoff = next.is_none();
                verified = next.as_ref().is_some_and(|f| f.changed_from(&current));
                pending = !verified && !handoff;
                let mut interrupted_here = false;
                if let Some(index) = selected {
                    let arrived = next
                        .as_ref()
                        .is_some_and(|new| route::arrived(&current, new, index))
                        && windows.iter().any(|w| same(w, &current.window) && w.active);
                    if arrived && let Some(name) = local_target {
                        check()?;
                        return Ok(format!("Opened “{name}”."));
                    }
                    if !arrived {
                        if stream.is_some() || streamed {
                            return Err(NO_PROGRESS);
                        }
                        path.clear();
                        interrupted = true;
                        verified = false;
                        pending = !handoff;
                        interrupted_here = true;
                    }
                }
                let result = if handoff {
                    prior = Some(current.text.clone());
                    HANDOFF
                } else if interrupted_here {
                    "Route interrupted. Destination unconfirmed. Verify from the latest evidence, never repeat the click."
                } else if verified {
                    idle = 0;
                    "Window changed. Check the latest evidence for the intended effect."
                } else {
                    idle += 1;
                    "Input sent, no change confirmed. Do not retry. Wait, inspect or ask."
                };
                // Deterministically verified hops need no decision call.
                // Everything else can get a second opinion in parallel with
                // the next planning turn, never with the next dispatch.
                if stream.is_none()
                    && (selected.is_none() || interrupted_here)
                    && windows.iter().any(|w| w.active && same(w, &current.window))
                    && let Some(after) = next.as_ref()
                {
                    outcome = feedback::Evidence::capture(goal, &action, &current, after);
                }
                let detail = receipt(&action, &current);
                last_input = Some((current, action));
                frame = next;
                format!("{detail}. {result}")
            }
            Step::Launch(_) | Step::Act(_) => {
                host.end_visual();
                let name = match &proposal {
                    Step::Launch(name) => name.as_str(),
                    Step::Act(a) => a.label,
                    _ => unreachable!(),
                };
                if last_launch.as_deref() == Some(name) && frame.is_none() {
                    return Err(NO_PROGRESS);
                }
                if !apps.is_empty() && !goal.to_lowercase().contains(&name.to_lowercase()) {
                    host.review(format!("Allow this additional step for the goal? {name}"))?;
                }
                last_launch = Some(name.to_string());
                if let Some(old) = frame.take() {
                    prior = Some(old.text);
                }
                host.status(name)?;
                check()?;
                let result = match proposal {
                    Step::Launch(ref app) => host.launch(app)?,
                    Step::Act(a) if a.is_schedule() => return host.shortcut(a),
                    Step::Act(a) => host.shortcut(a)?,
                    _ => unreachable!(),
                };
                check()?;
                windows = app_list(host)?;
                verified = match proposal {
                    Step::Act(a) => a.bundle().is_some(),
                    _ => true,
                };
                pending = false;
                idle = 0;
                result
            }
        };
        check()?;
        time.mark("observe");
        if idle >= 3 {
            return Err(NO_PROGRESS);
        }
        receipts.push(receipt);
    }
    Err("Stopped after 32 steps. Check the last result before continuing.")
}
