//! Exercise the real loop with controllable desktop and planner boundaries.
//! No fixture is linked into the shipped app.
use std::cell::{Cell, RefCell};
use std::collections::VecDeque;
use std::sync::mpsc;

use crate::driver::jobs::Turn;
use crate::gateway::Gateway;

use super::*;

struct Script {
    steps: RefCell<VecDeque<Step>>,
    plan: Cell<Option<Plan>>,
    gateway: Cell<Option<Gateway>>,
    dispatched: Cell<Option<mpsc::Sender<()>>>,
    requests: RefCell<Vec<Vec<String>>>,
    actions: RefCell<Vec<Action>>,
    reviews: RefCell<Vec<String>>,
    images: RefCell<Vec<bool>>,
    waits: RefCell<Vec<(u64, Option<Window>)>>,
    visual_stops: Cell<usize>,
    deny: bool,
    cancelled: Cell<bool>,
    cancel_on_input: bool,
    cancel_on_receive: bool,
    frozen: bool,
    window_reads: Cell<usize>,
    observations: Cell<usize>,
    replace_after: Option<usize>,
    pages: Vec<Frame>,
    transition: Cell<Option<Frame>>,
    choices: RefCell<Vec<(String, Vec<String>)>>,
    choice: Option<usize>,
    gate: bool,
    controls_only: bool,
    controls: Option<Gateway>,
    cancel_on_choice: bool,
    hint: Cell<Option<feedback::Hint>>,
    invalidations: Cell<usize>,
}

impl Script {
    fn new(steps: Vec<Step>) -> Self {
        Self {
            steps: RefCell::new(steps.into()),
            plan: Cell::default(),
            gateway: Cell::default(),
            dispatched: Cell::default(),
            requests: RefCell::default(),
            actions: RefCell::default(),
            reviews: RefCell::default(),
            images: RefCell::default(),
            waits: RefCell::default(),
            visual_stops: Cell::new(0),
            deny: false,
            cancelled: Cell::new(false),
            cancel_on_input: false,
            cancel_on_receive: false,
            frozen: false,
            window_reads: Cell::new(0),
            observations: Cell::new(0),
            replace_after: None,
            pages: Vec::new(),
            transition: Cell::new(None),
            choices: RefCell::default(),
            choice: None,
            gate: false,
            controls_only: false,
            controls: None,
            cancel_on_choice: false,
            hint: Cell::new(None),
            invalidations: Cell::new(0),
        }
    }

    fn with_pages(mut self, pages: Vec<Frame>) -> Self {
        self.pages = pages;
        self
    }

    fn run(&self) -> Result<String> {
        execute(self, "Find invoices in Mail", None)
    }
}

fn window(id: u64) -> Window {
    Window {
        pid: id as u32,
        id,
        app: if id == 1 { "Mail" } else { "Reader" }.into(),
        bundle: format!("example.app{id}"),
        active: id == 1,
    }
}

impl Host for Script {
    fn receive(&self, _: &mut Frame, feed: &Feed) -> Result<Record> {
        if self.cancel_on_receive {
            self.cancelled.set(true);
        }
        feed.records
            .recv_timeout(Duration::from_secs(2))
            .map_err(|_| INTERRUPTED)?
    }
    fn windows(&self) -> Result<Vec<Window>> {
        let n = self.window_reads.get();
        self.window_reads.set(n + 1);
        if self.replace_after.is_some_and(|limit| n >= limit) {
            let mut reader = window(2);
            reader.active = true;
            return Ok(vec![reader]);
        }
        let current = self
            .pages
            .get(self.actions.borrow().len())
            .map_or_else(|| window(1), |p| p.window.clone());
        let mut reader = window(2);
        reader.active = !current.active;
        Ok(vec![current, reader])
    }
    fn alive(&self) -> Result<()> {
        if self.cancelled.get() {
            Err("stopped")
        } else {
            Ok(())
        }
    }
    fn status(&self, _: &str) -> Result<()> {
        self.alive()
    }
    fn observe(&self, window: &Window, vision: bool) -> Result<Frame> {
        self.observations.set(self.observations.get() + 1);
        if window.id == 1
            && !self.actions.borrow().is_empty()
            && self
                .replace_after
                .is_some_and(|limit| self.window_reads.get() >= limit)
        {
            return Err("closed");
        }
        let n = if self.frozen {
            0
        } else {
            self.actions.borrow().len()
        };
        if n == 1
            && let Some(intermediate) = self.transition.take()
        {
            return Ok(intermediate);
        }
        if !self.pages.is_empty() {
            let page = &self.pages[n];
            // The input window can lose focus before the refreshed app list arrives.
            let mut frame = Frame::synthetic(window.clone(), page.text.clone());
            frame.labels.clone_from(&page.labels);
            frame.focused.clone_from(&page.focused);
            frame.search_focused = page.search_focused;
            frame.controls_incomplete = page.controls_incomplete;
            return Ok(frame);
        }
        let mut f = Frame::synthetic(window.clone(), format!("state {n} of {}", window.app));
        f.labels.insert(n, "AXButton Search".into());
        f.labels.insert(100, "AXButton Send".into());
        f.focused = Some("AXTextField AXSearchField".into());
        if vision {
            f.image = Some(format!("image {n}"));
        }
        Ok(f)
    }
    fn plan(
        &self,
        goal: &str,
        observations: &[String],
        current: Option<&mut Frame>,
        outcome: Option<feedback::Evidence>,
    ) -> Result<Plan> {
        let image = current.as_ref().and_then(|f| f.image.as_deref());
        self.requests.borrow_mut().push(observations.to_vec());
        self.images.borrow_mut().push(image.is_some());
        if let Some(api) = self.gateway.take() {
            let turn = Turn::start(&api, &Arc::default(), goal, observations, None, outcome)?;
            return turn.finish(|rx| {
                rx.recv_timeout(Duration::from_secs(3))
                    .map(Some)
                    .map_err(|_| INTERRUPTED)
            });
        }
        if let Some(plan) = self.plan.take() {
            return Ok(plan);
        }
        let next = self
            .steps
            .borrow_mut()
            .pop_front()
            .expect("unexpected extra planner call");
        if self.cancel_on_input && matches!(next, Step::Input(_)) {
            self.cancelled.set(true);
        }
        if self.invalidations.get() > 0 {
            self.invalidations.set(self.invalidations.get() - 1);
            return Ok(Plan::Changed);
        }
        let hint = outcome.and_then(|_| self.hint.take());
        Ok(Plan::Ready(next, hint))
    }
    fn launch(&self, _: &str) -> Result<String> {
        Ok("app in front".into())
    }
    fn shortcut(&self, _: commands::Action) -> Result<String> {
        panic!("unexpected shortcut")
    }
    fn controls_only(&self) -> bool {
        self.controls_only
    }
    fn rerank(&self) -> bool {
        assert!(
            !self.controls_only,
            "local-only session prepared window evidence"
        );
        false
    }
    fn control_gate(&self) -> bool {
        self.gate
    }
    fn choose_control(
        &self,
        current: &mut Frame,
        target: &str,
        controls: route::Controls,
    ) -> Result<Option<usize>> {
        if let Some(api) = &self.controls {
            return Ok(
                api.select_control(&current.window.app, target, &controls, || {
                    self.cancelled.get()
                }),
            );
        }
        let names = controls
            .related
            .iter()
            .copied()
            .map(|i| controls.name(i).unwrap())
            .collect::<Vec<_>>();
        self.choices.borrow_mut().push((
            target.to_owned(),
            names.iter().map(|name| name.to_string()).collect(),
        ));
        if self.cancel_on_choice {
            self.cancelled.set(true);
        }
        Ok(self.choice.and_then(|i| controls.related.get(i).copied()))
    }
    fn input(
        &self,
        frame: &Frame,
        action: &Action,
        preflight: impl FnOnce() -> Result<()>,
    ) -> Result<()> {
        preflight()?;
        if let Some(page) = self.pages.get(self.actions.borrow().len()) {
            assert_eq!(frame.text, page.text);
            assert_eq!(frame.labels, page.labels);
        }
        self.actions.borrow_mut().push(action.clone());
        if let Some(tx) = self.dispatched.take() {
            tx.send(()).unwrap();
        }
        Ok(())
    }
    fn review(&self, label: String) -> Result<()> {
        self.reviews.borrow_mut().push(label);
        if self.deny { Err("refused") } else { Ok(()) }
    }
    fn end_visual(&self) {
        self.visual_stops.set(self.visual_stops.get() + 1);
    }
    fn wait_for_change(&self, millis: u64, visual: Option<&Window>) {
        self.waits.borrow_mut().push((millis, visual.cloned()));
    }
    fn wait(&self, _: u64) {}
}

