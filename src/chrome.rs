//! Shared controls for the black command bar, preference sheets and pickers.
use rune::{Color, Cursor, El, Icon, el, row, text, tok::TextStyle};

pub(super) const BLACK: Color = Color::BLACK;
pub(super) const FG: Color = Color {
    a: 0.92,
    ..Color::WHITE
};
pub(super) const MUTED: Color = Color {
    a: 0.55,
    ..Color::WHITE
};
pub(super) const LINE: Color = Color {
    a: 0.10,
    ..Color::WHITE
};
// Linear sRGB equivalents of the desktop live and attention colors.
pub(super) const GREEN: Color = Color {
    r: 0.04374,
    g: 0.38643,
    b: 0.20156,
    a: 1.,
};
pub(super) const ERROR: Color = Color {
    r: 0.694,
    g: 0.153,
    b: 0.141,
    a: 1.,
};
pub(super) const BODY: TextStyle = TextStyle::new(13., 500.);
pub(super) const TITLE: TextStyle = TextStyle::new(16., 600.);
pub(super) const SMALL: TextStyle = TextStyle::new(12., 500.);

pub(super) fn icon(glyph: &'static Icon, size: f32, ink: Color) -> El {
    rune::icon(glyph, size).color(ink).a11y_hidden()
}

pub(super) fn interactive(label: impl Into<String>) -> El {
    row()
        .role("button")
        .label(label)
        .hit()
        .focusable(true)
        // Include controls in Rune's keyboard traversal. Ordinary keys still
        // fall through to the focused editor or the overlay.
        .on_key(|_: &mut super::Panel, _, _| false)
        .focus_ring(1., 1., Color::WHITE)
        .cursor(Cursor::Pointer)
        .items_center()
        .hover(LINE)
        .press(Color::WHITE.alpha(0.16))
}

pub(super) fn tool(label: &'static str, glyph: &'static Icon) -> El {
    interactive(label)
        .size(32., 32.)
        .radius(16.)
        .center()
        .child(icon(glyph, 17., MUTED))
}

pub(super) fn button(label: &'static str, primary: bool) -> El {
    let base = interactive(label).h(32.).radius(16.).center();
    let (control, ink) = if primary {
        (
            base.fill(FG)
                .hover(Color::WHITE)
                .press(Color::WHITE.alpha(0.76)),
            BLACK,
        )
    } else {
        (base.fill(Color::WHITE.alpha(0.06)), FG)
    };
    control.child(text(label).font(TextStyle::new(12., 560.)).color(ink))
}

pub(super) fn sheet() -> El {
    el().fill(BLACK).radius(20.).border(1., LINE)
}
