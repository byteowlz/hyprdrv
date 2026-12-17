//! Worker-local navigation in a single, pinned Mac window. Resolve fixed
//! native operations twice, keeping the original AX handle across review.
use std::cell::RefCell;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::{Duration, Instant};

use accessibility::{AXAttribute, AXUIElement, AXUIElementAttributes as _};
use accessibility_sys::{
    kAXDecrementAction, kAXErrorAttributeUnsupported as MISSING, kAXErrorNoValue as EMPTY,
    kAXFocusedUIElementAttribute, kAXIncrementAction, kAXMenuBarAttribute,
    kAXMenuItemCmdCharAttribute, kAXMenuItemCmdGlyphAttribute, kAXPressAction,
    kAXVerticalScrollBarAttribute,
};
use core_foundation::number::CFNumber;
use core_foundation::string::CFString;
use objc2_app_kit::NSWorkspace;

use crate::macos::Window;
use crate::model::{Control, FocusCheck, Problem, Rect};

const UNSUPPORTED: &str = "This window does not offer that navigation action.";
const CHANGED: &str = "Window or control changed. Try again.";
const TIMEOUT: &str = "The app took too long to respond.";
const AX_TIMEOUT: f32 = 0.08;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Move {
    ScrollDown,
    ScrollUp,
    NextTab,
    PreviousTab,
    ZoomIn,
    ZoomOut,
    Back,
    Forward,
}

impl Move {
    fn operation(self) -> &'static str {
        match self {
            Self::ScrollDown => kAXIncrementAction,
            Self::ScrollUp => kAXDecrementAction,
            _ => kAXPressAction,
        }
    }

    fn menu(self) -> Option<(&'static [&'static str], &'static [&'static str])> {
        const TABS: &[&str] = &["Window", "Fenster", "Tab", "Tabs"];
        const VIEW: &[&str] = &["View", "Darstellung", "Ansicht"];
        const HISTORY: &[&str] = &[
            "History",
            "Verlauf",
            "Go",
            "Gehe zu",
            "Navigate",
            "Navigieren",
        ];
        match self {
            Self::NextTab => Some((
                TABS,
                &[
                    "Next Tab",
                    "Select Next Tab",
                    "Show Next Tab",
                    "Nächster Tab",
                    "Nächsten Tab auswählen",
                    "Nächsten Tab anzeigen",
                ],
            )),
            Self::PreviousTab => Some((
                TABS,
                &[
                    "Previous Tab",
                    "Select Previous Tab",
                    "Show Previous Tab",
                    "Vorheriger Tab",
                    "Vorherigen Tab auswählen",
                    "Vorherigen Tab anzeigen",
                ],
            )),
            Self::ZoomIn => Some((VIEW, &["Zoom In", "Vergrößern", "Einzoomen"])),
            Self::ZoomOut => Some((VIEW, &["Zoom Out", "Verkleinern", "Auszoomen"])),
            Self::Back => Some((HISTORY, &["Back", "Zurück"])),
            Self::Forward => Some((HISTORY, &["Forward", "Vorwärts"])),
            Self::ScrollDown | Self::ScrollUp => None,
        }
    }
}

enum Prepared {
    Navigation(Move, AXUIElement),
    Button(Control, AXUIElement),
}

pub(crate) struct Target {
    pid: u32,
    name: String,
    generation: u64,
    app: AXUIElement,
    window: Window,
    cancel: Option<Arc<AtomicBool>>,
    buttons: RefCell<Vec<(Control, AXUIElement)>>,
    prepared: RefCell<Option<Prepared>>,
}

