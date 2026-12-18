//! Explicit CLI measurements. The only task dispatched here is Calculator.
//! The schedule probe stops before opening an app or reading an account.
use std::sync::mpsc::{Receiver, RecvTimeoutError};
use std::time::{Duration, Instant};

use core_foundation::runloop::{CFRunLoop, kCFRunLoopDefaultMode};
use objc2_app_kit::NSWorkspace;
use serde_json::{Value, json};

use super::{Services, Task, Update, commands, foreground, schedule};

const OPEN: &str = "Open Calculator";
const BUNDLE: &str = "com.apple.calculator";
const QUESTION: &str = "What’s on my schedule today?";
const POLL: Duration = Duration::from_millis(5);

fn ms(started: Instant) -> f64 {
    started.elapsed().as_micros() as f64 / 1000.0
}

pub(crate) fn schedule_only() -> Result<(), String> {
    let start = Instant::now();
    if !commands::resolve(QUESTION).is_some_and(|action| action.is_schedule()) {
        return Err("The fixed schedule question has no local route.".into());
    }
    let routing_ms = ms(start);
    let select = Instant::now();
    let _source = schedule::sources()
        .first()
        .copied()
        .ok_or("No calendar source.")?;
    let selection_ms = ms(select);
    let total_ms = ms(start);
    println!(
        "{}",
        json!({
            "benchmark":"schedule_source_selection_only",
            "command_routing_ms":routing_ms,
            "source_selection_ms":selection_ms,
            "elapsed_ms":total_ms,
            "calendar_opened":false,
            "calendar_read":false
        })
    );
    Ok(())
}

#[allow(unsafe_code)]
fn calculator_frontmost() -> bool {
    // NSWorkspace publishes changes on the main run loop. This CLI does
    // not run the overlay's event loop, so service pending changes here.
    // SAFETY: CoreFoundation provides the immutable process-wide mode.
    CFRunLoop::run_in_mode(unsafe { kCFRunLoopDefaultMode }, Duration::ZERO, false);
    foreground().as_deref() == Some(BUNDLE)
}

pub(crate) fn calculator(services: Services) -> Result<(), String> {
    if commands::resolve(OPEN).and_then(|action| action.bundle()) != Some(BUNDLE) {
        return Err("The fixed Calculator command has no local route.".into());
    }
    if foreground().as_deref() == Some("com.apple.loginwindow") {
        return Err("Unlock this Mac to measure foreground activation. Nothing launched.".into());
    }
    let frontmost = calculator_frontmost();
    let apps = NSWorkspace::sharedWorkspace().runningApplications();
    let running = frontmost
        || (0..apps.count()).any(|i| {
            apps.objectAtIndex(i)
                .bundleIdentifier()
                .is_some_and(|id| id.to_string() == BUNDLE)
        });

    let started = Instant::now();
    let task = Task::start(OPEN.to_owned(), services, None)?;
    let (report, outcome) = measure(
        &task.events,
        started,
        Duration::from_secs(5),
        running,
        frontmost,
        calculator_frontmost,
    );
    println!("{report}");
    outcome.map_err(str::to_owned)
}

fn measure(
    events: &Receiver<Update>,
    started: Instant,
    timeout: Duration,
    running: bool,
    frontmost: bool,
    mut is_front: impl FnMut() -> bool,
) -> (Value, super::Result<()>) {
    let mut status_ms = None;
    let mut observed_ms = None;
    let result = loop {
        let remaining = timeout.saturating_sub(started.elapsed());
        if remaining.is_zero() {
            break Err("Calculator benchmark timed out.");
        }
        let done = match events.recv_timeout(remaining.min(POLL)) {
            Ok(Update::Working(_)) => {
                // Receipt time of a status message, before any guarantee of dispatch.
                status_ms.get_or_insert_with(|| ms(started));
                false
            }
            Ok(Update::Review(_)) => break Err("Unexpected review. Benchmark cancelled."),
            Ok(Update::Answer(Err(_), _)) => break Err("Calculator task failed."),
            Ok(Update::Answer(Ok(_), _)) => true,
            Err(RecvTimeoutError::Disconnected) => break Err("Calculator worker stopped."),
            Err(RecvTimeoutError::Timeout) => false,
        };
        let now_front = is_front();
        if now_front && !frontmost {
            observed_ms.get_or_insert_with(|| ms(started));
        }
        if done {
            break now_front
                .then_some(())
                .ok_or("Could not verify Calculator in front.");
        }
    };
    let elapsed_ms = ms(started);
    let report = json!({
        "benchmark":"calculator_foreground",
        "already_running":running,
        "already_frontmost":frontmost,
        "first_status_ms":status_ms,
        "verified_foreground_ms":observed_ms.filter(|_|result.is_ok()),
        "foreground_verified":result.is_ok(),
        "elapsed_ms":elapsed_ms
    });
    (report, result)
}

#[cfg(test)]
mod tests {
    use std::sync::mpsc;

    use super::*;

    #[test]
    fn both_fixed_commands_resolve_without_inference() {
        assert_eq!(commands::resolve(OPEN).unwrap().bundle(), Some(BUNDLE));
        assert!(commands::resolve(QUESTION).unwrap().is_schedule());
    }

    #[test]
    fn status_and_worker_success_cannot_verify_the_foreground() {
        let (tx, rx) = mpsc::channel();
        tx.send(Update::Working("private status".into())).unwrap();
        tx.send(Update::Answer(Ok("private answer".into()), None))
            .unwrap();
        let (report, outcome) = measure(
            &rx,
            Instant::now(),
            Duration::from_secs(1),
            true,
            false,
            || false,
        );
        assert!(outcome.is_err());
        assert!(report["first_status_ms"].is_number());
        assert_eq!(report["foreground_verified"], false);
        assert!(report["verified_foreground_ms"].is_null());
        assert!(!report.to_string().contains("private"));
    }

    #[test]
    fn an_already_active_app_has_no_activation_latency() {
        for active in [false, true] {
            let (tx, rx) = mpsc::channel();
            tx.send(Update::Answer(Ok(String::new()), None)).unwrap();
            let (report, outcome) = measure(
                &rx,
                Instant::now(),
                Duration::from_secs(1),
                true,
                active,
                || true,
            );
            outcome.unwrap();
            assert!(report["first_status_ms"].is_null());
            assert_eq!(report["verified_foreground_ms"].is_null(), active);
            assert_eq!(report["foreground_verified"], true);
        }
    }

    #[test]
    fn expired_probe_does_not_query_the_desktop() {
        let (_tx, rx) = mpsc::channel();
        let (_, outcome) = measure(&rx, Instant::now(), Duration::ZERO, false, false, || {
            panic!("late poll")
        });
        assert!(outcome.is_err());
    }
}
