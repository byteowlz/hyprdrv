//! One view for the live, transparent panel and the synthetic demo.
use crate::fixture;
use crate::model::{Problem, Rank, Rect, Search, Services, State};
use rune::{
    AppSpec, Color, Cx, El, Key, KeyEvent, RunOptions, Tx, WindowOptions, WindowSpec, el, oklch,
    row, text, tok::TextStyle,
};

pub fn edit(s: &mut Search, event: &KeyEvent) -> bool {
    match &event.key {
        Key::Text(t) if !event.mods.cmd && !event.mods.ctrl => s.type_text(t),
        Key::Backspace if event.mods.cmd => s.clear(),
        Key::Backspace => s.backspace(),
        Key::Down => s.cycle(false),
        Key::Up => s.cycle(true),
        Key::Tab => s.cycle(event.mods.shift),
        Key::Escape => s.clear(),
        Key::Enter => {} // Guide mode has no execution gesture.
        _ => return false,
    }
    true
}

fn pill_position(s: &Search, area: Rect, sample: bool) -> Rect {
    let w = 490f64.min(area.w - 24.);
    let x = (area.w - w) / 2.;
    let y = if sample { 24. } else { 46. };
    let mut pill = Rect::new(x, y, w, 56.);
    if s.targets().any(|c| pill.intersect(&c.frame).is_some()) {
        pill.y = (area.h - 96.).max(0.);
    }
    pill
}

pub fn render(mut root: El, s: &Search, area: Rect, sample: bool) -> El {
    let black = oklch(0.158, 0.008, 240.);
    let white = Color::WHITE;
    let mint = oklch(0.9, 0.156, 164.);
    let green = oklch(0.56, 0.123, 165.);
    let muted = white.alpha(0.67);
    let status = s.status();
    for (i, c) in s.targets().enumerate() {
        let f = c.frame;
        let (x, y, w, h) = (f.x as f32, f.y as f32, f.w as f32, f.h as f32);
        let active = i == 0;
        root = root
            .child(
                el().absolute(x - 6., y - 6.)
                    .size(w + 12., h + 12.)
                    .radius(12.)
                    .border(4., white.alpha(if active { 0.95 } else { 0.55 })),
            )
            .child(
                el().key(format!("match-{i}"))
                    .absolute(x - 5., y - 5.)
                    .size(w + 10., h + 10.)
                    .radius(11.)
                    .border(
                        if active { 2.75 } else { 1.6 },
                        if active { green } else { green.alpha(0.65) },
                    )
                    .fill(if active {
                        mint.alpha(0.09)
                    } else {
                        Color::TRANSPARENT
                    }),
            );
    }
    let pos = pill_position(s, area, sample);
    let w = pos.w as f32;
    let mut bar = row()
        .key("guide")
        .absolute(pos.x as f32, pos.y as f32)
        .size(w, 56.)
        .radius(28.)
        .fill(black)
        .shadow(4., 14., black.alpha(0.17));
    // Parallel strokes form a small fast-forward mark.
    for i in 0..3 {
        for j in 0..14 {
            bar = bar.child(
                el().absolute(24. + i as f32 * 6. + (13 - j) as f32 * 0.42, 19. + j as f32)
                    .size(3., 4.)
                    .radius(1.5)
                    .fill(mint.alpha([0.45, 0.75, 1.][i])),
            );
        }
    }
    if matches!(s.state, State::Error(_)) {
        bar = bar.child(
            text(status)
                .absolute(58., 19.)
                .w(w - 80.)
                .truncate()
                .font(TextStyle::new(14., 520.))
                .color(white),
        );
    } else {
        let prompt = if s.query.is_empty() {
            "Type a control name"
        } else {
            &s.query
        };
        bar = bar
            .child(
                text("Find")
                    .absolute(57., 18.)
                    .font(TextStyle::new(15., 600.))
                    .color(mint),
            )
            .child(
                el().absolute(104., 16.)
                    .size(1., 24.)
                    .fill(white.alpha(0.25)),
            )
            .child(
                text(prompt.to_owned())
                    .key("query")
                    .absolute(121., 17.)
                    .w((w - 257.).max(20.))
                    .truncate_head()
                    .font(TextStyle::new(16., 520.))
                    .color(if s.query.is_empty() { muted } else { white }),
            )
            .child(
                row()
                    .absolute(w - 123., 12.)
                    .size(105., 32.)
                    .center()
                    .radius(16.)
                    .fill(white.alpha(0.095))
                    .child(
                        text(status)
                            .key("status")
                            .font(TextStyle::new(13., 540.))
                            .color(white.alpha(0.86)),
                    ),
            );
    }
    root.child(bar)
}

const SIZE: (f32, f32) = (840., 464.);

fn sample(rank: Rank) -> Search {
    let mut s = Search::new(rank);
    s.set_controls(fixture::controls());
    s.example("Export");
    s
}
fn demo_view(s: &Search, _: &mut Cx<Search>) -> El {
    render(
        fixture::backdrop(),
        s,
        Rect::new(0., 0., SIZE.0.into(), SIZE.1.into()),
        true,
    )
}
fn demo_key(s: &mut Search, event: &KeyEvent, tx: &mut Tx) -> bool {
    tx.instant();
    if matches!(s.state, State::Error(_)) {
        s.set_controls(fixture::controls());
    }
    edit(s, event)
}
pub fn demo(rank: Rank, args: Vec<String>) -> Result<(), String> {
    let spec = AppSpec {
        scenes: &[
            ("edit", |s: &mut Search| s.example("edit")),
            ("missing", |s| s.example("save")),
            ("blank", |s| s.clear()),
            ("denied", |s| s.fail(Problem::Permission)),
        ],
        on_key: Some(demo_key),
        ..AppSpec::new(
            "hyprdrv · Guide demo",
            SIZE,
            || sample(Services::default().rank),
            demo_view,
        )
    };
    rune::tooling::try_run_windows_with_args(RunOptions::default(), args, move |_| {
        vec![
            WindowSpec::new("demo", spec)
                .state(sample(rank))
                .options(WindowOptions {
                    resizable: false,
                    ..Default::default()
                }),
        ]
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use rune::{Env, Runtime};

    #[test]
    fn rune_keyboard_path_updates_rings_and_clears() {
        let mut rt = Runtime::new(
            sample(Services::default().rank),
            demo_view,
            SIZE,
            Env::new(true, 2.),
        );
        rt.on_key = Some(demo_key);
        rt.frame(0.);
        let key = |key| KeyEvent {
            key,
            mods: Default::default(),
        };
        assert!(rt.presented("match-0").is_some());
        rt.key(key(Key::Text("edit".into())));
        rt.frame(0.016);
        assert!(rt.presented("match-1").is_some());
        rt.key(key(Key::Tab));
        rt.frame(0.016);
        assert_eq!(rt.state.status(), "2 of 2");
        rt.key(key(Key::Enter));
        rt.frame(0.016);
        assert_eq!(rt.state.status(), "2 of 2");
        rt.key(key(Key::Escape));
        rt.frame(0.016);
        assert!(rt.state.query.is_empty());
        assert!(rt.presented("match-0").is_none());
    }
    #[test]
    fn pill_moves_away_from_matches() {
        let mut s = sample(Services::default().rank);
        let area = Rect::new(0., 0., 400., 500.);
        let mut items = fixture::controls();
        items[3].frame = Rect::new(100., 50., 60., 20.);
        s.set_controls(items);
        let bar = pill_position(&s, area, false);
        assert!(bar.y > 100. && bar.right() < area.w);
    }
}
