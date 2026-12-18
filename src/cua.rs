//! Same-process Cua runtime, owned by a single goal worker. Window and
//! element handles never cross the model or Pi boundary.
use std::cell::{Cell, RefCell};
use std::cmp::Reverse;
use std::collections::HashMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::{Duration, Instant};

use accessibility::{AXAttribute, AXUIElement, AXUIElementAttributes as _};
use core_foundation::base::{CFType, TCFType};
use core_foundation::string::CFString;
use cua_driver_contract::{
    ActionDeliveryMode, ActionEffect, ActionRoute, ActionTarget, ClickInput, ClickPosition,
    DragInput, InputDeliveryMode, ListWindowsInput, PressKeyInput, ToolInput, ToolOutput,
    TypeTextInput, WindowElement, WindowStateOutput,
};
use cua_driver_sdk::{
    ConfiguredDriverOptions, CuaDriver, RuntimeAuthorizationOptions, SessionPermissionMode,
    current_mac_os_permission_status,
};
use objc2_app_kit::NSRunningApplication;
use platform_macos::ax::exact_target::focused_element_in_window;
use platform_macos::windows::window_info_by_id;
use serde_json::{Value, json};
use tokio::runtime::{Builder, Runtime};

use crate::goal::Action;

#[path = "ax_wake.rs"]
mod ax_wake;
#[path = "motion.rs"]
mod motion;
#[path = "perception.rs"]
mod perception;
#[path = "window_stream.rs"]
mod window_stream;

type Result<T> = std::result::Result<T, &'static str>;
const ACCESS: &str = "Allow hyprdrv in Privacy & Security → Accessibility, then reopen it.";
const CAPTURE: &str = "A live window image is unavailable. Check Screen Recording permission.";
pub(crate) const STALE: &str =
    "The target window or control changed. Stopped before sending input.";
const SECURE: &str = "This window contains a protected field. Continue manually.";
const READ: &str = "Cua could not read this window. Check Accessibility and try again.";
const INPUT: &str = "Cua could not confirm delivery. Check the target window before retrying.";
const FOCUS: &str = "No matching editable field has keyboard focus.";
const STOP: &str = "Stopped.";
const MAX_TEXT: usize = 15_000;
const MAX_IMAGE: usize = 4 * 1024 * 1024;

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct Window {
    pub pid: u32,
    pub id: u64,
    pub app: String,
    pub bundle: String,
    pub active: bool,
}

impl Window {
    fn same_target(&self, other: &Self) -> bool {
        self.pid == other.pid && self.id == other.id && self.bundle == other.bundle
    }

    fn target(&self) -> ActionTarget {
        ActionTarget::Window {
            pid: self.pid,
            window_id: self.id,
        }
    }

    fn title(&self) -> Result<String> {
        let w = window_info_by_id(self.id.try_into().map_err(|_| STALE)?).ok_or(STALE)?;
        if w.pid != self.pid as i32
            || !w.is_on_screen
            || w.on_current_space == Some(false)
            || bundle(self.pid).as_deref() != Some(&self.bundle)
        {
            return Err(STALE);
        }
        Ok(w.title)
    }
}

fn bundle(pid: u32) -> Option<String> {
    let owner =
        NSRunningApplication::runningApplicationWithProcessIdentifier(pid.try_into().ok()?)?;
    (!owner.isTerminated()).then_some(owner.bundleIdentifier()?.to_string())
}

#[derive(PartialEq)]
struct Focus {
    handle: AXUIElement,
    name: String,
    editable: bool,
    search: bool,
    // Keep the receiver's value and selection local so an edit made while
    // the planner or user is thinking invalidates the proposed keystroke.
    value: Option<CFType>,
    selection: Option<CFType>,
}

// TextEdit exposes a writable AXTextArea without AXEnabled. Only that
// missing attribute can use native write capabilities as evidence. An
// explicit disabled state or a failed AX call must never be overridden.
fn receives_text(
    role: &str,
    enabled: impl FnOnce() -> std::result::Result<bool, accessibility::Error>,
    writable: impl FnOnce() -> bool,
) -> bool {
    if !matches!(
        role,
        "AXTextField" | "AXTextArea" | "AXComboBox" | "AXSearchField"
    ) {
        return false;
    }
    match enabled() {
        Ok(value) => value,
        Err(accessibility::Error::Ax(accessibility_sys::kAXErrorAttributeUnsupported))
            if role == "AXTextArea" =>
        {
            writable()
        }
        Err(_) => false,
    }
}