impl Target {
    pub(crate) fn pin(check: FocusCheck) -> Result<Self, &'static str> {
        static NEXT: AtomicU64 = AtomicU64::new(1);
        let pid = Window::front_pid().map_err(Problem::message)?;
        let window = Window::open(pid, check).map_err(Problem::message)?;
        let app = AXUIElement::application(pid as i32);
        app.set_messaging_timeout(AX_TIMEOUT).map_err(|_| TIMEOUT)?;
        let name = NSWorkspace::sharedWorkspace()
            .frontmostApplication()
            .filter(|a| a.processIdentifier() == pid as i32)
            .and_then(|a| a.localizedName())
            .map(|s| s.to_string())
            .filter(|s| !s.is_empty() && s.len() <= 96 && !s.chars().any(char::is_control))
            .unwrap_or_else(|| format!("App {pid}"));
        let target = Self {
            pid,
            name,
            generation: NEXT.fetch_add(1, Ordering::Relaxed),
            app,
            window,
            cancel: None,
            buttons: RefCell::new(Vec::new()),
            prepared: RefCell::new(None),
        };
        target.verify()?;
        Ok(target)
    }

    pub(crate) fn with_cancel(mut self, cancelled: Arc<AtomicBool>) -> Self {
        self.cancel = Some(cancelled);
        self
    }

    fn cancelled(&self) -> bool {
        self.cancel
            .as_ref()
            .is_some_and(|flag| flag.load(Ordering::Acquire))
    }

    pub(crate) fn app_name(&self) -> String {
        self.name.clone()
    }

    pub(crate) fn frame(&self) -> Rect {
        self.window.frame()
    }

    pub(crate) fn verify(&self) -> Result<(), &'static str> {
        if self.cancelled() {
            return Err(Problem::Cancelled.message());
        }
        if Window::front_pid() != Ok(self.pid) {
            return Err(CHANGED);
        }
        self.window.check().map_err(Problem::message)?;
        // A cancellation can arrive during an accessibility round trip.
        if self.cancelled() {
            return Err(Problem::Cancelled.message());
        }
        Ok(())
    }

    pub(crate) fn snapshot(&self) -> Result<Vec<Control>, &'static str> {
        self.buttons.borrow_mut().clear();
        if matches!(*self.prepared.borrow(), Some(Prepared::Button(..))) {
            self.prepared.take();
        }
        let mut buttons = Vec::new();
        let controls = self.scan_buttons(|control, node| {
            buttons.push((control.clone(), node.clone()));
        })?;
        self.buttons.replace(buttons);
        Ok(controls)
    }

    fn scan_buttons(
        &self,
        mut collect: impl FnMut(&Control, &AXUIElement),
    ) -> Result<Vec<Control>, &'static str> {
        self.verify()?;
        let deadline = Instant::now() + Duration::from_millis(900);
        self.window
            .scan_with_buttons(
                self.generation,
                || self.cancelled() || Instant::now() >= deadline,
                |control, node| {
                    if button_allowed(control) && native_button(node, control, deadline) {
                        collect(control, node);
                    }
                },
            )
            .map_err(|e| {
                if e == Problem::Cancelled && !self.cancelled() {
                    TIMEOUT
                } else {
                    e.message()
                }
            })
    }

    pub(crate) fn can_press(&self, control: &Control) -> bool {
        unique_button(&self.buttons.borrow(), control).is_some()
    }

    pub(crate) fn prepare_button(&self, control: &Control) -> Result<(), &'static str> {
        self.prepared.take();
        let observed = self.buttons.take();
        let original = unique_button(&observed, control).ok_or(UNSUPPORTED)?;
        self.recheck_button(control, original)?;
        self.prepared
            .replace(Some(Prepared::Button(control.clone(), original.clone())));
        Ok(())
    }

    pub(crate) fn press_button(&self, until: Option<Instant>) -> Result<(), &'static str> {
        let Some(Prepared::Button(control, original)) = self.prepared.take() else {
            return Err(CHANGED);
        };
        self.recheck_button(&control, &original)?;
        if until.is_some_and(|end| Instant::now() >= end) {
            return Err("Control expired. Inspect the window again.");
        }
        original
            .perform_action(&CFString::from_static_string(kAXPressAction))
            .map_err(|_| "The app did not acknowledge the button press.")
    }

    fn recheck_button(
        &self,
        control: &Control,
        original: &AXUIElement,
    ) -> Result<(), &'static str> {
        let mut matches = Vec::new();
        self.scan_buttons(|current, node| {
            if current == control {
                matches.push(node.clone());
            }
        })?;
        if matches.as_slice() != std::slice::from_ref(original)
            || !self.window.matches_button(original, control)
        {
            return Err(CHANGED);
        }
        self.verify()
    }

    pub(crate) fn available(&self, action: Move) -> Result<(), &'static str> {
        self.prepared.take();
        self.buttons.borrow_mut().clear();
        let node = self.resolve(action)?;
        self.prepared
            .replace(Some(Prepared::Navigation(action, node)));
        Ok(())
    }

    pub(crate) fn perform(&self, action: Move) -> Result<(), &'static str> {
        let Some(Prepared::Navigation(expected, original)) = self.prepared.take() else {
            return Err(CHANGED);
        };
        if expected != action || self.resolve(action)? != original {
            return Err(CHANGED);
        }
        self.verify()?;
        original
            .perform_action(&CFString::from_static_string(action.operation()))
            .map_err(|_| "The app did not acknowledge the navigation action.")
    }

    fn resolve(&self, action: Move) -> Result<AXUIElement, &'static str> {
        self.verify()?;
        let deadline = Instant::now() + Duration::from_millis(700);
        let node = match action.menu() {
            Some((headings, titles)) => menu_item(&self.app, headings, titles, deadline)?,
            None => scrollbar(&self.app, deadline)?,
        };
        let operation = CFString::from_static_string(action.operation());
        if !node.enabled().is_ok_and(bool::from)
            || !node
                .action_names()
                .is_ok_and(|names| names.iter().any(|name| *name == operation))
        {
            return Err(UNSUPPORTED);
        }
        self.verify()?;
        if Instant::now() >= deadline {
            return Err(TIMEOUT);
        }
        Ok(node)
    }
}