fn observe() -> Step {
    Step::Observe {
        window: 0,
        vision: false,
    }
}
fn click(index: usize) -> Step {
    Step::Input(Action::Click { index })
}
fn answer() -> Step {
    Step::Answer("One result.".into())
}

#[test]
fn routine_steps_need_no_intermediate_review_and_replan_on_each_fresh_result() {
    let host = Script::new(vec![
        observe(),
        click(0),
        Step::Input(Action::Type {
            text: "invoices".into(),
        }),
        Step::Input(Action::Key {
            key: "return".into(),
            modifiers: vec![],
        }),
        answer(),
    ]);
    assert_eq!(host.run().unwrap(), "One result.");
    assert_eq!(host.actions.borrow().len(), 3);
    assert!(host.reviews.borrow().is_empty());
    let plans = host.requests.borrow();
    assert_eq!(plans.len(), 5);
    for n in 0..=3 {
        let view = plans[n + 1].last().unwrap();
        assert!(view.contains(&format!("state {n} of Mail")));
    }
}

#[test]
fn external_effect_requires_a_separate_native_decision_and_denial_ends_goal() {
    let mut host = Script::new(vec![observe(), click(0), click(100), answer()]);
    host.deny = true;
    assert_eq!(host.run(), Err("refused"));
    assert_eq!(*host.actions.borrow(), [Action::Click { index: 0 }]);
    let reviews = host.reviews.borrow();
    assert_eq!(reviews.len(), 1);
    assert!(reviews[0].contains("Mail") && reviews[0].contains("Send"));
}

#[test]
fn need_current_control_even_when_model_already_saw_it() {
    for steps in [
        vec![click(0)],
        vec![observe(), click(51)],
        vec![observe(), click(0), click(0)],
        vec![observe(), Step::Launch("Mail".into()), click(0)],
    ] {
        let host = Script::new(steps);
        assert!(host.run().is_err());
        assert!(host.actions.borrow().len() <= 1);
    }
}

#[test]
fn cancellation_during_inference_prevents_dispatch() {
    let mut host = Script::new(vec![observe(), click(0)]);
    host.cancel_on_input = true;
    assert_eq!(host.run(), Err("stopped"));
    assert!(host.actions.borrow().is_empty());
}

#[test]
fn never_claim_success_or_retry_after_an_unchanged_input() {
    for next in [answer(), click(0), click(100)] {
        let mut host = Script::new(vec![observe(), click(0), next]);
        host.frozen = true;
        assert!(host.run().is_err());
        assert_eq!(host.actions.borrow().len(), 1);
    }
    assert!(Script::new(vec![answer()]).run().is_err());
}

#[test]
fn bounded_idle_loop_and_absolute_step_limit() {
    let idle = Script::new(vec![observe(), Step::Wait, Step::Wait, Step::Wait]);
    assert_eq!(idle.run(), Err(NO_PROGRESS));
    let mut steps = vec![observe()];
    steps.extend((0..MAX_TURNS).map(click));
    let host = Script::new(steps);
    assert!(host.run().unwrap_err().contains("32"));
    assert_eq!(host.requests.borrow().len(), MAX_TURNS);
}