// An arbitrary AX label containing the word "search" is not a search field.
fn search_field(role: &str, subrole: &str, label: &str) -> bool {
    role == "AXSearchField"
        || (role == "AXTextField"
            && (subrole == "AXSearchField"
                || (subrole.is_empty()
                    && matches!(
                        label.trim().to_lowercase().as_str(),
                        "find" | "search" | "suchen" | "suche"
                    ))))
}

#[allow(unsafe_code)]
fn focus(window: &Window) -> Result<Option<Focus>> {
    let id = window.id.try_into().map_err(|_| STALE)?;
    // SAFETY: Cua returns a retained AXUIElement only for this exact window.
    // wrap_under_create_rule takes its +1 and releases on this worker.
    let Some(raw) = (unsafe { focused_element_in_window(window.pid as i32, id) }) else {
        return Ok(None);
    };
    let handle = unsafe { AXUIElement::wrap_under_create_rule(raw.cast()) };
    handle.set_messaging_timeout(0.15).map_err(|_| READ)?;
    let role = handle.role().map_err(|_| READ)?.to_string();
    let subrole = match handle.subrole() {
        Ok(s) => s.to_string(),
        Err(accessibility::Error::Ax(code))
            if code == accessibility_sys::kAXErrorNoValue
                || code == accessibility_sys::kAXErrorAttributeUnsupported =>
        {
            String::new()
        }
        Err(_) => return Err(READ),
    };
    if protected(&role) || protected(&subrole) {
        return Err(SECURE);
    }
    let label = handle
        .title()
        .or_else(|_| handle.description())
        .map(|s| s.to_string())
        .unwrap_or_default();
    let editable = receives_text(
        &role,
        || handle.enabled().map(bool::from),
        || {
            handle.is_settable(&AXAttribute::value()).unwrap_or(false)
                && handle
                    .is_settable(&AXAttribute::new(&CFString::from_static_string(
                        "AXSelectedText",
                    )))
                    .unwrap_or(false)
        },
    );
    let (value, selection) = if editable {
        (
            handle.value().ok(),
            handle
                .attribute(&AXAttribute::new(&CFString::from_static_string(
                    "AXSelectedTextRange",
                )))
                .ok(),
        )
    } else {
        (None, None)
    };
    Ok(Some(Focus {
        value,
        selection,
        handle,
        editable,
        search: editable && search_field(&role, &subrole, &label),
        name: excerpt(format!("{role} {subrole} {label}").trim(), 220),
    }))
}

fn protected(name: &str) -> bool {
    let name = name.to_ascii_lowercase();
    name.contains("secure") || name.contains("password")
}

pub(crate) struct Frame {
    pub window: Window,
    pub text: String,
    pub image: Option<String>,
    pub labels: HashMap<usize, String>,
    pub controls_incomplete: bool,
    pub focused: Option<String>,
    pub search_focused: bool,
    focus: Option<Focus>,
    title: String,
    elements: HashMap<usize, WindowElement>,
    size: Option<[u32; 2]>,
    revision: u64,
    tree_revision: Option<u64>,
    captured: Instant,
}

impl Frame {
    fn current(&self, latest: u64) -> bool {
        self.revision != 0
            && self.revision == latest
            && self.captured.elapsed() <= Duration::from_secs(150)
    }

    // A changed selection matters for navigation even when the exposed
    // label and value are identical. These AX handles never enter the prompt.
    pub(crate) fn changed_from(&self, before: &Self) -> bool {
        self.text != before.text || self.image != before.image || self.focus != before.focus
    }

    fn empty(window: Window, title: String, focus: Option<Focus>) -> Self {
        Self {
            window,
            title,
            search_focused: focus.as_ref().is_some_and(|f| f.search),
            focused: focus.as_ref().map(|f| f.name.clone()),
            focus,
            text: String::new(),
            labels: HashMap::new(),
            controls_incomplete: false,
            elements: HashMap::new(),
            image: None,
            size: None,
            revision: 0,
            tree_revision: None,
            captured: Instant::now(),
        }
    }

    #[cfg(test)]
    pub(crate) fn synthetic(window: Window, text: String) -> Self {
        Self {
            text,
            ..Self::empty(window, String::new(), None)
        }
    }

