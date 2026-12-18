//! Watch the approved window while a model request is in flight. AX objects,
//! input handles and the live frame stay on the desktop worker.
use std::sync::mpsc::{Receiver, RecvTimeoutError};
use std::time::{Duration, Instant};

use super::{Driver, Frame, Result, STALE, Window, ax_wake};

// The reply channel wakes immediately. Even without notifications we check
// cancellation regularly and sample the same window on a slower timer.
const SLICE: Duration = Duration::from_millis(24);
const LIMIT: Duration = Duration::from_secs(32);
const UNAVAILABLE: &str = "The model worker did not return a result.";

impl Driver {
    /// None means the evidence changed and the caller must discard this
    /// request. Even an unchanged read supersedes old Cua element tokens.
    pub(crate) fn await_reply<T>(
        &self,
        current: Option<&mut Frame>,
        rx: &Receiver<T>,
        check: impl Fn() -> Result<()>,
    ) -> Result<Option<T>> {
        let alive = || {
            self.alive()?;
            check()
        };
        alive()?;
        if current
            .as_ref()
            .is_some_and(|frame| !frame.current(self.latest.get()))
        {
            return Err(STALE);
        }
        self.wake.set(None);
        let mut watch = current
            .as_ref()
            .and_then(|frame| ax_wake::Watch::arm(&frame.window));
        monitor(
            current,
            rx,
            alive,
            || ax_wake::pending(&mut watch),
            |window| {
                self.preview
                    .borrow()
                    .as_ref()
                    .is_some_and(|p| p.matches(window) && p.settled())
            },
            |window, vision| {
                let mut observed = self.observe(window, vision)?;
                // observe() verifies the exact target and its focus handle. Its
                // Window is a copy of the input, so renew the frontmost flag too.
                observed.window = pinned(self.windows_for(Some(window.pid))?, window)?;
                Ok(observed)
            },
        )
    }
}

fn pinned(windows: Vec<Window>, target: &Window) -> Result<Window> {
    windows
        .into_iter()
        .find(|w| w.same_target(target))
        .ok_or(STALE)
}

// Keep full Cua reads infrequent even if AX notifications arrive in bursts.
// The window preview is independent. Measure delays after slow AX walks.
fn due(age: Duration, vision: bool, hinted: bool) -> bool {
    let ms = match (vision, hinted) {
        (false, true) => 120,
        (false, false) => 500,
        (true, true) => 600,
        (true, false) => 1000,
    };
    age >= Duration::from_millis(ms)
}

fn monitor<T>(
    mut current: Option<&mut Frame>,
    rx: &Receiver<T>,
    check: impl Fn() -> Result<()>,
    mut hinted: impl FnMut() -> bool,
    mut settled: impl FnMut(&Window) -> bool,
    mut read: impl FnMut(&Window, bool) -> Result<Frame>,
) -> Result<Option<T>> {
    let start = Instant::now();
    let mut last = start;
    let mut dirty = false;
    let alive = || {
        check()?;
        if start.elapsed() >= LIMIT {
            return Err(UNAVAILABLE);
        }
        Ok(())
    };
    loop {
        alive()?;
        let reply = match rx.recv_timeout(SLICE) {
            Ok(reply) => Some(reply),
            Err(RecvTimeoutError::Timeout) => None,
            Err(RecvTimeoutError::Disconnected) => return Err(UNAVAILABLE),
        };
        alive()?;
        if let Some(frame) = current.as_deref_mut() {
            dirty |= hinted();
            let vision = frame.image.is_some();
            // Always validate a ready answer, including fast responses and
            // applications that never publish accessibility notifications.
            if reply.is_some()
                || due(last.elapsed(), vision, dirty)
                || (vision
                    && last.elapsed() >= Duration::from_millis(120)
                    && settled(&frame.window))
            {
                let fresh = read(&frame.window, vision)?;
                alive()?;
                if !fresh.window.same_target(&frame.window) || fresh.image.is_some() != vision {
                    return Err(STALE);
                }
                let changed = invalidated(frame, &fresh);
                *frame = fresh;
                if changed {
                    return Ok(None);
                }
                if reply.is_none()
                    && let Ok(result) = rx.try_recv()
                {
                    alive()?;
                    return Ok(Some(result));
                }
                dirty = false;
                last = Instant::now();
            }
        }
        if reply.is_some() {
            return Ok(reply);
        }
    }
}