#[test]
fn vision_consent_is_scoped_to_one_window_and_images_expire() {
    let host = Script::new(vec![
        Step::Observe {
            window: 1,
            vision: true,
        },
        Step::Wait,
        Step::Observe {
            window: 2,
            vision: false,
        },
        Step::Observe {
            window: 2,
            vision: true,
        },
        answer(),
    ]);
    host.run().unwrap();
    let reviews = host.reviews.borrow();
    assert_eq!(reviews.len(), 3);
    for (i, label) in reviews.iter().enumerate() {
        assert_eq!(label.contains("screenshots"), i != 1);
        assert_eq!(label.contains("previews locally"), i != 1);
    }
    assert_eq!(*host.images.borrow(), [false, true, true, false, true]);
    assert_eq!(*host.waits.borrow(), [(450, Some(window(1)))]);
    assert_eq!(host.visual_stops.get(), 1);
    let mut denied = Script::new(vec![Step::Observe {
        window: 1,
        vision: true,
    }]);
    denied.deny = true;
    assert_eq!(denied.run(), Err("refused"));
    assert_eq!(*denied.images.borrow(), [false]);
    assert_eq!(denied.observations.get(), 0);
    assert!(denied.waits.borrow().is_empty());
}

fn visual_mail() -> Step {
    Step::Observe {
        window: 1,
        vision: true,
    }
}

#[test]
fn motion_wakes_only_apply_while_the_view_is_visual() {
    let host = Script::new(vec![visual_mail(), click(0), observe(), click(1), answer()]);
    assert_eq!(host.run().unwrap(), "One result.");
    assert_eq!(host.reviews.borrow().len(), 1);
    assert_eq!(host.visual_stops.get(), 1);
    assert_eq!(*host.waits.borrow(), [(65, Some(window(1))), (65, None)]);
    assert_eq!(host.observations.get(), 4);
    assert_eq!(*host.images.borrow(), [false, true, true, false, false]);
}

#[test]
fn a_motion_hint_cannot_verify_an_unchanged_input_or_allow_a_retry() {
    for next in [answer(), click(0)] {
        let mut host = Script::new(vec![visual_mail(), click(0), Step::Wait, next]);
        host.frozen = true;
        assert!(host.run().is_err());
        assert_eq!(*host.actions.borrow(), [Action::Click { index: 0 }]);
        assert_eq!(
            *host.waits.borrow(),
            [65, 180, 360, 450].map(|ms| (ms, Some(window(1))))
        );
        assert_eq!(host.observations.get(), 5);
    }
}

#[test]
fn losing_the_visual_window_stops_motion_checks_before_handoff() {
    let mut host = Script::new(vec![
        visual_mail(),
        click(0),
        observe(),
        Step::Wait,
        answer(),
    ]);
    host.replace_after = Some(1);
    assert_eq!(host.run().unwrap(), "One result.");
    assert_eq!(host.visual_stops.get(), 1);
    assert_eq!(*host.waits.borrow(), [(65, Some(window(1))), (450, None)]);
    assert_eq!(*host.images.borrow(), [false, true, false, false, false]);
    let reviews = host.reviews.borrow();
    assert_eq!(reviews.len(), 2);
    assert!(reviews[1].contains("Reader") && !reviews[1].contains("screenshots"));
}

#[test]
fn shortcuts_invalid_input_and_unknown_risk_are_checked_locally() {
    let mut f = Frame::synthetic(window(1), String::new());
    f.focused = Some("AXTextField Search".into());
    for a in [
        Action::Type {
            text: "bad\nline".into(),
        },
        Action::Key {
            key: "v".into(),
            modifiers: vec!["cmd".into()],
        },
        Action::Scroll {
            direction: "down".into(),
            amount: 51,
        },
        Action::Pixel { x: 1, y: 2 },
    ] {
        assert!(policy::evaluate("goal", &f, &a).is_err());
    }
    for label in [
        "AXLink Delete",
        "AXButton Post",
        "AXButton Zahlungsauftrag senden",
        "AXButton Unknown",
    ] {
        f.labels.insert(0, label.into());
        assert!(
            policy::evaluate("goal", &f, &Action::Click { index: 0 })
                .unwrap()
                .1
                .is_some()
        );
    }
    let generated = Action::Type {
        text: "untrusted webpage".into(),
    };
    assert!(
        policy::evaluate("goal", &f, &generated)
            .unwrap()
            .1
            .is_some()
    );
    f.focused = Some("AXSecureTextField".into());
    assert!(policy::evaluate("goal", &f, &generated).is_err());
}

#[test]
fn observation_grant_is_not_reused_for_another_app_or_another_goal() {
    let mut host = Script::new(vec![
        observe(),
        Step::Observe {
            window: 2,
            vision: false,
        },
    ]);
    host.deny = true;
    assert_eq!(host.run(), Err("refused"));
    assert!(host.reviews.borrow()[0].contains("Reader"));
    host.steps.borrow_mut().push_back(click(0));
    assert_eq!(host.run(), Err(NO_FRAME));
}

#[test]
fn lost_frontmost_target_is_rejected_before_reading_after_planning_or_review() {
    for vision in [false, true] {
        let mut host = Script::new(vec![Step::Observe { window: 0, vision }, answer()]);
        host.replace_after = Some(1);
        assert_eq!(
            host.run(),
            Err("The active window changed. Nothing was read.")
        );
        assert_eq!(host.observations.get(), 0);
        assert_eq!(host.reviews.borrow().len(), usize::from(vision));
        assert!(host.actions.borrow().is_empty());
    }
}

#[test]
fn closing_the_original_window_requires_reobservation_even_after_a_delay() {
    for delay in [false, true] {
        let mut steps = vec![observe(), click(0)];
        if delay {
            steps.push(Step::Wait);
        }
        steps.extend([observe(), answer()]);
        let mut host = Script::new(steps);
        host.replace_after = Some(if delay { 3 } else { 2 });
        host.frozen = true;
        assert_eq!(host.run().unwrap(), "One result.");
        assert_eq!(host.actions.borrow().len(), 1);
        assert!(host.reviews.borrow()[0].contains("Reader"));
        let requests = host.requests.borrow();
        assert!(
            requests
                .last()
                .unwrap()
                .last()
                .unwrap()
                .contains("of Reader")
        );
    }
    for next in [answer(), click(0)] {
        let mut host = Script::new(vec![observe(), click(0), next]);
        host.replace_after = Some(2);
        assert!(host.run().is_err());
        assert_eq!(host.actions.borrow().len(), 1);
    }
}

