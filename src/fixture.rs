//! Synthetic audio editor for the standalone demo and offscreen checks.
//! The toolbar and guide both use the same point-space rectangles.
use crate::model::Rect;
use rune::{Color, El, col, el, oklch, row, text, tok::TextStyle};

use crate::model::Control;

pub fn controls() -> Vec<Control> {
    [
        ("Trim", "edit", 416., 70.),
        ("Split", "edit", 506., 70.),
        ("Share", "output", 596., 78.),
        ("Export", "output", 694., 88.),
    ]
    .into_iter()
    .map(|(name, keyword, x, width)| Control {
        name: name.into(),
        keywords: vec![keyword.into()],
        frame: Rect::new(x, 126., width, 34.),
    })
    .collect()
}

fn block(x: f32, y: f32, w: f32, h: f32, radius: f32, fill: Color) -> El {
    el().absolute(x, y).size(w, h).radius(radius).fill(fill)
}

fn label(x: f32, y: f32, value: &str, size: f32, weight: f32, ink: Color) -> El {
    text(value.to_owned())
        .absolute(x, y)
        .font(TextStyle::new(size, weight))
        .color(ink)
}

fn track(name: &str, top: f32, hue: f32, phase: f32, amplitude: f32) -> El {
    let wave = oklch(0.54, 0.145, hue);
    let mut lane = row()
        .absolute(58., top)
        .size(724., 64.)
        .child(block(0., 22., 3., 20., 1.5, wave))
        .child(label(13., 23., name, 14., 550., oklch(0.3, 0.022, 260.)))
        .child(block(108., 0., 616., 64., 7., oklch(0.954, 0.025, hue)));
    // Two deterministic envelopes keep rendered snapshots independent of audio input.
    for i in 0..200 {
        let t = i as f32 + phase;
        let envelope = (t * 0.095).sin().abs() * (t * 0.043).cos().abs();
        let height = 2. + amplitude * envelope * (0.36 + 0.64 * (t * 5.12).sin().abs());
        lane = lane.child(block(
            116.5 + 3. * i as f32,
            32. - height / 2.,
            2.,
            height,
            1.,
            wave,
        ));
    }
    lane
}

pub fn backdrop() -> El {
    let ink = oklch(0.23, 0.023, 260.);
    let quiet = oklch(0.45, 0.025, 260.);
    let gray = oklch(0.946, 0.009, 260.);
    let mut root = col()
        .w_full()
        .h_full()
        .fill(oklch(0.9, 0.018, 250.))
        .child(block(34., 114., 772., 286., 18., ink.alpha(0.055)))
        .child(block(34., 110., 772., 286., 18., ink.alpha(0.08)))
        .child(block(34., 108., 772., 286., 18., Color::WHITE))
        .child(block(34., 178., 772., 1., 0., gray))
        .child(block(58., 137., 12., 12., 6., oklch(0.685, 0.19, 25.)))
        .child(block(78., 137., 12., 12., 6., oklch(0.82, 0.16, 79.)))
        .child(block(98., 137., 12., 12., 6., oklch(0.72, 0.17, 147.)))
        .child(label(132., 132., "Field notes", 17., 650., ink))
        .child(label(236., 134., "/   Morning take", 14., 460., quiet));

    for control in controls() {
        let f = control.frame;
        root = root.child(
            row()
                .absolute(f.x as f32, f.y as f32)
                .size(f.w as f32, f.h as f32)
                .center()
                .radius(8.)
                .fill(gray)
                .child(
                    text(control.name)
                        .font(TextStyle::new(14., 550.))
                        .color(ink),
                ),
        );
    }

    for i in 0..=6 {
        let x = 175. + i as f32 * 99.;
        root = root
            .child(label(
                x - 15.,
                193.,
                &format!("00:{:02}", i * 5),
                11.,
                520.,
                quiet,
            ))
            .child(block(x, 212., 1., 5., 0., quiet.alpha(0.42)));
    }
    root = root
        .child(track("Voice", 224., 254., 0., 54.))
        .child(track("Ambient", 302., 301., 47., 34.))
        .child(block(412., 216., 2., 155., 1., ink))
        .child(block(408., 214., 10., 7., 2., ink))
        .child(label(48., 420., "Sample window", 13., 590., quiet))
        .child(label(
            279.,
            420.,
            "Type “edit” or “output”",
            13.,
            500.,
            quiet,
        ));

    for (x, key, hint) in [
        (460., "Tab", "cycles matches"),
        (654., "Esc", "clears the query"),
    ] {
        root = root
            .child(
                row()
                    .absolute(x, 417.)
                    .size(37., 23.)
                    .center()
                    .radius(5.)
                    .fill(Color::WHITE.alpha(0.72))
                    .child(text(key).font(TextStyle::new(12., 600.)).color(ink)),
            )
            .child(label(x + 45., 420., hint, 13., 500., quiet));
    }
    root
}