    // Only the latest token goes to Cua. Match the rest of the original
    // element, including geometry, state, ancestry, label and value.
    fn token(&self, fresh: &Self, index: usize) -> Result<String> {
        let mut old = self.elements.get(&index).ok_or(STALE)?.clone();
        let new = fresh.elements.get(&index).ok_or(STALE)?;
        old.element_token = new.element_token.clone();
        if old != *new {
            return Err(STALE);
        }
        old.element_token.ok_or(STALE)
    }

    fn pixel(&self, fresh: &Self, x: u32, y: u32) -> Result<(f64, f64)> {
        let [w, h] = self.size.ok_or(CAPTURE)?;
        if x >= w
            || y >= h
            || fresh.size != self.size
            || self.image.is_none()
            || self.image != fresh.image
        {
            return Err(STALE);
        }
        Ok((x.into(), y.into()))
    }

    fn project(&mut self, (state, revision): (WindowStateOutput, Option<u64>)) -> Result<()> {
        self.tree_revision = revision;
        if state.pid != self.window.pid || state.window_id != self.window.id {
            return Err(STALE);
        }
        if state.degraded_reason.as_deref() == Some("screen_locked") {
            return Err(READ);
        }
        self.controls_incomplete = state.truncated == Some(true) || state.degraded_reason.is_some();
        let mut truncated =
            state.truncated == Some(true) || state.observations_truncated == Some(true);
        let mut view = json!({
            "app": excerpt(&self.window.app, 96), "title":excerpt(&self.title, 256),
            "focused": self.focused, "elements":[], "observations":[],
            "image_size": self.size, "truncated": false,
        });
        let mut remaining = MAX_TEXT.saturating_sub(view.to_string().len());
        // Reserve space for both static contents and action handles.
        let mut observations = Vec::new();
        let mut prose = remaining / 2;
        for row in state.observations.unwrap_or_default() {
            if protected(&row.role) {
                return Err(SECURE);
            }
            let mut s = row.label.unwrap_or_default();
            if let Some(value) = row.value
                && value != s
            {
                if !s.is_empty() {
                    s.push(' ');
                }
                s.push_str(&value);
            }
            if s.is_empty() {
                continue;
            }
            truncated |= s.len() > 3200;
            let value = Value::String(excerpt(&s, 3200));
            let cost = value.to_string().len() + 1;
            if cost > prose {
                truncated = true;
                continue;
            }
            prose -= cost;
            remaining -= cost;
            observations.push(value);
        }

        let mut rows = Vec::new();
        for element in state.elements.unwrap_or_default() {
            if element.is_password == Some(true) || protected(&element.role) {
                return Err(SECURE);
            }
            let index = usize::try_from(element.element_index).map_err(|_| READ)?;
            let clickable = element.enabled != Some(false) && element.element_token.is_some();
            let mut row = json!({"role":element.role});
            if clickable {
                row["index"] = json!(index);
            }
            if let Some(label) = &element.label {
                let limit = if matches!(element.role.as_str(), "AXTextArea" | "AXTextField")
                    && element.value.as_ref() == Some(label)
                {
                    4000
                } else {
                    320
                };
                row["label"] = json!(excerpt(label, limit));
                truncated |= label.len() > limit;
            }
            if let Some(value) = &element.value
                && element.label.as_ref() != Some(value)
            {
                row["value"] = json!(excerpt(value, 2500));
                truncated |= value.len() > 2500;
            }
            if let Some(selected) = element.selected {
                row["selected"] = json!(selected);
            }
            let cost = row.to_string().len() + 1;
            if cost > remaining {
                self.controls_incomplete |= clickable;
                truncated = true;
                continue;
            }
            remaining -= cost;
            rows.push(row);
            if clickable {
                let name = match &element.label {
                    Some(label) => format!("{} {}", element.role, excerpt(label, 320)),
                    None => element.role.clone(),
                };
                self.labels.insert(index, name);
                if self.elements.insert(index, element).is_some() {
                    return Err(READ);
                }
            }
        }
        view["truncated"] = json!(truncated);
        view["elements"] = Value::Array(rows);
        view["observations"] = Value::Array(observations);
        self.text = view.to_string();
        if self.text.len() > MAX_TEXT {
            return Err(READ);
        }
        Ok(())
    }
}

fn excerpt(s: &str, bytes: usize) -> String {
    s[..s.floor_char_boundary(bytes)]
        .chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect()
}