fn unique_button<'a, T>(observed: &'a [(Control, T)], expected: &Control) -> Option<&'a T> {
    let mut matches = observed.iter().filter(|(control, _)| control == expected);
    let (_, first) = matches.next()?;
    matches.next().is_none().then_some(first)
}

// Exact names only. A second label may clarify the same operation but must
// not add a different one. A matching title alone never makes a button safe.
fn button_allowed(control: &Control) -> bool {
    #[rustfmt::skip]
    const GROUPS: &[&[&str]] = &[
        &["Sidebar", "Toggle Sidebar", "Seitenleiste"],
        &["Sidebar", "Show Sidebar", "Seitenleiste", "Seitenleiste einblenden"],
        &["Sidebar", "Hide Sidebar", "Seitenleiste", "Seitenleiste ausblenden"],
        &["Calendar", "Calendars", "Show Calendars", "Kalender", "Kalender einblenden"],
        &["Today", "Go to Today", "Heute", "Gehe zu Heute"],
        &["Next", "Next Day", "Nächster Tag"],
        &["Next", "Next Week", "Nächste Woche"],
        &["Next", "Next Month", "Nächster Monat"],
        &["Previous", "Previous Day", "Vorheriger Tag"],
        &["Previous", "Previous Week", "Vorherige Woche"],
        &["Previous", "Previous Month", "Vorheriger Monat"],
        &["Back", "Go Back", "Zurück"],
        &["Forward", "Go Forward", "Vorwärts"],
        &["Zoom In", "Vergrößern", "Einzoomen"],
        &["Zoom Out", "Verkleinern", "Auszoomen"],
        &["View", "Ansicht", "Darstellung"],
        &["Tabs", "Show All Tabs", "Tab Overview", "Alle Tabs anzeigen", "Tabübersicht"],
        &["Search", "Show Search", "Suchen", "Suche", "Suche einblenden"],
    ];
    GROUPS.iter().any(|group| {
        group.contains(&control.name.as_str())
            && control
                .keywords
                .iter()
                .all(|word| group.contains(&word.as_str()))
    })
}

