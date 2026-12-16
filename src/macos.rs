//! Worker-local Accessibility state. A session pins one concrete window. Never
//! follow focus into another window, even one in the same app at the same origin.
use std::cell::Cell;
use std::collections::VecDeque;
use std::time::{Duration, Instant};

use accessibility::{AXUIElement, AXUIElementAttributes as _};
use accessibility_sys::{
    kAXErrorAPIDisabled as AX_DISABLED, kAXErrorCannotComplete as AX_TIMEOUT_ERROR,
    kAXErrorInvalidUIElement as AX_INVALID,
};
use macos_accessibility_client::accessibility::application_is_trusted;
use objc2_app_kit::NSWorkspace;

use crate::model::{Control, FocusCheck, Problem, Rect};

use geometry::frame_of;

const AX_TIMEOUT: f32 = 0.08;
const SCAN_BUDGET: Duration = Duration::from_millis(1200);
const MAX_NODES: usize = 2048;
const MAX_DEPTH: usize = 24;
pub(crate) const MAX_CONTROLS: usize = 256;

pub struct Window {
    pid: u32,
    app: AXUIElement,
    window: AXUIElement,
    frame: Rect,
    focus_token: Cell<Option<u64>>,
    check_focus: FocusCheck,
}

impl Window {
    pub fn front_pid() -> Result<u32, Problem> {
        let process = NSWorkspace::sharedWorkspace()
            .frontmostApplication()
            .ok_or(Problem::Unavailable)?
            .processIdentifier();
        let pid = u32::try_from(process).map_err(|_| Problem::Unavailable)?;
        if pid == 0 || pid == std::process::id() {
            return Err(Problem::Unavailable);
        }
        Ok(pid)
    }

    pub fn open(pid: u32, check_focus: FocusCheck) -> Result<Self, Problem> {
        if !application_is_trusted() {
            return Err(Problem::Permission);
        }
        let app = AXUIElement::application(pid as i32);
        app.set_messaging_timeout(AX_TIMEOUT).map_err(ax_error)?;
        let window = app.focused_window().map_err(ax_error)?;
        window.set_messaging_timeout(AX_TIMEOUT).map_err(ax_error)?;
        let frame = frame_of(&window).ok_or(Problem::Unavailable)?;
        let pin = Self {
            pid,
            app,
            window,
            frame,
            focus_token: Cell::new(None),
            check_focus,
        };
        pin.check()?;
        Ok(pin)
    }

    pub fn frame(&self) -> Rect {
        self.frame
    }

    pub fn check(&self) -> Result<(), Problem> {
        if !bool::from(self.app.frontmost().map_err(ax_error)?)
            || self.app.focused_window().map_err(ax_error)? != self.window
            || frame_of(&self.window) != Some(self.frame)
        {
            return Err(Problem::Changed);
        }
        Ok(())
    }

    pub fn scan(
        &self,
        generation: u64,
        cancelled: impl Fn() -> bool,
    ) -> Result<Vec<Control>, Problem> {
        self.scan_with_buttons(generation, cancelled, |_, _| {})
    }