pub(crate) struct Driver {
    runtime: Runtime,
    sdk: Arc<CuaDriver>,
    cancelled: Arc<AtomicBool>,
    latest: Cell<u64>,
    wake: Cell<Option<ax_wake::Watch>>,
    preview: RefCell<Option<window_stream::Watch>>,
}

impl Driver {
    pub(crate) fn new(cancelled: Arc<AtomicBool>) -> Result<Self> {
        if cancelled.load(Ordering::Acquire) {
            return Err(STOP);
        }
        let runtime = Builder::new_current_thread()
            .enable_all()
            .build()
            .map_err(|_| "Could not start the Cua worker.")?;
        let sdk = CuaDriver::create_configured(ConfiguredDriverOptions {
            claude_code_compatibility: false,
            authorization: RuntimeAuthorizationOptions {
                allowed_modes: vec![SessionPermissionMode::Standard],
                compatibility_mode: SessionPermissionMode::Standard,
                compatibility_capability_manifest_path: None,
                compatibility_bounded_manifest_path: None,
                unrestricted_acknowledged: false,
                max_session_ttl_seconds: 900,
                max_idle_ttl_seconds: 300,
            },
        })
        .map_err(
            |_| "Cua could not start. Check for an active session or conflicting Cua policy.",
        )?;
        Ok(Self {
            runtime,
            sdk,
            cancelled,
            latest: Cell::new(0),
            wake: Cell::new(None),
            preview: RefCell::new(None),
        })
    }

    fn alive(&self) -> Result<()> {
        if self.cancelled.load(Ordering::Acquire) {
            Err(STOP)
        } else {
            Ok(())
        }
    }

    pub(crate) fn windows(&self) -> Result<Vec<Window>> {
        self.windows_for(None)
    }

    fn windows_for(&self, pid: Option<u32>) -> Result<Vec<Window>> {
        // Listing targets ends this input's verification phase. Disarm
        // before any further planning, review or window handoff.
        self.wake.set(None);
        self.alive()?;
        let mut rows = self
            .runtime
            .block_on(self.sdk.list_windows(ListWindowsInput {
                pid,
                on_screen_only: Some(true),
            }))
            .map_err(|_| READ)?
            .windows;
        self.alive()?;
        rows.sort_by_key(|row| Reverse(row.z_index));
        let mut windows = Vec::new();
        let mut found_active = false;
        for row in rows {
            let Some(pid) = row.pid else { continue };
            if pid == 0
                || pid == std::process::id()
                || row.window_id == 0
                || !row.is_on_screen
                || row.on_current_space == Some(false)
                || row.kind.is_some()
                || row.minimized == Some(true)
            {
                continue;
            }
            let Some(bundle) = bundle(pid) else { continue };
            if bundle.is_empty() || bundle.starts_with("org.byteowlz.hyprdrv") {
                continue;
            }
            let active = !found_active
                && row.z_index.is_some()
                && NSRunningApplication::runningApplicationWithProcessIdentifier(pid as i32)
                    .is_some_and(|owner| owner.isActive());
            found_active |= active;
            windows.push(Window {
                pid,
                id: row.window_id,
                app: excerpt(&row.app_name, 96),
                bundle,
                active,
            });
        }
        Ok(windows)
    }

    /// True means this interval was handled here. Only a fresh observation
    /// can establish whether the target actually changed.
    pub(crate) fn wait_for_change(&self, millis: u64, visual: Option<&Window>) -> bool {
        if self.cancelled.load(Ordering::Acquire) {
            self.wake.set(None);
            return true;
        }
        if let Some(window) = visual
            && let Some(preview) = self.preview.borrow().as_ref().filter(|w| w.matches(window))
        {
            let mut observer = self.wake.take();
            let waited = preview.wait(Duration::from_millis(millis), || {
                let fired = ax_wake::pending(&mut observer);
                if fired {
                    observer = None;
                }
                fired
            });
            self.wake.set(observer);
            if waited {
                return true;
            }
        }
        ax_wake::wait_once(&self.wake, |watch| watch.wait(millis))
    }

    pub(crate) fn end_visual(&self) {
        self.preview.take();
    }

    pub(crate) fn observe(&self, window: &Window, vision: bool) -> Result<Frame> {
        if !vision
            || self
                .preview
                .borrow()
                .as_ref()
                .is_some_and(|p| !p.matches(window))
        {
            self.end_visual();
        }
        // Clear only earlier hints. A change during a slow Cua read is
        // still relevant to the next request.
        if let Some(preview) = self.preview.borrow().as_ref() {
            preview.reset();
        }
        // This is the only entry to preview capture. Wait for a reviewed,
        // unprotected, exact-window Cua read before starting the stream.
        let frame = self
            .read(window, vision)
            .inspect_err(|_| self.end_visual())?;
        if vision {
            self.preview.borrow_mut().get_or_insert_with(|| {
                window_stream::Watch::arm(window, Arc::clone(&self.cancelled))
            });
        }
        Ok(frame)
    }