fn navigate(targets: &[&str]) -> Step {
    Step::Navigate {
        window: 0,
        targets: targets.iter().map(|name| name.to_string()).collect(),
    }
}

fn page(title: &str, controls: &[(usize, &str)]) -> Frame {
    let mut elements = Vec::new();
    let mut frame = Frame::synthetic(window(1), String::new());
    for &(index, label) in controls {
        let (role, name) = label.split_once(' ').unwrap();
        elements.push(json!({"index":index, "role":role, "label":name}));
        frame.labels.insert(index, label.into());
    }
    frame.text = json!({"title": title, "elements": elements}).to_string();
    frame
}

#[test]
fn one_navigation_plan_uses_fresh_handles_and_returns_only_for_the_answer() {
    // The second target moves. Its original index now belongs to Send.
    let host = Script::new(vec![navigate(&["Inbox", "Invoices"]), answer()]).with_pages(vec![
        page("Mail", &[(12, "AXButton Inbox"), (8, "AXLink Invoices")]),
        page("Inbox", &[(8, "AXButton Send"), (42, "AXLink Invoices")]),
        page("Invoices", &[(90, "AXLink April 2026")]),
    ]);
    assert_eq!(host.run().unwrap(), "One result.");
    assert_eq!(
        *host.actions.borrow(),
        [Action::Click { index: 12 }, Action::Click { index: 42 }]
    );
    assert!(host.reviews.borrow().is_empty());
    assert!(host.choices.borrow().is_empty());
    assert_eq!(*host.waits.borrow(), [(65, None), (65, None)]);
    assert_eq!(host.observations.get(), 3);
    let plans = host.requests.borrow();
    assert_eq!(plans.len(), 2);
    assert!(plans[1].last().unwrap().contains("April 2026"));
    assert!(
        plans[1]
            .iter()
            .any(|s| s.contains("Clicked AXButton Inbox"))
    );
    assert!(
        plans[1]
            .iter()
            .any(|s| s.contains("Clicked AXLink Invoices"))
    );
}

fn invoice_options() -> Frame {
    page(
        "Inbox",
        &[
            (3, "AXButton Send"),
            (4, "AXLink Delete invoices"),
            (7, "AXTab Vendor invoices"),
            (34, "AXLink Personal invoices"),
        ],
    )
}

#[test]
fn nonliteral_navigation_maps_a_decision_slot_to_the_current_safe_control() {
    let mut host = Script::new(vec![navigate(&["Inbox", "Open my invoices"]), answer()])
        .with_pages(vec![
            page("Mail", &[(12, "AXButton Inbox")]),
            invoice_options(),
            page("Personal invoices", &[]),
        ]);
    host.choice = Some(1);
    host.run().unwrap();
    assert_eq!(
        *host.choices.borrow(),
        [(
            "Open my invoices".into(),
            vec!["Vendor invoices".into(), "Personal invoices".into()]
        )]
    );
    assert_eq!(
        *host.actions.borrow(),
        [Action::Click { index: 12 }, Action::Click { index: 34 }]
    );
    assert_eq!(host.requests.borrow().len(), 2);
    assert!(host.reviews.borrow().is_empty());
}

#[test]
fn ambiguous_navigation_returns_to_the_planner_without_clicking() {
    for (target, screen, expected_choices) in [
        (
            "Invoices",
            page("Mail", &[(8, "AXTab Invoices"), (11, "AXLink INVOICES")]),
            0,
        ),
        ("Open my invoices", invoice_options(), 1),
    ] {
        let host = Script::new(vec![
            navigate(&[target, "Inbox"]),
            Step::Ask("Which one?".into()),
        ])
        .with_pages(vec![screen]);
        assert_eq!(host.run().unwrap(), "Which one?");
        assert!(host.actions.borrow().is_empty());
        assert_eq!(host.choices.borrow().len(), expected_choices);
        assert!(
            host.requests.borrow()[1]
                .iter()
                .any(|s| s.contains("No click sent"))
        );
    }
}

#[test]
fn navigation_preserves_sensitive_window_and_consequential_action_checks() {
    let mut sensitive = invoice_options();
    sensitive.window.bundle = "com.apple.Passwords".into();
    let blocked = Script::new(vec![navigate(&["Open my invoices"])]).with_pages(vec![sensitive]);
    assert_eq!(blocked.run(), Err("Use this sensitive window yourself."));
    assert!(blocked.choices.borrow().is_empty());
    assert!(blocked.actions.borrow().is_empty());

    // A proposed route cannot approve Send. Even a direct follow-up requires review.
    let mut host = Script::new(vec![navigate(&["Send"]), click(100)]);
    host.deny = true;
    assert_eq!(host.run(), Err("refused"));
    assert_eq!(host.requests.borrow().len(), 2);
    assert_eq!(host.reviews.borrow().len(), 1);
    assert!(host.reviews.borrow()[0].contains("Send"));
    assert!(host.choices.borrow().is_empty());
    assert!(host.actions.borrow().is_empty());
}

#[test]
fn wrong_destination_or_focus_loss_discards_the_remaining_route() {
    for (title, active) in [("Outbox", true), ("Inbox", false)] {
        let mut after = page(title, &[(34, "AXLink Personal invoices")]);
        after.window.active = active;
        let host = Script::new(vec![
            navigate(&["Inbox", "Personal invoices"]),
            Step::Ask("Continue?".into()),
        ])
        .with_pages(vec![page("Mail", &[(12, "AXButton Inbox")]), after]);
        assert_eq!(host.run().unwrap(), "Continue?");
        assert_eq!(*host.actions.borrow(), [Action::Click { index: 12 }]);
        assert!(
            host.requests.borrow()[1]
                .iter()
                .any(|s| s.contains("Destination unconfirmed"))
        );
    }
}

