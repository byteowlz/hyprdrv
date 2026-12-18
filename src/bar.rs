//! A single focus surface. Only pending reviews expose a Run action.
use rune::text::{RichLayoutOptions, measure_with};
use rune::{Color, El, Key, ScrollSpec, el, row, text, text_input, tok::Family};

use super::chrome::{self, BODY, ERROR, FG, GREEN, MUTED, SMALL, TITLE};
use super::{LIMIT, Panel, Phase, Review, SIZE, icons};
use crate::schedule::Source;

const REVIEW_WIDTH: f32 = 190.;
const RESULT_WIDTH: f32 = 296.;
const END: f32 = 298.;

fn height_for(value: &str, width: f32) -> f32 {
    measure_with(
        value,
        &[],
        BODY,
        Some(width),
        RichLayoutOptions::new().wrap_anywhere(),
    )
    .1
    .ceil()
}

impl Panel {
    pub(super) fn size(&self) -> (f32, f32) {
        if !self.accepts_input() && self.message().is_none() {
            return SIZE;
        }
        let h = if self.settings.open {
            self.settings.height()
        } else if let Some(review) = &self.review {
            let caption = if review.alternate.is_some() { 20. } else { 0. };
            (height_for(label(review, self.alternate), REVIEW_WIDTH) + caption + 22.)
                .clamp(SIZE.1, 240.)
        } else if let Some((_, body)) = self.message() {
            // Large calendars stay scrollable. Don't shape a day of events to size a window.
            if body.len() > 1024 {
                300.
            } else {
                (height_for(body, RESULT_WIDTH) + 76.).clamp(94., 300.)
            }
        } else {
            SIZE.1
        };
        (SIZE.0, h)
    }

    pub(super) fn message(&self) -> Option<(&'static str, &str)> {
        if let Phase::Error(reason) = self.phase {
            Some(("Stopped", reason))
        } else if !self.answer.is_empty() {
            Some(("Result", &self.answer))
        } else {
            None
        }
    }
}

fn label(review: &Review, alternate: bool) -> &str {
    if alternate {
        review.alternate.as_ref().unwrap_or(&review.label)
    } else {
        &review.label
    }
}

fn pill() -> El {
    chrome::sheet().radius(22.).size(SIZE.0, SIZE.1)
}

pub(super) fn resume(agent_mode: bool) -> El {
    let (label, help, title) = if agent_mode {
        (
            "Review Pi request",
            "Esc cancels the request",
            "Click to review Pi request",
        )
    } else {
        (
            "Resume hyprdrv",
            "Control + Option + Space stops the session",
            "Click to resume hyprdrv",
        )
    };
    pill()
        .key("resume")
        .center()
        .label(label)
        .help(help)
        .child(text(title).font(BODY).color(MUTED))
        .on_press::<Panel>(|_| {})
}

fn close(s: &Panel, title: &'static str, y: f32) -> El {
    let session = s.session;
    chrome::tool(title, &icons::CLOSE)
        .key(format!("{title}-{session}"))
        .absolute(END, y)
        .on_press_tx(move |p: &mut Panel, tx| {
            if p.session == session {
                tx.instant();
                p.clear()
            }
        })
}

fn microphone(s: &Panel) -> El {
    let empty = s.draft.text.is_empty();
    let mic = row()
        .absolute(6., 6.)
        .size(32., 32.)
        .center()
        .radius(16.)
        .fill(Color::WHITE.alpha(0.06))
        .child(chrome::icon(
            &icons::MIC,
            17.,
            if empty { FG } else { MUTED },
        ));
    if empty {
        let session = s.session;
        let busy = s.task.is_some();
        mic.key(format!("mic-{session}-{busy}"))
            .label(if busy {
                "Stop and record a new command"
            } else {
                "Start recording"
            })
            .help(if busy {
                "Hold Space or type to replace. Command + E to edit."
            } else {
                "Hold Space to talk or click to record"
            })
            .cursor(rune::Cursor::Pointer)
            .hover(chrome::LINE)
            .on_press_tx(move |p: &mut Panel, tx| {
                if p.session == session {
                    tx.instant();
                    p.start(false, tx)
                }
            })
    } else {
        mic.a11y_hidden()
    }
}

