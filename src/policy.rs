//! Input authority is evaluated against the current native frame. A model
//! cannot designate its own action as safe or supply a replacement label.
use super::{Action, Frame, Result};

const INVALID: &str = "That input isn’t available in the current window.";
const SENSITIVE: &str = "Use this sensitive window yourself.";

pub(crate) fn plain(s: &str) -> bool {
    !s.chars().any(|c| {
        c.is_control()
            || matches!(c, '\u{061c}' | '\u{200b}'..='\u{200f}' |
        '\u{2028}'..='\u{202e}' | '\u{2060}'..='\u{206f}' | '\u{feff}')
    })
}

pub(super) fn sensitive(bundle: &str) -> bool {
    let bundle = bundle.to_ascii_lowercase();
    [
        "keychainaccess",
        "passwords",
        "1password",
        "bitwarden",
        "securityagent",
        "authorizationhost",
        "loginwindow",
        "com.apple.terminal",
        "iterm2",
        "ghostty",
        "alacritty",
        "wezterm",
        "kitty",
        "scripteditor",
        "automator",
        "com.apple.systempreferences",
    ]
    .iter()
    .any(|part| bundle.contains(part))
}

fn search(field: &str) -> bool {
    let label = field.to_lowercase();
    label.contains("axsearchfield")
        || (label.starts_with("axtextfield ")
            && ["search", "suche", "suchen", "find"]
                .iter()
                .any(|w| label.split_whitespace().any(|s| s == *w)))
}

fn navigation(label: &str) -> bool {
    let (role, name) = label.split_once(' ').unwrap_or((label, ""));
    let name = name.trim().to_lowercase();
    let risk = [
        "send",
        "post",
        "submit",
        "publish",
        "share",
        "upload",
        "forward",
        "pay",
        "buy",
        "purchase",
        "order",
        "transfer",
        "confirm",
        "allow",
        "install",
        "run",
        "sign",
        "grant",
        "delete",
        "erase",
        "remove",
        "trash",
        "clear",
        "discard",
        "save",
        "replace",
        "unsubscribe",
        "senden",
        "teilen",
        "löschen",
        "kaufen",
        "zahlen",
        "bestätigen",
        "speichern",
        "entfernen",
    ];
    if risk.iter().any(|verb| name.contains(verb)) {
        return false;
    }
    match role {
        "AXTextField"
        | "AXTextArea"
        | "AXSearchField"
        | "AXRow"
        | "AXCell"
        | "AXTab"
        | "AXDisclosureTriangle"
        | "AXPopUpButton"
        | "AXComboBox" => true,
        "AXLink" => !name.is_empty(),
        "AXButton" | "AXMenuItem" | "AXRadioButton" => matches!(
            name.as_str(),
            "search"
                | "find"
                | "inbox"
                | "back"
                | "next"
                | "previous"
                | "new tab"
                | "new message"
                | "new document"
                | "compose"
                | "filter"
                | "sort"
                | "today"
                | "calendar"
                | "mail"
                | "view"
                | "show more"
                | "more"
                | "expand"
                | "sidebar"
                | "show sidebar"
                | "suche"
                | "suchen"
                | "weiter"
                | "zurück"
                | "posteingang"
                | "kalender"
                | "heute"
                | "verfassen"
        ),
        _ => false,
    }
}

pub(super) fn evaluate(
    goal: &str,
    frame: &Frame,
    action: &Action,
) -> Result<(String, Option<String>)> {
    let focus = frame.focused.as_deref().unwrap_or("");
    if sensitive(&frame.window.bundle) || focus.to_lowercase().contains("securetext") {
        return Err(SENSITIVE);
    }
    let (summary, detail) = match action {
        Action::Click { index } => {
            let name = frame
                .labels
                .get(index)
                .filter(|s| !s.is_empty() && s.len() <= 512 && plain(s))
                .ok_or(INVALID)?;
            (
                "Click",
                (!navigation(name)).then(|| format!("Click “{name}”")),
            )
        }
        Action::Type { text } => {
            if text.trim().is_empty() || text.len() > 1024 || !plain(text) || focus.is_empty() {
                return Err(INVALID);
            }
            let literal = goal.to_lowercase().contains(&text.to_lowercase());
            let editing = focus.starts_with("AXTextField")
                || focus.starts_with("AXTextArea")
                || search(focus);
            let safe = literal && editing && !text.contains("://") && !text.contains(':');
            (
                "Type",
                (!safe).then(|| format!("Type “{text}” into the focused field")),
            )
        }
        Action::Key { key, modifiers } => {
            let combo = modifiers.iter().map(String::as_str).collect::<Vec<_>>();
            let safe = match (key.as_str(), combo.as_slice()) {
                (
                    "tab" | "escape" | "up" | "down" | "left" | "right" | "pageup" | "pagedown",
                    [],
                )
                | ("tab", ["shift"])
                | ("f" | "l" | "t" | "n" | "a", ["cmd"])
                | ("f", ["cmd", "shift"] | ["shift", "cmd"]) => true,
                ("return", []) => search(focus),
                ("backspace" | "space", []) => false,
                _ => return Err(INVALID),
            };
            (
                "Key",
                (!safe).then(|| format!("Press {key} in the current window")),
            )
        }
        Action::Scroll { direction, amount }
            if matches!(direction.as_str(), "up" | "down" | "left" | "right")
                && (1..=50).contains(amount) =>
        {
            ("Scroll", None)
        }
        Action::Pixel { x, y } if frame.image.is_some() => (
            "Click",
            Some(format!("Click unlabelled position ({x}, {y})")),
        ),
        Action::Drag {
            from_x,
            from_y,
            to_x,
            to_y,
        } if frame.image.is_some() && (from_x, from_y) != (to_x, to_y) => (
            "Drag",
            Some(format!("Drag ({from_x}, {from_y}) to ({to_x}, {to_y})")),
        ),
        _ => return Err(INVALID),
    };
    Ok((
        summary.to_owned(),
        detail.map(|d| format!("{} · {d}?", frame.window.app)),
    ))
}