fn invalidated(a: &Frame, b: &Frame) -> bool {
    a.window != b.window
        || a.title != b.title
        || a.tree_revision != b.tree_revision
        || a.controls_incomplete != b.controls_incomplete
        || a.size != b.size
        || a.changed_from(b)
        // The text projection omits metadata such as hidden link URLs.
        // Match the same control identity as dispatch, ignoring token churn.
        || a.elements.len() != b.elements.len()
        || a.elements.keys().any(|&i| a.token(b, i).is_err())
}

#[cfg(test)]
mod tests {
    use std::cell::Cell;
    use std::sync::mpsc;

    use super::*;
    use crate::cua::{SECURE, STOP, decode};

    fn frame() -> Frame {
        Frame::synthetic(
            Window {
                pid: 7,
                id: 21,
                app: "Reader".into(),
                bundle: "example.reader".into(),
                active: true,
            },
            "Page 1".into(),
        )
    }

    fn reply() -> Receiver<u8> {
        let (tx, rx) = mpsc::channel();
        tx.send(7).unwrap();
        rx
    }

    #[test]
    fn no_frame_means_no_window_read_even_when_the_model_is_ready() {
        let answer = monitor(
            None,
            &reply(),
            || Ok(()),
            || panic!("no observer"),
            |_| false,
            |_, _| panic!("no capture"),
        );
        assert_eq!(answer, Ok(Some(7)));
    }

    #[test]
    fn coalesces_bursts_and_polls_quiet_apps_less_often_in_visual_mode() {
        let elapsed = Duration::from_millis;
        assert!(!due(elapsed(100), false, true));
        assert!(due(elapsed(120), false, true));
        assert!(!due(elapsed(120), false, false));
        assert!(due(elapsed(500), false, false));
        assert!(!due(elapsed(500), true, true));
        assert!(due(elapsed(600), true, true));
        assert!(!due(elapsed(600), true, false));
        assert!(due(elapsed(1000), true, false));
    }

    #[test]
    fn notification_alone_cannot_discard_a_reply_and_handles_are_renewed() {
        let mut f = frame();
        let reply = monitor(
            Some(&mut f),
            &reply(),
            || Ok(()),
            || true,
            |_| false,
            |w, vision| {
                assert_eq!(w.id, 21);
                assert!(!vision);
                let mut fresh = frame();
                fresh.revision = 42;
                Ok(fresh)
            },
        );
        assert_eq!(reply, Ok(Some(7)));
        assert_eq!(f.revision, 42);
    }

    #[test]
    fn changed_evidence_interrupts_a_still_pending_request() {
        let (_tx, rx) = mpsc::channel::<u8>();
        let mut f = frame();
        let answer = monitor(
            Some(&mut f),
            &rx,
            || Ok(()),
            || true,
            |_| panic!("AX alone never polls previews"),
            |_, vision| {
                assert!(!vision);
                let mut new = frame();
                new.text = "Page 2".into();
                Ok(new)
            },
        );
        assert_eq!(answer, Ok(None));
        assert_eq!(f.text, "Page 2");
    }

    #[test]
    fn same_window_can_lose_focus_even_without_an_ax_event() {
        let mut f = frame();
        let answer = monitor(
            Some(&mut f),
            &reply(),
            || Ok(()),
            || false,
            |_| false,
            |w, _| {
                let mut fresh = frame();
                let mut background = w.clone();
                background.active = false;
                fresh.window = pinned(vec![background], w)?;
                Ok(fresh)
            },
        );
        assert_eq!(answer, Ok(None));
        assert!(!f.window.active);
    }

    #[test]
    fn visual_comparison_requires_prior_approval_and_exact_window() {
        let mut f = frame();
        f.image = Some("image one".into());
        let reply = monitor(
            Some(&mut f),
            &reply(),
            || Ok(()),
            || false,
            |_| false,
            |w, vision| {
                assert_eq!(w.id, 21);
                assert!(vision);
                let mut fresh = frame();
                fresh.image = Some("image two".into());
                Ok(fresh)
            },
        );
        assert_eq!(reply, Ok(None));
        assert_eq!(f.image.as_deref(), Some("image two"));
    }

