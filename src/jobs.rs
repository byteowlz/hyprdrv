//! Model workers carry owned request data and one private reply channel.
//! They cannot review actions, use Cua or send UI events. A discarded reply
//! cannot reach another goal. Bound in-flight HTTP even during rapid redirects.
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::mpsc::{self, Receiver};
use std::thread;

use crate::gateway::Gateway;
use crate::goal::{Plan, feedback};
use crate::planner::Step;

use super::Result;

pub(super) struct Pool {
    active: AtomicUsize,
    limit: usize,
}

static PLANS: Pool = Pool::new(4);
pub(super) static DECISIONS: Pool = Pool::new(3);

struct Slot(&'static Pool);

impl Drop for Slot {
    fn drop(&mut self) {
        self.0.active.fetch_sub(1, Ordering::AcqRel);
    }
}

impl Pool {
    const fn new(limit: usize) -> Self {
        Self {
            active: AtomicUsize::new(0),
            limit,
        }
    }

    pub(super) fn spawn<T: Send + 'static>(
        &'static self,
        cancelled: &Arc<AtomicBool>,
        run: impl FnOnce() -> T + Send + 'static,
    ) -> Result<Receiver<T>> {
        if cancelled.load(Ordering::Acquire) {
            return Err(super::CANCEL);
        }
        self.active
            .fetch_update(Ordering::AcqRel, Ordering::Acquire, |n| {
                (n < self.limit).then_some(n + 1)
            })
            .map_err(|_| "Earlier model requests are still finishing. Please try again shortly.")?;
        let slot = Slot(self);
        let cancelled = cancelled.clone();
        let (tx, rx) = mpsc::channel();
        thread::Builder::new()
            .name("hyprdrv inference".into())
            .spawn(move || {
                if cancelled.load(Ordering::Acquire) {
                    return;
                }
                let result = run();
                drop(slot);
                if !cancelled.load(Ordering::Acquire) {
                    let _ = tx.send(result);
                }
            })
            .map_err(|_| "Could not start inference.")?;
        Ok(rx)
    }
}

/// Independent requests share no UI state. Monitor the planner on the
/// desktop thread and take only feedback available for that same turn.
pub(super) struct Turn {
    planner: Receiver<Result<Step>>,
    feedback: Option<Receiver<Option<feedback::Hint>>>,
}

impl Turn {
    pub(super) fn start(
        gateway: &Gateway,
        cancel: &Arc<AtomicBool>,
        goal: &str,
        observations: &[String],
        image: Option<String>,
        outcome: Option<feedback::Evidence>,
    ) -> Result<Self> {
        let api = gateway.clone();
        let goal = goal.to_owned();
        let items = observations.to_vec();
        let planner = PLANS.spawn(cancel, move || api.plan(&goal, &items, image.as_deref()))?;
        let feedback = outcome
            .filter(|_| gateway.control_model().is_some())
            .and_then(|e| {
                let api = gateway.clone();
                DECISIONS.spawn(cancel, move || api.feedback(&e)).ok()
            });
        Ok(Self { planner, feedback })
    }

    pub(super) fn finish(
        self,
        watch: impl FnOnce(&Receiver<Result<Step>>) -> Result<Option<Result<Step>>>,
    ) -> Result<Plan> {
        let Some(step) = watch(&self.planner)? else {
            return Ok(Plan::Changed);
        };
        let hint = self.feedback.and_then(|rx| rx.try_recv().ok()).flatten();
        Ok(Plan::Ready(step?, hint))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    #[test]
    fn late_feedback_and_superseded_plans_expire_together() {
        for changed in [true, false] {
            let (send, planner) = mpsc::channel();
            let (vote, feedback) = mpsc::channel();
            let turn = Turn {
                planner,
                feedback: Some(feedback),
            };
            send.send(Ok(Step::Wait)).unwrap();
            let plan = turn
                .finish(|rx| {
                    let reply = rx.try_recv().unwrap();
                    Ok((!changed).then_some(reply))
                })
                .unwrap();
            assert!(vote.send(Some(feedback::Hint::Complete)).is_err());
            if changed {
                assert!(matches!(plan, Plan::Changed))
            } else {
                assert!(matches!(plan, Plan::Ready(Step::Wait, None)));
            }
        }
    }

    #[test]
    fn cancelled_work_is_bounded_and_cannot_reach_a_replacement() {
        static POOL: Pool = Pool::new(2);
        let old = Arc::new(AtomicBool::new(false));
        let next = Arc::new(AtomicBool::new(false));
        let (started, running) = mpsc::channel();
        let (release, stalled) = mpsc::channel();
        let first = POOL
            .spawn(&old, move || {
                started.send(()).unwrap();
                stalled.recv_timeout(Duration::from_secs(3)).unwrap();
                "discard"
            })
            .unwrap();
        running.recv_timeout(Duration::from_secs(2)).unwrap();
        old.store(true, Ordering::Release);
        assert!(POOL.spawn(&old, || "never").is_err());
        let (send, wait) = mpsc::channel();
        let second = POOL
            .spawn(&next, move || {
                wait.recv_timeout(Duration::from_secs(3)).unwrap()
            })
            .unwrap();
        assert!(POOL.spawn(&next, || "over limit").is_err());
        send.send("fresh").unwrap();
        assert_eq!(
            second.recv_timeout(Duration::from_secs(2)).unwrap(),
            "fresh"
        );
        release.send(()).unwrap();
        assert!(matches!(
            first.recv_timeout(Duration::from_secs(2)),
            Err(mpsc::RecvTimeoutError::Disconnected)
        ));
        assert_eq!(POOL.active.load(Ordering::Acquire), 0);
    }
}