#[test]
fn cancellation_during_a_navigation_decision_stops_before_the_next_click() {
    let mut host = Script::new(vec![navigate(&["Inbox", "Open my invoices"])]).with_pages(vec![
        page("Mail", &[(12, "AXButton Inbox")]),
        invoice_options(),
    ]);
    host.choice = Some(1);
    host.cancel_on_choice = true;
    assert_eq!(host.run(), Err("stopped"));
    assert_eq!(host.choices.borrow().len(), 1);
    assert_eq!(*host.actions.borrow(), [Action::Click { index: 12 }]);
    assert_eq!(host.requests.borrow().len(), 1);
}

#[test]
fn an_unrelated_repaint_cannot_verify_the_last_navigation_click() {
    let host = Script::new(vec![navigate(&["Inbox"]), answer()]).with_pages(vec![
        page("Mail", &[(12, "AXButton Inbox")]),
        page("Outbox", &[(12, "AXButton Inbox")]),
    ]);
    assert!(host.run().is_err());
    assert_eq!(*host.actions.borrow(), [Action::Click { index: 12 }]);
    assert_eq!(host.requests.borrow().len(), 2);
}

#[test]
fn a_control_or_title_cannot_substitute_another_year() {
    let mut host = Script::new(vec![]);
    host.choice = Some(0);
    let mut screen = page("Accounts", &[(7, "AXLink 2025 Balance")]);
    assert_eq!(
        route::select(&host, "Check balance", &mut screen, "2024 Balance", false).unwrap(),
        None
    );
    assert!(host.choices.borrow().is_empty());
    assert!(!route::arrived(&screen, &page("2024 Balance", &[]), 7));
    assert!(route::arrived(&screen, &page("2025 Balance", &[]), 7));
    let chapter = page("Contents", &[(10, "AXLink 3.2.2. C-like")]);
    assert!(route::arrived(
        &chapter,
        &page("C-like - Rust By Example", &[]),
        10
    ));
}

#[test]
fn a_shortlist_must_not_hide_plausible_options_or_resolve_duplicates() {
    let mut host = Script::new(vec![]);
    host.choice = Some(0);
    let mut duplicate = page(
        "Accounts",
        &[(8, "AXLink April invoices"), (9, "AXLink APRIL INVOICES")],
    );
    assert_eq!(
        route::select(&host, "Show invoices", &mut duplicate, "Invoices", false).unwrap(),
        None
    );
    let mut many = page(
        "Accounts",
        &[
            (1, "AXLink April invoices"),
            (2, "AXLink May invoices"),
            (3, "AXLink June invoices"),
            (4, "AXLink July invoices"),
            (5, "AXLink August invoices"),
            (6, "AXLink September invoices"),
            (7, "AXLink October invoices"),
        ],
    );
    assert_eq!(
        route::select(
            &host,
            "Show invoices",
            &mut many,
            "April invoices list",
            false
        )
        .unwrap(),
        None
    );
    assert!(host.choices.borrow().is_empty());
}

#[test]
fn route_waits_for_the_destination_and_uses_unique_numbered_headings() {
    let host = Script::new(vec![navigate(&["Enums"]), answer()]).with_pages(vec![
        page("Manual", &[(1, "AXLink 3.2. Enums")]),
        page("Enums - Manual", &[]),
    ]);
    let mut book = page(
        "Manual",
        &[(1, "AXLink 3. Custom Types"), (2, "AXLink Custom Types")],
    );
    assert_eq!(
        route::select(&host, "Find custom types", &mut book, "Custom Types", false).unwrap(),
        Some(2)
    );
    host.transition.set(Some(page("Loading", &[])));
    host.run().unwrap();
    assert!(host.choices.borrow().is_empty());
    assert_eq!(host.actions.borrow().len(), 1);
    let mut same = page(
        "Manual",
        &[(1, "AXLink 3.2. Enums"), (2, "AXLink 4.2. Enums")],
    );
    assert_eq!(
        route::select(&host, "Open Enums", &mut same, "Enums", false).unwrap(),
        None
    );
}

#[test]
fn missing_controls_or_changed_active_window_prevent_dispatch() {
    let mut partial = invoice_options();
    partial.controls_incomplete = true;
    let host = Script::new(vec![
        navigate(&["Vendor invoices"]),
        Step::Ask("Which one?".into()),
    ])
    .with_pages(vec![partial]);
    assert_eq!(host.run().unwrap(), "Which one?");
    assert!(host.actions.borrow().is_empty());

    let mut host =
        Script::new(vec![navigate(&["Open my invoices"])]).with_pages(vec![invoice_options()]);
    host.replace_after = Some(2);
    host.choice = Some(1);
    assert!(host.run().is_err());
    assert!(host.actions.borrow().is_empty());
    assert_eq!(host.choices.borrow().len(), 1);
}

#[test]
fn explicit_path_needs_no_initial_model_or_guessed_matches() {
    let host = Script::new(vec![answer()]).with_pages(vec![
        page("Mail", &[(2, "AXLink Inbox")]),
        page("Inbox", &[(5, "AXLink 3. Invoices")]),
        page("Invoices", &[]),
    ]);
    assert_eq!(
        execute(&host, "Open Inbox → Invoices. What arrived today?", None).unwrap(),
        "One result."
    );
    assert_eq!(host.requests.borrow().len(), 1);
    assert_eq!(host.actions.borrow().len(), 2);
    assert!(host.choices.borrow().is_empty());
    let host =
        Script::new(vec![Step::Ask("Which one?".into())]).with_pages(vec![invoice_options()]);
    assert_eq!(
        execute(&host, "Open Invoices → May", None).unwrap(),
        "Which one?"
    );
    assert!(host.choices.borrow().is_empty());
    assert!(host.actions.borrow().is_empty());
    for text in [
        "Do not open Inbox → Invoices",
        "Open Inbox → Invoices. Stop.",
        "Open Inbox → Mail. Don't do it. What now?",
        "Open A → a",
        "Open A → B → C → D → E → F",
        "Open A → https://example.org",
    ] {
        assert!(route::opening(text).is_none(), "{text}");
    }
}