    fn read(&self, window: &Window, vision: bool) -> Result<Frame> {
        self.wake
            .set(self.wake.take().filter(|w| w.matches(window)));
        self.alive()?;
        self.latest.set(0);
        let permissions = current_mac_os_permission_status();
        if !permissions.accessibility {
            return Err(ACCESS);
        }
        if vision && !permissions.screen_recording {
            return Err(CAPTURE);
        }
        let title = window.title()?;
        let mut frame = Frame::empty(window.clone(), title, focus(window)?);
        self.alive()?;
        // The typed snapshot discards AXSubrole on macOS, including
        // AXSecureTextField. Check it before reducing to the typed contract.
        let request = json!({
            "pid":window.pid, "window_id":window.id,
            "include_accessibility_tree":true, "include_screenshot":vision,
            "tree_format":"elements", "max_elements":500, "max_depth":32,
            "timeout_ms":1200, "max_image_dimension":1280,
        });
        let result = self
            .runtime
            .block_on(
                self.sdk
                    .call_tool("get_window_state".into(), request.to_string()),
            )
            .map_err(|_| READ)?;
        self.alive()?;
        if result.is_error {
            return Err(READ);
        }
        let (state, revision) = decode(result.structured_json.as_deref().ok_or(READ)?)?;
        if vision {
            let [image] = result.images.as_slice() else {
                return Err(CAPTURE);
            };
            if state.screenshot_frame_valid != Some(true)
                || image.data_base64.is_empty()
                || image.data_base64.len() + 32 > MAX_IMAGE
                || !matches!(image.mime_type.as_str(), "image/png" | "image/jpeg")
                || state.screenshot_mime_type.as_ref() != Some(&image.mime_type)
            {
                return Err(CAPTURE);
            }
            frame.size = Some([
                state.screenshot_width.ok_or(CAPTURE)?,
                state.screenshot_height.ok_or(CAPTURE)?,
            ]);
            frame.image = Some(format!(
                "data:{};base64,{}",
                image.mime_type, image.data_base64
            ));
        }
        frame.project((state, revision))?;
        if window.title()? != frame.title || focus(window)? != frame.focus {
            return Err(STALE);
        }
        self.alive()?;
        static NEXT: AtomicU64 = AtomicU64::new(1);
        frame.revision = NEXT.fetch_add(1, Ordering::Relaxed);
        self.latest.set(frame.revision);
        Ok(frame)
    }

