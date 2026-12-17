//! Offscreen Rune snapshots with synthetic state, no polling and no input events.

use std::io::Read;
use std::path::PathBuf;
use std::sync::{Arc, atomic::AtomicBool};
use std::time::{Duration, Instant};

use rune::{AppSpec, RunOptions, TextEdit, WindowOptions, WindowSpec};

use super::{Panel, Phase, view};
use crate::driver::Review;
use crate::voice::Recording;

pub(super) fn capture(panel: Panel, name: &str) {
    let dir = PathBuf::from(
        std::env::var_os("HYPRDRV_RENDER_DIR")
            .expect("set HYPRDRV_RENDER_DIR to an existing directory"),
    );
    assert!(dir.is_dir(), "missing directory {}", dir.display());
    let stem = name.strip_suffix(".png").unwrap_or(name);
    assert!(
        !stem.is_empty()
            && stem
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
    );
    let path = dir.join(format!("{stem}.png"));
    let size = panel.size();
    let args = ["--snap", path.to_str().expect("UTF-8 path"), "--scale", "2"];
    rune::tooling::try_run_windows_with_args(
        RunOptions::default(),
        args.map(String::from),
        move |_| {
            let app = AppSpec::new("hyprdrv", size, Panel::default, view);
            [WindowSpec::new("compact", app)
                .state(panel)
                .options(WindowOptions {
                    transparent: true,
                    borderless: true,
                    min_size: Some(size),
                    ..Default::default()
                })]
        },
    )
    .expect("render offscreen");

    let mut header = [0; 24];
    std::fs::File::open(&path)
        .unwrap()
        .read_exact(&mut header)
        .unwrap();
    assert_eq!(&header[..8], b"\x89PNG\r\n\x1a\n");
    assert_eq!(header[16..20], ((size.0 * 2.).round() as u32).to_be_bytes());
    assert_eq!(header[20..24], ((size.1 * 2.).round() as u32).to_be_bytes());
}

fn ready() -> Panel {
    Panel {
        focused: true,
        visible: Arc::new(AtomicBool::new(true)),
        ..Default::default()
    }
}

#[test]
#[ignore = "requires an offscreen renderer and HYPRDRV_RENDER_DIR"]
fn compact_bar() {
    capture(ready(), "idle");
    capture(
        Panel {
            draft: TextEdit::new("Open Calendar"),
            ..ready()
        },
        "typing",
    );

    let (recording, _signal, _updates) = Recording::synthetic();
    capture(
        Panel {
            recording: Some(recording),
            phase: Phase::Live(Instant::now() - Duration::from_secs(3)),
            held: true,
            transcript: "What’s on my calendar today?".into(),
            level: 0.6,
            ..ready()
        },
        "listening",
    );

    capture(
        Panel {
            review: Some(Review {
                id: 1,
                label: crate::schedule::Source::Outlook.label().into(),
                alternate: Some(crate::schedule::Source::Google.label().into()),
                point: None,
            }),
            ..ready()
        },
        "review",
    );
    capture(
        Panel {
            review: Some(Review {
                id: 2,
                label: "Run automatically? Share app names and window text with planner via EAVS. Allow navigation, clicks and typing.\n\nFind yesterday’s invoice in Mail.".into(),
                alternate: None,
                point: None,
            }),
            ..ready()
        },
        "goal",
    );
    capture(
        Panel {
            task: Some(crate::driver::Task::synthetic().0),
            focused: false,
            executing: true,
            progress: "Planning · Step 3 of 32".into(),
            ..ready()
        },
        "progress",
    );
    capture(
        Panel {
            answer: "Outlook default calendar · local times\nRecurring events may be missing. Verify in Outlook.\n09:30–10:00  Design review\n14:00–14:15  Team check-in".into(),
            ..ready()
        },
        "result",
    );
}