fn prompt(s: &Panel) -> El {
    let empty = s.draft.text.is_empty();
    let action = if empty {
        chrome::tool("Settings", &icons::SETTINGS)
            .key("settings")
            .help("Settings (Command + ,)")
            .on_press_tx(Panel::configure)
    } else {
        let session = s.session;
        chrome::interactive("Submit command")
            .key(format!("submit-{session}"))
            .center()
            .size(32., 32.)
            .radius(16.)
            .fill(FG)
            .hover(Color::WHITE)
            .press(MUTED)
            .child(chrome::icon(&icons::SEND, 17., chrome::BLACK))
            .on_press_tx(move |p: &mut Panel, tx| {
                if p.session == session {
                    p.submit(tx)
                }
            })
    };
    let placeholder = if s.saved.is_some() {
        "Settings saved"
    } else {
        "Hold Space to talk, or type"
    };
    let input = text_input(&s.draft, BODY)
        .key("command")
        .label("Command")
        .single_line()
        .absolute(48., 6.)
        .size(232., 32.)
        .py(8.)
        .color(FG)
        .caret(FG, Color::WHITE.alpha(0.26))
        .placeholder(placeholder, MUTED)
        .on_edit(|p: &mut Panel| &mut p.draft)
        .on_input_key(|p: &mut Panel, ev, tx| {
            // A space within a typed goal must stay in the native editor.
            let talk = matches!(&ev.key, Key::Text(c) if c==" " && p.draft.text.is_empty() && ev.mods==Default::default());
            if talk || matches!(ev.key, Key::Escape | Key::Command(',' | 'l' | 'q') | Key::Enter) {
                p.key(ev, tx);
                return true;
            }
            false
        });
    pill()
        .child(microphone(s))
        .child(input)
        .child(
            el().absolute(290., 13.)
                .size(1., 18.)
                .fill(Color::WHITE.alpha(0.14)),
        )
        .child(action.absolute(END, 6.))
}

fn status(value: &str, width: f32) -> El {
    row()
        .absolute(38., 6.)
        .size(width, 32.)
        .items_center()
        .child(
            text(value.to_owned())
                .key("transcript")
                .font(BODY)
                .color(FG)
                .w(width)
                .truncate_head(),
        )
}

fn voice(s: &Panel) -> El {
    let finishing = matches!(s.phase, Phase::Finishing | Phase::Finalized);
    let elapsed = if let Phase::Live(at) = s.phase {
        at.elapsed().as_secs().min(LIMIT)
    } else {
        0
    };
    let value = if !s.transcript.is_empty() {
        &s.transcript
    } else if finishing {
        "Finishing…"
    } else if matches!(s.phase, Phase::Starting) {
        "Connecting…"
    } else {
        "Listening…"
    };
    let control = if finishing {
        close(s, "Cancel", 6.)
    } else {
        let session = s.session;
        chrome::tool("Finish recording", &icons::STOP)
            .key(format!("finish-{session}"))
            .absolute(END, 6.)
            .on_press_tx(move |p: &mut Panel, tx| {
                if p.session == session {
                    tx.instant();
                    p.finish()
                }
            })
    };
    // Only the live microphone gets the green input indicator.
    let color = if matches!(s.phase, Phase::Live(_)) {
        GREEN.alpha(0.75 + 0.25 * s.level)
    } else {
        MUTED
    };
    pill()
        .child(
            el().absolute(16., 17.5)
                .size(9., 9.)
                .radius(4.5)
                .fill(color),
        )
        .child(status(value, 206.))
        .child(
            row().absolute(252., 6.).size(40., 32.).center().child(
                text(format!("{}:{:02}", elapsed / 60, elapsed % 60))
                    .font(SMALL.family(Family::SystemMono))
                    .color(MUTED),
            ),
        )
        .child(control)
}