    pub(crate) fn act(
        &self,
        frame: &Frame,
        action: &Action,
        preflight: impl FnOnce() -> Result<()>,
    ) -> Result<()> {
        self.wake.set(None);
        self.alive()?;
        if !frame.current(self.latest.replace(0)) {
            return Err(STALE);
        }
        let visual = frame.image.is_some()
            && matches!(
                action,
                Action::Pixel { .. } | Action::Drag { .. } | Action::Scroll { .. }
            );
        // The preflight may need only AX even in a visual session.
        // It must neither start a new stream nor end the approved one.
        let fresh = self.read(&frame.window, visual)?;
        self.latest.set(0);
        if frame.title != fresh.title
            || frame.focus != fresh.focus
            || frame.tree_revision != fresh.tree_revision
        {
            return Err(STALE);
        }
        let target = frame.window.target();
        let click = |position| ClickInput {
            target: frame.window.target(),
            position,
            delivery_mode: InputDeliveryMode::Background,
            session: None,
            button: None,
            count: None,
        };
        let (tool, args) = match action {
            Action::Click { index } => typed(click(ClickPosition::Element {
                element_token: frame.token(&fresh, *index)?,
            }))?,
            Action::Type { text } => {
                if !fresh.focus.as_ref().is_some_and(|f| f.editable) {
                    return Err(FOCUS);
                }
                typed(TypeTextInput {
                    target: Some(target),
                    text: text.clone(),
                    scope: None,
                    session: None,
                })?
            }
            Action::Key { key, modifiers } => {
                if fresh.focus.is_none() {
                    return Err("Cannot verify keyboard focus in this window.");
                }
                typed(PressKeyInput {
                    target: Some(target),
                    key: key.clone(),
                    modifiers: Some(modifiers.clone()),
                    scope: None,
                    session: None,
                })?
            }
            Action::Scroll { direction, amount } => {
                if !matches!(direction.as_str(), "up" | "down" | "left" | "right")
                    || !(1..=50).contains(amount)
                {
                    return Err(INPUT);
                }
                // The cross-platform ScrollInput requires pixel coordinates.
                // macOS also supports exact-window scrolling with no capture.
                let mut args =
                    json!({"target":target, "direction":direction, "amount":amount,"by":"line"});
                if let Some([width, height]) = frame.size {
                    if fresh.size != frame.size {
                        return Err(STALE);
                    }
                    args["x"] = json!(width / 2);
                    args["y"] = json!(height / 2);
                }
                ("scroll", args)
            }
            Action::Pixel { x, y } => {
                let (x, y) = frame.pixel(&fresh, *x, *y)?;
                typed(click(ClickPosition::Coordinates { x, y }))?
            }
            Action::Drag {
                from_x,
                from_y,
                to_x,
                to_y,
            } => {
                let (from_x, from_y) = frame.pixel(&fresh, *from_x, *from_y)?;
                let (to_x, to_y) = frame.pixel(&fresh, *to_x, *to_y)?;
                typed(DragInput {
                    target: Some(target),
                    from_x,
                    from_y,
                    to_x,
                    to_y,
                    scope: None,
                    session: None,
                    duration_ms: Some(350),
                    steps: None,
                    button: None,
                    modifier: None,
                })?
            }
        };
        let json = background(frame, args)?;
        preflight()?;
        self.alive()?;
        // Arm after preflight and before dispatch, so notifications that
        // arrive during delivery are queued for the first verification.
        let wake = ax_wake::Watch::arm(&frame.window);
        // The active-window check may itself be slow. The user can change
        // editors without switching windows, including during a Find.
        if matches!(action, Action::Type { .. } | Action::Key { .. })
            && focus(&frame.window)? != frame.focus
        {
            return Err(STALE);
        }
        self.alive()?;
        if let Some(preview) = self.preview.borrow().as_ref() {
            preview.reset();
        }
        let reply = self
            .runtime
            .block_on(self.sdk.call_tool(tool.to_owned(), json))
            .map_err(|_| INPUT)?;
        self.alive()?;
        if reply.is_error {
            return Err(if reply.error_code.as_deref() == Some("stale_revision") {
                STALE
            } else {
                INPUT
            });
        }
        let result = reply.action.ok_or(INPUT)?;
        // Delivery alone is never task success. The caller observes again,
        // including after an unverifiable delivery. Never blindly retry.
        if result.route == ActionRoute::GlobalInput
            || result
                .delivery
                .is_some_and(|d| d.mode == ActionDeliveryMode::Foreground)
            || !matches!(
                result.effect,
                ActionEffect::Confirmed | ActionEffect::Unverifiable
            )
        {
            return Err(INPUT);
        }
        self.wake.set(wake);
        Ok(())
    }
}

fn typed<T: ToolInput>(input: T) -> Result<(&'static str, Value)> {
    input.validate().map_err(|_| INPUT)?;
    Ok((
        T::TOOL_NAME,
        serde_json::to_value(input).map_err(|_| INPUT)?,
    ))
}

// Several portable input types omit the Mac delivery fields. An omitted
// delivery_mode allows an operator-configured foreground retry (even a
// pointer warp on drag). Explicit background never takes that route.
fn background(frame: &Frame, mut args: Value) -> Result<String> {
    if args["target"] != json!(frame.window.target()) || args.get("scope").is_some() {
        return Err(STALE);
    }
    args["delivery_mode"] = json!("background");
    // hyprdrv always observes the result. Skip Cua’s redundant 300 ms wait.
    args["post_action_wait"] = json!("none");
    if let Some(revision) = frame.tree_revision {
        args["ui_tree_revision"] = json!(revision);
    }
    Ok(args.to_string())
}

impl Drop for Driver {
    fn drop(&mut self) {
        self.wake.set(None);
        let _ = self.runtime.block_on(self.sdk.shutdown());
    }
}