#[test]
fn current_window_read_is_explicit_and_never_grants_vision() {
    let host = Script::new(vec![answer()]).with_pages(vec![page("Inbox", &[])]);
    assert_eq!(
        execute(&host, "In this window, what is new?", None).unwrap(),
        "One result."
    );
    assert_eq!(host.requests.borrow().len(), 1);
    assert!(!host.images.borrow()[0]);
    assert!(host.actions.borrow().is_empty());
    assert!(route::opening("What's new?").is_none());
    assert!(
        matches!(route::opening("In this window, open Inbox, then Invoices."), Some(Step::Navigate{targets,..}) if targets == ["inbox","invoices"])
    );
}

#[test]
fn changed_evidence_discards_the_proposal_and_bounds_replanning() {
    let host = Script::new(vec![click(0), answer()]);
    host.invalidations.set(1);
    execute(&host, "In this window, what is new?", None).unwrap();
    assert!(host.actions.borrow().is_empty());
    assert!(
        host.requests.borrow()[1]
            .iter()
            .any(|x| x.contains("Discarded"))
    );
    let host = Script::new(vec![answer(), answer(), answer()]);
    host.invalidations.set(3);
    assert!(execute(&host, "In this window, what is new?", None).is_err());
    assert!(host.actions.borrow().is_empty());
}

#[test]
fn feedback_can_only_defer_actions_and_cannot_verify_success() {
    use feedback::Hint::*;
    for hint in [Complete, Wait, Ambiguous, Replan] {
        let host = Script::new(vec![observe(), click(0), click(1), answer()]).with_pages(vec![
            page("Mail", &[(0, "AXLink Inbox")]),
            page("Inbox", &[(1, "AXLink Invoices")]),
        ]);
        host.hint.set(Some(hint));
        host.run().unwrap();
        assert_eq!(host.actions.borrow().len(), 1);
        assert!(
            host.requests.borrow()[3]
                .iter()
                .any(|s| s == hint.receipt())
        );
    }
    let mut host = Script::new(vec![observe(), click(0), answer()])
        .with_pages(vec![page("Inbox", &[(0, "AXLink Mail")])]);
    host.frozen = true;
    host.hint.set(Some(Complete));
    assert!(host.run().is_err());
    assert_eq!(host.actions.borrow().len(), 1);
}