// Do not accept a button in a web page, sheet or form that happens to say
// “Next”. Only a native toolbar in the current window may supply a target.
fn native_button(node: &AXUIElement, control: &Control, deadline: Instant) -> bool {
    let original_labels = [node.title(), node.description()];
    for label in original_labels {
        match label {
            Ok(text) if text.char_len() <= 96 => {
                let raw = text.to_string();
                if !raw.is_empty() && raw != control.name && !control.keywords.contains(&raw) {
                    return false;
                }
            }
            Err(accessibility::Error::Ax(MISSING | EMPTY)) => {}
            _ => return false,
        }
    }
    if !node.action_names().is_ok_and(|names| {
        names
            .iter()
            .any(|s| *s == CFString::from_static_string(kAXPressAction))
    }) {
        return false;
    }
    let Ok(window) = node.window() else {
        return false;
    };
    let mut current = node.clone();
    let mut toolbar = false;
    for _ in 0..12 {
        let Ok(parent) = current.parent() else {
            return false;
        };
        if parent == window {
            return toolbar;
        }
        match role(&parent, deadline).as_deref() {
            Ok("AXToolbar") => toolbar = true,
            Ok("AXGroup" | "AXSplitGroup") => {}
            _ => return false,
        }
        current = parent;
    }
    false
}

fn element(parent: &AXUIElement, name: &'static str) -> Result<AXUIElement, &'static str> {
    let child = parent
        .attribute(&AXAttribute::new(&CFString::from_static_string(name)))
        .map_err(|_| UNSUPPORTED)?
        .downcast_into::<AXUIElement>()
        .ok_or(UNSUPPORTED)?;
    child
        .set_messaging_timeout(AX_TIMEOUT)
        .map_err(|_| TIMEOUT)?;
    Ok(child)
}

fn role(node: &AXUIElement, deadline: Instant) -> Result<String, &'static str> {
    if Instant::now() >= deadline {
        return Err(TIMEOUT);
    }
    node.set_messaging_timeout(AX_TIMEOUT)
        .map_err(|_| TIMEOUT)?;
    node.role().map(|s| s.to_string()).map_err(|_| UNSUPPORTED)
}

fn titled(node: &AXUIElement, titles: &[&str]) -> bool {
    node.title()
        .is_ok_and(|s| s.char_len() <= 64 && titles.contains(&s.to_string().as_str()))
}

// Window and History menus may also contain dynamic document or site
// titles. Require a menu command with an actual keyboard equivalent.
// We inspect the metadata only; execution is always via AXPress.
fn has_shortcut(item: &AXUIElement) -> bool {
    let read = |name| {
        item.attribute(&AXAttribute::new(&CFString::from_static_string(name)))
            .ok()
    };
    read(kAXMenuItemCmdCharAttribute)
        .and_then(|v| v.downcast_into::<CFString>())
        .is_some_and(|s| s.char_len() > 0)
        || read(kAXMenuItemCmdGlyphAttribute)
            .and_then(|v| v.downcast_into::<CFNumber>())
            .and_then(|n| n.to_i64())
            .is_some_and(|glyph| glyph > 0)
}