    // Keep platform references on the worker. The guide still receives only
    // the plain snapshot, while navigation can bind a particular observation.
    pub(crate) fn scan_with_buttons(
        &self,
        generation: u64,
        cancelled: impl Fn() -> bool,
        mut observe: impl FnMut(&Control, &AXUIElement),
    ) -> Result<Vec<Control>, Problem> {
        let until = Instant::now() + SCAN_BUDGET;
        let checkpoint = || {
            if cancelled() {
                Err(Problem::Cancelled)
            } else if Instant::now() >= until {
                Err(Problem::Timeout)
            } else {
                Ok(())
            }
        };
        checkpoint()?;
        self.check()?;
        checkpoint()?;
        let token = (self.check_focus)(self.pid, generation, self.frame)?;
        checkpoint()?;
        bind_token(&self.focus_token, token)?;
        self.check()?;
        checkpoint()?;

        // Limit queued references as well as work. Breadth first keeps toolbars
        // reachable even in applications with very deep document subtrees.
        let mut pending = VecDeque::from([(self.window.clone(), 0)]);
        let mut controls = Vec::new();
        let mut visited: usize = 0;
        while let Some((node, depth)) = pending.pop_front() {
            checkpoint()?;
            visited += 1;
            if visited.is_multiple_of(64) {
                self.check()?;
            }
            if depth > 0 {
                node.set_messaging_timeout(AX_TIMEOUT).map_err(ax_error)?;
                let Ok(role) = node.role() else { continue };
                let role = role.to_string();
                if excluded(&role) {
                    continue;
                }
                if candidate(&role) {
                    checkpoint()?;
                    if let Some(control) = self.control(&node) {
                        if role == "AXButton" {
                            observe(&control, &node);
                        }
                        controls.push(control);
                        if controls.len() == MAX_CONTROLS {
                            break;
                        }
                    }
                }
            }
            let remaining = MAX_NODES - visited - pending.len();
            if depth < MAX_DEPTH && remaining > 0 {
                checkpoint()?;
                if let Ok(children) = node.children() {
                    pending.extend(
                        children
                            .iter()
                            .take(remaining)
                            .map(|child| ((*child).clone(), depth + 1)),
                    );
                }
            }
        }
        checkpoint()?;
        self.check()?;
        checkpoint()?;
        Ok(controls)
    }

    pub(crate) fn matches_button(&self, node: &AXUIElement, expected: &Control) -> bool {
        node.role().is_ok_and(|v| v == "AXButton")
            && self.control(node).as_ref() == Some(expected)
            && frame_of(node) == Some(expected.frame)
    }

    // Read names only on enabled controls belonging to the original window.
    fn control(&self, node: &AXUIElement) -> Option<Control> {
        if node.window().ok()? != self.window || !bool::from(node.enabled().ok()?) {
            return None;
        }
        if node.subrole().is_ok_and(|s| excluded(&s.to_string())) {
            return None;
        }
        let frame = frame_of(node)?;
        if !self.frame.contains(frame.center()) {
            return None;
        }
        let frame = self.frame.intersect(&frame)?;
        let mut labels = [node.title(), node.description()]
            .into_iter()
            .filter_map(Result::ok)
            .filter(|s| s.char_len() <= 192)
            .filter_map(|s| clean_label(&s.to_string()));
        let name = labels.next()?;
        let keywords = labels.filter(|s| *s != name).collect();
        Some(Control {
            name,
            keywords,
            frame,
        })
    }
}

// Additional focus evidence is optional. Its absence cannot erase an earlier
// observation or move the mandatory AX window pin.
fn bind_token(pin: &Cell<Option<u64>>, token: Option<u64>) -> Result<(), Problem> {
    if let Some(token) = token {
        if pin.get().is_some_and(|previous| previous != token) {
            return Err(Problem::Changed);
        }
        pin.set(Some(token));
    }
    Ok(())
}

fn ax_error(error: accessibility::Error) -> Problem {
    match error {
        accessibility::Error::Ax(AX_DISABLED) => Problem::Permission,
        accessibility::Error::Ax(AX_TIMEOUT_ERROR) => Problem::Timeout,
        accessibility::Error::Ax(AX_INVALID) => Problem::Changed,
        _ => Problem::Unavailable,
    }
}

mod geometry {
    use accessibility::{AXAttribute, AXUIElement};
    use accessibility_sys::{
        AXValueGetType, AXValueGetTypeID, AXValueGetValue, AXValueRef, kAXValueTypeCGPoint,
        kAXValueTypeCGSize,
    };
    use core_foundation::base::{CFType, TCFType};
    use core_foundation::string::CFString;
    use core_graphics_types::geometry::{CGPoint, CGSize};

    use super::Rect;

    pub(super) fn frame_of(node: &AXUIElement) -> Option<Rect> {
        let position = node
            .attribute(&AXAttribute::new(&CFString::from_static_string(
                "AXPosition",
            )))
            .ok()?;
        let size = node
            .attribute(&AXAttribute::new(&CFString::from_static_string("AXSize")))
            .ok()?;
        decode(&position, &size)
    }