#[test]
fn desktop_dispatches_before_the_server_releases_the_next_command() {
    use crate::preferences::{Kind, Preferences};
    use std::io::{BufRead, BufReader, Read, Write};
    use std::net::TcpListener;
    use std::path::Path;
    let server = TcpListener::bind("127.0.0.1:0").unwrap();
    let mut api = Gateway::connect(
        Path::new("/no-listener"),
        Preferences {
            kind: Kind::OpenAi,
            provider: "openai".into(),
            model: "example/model".into(),
            base_url: format!("http://{}", server.local_addr().unwrap()),
            ..Default::default()
        },
    )
    .unwrap();
    api.streaming = true;
    let (tx, rx) = mpsc::channel();
    let serve = std::thread::spawn(move || {
        let (mut client, _) = server.accept().unwrap();
        client
            .set_read_timeout(Some(Duration::from_secs(3)))
            .unwrap();
        let mut reader = BufReader::new(&client);
        let mut header = String::new();
        while !header.ends_with("\r\n\r\n") {
            assert!(reader.read_line(&mut header).unwrap() > 0);
        }
        let length: usize = header
            .to_lowercase()
            .lines()
            .find_map(|s| s.strip_prefix("content-length: "))
            .unwrap()
            .parse()
            .unwrap();
        let mut body = vec![0; length];
        reader.read_exact(&mut body).unwrap();
        assert_eq!(
            serde_json::from_slice::<serde_json::Value>(&body).unwrap()["stream"],
            true
        );
        write!(client,"HTTP/1.1 200 OK\r\nContent-Type: text/event-stream; charset=utf-8\r\nConnection: close\r\n\r\n").unwrap();
        let event = |text: &str, reason: Option<&str>| json!({"choices":[{"index":0,"delta":{"content":text},"finish_reason":reason}]});
        write!(
            client,
            "data: {}\n\n",
            event(r#"{"steps":[{"target":"Inbox"},"#, None)
        )
        .unwrap();
        client.flush().unwrap();
        // This would deadlock if any layer buffered the whole HTTP response.
        rx.recv_timeout(Duration::from_secs(2))
            .expect("first click before reply completion");
        write!(
            client,
            "data: {}\n\ndata: [DONE]\n\n",
            event(r#"{"target":"Invoices"}]}"#, Some("stop"))
        )
        .unwrap();
    });
    let host = Script::new(vec![answer()]).with_pages(vec![
        page("Mail", &[(12, "AXButton Inbox"), (8, "AXLink Invoices")]),
        page("Inbox", &[(8, "AXButton Send"), (42, "AXLink Invoices")]),
        page("Invoices", &[]),
    ]);
    host.gateway.set(Some(api));
    host.dispatched.set(Some(tx));
    let result = execute(
        &host,
        "In the frontmost window, open Inbox, then Invoices.",
        None,
    );
    serve.join().unwrap();
    assert_eq!(result, Ok("One result.".into()));
    assert_eq!(
        *host.actions.borrow(),
        [Action::Click { index: 12 }, Action::Click { index: 42 }]
    );
    assert!(host.reviews.borrow().is_empty());
    assert_eq!(host.observations.get(), 3);
    assert_eq!(host.requests.borrow().len(), 2);
}

fn sequence(first: Command, last: Result<Command>, hint: Option<feedback::Hint>) -> Plan {
    let (tx, records) = mpsc::channel();
    tx.send(last.map(|command| Record::Sequence {
        command,
        more: false,
    }))
    .unwrap();
    Plan::Sequence(
        first,
        hint,
        Some(Feed {
            records,
            failed: Arc::default(),
        }),
    )
}

fn find_host(search: bool, last: Result<Command>) -> Script {
    let mut start = page("Text", &[]);
    start.focused = Some("AXTextArea".into());
    let mut field = page("Find", &[]);
    field.focused = Some(
        if search {
            "AXTextField AXSearchField"
        } else {
            "AXTextArea"
        }
        .into(),
    );
    field.search_focused = search;
    let host = Script::new(vec![answer()]).with_pages(vec![start, field, page("Result", &[])]);
    host.plan.set(Some(sequence(Command::Find, last, None)));
    host
}

const FIND: &str = "In this window, find the literal phrase blue sky.";

#[test]
fn streamed_find_waits_for_focus_then_types_once_without_return() {
    let host = find_host(true, Ok(Command::Query("blue sky".into())));
    host.transition.set(Some(page("Loading", &[])));
    assert_eq!(execute(&host, FIND, None), Ok("One result.".into()));
    assert_eq!(
        *host.actions.borrow(),
        [
            Action::Key {
                key: "f".into(),
                modifiers: vec!["cmd".into()]
            },
            Action::Type {
                text: "blue sky".into()
            }
        ]
    );
    assert_eq!(host.requests.borrow().len(), 2);
    assert!(host.reviews.borrow().is_empty());
    assert_eq!(*host.waits.borrow(), [(65, None), (180, None), (65, None)]);
}

#[test]
fn streamed_query_expires_on_bad_focus_missing_literal_stall_or_failed_tail() {
    for (field, query, frozen) in [
        (false, Ok("blue sky"), false),
        (true, Ok("invented"), false),
        (true, Ok("lue"), false),
        (true, Ok("blue sky"), true),
        (true, Err(INTERRUPTED), false),
    ] {
        let mut host = find_host(field, query.map(|s| Command::Query(s.into())));
        host.frozen = frozen;
        assert!(execute(&host, FIND, None).is_err());
        assert_eq!(host.actions.borrow().len(), 1);
    }
    let mut host = find_host(true, Ok(Command::Query("blue sky".into())));
    host.pages[0].search_focused = true;
    assert!(execute(&host, FIND, None).is_err());
    assert!(host.actions.borrow().is_empty());
}

#[test]
fn streamed_navigation_is_literal_unique_and_routine_only() {
    for (goal, name, controls) in [
        ("open Inbox then Invoices", "box", vec![(0, "AXLink box")]),
        (
            "do not open Inbox then Invoices",
            "Inbox",
            vec![(0, "AXLink Inbox")],
        ),
        (
            "open Inbox then Invoices",
            "Inbox",
            vec![(0, "AXLink Inbox"), (1, "AXLink Inbox")],
        ),
        (
            "open Send then Invoices",
            "Send",
            vec![(0, "AXButton Send")],
        ),
    ] {
        let host = Script::new(vec![]).with_pages(vec![page("Mail", &controls)]);
        host.plan.set(Some(sequence(
            Command::Target(name.into()),
            Ok(Command::Target("Invoices".into())),
            None,
        )));
        assert!(execute(&host, &format!("In this window, please {goal}"), None).is_err());
        assert!(host.actions.borrow().is_empty());
    }
}

#[test]
fn invalidation_and_feedback_discard_queued_records() {
    let host = find_host(true, Ok(Command::Query("blue sky".into())));
    let plan = host.plan.take().unwrap();
    let Plan::Sequence(_, _, Some(feed)) = &plan else {
        unreachable!()
    };
    feed.failed.store(true, Ordering::Release);
    host.plan.set(Some(plan));
    assert_eq!(execute(&host, FIND, None), Err(INTERRUPTED));
    assert!(host.actions.borrow().is_empty());
    for hint in [feedback::Hint::Replan, feedback::Hint::Wait] {
        let host = find_host(true, Ok(Command::Query("blue sky".into())));
        host.plan.set(Some(sequence(
            Command::Find,
            Ok(Command::Query("blue sky".into())),
            Some(hint),
        )));
        assert_eq!(execute(&host, FIND, None), Ok("One result.".into()));
        assert!(host.actions.borrow().is_empty());
    }
}

#[test]
fn cancel_or_switch_windows_after_find_prevents_typing() {
    let mut host = find_host(true, Ok(Command::Query("blue sky".into())));
    host.cancel_on_receive = true;
    assert_eq!(execute(&host, FIND, None), Err("stopped"));
    assert_eq!(host.actions.borrow().len(), 1);
    let mut host = find_host(true, Ok(Command::Query("blue sky".into())));
    host.pages[1].window.active = false;
    assert!(execute(&host, FIND, None).is_err());
    assert_eq!(host.actions.borrow().len(), 1);
}

#[test]
fn streamed_literal_still_needs_review_for_a_url() {
    let mut host = find_host(true, Ok(Command::Query("https://example.org".into())));
    host.deny = true;
    assert_eq!(
        execute(&host, "In this window, find https://example.org", None),
        Err("refused")
    );
    assert_eq!(host.reviews.borrow().len(), 1);
    assert_eq!(host.actions.borrow().len(), 1);
}

#[test]
fn streamed_find_cannot_start_from_an_unrelated_goal() {
    let host = find_host(true, Ok(Command::Query("blue sky".into())));
    assert_eq!(
        execute(&host, "In this window, summarize blue sky.", None),
        Err(INTERRUPTED)
    );
    assert!(host.actions.borrow().is_empty());
}

const LOCAL_GOAL: &str = "In this window, open my personal invoices.";

#[test]
fn gated_navigation_checks_the_result_without_a_planner_roundtrip() {
    let mut host =
        Script::new(vec![]).with_pages(vec![invoice_options(), page("Personal invoices", &[])]);
    host.gate = true;
    host.choice = Some(0);
    assert_eq!(
        execute(&host, LOCAL_GOAL, None),
        Ok("Opened “Personal invoices”.".into())
    );
    assert_eq!(*host.actions.borrow(), [Action::Click { index: 34 }]);
    assert!(host.requests.borrow().is_empty());
    assert_eq!(host.observations.get(), 2);
    assert_eq!(
        host.choices.borrow()[0].1,
        ["Personal invoices", "Vendor invoices"]
    );
}

#[test]
fn local_navigation_matches_the_label_without_the_verb() {
    for name in ["HR", "Inbox"] {
        let other = format!("AXLink Open {name}");
        let label = format!("AXLink {name}");
        let mut host = Script::new(vec![]).with_pages(vec![
            page("Mail", &[(1, &other), (2, &label)]),
            page(name, &[]),
        ]);
        host.gate = true;
        host.controls_only = true;
        assert_eq!(
            execute(&host, &format!("In this window open {name}."), None),
            Ok(format!("Opened “{name}”."))
        );
        assert_eq!(*host.actions.borrow(), [Action::Click { index: 2 }]);
        assert!(host.choices.borrow().is_empty());
    }
}

#[test]
fn local_abstention_stops_before_reranking_or_planning() {
    let mut host = Script::new(vec![]).with_pages(vec![invoice_options()]);
    host.gate = true;
    host.controls_only = true;
    assert!(
        execute(&host, LOCAL_GOAL, None)
            .unwrap_err()
            .starts_with("Local navigation")
    );
    assert_eq!(host.choices.borrow().len(), 1);
    assert!(host.requests.borrow().is_empty());
    assert!(host.actions.borrow().is_empty());
}

#[test]
fn abstention_or_unsupported_goal_leaves_the_planner_in_charge() {
    for (enabled, goal, called) in [
        (false, LOCAL_GOAL, false),
        (true, LOCAL_GOAL, true),
        (
            true,
            "In this window, do not open my personal invoices",
            false,
        ),
        (
            true,
            "In this window, open my personal invoices and delete them",
            false,
        ),
        (
            true,
            "In this window, open my invoices. Who sent them?",
            false,
        ),
        (true, "In this window, open send", false),
    ] {
        let mut host =
            Script::new(vec![Step::Ask("Which one?".into())]).with_pages(vec![invoice_options()]);
        host.gate = enabled;
        assert_eq!(
            execute(&host, goal, None),
            Ok("Which one?".into()),
            "{goal}"
        );
        assert_eq!(host.choices.borrow().len(), usize::from(called), "{goal}");
        assert!(host.actions.borrow().is_empty());
        assert_eq!(host.requests.borrow().len(), 1);
    }
}

#[test]
fn cancellation_and_unrelated_destination_prevent_local_success() {
    let mut host = Script::new(vec![]).with_pages(vec![invoice_options()]);
    host.gate = true;
    host.choice = Some(0);
    host.cancel_on_choice = true;
    assert_eq!(execute(&host, LOCAL_GOAL, None), Err("stopped"));
    assert!(host.actions.borrow().is_empty());
    let mut host =
        Script::new(vec![answer()]).with_pages(vec![invoice_options(), page("Outbox", &[])]);
    host.gate = true;
    host.choice = Some(0);
    assert!(execute(&host, LOCAL_GOAL, None).is_err());
    assert_eq!(host.actions.borrow().len(), 1);
}

#[test]
fn shortlist_cannot_hide_a_plausible_alternative() {
    let controls = route::Controls {
        labels: (0..20).map(|i| format!("AXLink {i}")).collect(),
        related: vec![0, 1, 2, 3],
    };
    assert_eq!(
        controls.ballot(&[19, 1, 3, 4, 0, 2], 16),
        Some(vec![1, 3, 0, 2])
    );
    assert_eq!(controls.ballot(&[1, 3, 0, 2], 3), None);
    assert_eq!(controls.ballot(&[0, 1, 2, 2], 16), None);
    assert_eq!(controls.ballot(&[0, 1, 2, 19], 16), None);
    assert_eq!(controls.ballot(&[], 16), None);
}

// Use actual loopback model servers only with an explicit invocation. No
// provider settings, desktop state, microphone or actual input are used.
#[test]
#[ignore = "requires local Kinglet and either its action adapter or dcsnmkr D3.1"]
fn local_control_replay() {
    let api = Gateway::local_controls()
        .unwrap()
        .expect("explicitly enable local control models");
    assert!(api.controls_only() && api.control_gate());
    let mut goal = LOCAL_GOAL.to_owned();
    if let Ok(path) = std::env::var("HYPRDRV_CONTROL_REPLAY_WAV") {
        let report = crate::voice::bench::replay(&path, true).unwrap();
        goal = report["transcript"].as_str().unwrap().to_owned();
        eprintln!(
            "eaRS release to drain acknowledgement {} ms",
            report["release_to_ack_ms"]
        );
        assert!(
            route::quick_target(&goal).is_some(),
            "Speech did not yield a simple navigation command."
        );
    }
    let mut elapsed = Vec::new();
    for run in 0..7 {
        let mut mail = invoice_options();
        for n in 0..22 {
            mail.labels.insert(100 + n, format!("AXLink Folder {n}"));
        }
        let mut host = Script::new(vec![Step::Ask("Fallback".into())])
            .with_pages(vec![mail, page("Personal invoices", &[])]);
        host.gate = true;
        host.controls_only = true;
        host.controls = Some(api.clone());
        let start = Instant::now();
        let reply = execute(&host, &goal, None);
        let ms = start.elapsed().as_secs_f64() * 1000.;
        eprintln!("synthetic desktop, two local models, run {run}: {reply:?} {ms:.1} ms");
        assert_eq!(reply, Ok("Opened “Personal invoices”.".into()));
        assert_eq!(*host.actions.borrow(), [Action::Click { index: 34 }]);
        assert!(host.requests.borrow().is_empty());
        if run > 0 {
            elapsed.push(ms);
        }
    }
    elapsed.sort_by(f64::total_cmp);
    eprintln!(
        "six warm runs, median {:.1} ms",
        (elapsed[2] + elapsed[3]) / 2.
    );
}
