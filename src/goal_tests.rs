//! Exercise the real loop with controllable desktop and planner boundaries.
//! No fixture is linked into the shipped app.
use std::cell::{Cell, RefCell};
use std::collections::VecDeque;

use super::*;

struct Script {
    steps: RefCell<VecDeque<Step>>,
    requests: RefCell<Vec<Vec<String>>>,
    actions: RefCell<Vec<Action>>,
    reviews: RefCell<Vec<String>>,
    images: RefCell<Vec<bool>>,
    deny: bool,
    cancelled: Cell<bool>,
    cancel_on_input: bool,
    frozen: bool,
    window_reads: Cell<usize>,
    replace_after: Option<usize>,
}

impl Script {
    fn new(steps: Vec<Step>) -> Self {
        Self {
            steps: RefCell::new(steps.into()),
            requests: RefCell::default(),
            actions: RefCell::default(),
            reviews: RefCell::default(),
            images: RefCell::default(),
            deny: false,
            cancelled: Cell::new(false),
            cancel_on_input: false,
            frozen: false,
            window_reads: Cell::new(0),
            replace_after: None,
        }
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
    fn windows(&self) -> Result<Vec<Window>> {
        let n = self.window_reads.get();
        self.window_reads.set(n + 1);
        if self.replace_after.is_some_and(|limit| n >= limit) {
            let mut reader = window(2);
            reader.active = true;
            return Ok(vec![reader]);
        }
        Ok(vec![window(1), window(2)])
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
        let mut f = Frame::synthetic(window.clone(), format!("state {n} of {}", window.app));
        f.labels.insert(n, "AXButton Search".into());
        f.labels.insert(100, "AXButton Send".into());
        f.focused = Some("AXTextField AXSearchField".into());
        if vision {
            f.image = Some(format!("image {n}"));
        }
        Ok(f)
    }
    fn plan(&self, _: &str, observations: &[String], image: Option<&str>) -> Result<Step> {
        self.requests.borrow_mut().push(observations.to_vec());
        self.images.borrow_mut().push(image.is_some());
        let next = self
            .steps
            .borrow_mut()
            .pop_front()
            .expect("unexpected extra planner call");
        if self.cancel_on_input && matches!(next, Step::Input(_)) {
            self.cancelled.set(true);
        }
        Ok(next)
    }
    fn launch(&self, _: &str) -> Result<String> {
        Ok("app in front".into())
    }
    fn shortcut(&self, _: commands::Action) -> Result<String> {
        panic!("unexpected shortcut")
    }
    fn input(&self, _: &Frame, action: &Action) -> Result<()> {
        self.actions.borrow_mut().push(action.clone());
        Ok(())
    }
    fn review(&self, label: String) -> Result<()> {
        self.reviews.borrow_mut().push(label);
        if self.deny { Err("refused") } else { Ok(()) }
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
    assert_eq!(host.reviews.borrow().len(), 3);
    assert_eq!(*host.images.borrow(), [false, true, true, false, true]);
    let mut denied = Script::new(vec![Step::Observe {
        window: 1,
        vision: true,
    }]);
    denied.deny = true;
    assert_eq!(denied.run(), Err("refused"));
    assert_eq!(*denied.images.borrow(), [false]);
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
fn closing_the_original_window_requires_reobservation_even_after_a_delay() {
    for delay in [false, true] {
        let mut steps = vec![observe(), click(0)];
        if delay {
            steps.push(Step::Wait);
        }
        steps.extend([observe(), answer()]);
        let mut host = Script::new(steps);
        host.replace_after = Some(if delay { 2 } else { 1 });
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
        host.replace_after = Some(1);
        assert!(host.run().is_err());
        assert_eq!(host.actions.borrow().len(), 1);
    }
}