    #[test]
    fn preview_wakes_visual_reads_but_only_cua_can_invalidate_the_reply() {
        for changed in [false, true] {
            let mut f = frame();
            f.image = Some("before".into());
            let (tx, rx) = mpsc::channel();
            let hinted = Cell::new(false);
            let result = monitor(
                Some(&mut f),
                &rx,
                || Ok(()),
                || false,
                |window| {
                    assert_eq!(window.id, 21);
                    hinted.set(true);
                    true
                },
                |_, vision| {
                    assert!(vision && hinted.get());
                    let mut fresh = frame();
                    fresh.image = Some(if changed { "after" } else { "before" }.into());
                    fresh.revision = 8;
                    tx.send(7).unwrap();
                    Ok(fresh)
                },
            );
            assert_eq!(result, Ok((!changed).then_some(7)));
            assert_eq!(f.revision, 8);
        }
    }

    #[test]
    fn scope_drift_secure_fields_and_cancellation_drop_the_reply() {
        let mut f = frame();
        for case in 0..5 {
            let cancelled = Cell::new(false);
            let answer = monitor(
                Some(&mut f),
                &reply(),
                || if cancelled.get() { Err(STOP) } else { Ok(()) },
                || false,
                |_| false,
                |_, _| {
                    let mut obs = frame();
                    match case {
                        0 => obs.window.id += 1,
                        1 => obs.window.bundle.push('x'),
                        2 => obs.image = Some("unexpected".into()),
                        3 => return Err(SECURE),
                        _ => cancelled.set(true),
                    }
                    Ok(obs)
                },
            );
            assert_eq!(
                answer,
                Err(match case {
                    3 => SECURE,
                    4 => STOP,
                    _ => STALE,
                })
            );
            assert!(f.image.is_none());
            assert_eq!(f.window, frame().window);
        }
    }

    #[test]
    fn pending_reads_do_not_revive_consumed_or_expired_handles() {
        let mut f = frame();
        assert!(!f.current(0));
        f.revision = 42;
        assert!(f.current(42));
        assert!(!f.current(0));
        assert!(!f.current(43));
        f.captured -= Duration::from_secs(151);
        assert!(!f.current(42));
    }

    #[test]
    fn a_reply_arriving_during_a_slow_read_needs_no_second_capture() {
        let (tx, rx) = mpsc::channel();
        let mut f = frame();
        let mut reads = 0;
        let answer = monitor(
            Some(&mut f),
            &rx,
            || Ok(()),
            || true,
            |_| false,
            |_, _| {
                reads += 1;
                tx.send(7).unwrap();
                Ok(frame())
            },
        );
        assert_eq!(answer, Ok(Some(7)));
        assert_eq!(reads, 1);
    }

    #[test]
    fn cancellation_and_disconnect_skip_capture() {
        let mut f = frame();
        let result = monitor(
            Some(&mut f),
            &reply(),
            || Err(STOP),
            || panic!("cancelled"),
            |_| false,
            |_, _| panic!("cancelled"),
        );
        assert_eq!(result, Err(STOP));
        let (tx, rx) = mpsc::channel::<u8>();
        drop(tx);
        let result = monitor(
            Some(&mut f),
            &rx,
            || Ok(()),
            || panic!("disconnected"),
            |_| false,
            |_, _| panic!("disconnected"),
        );
        assert_eq!(result, Err(UNAVAILABLE));
    }

    #[test]
    fn changing_only_a_token_is_safe_but_changing_a_link_is_not() {
        let link = |token: &str, url: &str| {
            let mut f = frame();
            let view = serde_json::json!({
                "pid": 7, "window_id": 21,
                "elements":[{"element_index":12,"depth":3,"role":"AXLink",
                    "label":"Read","url":url,"element_token":token}]});
            f.project(decode(&view.to_string()).unwrap()).unwrap();
            f
        };
        let before = link("s01234567:12", "https://example.org/a");
        assert!(!invalidated(
            &before,
            &link("s76543210:12", "https://example.org/a")
        ));
        let after = link("s76543210:12", "https://example.org/b");
        assert_eq!(before.text, after.text);
        assert!(invalidated(&before, &after));
    }
}