fn decode(data: &str) -> Result<(WindowStateOutput, Option<u64>)> {
    let value: Value = serde_json::from_str(data).map_err(|_| READ)?;
    if value["elements"].as_array().is_some_and(|rows| {
        rows.iter()
            .any(|row| row["subrole"].as_str().is_some_and(protected))
    }) {
        return Err(SECURE);
    }
    let revision = value["ui_tree_revision"].as_u64();
    let output: WindowStateOutput = serde_json::from_value(value).map_err(|_| READ)?;
    output.validate().map_err(|_| READ)?;
    Ok((output, revision))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_writable_text_area_can_substitute_an_unsupported_enabled_attribute() {
        use accessibility::Error::Ax;
        use accessibility_sys::{
            kAXErrorAttributeUnsupported, kAXErrorCannotComplete, kAXErrorNoValue,
        };
        let absent = || Err(Ax(kAXErrorAttributeUnsupported));
        let unexpected = || panic!("unexpected writable check");
        assert!(receives_text("AXTextArea", absent, || true));
        assert!(!receives_text("AXTextArea", absent, || false));
        assert!(!receives_text("AXTextArea", || Ok(false), unexpected));
        assert!(receives_text("AXTextField", || Ok(true), unexpected));
        for code in [kAXErrorCannotComplete, kAXErrorNoValue] {
            assert!(!receives_text("AXTextArea", || Err(Ax(code)), unexpected));
        }
        for role in [
            "AXTextField",
            "AXButton",
            "AXSecureTextField",
            "AXStaticText",
        ] {
            assert!(!receives_text(role, absent, unexpected));
        }
    }

    #[test]
    fn search_must_be_an_editable_role_with_explicit_search_evidence() {
        assert!(search_field("AXTextField", "AXSearchField", ""));
        assert!(search_field("AXSearchField", "", "Query"));
        assert!(search_field("AXTextField", "", "Suchen"));
        assert!(!search_field("AXTextField", "", "Search notes"));
        assert!(!search_field("AXTextArea", "", "AXSearchField"));
        assert!(!search_field("AXButton", "", "Search"));
    }

    fn frame() -> Frame {
        Frame::synthetic(
            Window {
                pid: 7,
                id: 21,
                app: "Reader".into(),
                bundle: "org.example.Reader".into(),
                active: true,
            },
            String::new(),
        )
    }

    fn controls(token: &str) -> Value {
        json!({
            "pid":7, "window_id":21,
            "elements":[
                {"element_index":12,"depth":3,"role":"AXButton","label":"Search","element_token":token},
                {"element_index":13,"depth":1,"role":"AXButton","label":"Send","enabled":false,"element_token":"s01234567:13"}
            ],
            "observations":[{"depth":1,"role":"AXStaticText","value":"Tuesday"}]
        })
    }

    #[test]
    fn mac_dispatch_pins_the_delivery_mode_window_and_revision() {
        let mut f = frame();
        f.tree_revision = Some(34);
        let (tool, args) = typed(DragInput {
            target: Some(f.window.target()),
            scope: None,
            session: None,
            button: None,
            modifier: None,
            duration_ms: None,
            steps: None,
            from_x: 1.,
            from_y: 2.,
            to_x: 3.,
            to_y: 4.,
        })
        .unwrap();
        assert_eq!(tool, "drag");
        let body: Value = serde_json::from_str(&background(&f, args).unwrap()).unwrap();
        assert_eq!(
            body["target"],
            json!({"kind":"window","pid":7,"window_id":21})
        );
        assert_eq!(body["delivery_mode"], "background");
        assert_eq!(body["ui_tree_revision"], 34);
        assert_eq!(body["post_action_wait"], "none");
        assert_eq!(
            background(
                &f,
                json!({"target":{"kind":"desktop","display_id":"primary"}})
            ),
            Err(STALE)
        );
        assert_eq!(
            background(
                &f,
                json!({"target":{"kind":"window","pid":7,"window_id":22}})
            ),
            Err(STALE)
        );
    }

    #[test]
    fn typed_click_key_and_text_keep_the_window_target() {
        let f = frame();
        let click = typed(ClickInput {
            target: f.window.target(),
            position: ClickPosition::Element {
                element_token: "s01234567:12".into(),
            },
            delivery_mode: InputDeliveryMode::Background,
            session: None,
            button: None,
            count: None,
        })
        .unwrap();
        let key = typed(PressKeyInput {
            target: Some(f.window.target()),
            key: "f".into(),
            modifiers: Some(vec!["cmd".into()]),
            scope: None,
            session: None,
        })
        .unwrap();
        let text = typed(TypeTextInput {
            target: Some(f.window.target()),
            text: "hello".into(),
            scope: None,
            session: None,
        })
        .unwrap();
        for (tool, args) in [click, key, text] {
            let body: Value = serde_json::from_str(&background(&f, args).unwrap()).unwrap();
            assert_eq!(body["target"]["pid"], 7, "{tool}");
            assert_eq!(body["target"]["window_id"], 21, "{tool}");
            assert_eq!(body["delivery_mode"], "background", "{tool}");
        }
    }

    #[test]
    fn mac_secure_subrole_is_rejected_before_typed_deserialization() {
        let mut state = controls("s01234567:12");
        state["elements"][0]["subrole"] = json!("AXSecureTextField");
        state["elements"][0]["role"] = json!("AXTextField");
        assert_eq!(decode(&state.to_string()).unwrap_err(), SECURE);
    }

    #[test]
    fn native_tokens_stay_local_and_disabled_controls_have_no_index() {
        let mut f = frame();
        f.project(decode(&controls("s01234567:12").to_string()).unwrap())
            .unwrap();
        assert_eq!(f.labels.len(), 1);
        assert_eq!(f.labels[&12], "AXButton Search");
        assert!(!f.text.contains("s01234567"));
        let view: Value = serde_json::from_str(&f.text).unwrap();
        assert_eq!(view["elements"][0]["index"], 12);
        assert!(view["elements"][1].get("index").is_none());
        assert_eq!(view["observations"][0], "Tuesday");
        assert_eq!(
            f.window.target(),
            ActionTarget::Window {
                pid: 7,
                window_id: 21
            }
        );
    }

    #[test]
    fn click_rebinds_only_a_matching_current_element() {
        let mut old = frame();
        old.project(decode(&controls("s01234567:12").to_string()).unwrap())
            .unwrap();
        let mut fresh = frame();
        fresh
            .project(decode(&controls("s76543210:12").to_string()).unwrap())
            .unwrap();
        assert_eq!(old.token(&fresh, 12).unwrap(), "s76543210:12");
        assert_eq!(old.token(&fresh, 13), Err(STALE));
        fresh.elements.get_mut(&12).unwrap().label = Some("Pay".into());
        assert_eq!(old.token(&fresh, 12), Err(STALE));
        let other = decode(r#"{"pid":7,"window_id":22}"#).unwrap();
        assert_eq!(frame().project(other), Err(STALE));
    }

    #[test]
    fn pixel_requires_same_live_image_and_in_bounds_coordinates() {
        let mut before = frame();
        let mut now = frame();
        assert_eq!(before.pixel(&now, 0, 0), Err(CAPTURE));
        for f in [&mut before, &mut now] {
            f.image = Some("image-one".into());
            f.size = Some([128, 64]);
        }
        assert_eq!(before.pixel(&now, 127, 63), Ok((127., 63.)));
        assert_eq!(before.pixel(&now, 128, 63), Err(STALE));
        assert_eq!(before.pixel(&now, 127, 64), Err(STALE));
        now.image = Some("image-two".into());
        assert_eq!(before.pixel(&now, 0, 0), Err(STALE));
    }

    #[test]
    fn omitted_controls_prevent_navigation_but_omitted_prose_does_not() {
        for field in ["truncated", "observations_truncated"] {
            let mut f = frame();
            let mut view = controls("token");
            view[field] = json!(true);
            f.project(decode(&view.to_string()).unwrap()).unwrap();
            assert_eq!(f.controls_incomplete, field == "truncated");
        }
    }

    #[test]
    fn utf8_projection_budget_never_leaves_an_unadvertised_handle() {
        let mut f = frame();
        let rows: Vec<_> = (0..100)
            .map(|i| {
                json!({
                    "element_index":i,"depth":3,"role":"AXLink","label":"Ü\\\"".repeat(400),
                    "element_token":format!("s01234567:{i}")
                })
            })
            .collect();
        let state = json!({"pid":7,"window_id":21,"elements":rows});
        f.project(decode(&state.to_string()).unwrap()).unwrap();
        assert!(f.controls_incomplete);
        assert!(f.text.len() <= MAX_TEXT);
        let view: Value = serde_json::from_str(&f.text).unwrap();
        assert_eq!(view["truncated"], true);
        assert_eq!(view["elements"].as_array().unwrap().len(), f.labels.len());
        assert_eq!(f.elements.len(), f.labels.len());
    }
}