// Only direct children of known top-level menus. Never follow dynamic
// submenus, page links, window titles, toolbars, or document controls.
fn menu_item(
    app: &AXUIElement,
    headings: &[&str],
    titles: &[&str],
    deadline: Instant,
) -> Result<AXUIElement, &'static str> {
    let bar = element(app, kAXMenuBarAttribute)?;
    if role(&bar, deadline)? != "AXMenuBar" {
        return Err(UNSUPPORTED);
    }
    let menus = bar.children().map_err(|_| UNSUPPORTED)?;
    if menus.len() > 64 {
        return Err(UNSUPPORTED);
    }
    let mut found = None;
    for heading in menus.iter() {
        if role(&heading, deadline)? != "AXMenuBarItem" || !titled(&heading, headings) {
            continue;
        }
        let groups = heading.children().map_err(|_| UNSUPPORTED)?;
        if groups.len() != 1 {
            return Err(UNSUPPORTED);
        }
        let menu = groups.get(0).ok_or(UNSUPPORTED)?;
        if role(&menu, deadline)? != "AXMenu" {
            return Err(UNSUPPORTED);
        }
        let items = menu.children().map_err(|_| UNSUPPORTED)?;
        if items.len() > 256 {
            return Err(UNSUPPORTED);
        }
        for item in items.iter() {
            if role(&item, deadline)? != "AXMenuItem"
                || !has_shortcut(&item)
                || !titled(&item, titles)
            {
                continue;
            }
            if found.replace((*item).clone()).is_some() {
                return Err("Multiple navigation controls match.");
            }
        }
    }
    found.ok_or(UNSUPPORTED)
}

// Follow focus up to the nearest scroll area rather than guessing which
// region to move. Only the vertical scrollbar can receive increment/decrement.
fn scrollbar(app: &AXUIElement, deadline: Instant) -> Result<AXUIElement, &'static str> {
    let window = app.focused_window().map_err(|_| CHANGED)?;
    let mut node = element(app, kAXFocusedUIElementAttribute)?;
    for _ in 0..24 {
        if node == window {
            break;
        }
        if role(&node, deadline)? == "AXScrollArea" {
            let bar = element(&node, kAXVerticalScrollBarAttribute)?;
            if role(&bar, deadline)? == "AXScrollBar"
                && bar.window().map_err(|_| CHANGED)? == window
            {
                return Ok(bar);
            }
            return Err(UNSUPPORTED);
        }
        node = node.parent().map_err(|_| UNSUPPORTED)?;
    }
    Err(UNSUPPORTED)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn button_preview_requires_one_exact_control_and_consistent_labels() {
        let mut c = Control {
            name: "Today".into(),
            keywords: vec!["Go to Today".into()],
            frame: Rect::new(1., 2., 40., 24.),
        };
        assert!(button_allowed(&c));
        let observed = [(c.clone(), 42)];
        assert_eq!(unique_button(&observed, &c), Some(&42));
        assert!(unique_button(&[(c.clone(), 42), (c.clone(), 43)], &c).is_none());
        c.frame.x += 1.;
        assert!(unique_button(&observed, &c).is_none());
        c.keywords.push("Submit".into());
        assert!(!button_allowed(&c));
        c.keywords.clear();
        for title in [
            "Today…",
            "Send",
            "Delete",
            "Pay",
            "Next and confirm",
            "Create",
            "Cancel",
        ] {
            c.name = title.into();
            assert!(!button_allowed(&c));
        }
        c.name = "Seitenleiste einblenden".into();
        assert!(button_allowed(&c));
        c.keywords.push("Seitenleiste ausblenden".into());
        assert!(!button_allowed(&c));
    }

    #[test]
    fn exact_menu_scope_rejects_similar_or_unrelated_labels() {
        let (headings, titles) = Move::NextTab.menu().unwrap();
        assert!(headings.contains(&"Window") && titles.contains(&"Nächsten Tab anzeigen"));
        assert!(!headings.contains(&"Bookmarks"));
        assert!(!titles.contains(&"Close Next Tab"));
        assert!(!titles.contains(&"Next Tab…"));
        for action in [
            Move::NextTab,
            Move::PreviousTab,
            Move::ZoomIn,
            Move::ZoomOut,
            Move::Back,
            Move::Forward,
        ] {
            assert_eq!(action.operation(), kAXPressAction);
            assert!(action.menu().is_some());
        }
        assert!(Move::ScrollDown.menu().is_none() && Move::ScrollUp.menu().is_none());
        assert_eq!(Move::ScrollDown.operation(), kAXIncrementAction);
        assert_eq!(Move::ScrollUp.operation(), kAXDecrementAction);
    }
}