    #[allow(unsafe_code)]
    fn decode(position: &CFType, size: &CFType) -> Option<Rect> {
        let mut origin = CGPoint::default();
        let mut extent = CGSize::default();
        // SAFETY: Both borrowed objects remain retained. Check their CF types
        // before treating them as AXValue, then require the exact matching
        // geometry tag before writing into each distinct repr(C) output.
        unsafe {
            if position.type_of() != AXValueGetTypeID() || size.type_of() != AXValueGetTypeID() {
                return None;
            }
            let point = position.as_CFTypeRef() as AXValueRef;
            let dimensions = size.as_CFTypeRef() as AXValueRef;
            if AXValueGetType(point) != kAXValueTypeCGPoint
                || AXValueGetType(dimensions) != kAXValueTypeCGSize
                || !AXValueGetValue(point, kAXValueTypeCGPoint, (&raw mut origin).cast())
                || !AXValueGetValue(dimensions, kAXValueTypeCGSize, (&raw mut extent).cast())
            {
                return None;
            }
        }
        valid_frame(origin, extent)
    }

    fn valid_frame(origin: CGPoint, extent: CGSize) -> Option<Rect> {
        let CGPoint { x, y } = origin;
        let CGSize { width, height } = extent;
        (width > 0.
            && height > 0.
            && [x, y, x + width, y + height]
                .into_iter()
                .all(f64::is_finite))
        .then(|| Rect::new(x, y, width, height))
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        #[test]
        fn reject_non_geometry_core_foundation_values() {
            let other = CFString::new("unrelated").as_CFType();
            assert!(decode(&other, &other).is_none());
        }

        #[test]
        fn geometry_keeps_negative_screen_origins_but_requires_real_area() {
            let p = CGPoint::new(-152.5, 28.0);
            assert_eq!(
                valid_frame(p, CGSize::new(72., 18.)),
                Some(Rect::new(-152.5, 28., 72., 18.))
            );
            assert!(valid_frame(p, CGSize::new(0., 18.)).is_none());
            assert!(valid_frame(p, CGSize::new(72., f64::NAN)).is_none());
        }
    }
}

fn excluded(role: &str) -> bool {
    matches!(
        role,
        "AXSecureTextField"
            | "AXTextField"
            | "AXSearchField"
            | "AXTextArea"
            | "AXTextEditor"
            | "AXComboBox"
            | "AXStaticText"
            | "AXWindow"
            | "AXApplication"
    )
}

fn candidate(role: &str) -> bool {
    matches!(
        role,
        "AXButton"
            | "AXToolbarButton"
            | "AXMenuButton"
            | "AXPopUpButton"
            | "AXRadioButton"
            | "AXCheckBox"
            | "AXSwitch"
            | "AXSlider"
            | "AXTab"
            | "AXLink"
            | "AXMenuItem"
    )
}

fn clean_label(raw: &str) -> Option<String> {
    let text = raw.split_whitespace().collect::<Vec<_>>().join(" ");
    (!text.is_empty() && text.chars().count() <= 96 && !text.chars().any(char::is_control))
        .then_some(text)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_interactive_controls_supply_names() {
        for role in [
            "AXSecureTextField",
            "AXTextField",
            "AXTextArea",
            "AXWindow",
            "AXStaticText",
        ] {
            assert!(excluded(role));
            assert!(!candidate(role));
        }
        assert!(!candidate("AXUnknown"));
        assert!(candidate("AXButton"));
    }

    #[test]
    fn empty_and_oversized_labels_are_discarded() {
        assert_eq!(
            clean_label("  Export\n PDF ").as_deref(),
            Some("Export PDF")
        );
        assert!(clean_label("  ").is_none());
        assert!(clean_label(&"q".repeat(97)).is_none());
    }

    #[test]
    fn no_evidence_does_not_replace_the_first_window_identity() {
        let token = Cell::new(None);
        assert!(bind_token(&token, Some(44)).is_ok());
        assert!(bind_token(&token, None).is_ok());
        assert!(matches!(
            bind_token(&token, Some(45)),
            Err(Problem::Changed)
        ));
        assert_eq!(token.get(), Some(44));
    }
}