fn review(s: &Panel, step: &Review, h: f32) -> El {
    let id = step.id;
    let alternate = s.alternate;
    let value = label(step, alternate);
    let is_calendar = [Source::Outlook, Source::Google]
        .iter()
        .any(|source| source.label() == value);
    let glyph = if is_calendar {
        &icons::QUEUED
    } else {
        &icons::FORWARD
    };
    let dual = step.alternate.is_some();
    let y = (h - 32.) / 2.;
    let top = if h == SIZE.1 { 13. } else { 10. };
    let area = h - top - if dual { 30. } else { 10. };
    let mut surface = chrome::sheet()
        .size(SIZE.0, h)
        .radius(22.)
        .child(
            row()
                .absolute(6., y)
                .size(32., 32.)
                .center()
                .child(chrome::icon(glyph, 17., MUTED)),
        )
        .child(
            el().absolute(42., top)
                .size(REVIEW_WIDTH, area)
                .key(format!("proposal-{id}-{alternate}"))
                .scroll(ScrollSpec {
                    stick_bottom: false,
                })
                .child(
                    text(value.to_owned())
                        .font(BODY)
                        .key("transcript")
                        .w(REVIEW_WIDTH)
                        .color(FG)
                        .wrap_anywhere(),
                ),
        )
        .child(
            chrome::button("Run", true)
                .key(format!("review-{id}-{alternate}"))
                .focusable(false)
                .absolute(240., y)
                .w(50.)
                .on_press_tx(move |s: &mut Panel, tx| {
                    tx.instant();
                    s.confirm(id, alternate, tx)
                }),
        )
        .child(close(s, "Cancel", y));
    if dual {
        surface = surface.child(
            row()
                .key("switch")
                .absolute(42., h - 31.)
                .size(REVIEW_WIDTH, 27.)
                .items_center()
                .label("Switch calendar")
                .cursor(rune::Cursor::Pointer)
                .child(text("Tab to switch calendars").font(SMALL).color(MUTED))
                .on_press(move |s: &mut Panel| {
                    if s.accepts_input() && s.review.as_ref().is_some_and(|r| r.id == id) {
                        s.alternate = !s.alternate;
                    }
                }),
        );
    }
    surface
}

fn result(s: &Panel, title: &str, body: &str, h: f32, failed: bool) -> El {
    chrome::sheet()
        .size(SIZE.0, h)
        .child(
            row()
                .absolute(18., 14.)
                .size(244., 32.)
                .items_center()
                .child(
                    text(title)
                        .font(TITLE)
                        .color(if failed { ERROR } else { FG }),
                ),
        )
        .child(close(s, "Close", 14.).absolute(292., 14.))
        .child(
            el().absolute(18., 54.)
                .size(300., h - 70.)
                .key("words")
                .scroll(ScrollSpec {
                    stick_bottom: false,
                })
                .child(
                    text(body.to_owned())
                        .key("transcript")
                        .w(RESULT_WIDTH)
                        .font(BODY)
                        .color(FG)
                        .wrap_anywhere(),
                ),
        )
}

pub(super) fn view(s: &Panel, h: f32) -> El {
    if let Some(step) = &s.review {
        return review(s, step, h);
    }
    if s.task.is_some() {
        return pill()
            .child(microphone(s))
            .child(status(&s.progress, 238.).absolute(48., 6.))
            .child(close(s, "Stop", 6.));
    }
    if let Some((title, body)) = s.message() {
        return result(s, title, body, h, matches!(s.phase, Phase::Error(_)));
    }
    if s.recording.is_some() {
        return voice(s);
    }
    prompt(s)
}
