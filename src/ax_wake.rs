//! Disposable AX wake hint for one input. Only the worker's private run-loop
//! mode services this source. Real state still comes from a fresh Cua read.
use std::cell::Cell;
use std::ffi::c_void;
use std::ptr;
use std::time::{Duration, Instant};

use accessibility::AXUIElement;
use accessibility_sys::{
    AXObserverAddNotification, AXObserverCreate, AXObserverGetRunLoopSource, AXObserverRef,
    AXUIElementRef, kAXErrorNotificationUnsupported as UNSUPPORTED, kAXErrorSuccess as SUCCESS,
    kAXFocusedUIElementChangedNotification, kAXFocusedWindowChangedNotification,
    kAXLayoutChangedNotification, kAXSelectedTextChangedNotification, kAXValueChangedNotification,
    kAXWindowCreatedNotification,
};
use core_foundation::base::{CFType, TCFType};
use core_foundation::runloop::{CFRunLoop, CFRunLoopRunResult, CFRunLoopSource};
use core_foundation::string::{CFString, CFStringRef};

use super::Window;

// Both creating the observer and subscribing involve IPC. Do not spend the
// normal first poll interval trying to subscribe to an unresponsive app.
const SETUP_BUDGET: Duration = Duration::from_millis(12);

// An AX application subscription can fire for any window of this PID.
// Deliberately ignore the payload. A spurious wake only checks the already
// approved window sooner. No callback state, borrowed pointers or UI reads.
extern "C" fn wake(_: AXObserverRef, _: AXUIElementRef, _: CFStringRef, _: *mut c_void) {}

pub(super) struct Watch {
    pid: u32,
    window: u64,
    mode: CFString,
    source: CFRunLoopSource,
    _observer: CFType,
}

impl Watch {
    #[allow(unsafe_code)]
    pub(super) fn arm(window: &Window) -> Option<Self> {
        let pid = i32::try_from(window.pid).ok()?;
        if pid <= 0 || window.id == 0 {
            return None;
        }
        let started = Instant::now();
        let app = AXUIElement::application(pid);
        app.set_messaging_timeout(SETUP_BUDGET.as_secs_f32()).ok()?;
        let mut raw = ptr::null_mut();
        // SAFETY: AXObserverCreate writes a retained observer on success.
        // The callback is static and never dereferences any of its arguments.
        if unsafe { AXObserverCreate(pid, wake, &mut raw) } != SUCCESS || raw.is_null() {
            return None;
        }
        // SAFETY: Take the Create retain immediately, including on early returns.
        let observer = unsafe { CFType::wrap_under_create_rule(raw.cast()) };
        let mut subscribed = false;
        for kind in [
            kAXValueChangedNotification,
            kAXFocusedUIElementChangedNotification,
            kAXFocusedWindowChangedNotification,
            kAXWindowCreatedNotification,
            kAXSelectedTextChangedNotification,
            kAXLayoutChangedNotification,
        ] {
            if started.elapsed() >= SETUP_BUDGET {
                break;
            }
            let name = CFString::from_static_string(kind);
            // SAFETY: All three CF objects live through registration. No
            // Rust reference is handed to AX as the callback context.
            match unsafe {
                AXObserverAddNotification(
                    raw,
                    app.as_concrete_TypeRef(),
                    name.as_concrete_TypeRef(),
                    ptr::null_mut(),
                )
            } {
                SUCCESS => subscribed = true,
                UNSUPPORTED => continue,
                _ => break,
            }
        }
        if !subscribed {
            return None;
        }
        // SAFETY: The Get result is borrowed from the live observer. Keep an
        // independent retain so we can explicitly detach before releasing it.
        let raw_source = unsafe { AXObserverGetRunLoopSource(raw) };
        if raw_source.is_null() {
            return None;
        }
        let source = unsafe { CFRunLoopSource::wrap_under_get_rule(raw_source) };
        let mode = CFString::from_static_string("org.byteowlz.hyprdrv.inputChange");
        CFRunLoop::get_current().add_source(&source, mode.as_concrete_TypeRef());
        Some(Self {
            pid: window.pid,
            window: window.id,
            mode,
            source,
            _observer: observer,
        })
    }

    pub(super) fn matches(&self, window: &Window) -> bool {
        (self.pid, self.window) == (window.pid, window.id)
    }

    pub(super) fn wait(&self, millis: u64) -> CFRunLoopRunResult {
        CFRunLoop::run_in_mode(
            self.mode.as_concrete_TypeRef(),
            Duration::from_millis(millis),
            true,
        )
    }
}

impl Drop for Watch {
    fn drop(&mut self) {
        CFRunLoop::get_current().remove_source(&self.source, self.mode.as_concrete_TypeRef());
        // Releasing the AX observer ends its subscriptions.
    }
}

/// A timeout uses the regular poll interval and leaves later intervals armed.
/// Consume only one wake per input so a burst cannot exhaust all verification
/// attempts before the target settles. Broken sources fall back to sleeping.
pub(super) fn wait_once<T>(
    slot: &Cell<Option<T>>,
    poll: impl FnOnce(&T) -> CFRunLoopRunResult,
) -> bool {
    let Some(watch) = slot.take() else {
        return false;
    };
    match poll(&watch) {
        CFRunLoopRunResult::HandledSource => true,
        CFRunLoopRunResult::TimedOut => {
            slot.set(Some(watch));
            true
        }
        CFRunLoopRunResult::Finished | CFRunLoopRunResult::Stopped => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use CFRunLoopRunResult::*;

    #[test]
    fn early_wake_is_one_shot_even_after_a_timeout() {
        let slot = Cell::new(Some(()));
        assert!(wait_once(&slot, |_| TimedOut));
        assert!(wait_once(&slot, |_| HandledSource));
        assert!(!wait_once(&slot, |_| panic!("already consumed")));
    }

    #[test]
    fn empty_or_broken_source_leaves_sleep_to_caller() {
        for failure in [Finished, Stopped] {
            let slot = Cell::new(Some(()));
            assert!(!wait_once(&slot, |_| failure));
            assert!(!wait_once(&slot, |_| panic!("source was discarded")));
        }
    }
}
