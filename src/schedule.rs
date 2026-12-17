//! Pick a calendar for review without opening it. After confirmation read
//! only that source. An unavailable source never triggers a second provider.
use std::io::{ErrorKind, Read};
use std::os::fd::OwnedFd;
use std::os::unix::net::UnixStream;
use std::process::{Child, Command, Stdio};
use std::thread;
use std::time::{Duration, Instant};

use chrono::{DateTime, Datelike, Local, NaiveDate};
use objc2_app_kit::NSWorkspace;

#[path = "google.rs"]
mod google;
#[path = "outlook.rs"]
mod outlook;

const GOOGLE_DAY: &str = "https://calendar.google.com/calendar/u/0/r/day";
const CANCELLED: &str = "Cancelled";
const INVALID: &str = "Could not verify the calendar times.";
const MAX_BYTES: usize = 1024 * 1024;
const MAX_EVENTS: usize = 256;

struct Event {
    start: Option<i64>,
    end: Option<i64>,
    title: String,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum Source {
    Outlook,
    Google,
}

pub(crate) struct Agenda {
    pub text: String,
    pub read: bool,
}

pub(crate) fn sources() -> Vec<Source> {
    let active = NSWorkspace::sharedWorkspace()
        .frontmostApplication()
        .and_then(|app| app.bundleIdentifier())
        .map(|id| id.to_string());
    ordered(active.as_deref(), outlook::available(), google::available())
}

fn ordered(front: Option<&str>, has_outlook: bool, has_gog: bool) -> Vec<Source> {
    use Source::{Google, Outlook};
    if !has_outlook {
        return vec![Google];
    }
    let browser = matches!(
        front,
        Some(
            "com.apple.Safari"
                | "com.google.Chrome"
                | "org.mozilla.firefox"
                | "com.microsoft.edgemac"
                | "com.brave.Browser"
                | "company.thebrowser.Browser"
                | "com.vivaldi.Vivaldi"
                | "com.operasoftware.Opera"
                | "org.chromium.Chromium"
        )
    );
    if browser && has_gog {
        vec![Google, Outlook]
    } else {
        vec![Outlook, Google]
    }
}

impl Source {
    pub(crate) fn label(self) -> &'static str {
        match self {
            Self::Outlook => "Open Outlook and read today's default calendar",
            Self::Google => {
                "Open Google Calendar and read today's primary calendar via gog if available"
            }
        }
    }

    pub(crate) fn check(self, cancel: &dyn Fn() -> bool) -> Result<Agenda, &'static str> {
        if cancel() {
            return Err(CANCELLED);
        }
        let day = Local::now().date_naive();
        let events = match self {
            Self::Outlook => outlook::today(cancel)?,
            Self::Google => {
                let mut open = Command::new("/usr/bin/open");
                open.arg(GOOGLE_DAY);
                read(open, cancel)?;
                if cancel() {
                    return Err(CANCELLED);
                }
                if !google::available() {
                    return Ok(Agenda {
                        text: "Opened Google Calendar in the browser. No events were read because gog is unavailable.".into(),
                        read: false,
                    });
                }
                google::today(cancel)?
            }
        };
        if cancel() {
            return Err(CANCELLED);
        }
        if Local::now().date_naive() != day {
            return Err("The day changed. Check today's schedule again.");
        }
        Ok(Agenda {
            text: render(self, events, day)?,
            read: true,
        })
    }
}

// Keep untrusted event titles on a single line and exclude directional
// overrides. Nothing from this display is routed back into command parsing.
fn title(text: &str) -> String {
    let line: String = text
        .chars()
        .take(256)
        .map(|c| {
            if c.is_control()
                || matches!(c, '\u{061c}' | '\u{200b}'..='\u{200f}'
                | '\u{2028}'..='\u{202e}' | '\u{2060}'..='\u{206f}' | '\u{feff}')
            {
                ' '
            } else {
                c
            }
        })
        .collect();
    let line = line.split_whitespace().collect::<Vec<_>>().join(" ");
    if line.is_empty() { "Busy".into() } else { line }
}

fn clock(seconds: i64, day: NaiveDate) -> Result<String, &'static str> {
    let utc = DateTime::from_timestamp(seconds, 0)
        .filter(|t| (1..=9998).contains(&t.year()))
        .ok_or(INVALID)?;
    let local = utc.with_timezone(&Local);
    let pattern = if local.date_naive() == day {
        "%H:%M"
    } else {
        "%d %b %H:%M"
    };
    Ok(local.format(pattern).to_string())
}

fn render(source: Source, mut events: Vec<Event>, day: NaiveDate) -> Result<String, &'static str> {
    if events.len() > MAX_EVENTS {
        return Err("More than 256 events returned. Check the calendar directly.");
    }
    let mut result = match source {
        Source::Outlook => "Outlook default calendar · local times\nRecurring events may be missing. Verify in Outlook.",
        Source::Google => "Google Calendar · local times\nThe gog primary calendar may differ from the browser account.",
    }.to_owned();
    if events.is_empty() {
        result.push_str("\nNo events returned for today.");
    }
    events.sort_by_key(|event| (event.start, event.end));
    for event in events {
        let when = match (event.start, event.end) {
            (None, None) => "All day".into(),
            (Some(start), Some(end)) if start < end => {
                format!("{}–{}", clock(start, day)?, clock(end, day)?)
            }
            _ => return Err(INVALID),
        };
        result.push_str(&format!("\n{when}  {}", title(&event.title)));
    }
    Ok(result)
}

struct Worker(Child);

impl Drop for Worker {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

// A nonblocking, anonymous socket pair lets the worker enforce the same
// deadline during output reads and process exit, without a detached reader.
fn read(mut command: Command, cancel: &dyn Fn() -> bool) -> Result<Vec<u8>, &'static str> {
    let failed = match command.get_program().to_str() {
        Some("/usr/bin/open") => "Could not open Google Calendar in the browser.",
        Some("/usr/bin/osascript") => {
            "Could not read Outlook. Check Automation access and calendar support."
        }
        _ => "Could not read the gog primary calendar. Check the configured Google account.",
    };
    let deadline = Instant::now() + Duration::from_secs(15);
    let (mut output, writer) = UnixStream::pair().map_err(|_| failed)?;
    output.set_nonblocking(true).map_err(|_| failed)?;
    if cancel() {
        return Err(CANCELLED);
    }
    let child = command
        .stdin(Stdio::null())
        .stdout(OwnedFd::from(writer))
        .stderr(Stdio::null())
        .spawn()
        .map_err(|_| failed)?;
    drop(command); // Release the parent's copy of the writer so EOF is observable.
    let mut worker = Worker(child);
    let mut bytes = Vec::new();
    let mut buf = [0; 8192];
    loop {
        if cancel() {
            return Err(CANCELLED);
        }
        if Instant::now() >= deadline {
            return Err("The calendar took too long to respond.");
        }
        match output.read(&mut buf) {
            Ok(0) => {
                if let Some(status) = worker.0.try_wait().map_err(|_| failed)? {
                    return if status.success() {
                        Ok(bytes)
                    } else {
                        Err(failed)
                    };
                }
            }
            Ok(n) => {
                if bytes.len() + n > MAX_BYTES {
                    return Err("The calendar response was too large.");
                }
                bytes.extend_from_slice(&buf[..n]);
                continue;
            }
            Err(e) if e.kind() == ErrorKind::Interrupted => continue,
            Err(e) if e.kind() == ErrorKind::WouldBlock => {}
            Err(_) => return Err(failed),
        }
        thread::sleep(Duration::from_millis(10));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use Source::{Google, Outlook};

    #[test]
    fn preferred_source_can_read_and_browser_only_is_always_an_option() {
        assert_eq!(
            ordered(Some("com.microsoft.Outlook"), true, true),
            [Outlook, Google]
        );
        assert_eq!(
            ordered(Some("com.apple.Safari"), true, true),
            [Google, Outlook]
        );
        assert_eq!(
            ordered(Some("com.google.Chrome"), true, false),
            [Outlook, Google]
        );
        assert_eq!(ordered(None, true, true), [Outlook, Google]);
        assert_eq!(ordered(None, false, false), [Google]);
    }

    #[test]
    fn calendar_titles_cannot_add_lines_or_directional_overrides() {
        assert_eq!(title(" \tReview\n\u{202e}  plan "), "Review plan");
        assert_eq!(title("\u{2066}"), "Busy");
        assert_eq!(title(&"ü".repeat(300)).chars().count(), 256);
    }

    #[test]
    fn bounded_reader_captures_output_and_respects_cancellation_before_spawn() {
        let mut echo = Command::new("/bin/echo");
        echo.arg("fixture");
        assert_eq!(read(echo, &|| false).unwrap(), b"fixture\n");
        let never = Command::new("/does/not/exist");
        assert_eq!(read(never, &|| true), Err(CANCELLED));
    }

    #[test]
    fn oversized_calendars_never_display_as_complete() {
        let day = NaiveDate::from_ymd_opt(2026, 12, 16).unwrap();
        let rows = (0..=MAX_EVENTS)
            .map(|_| Event {
                start: None,
                end: None,
                title: "Test".into(),
            })
            .collect();
        assert!(render(Google, rows, day).is_err());
    }

    #[test]
    fn sorted_local_schedule_discloses_source_limitations() {
        let day = NaiveDate::from_ymd_opt(2026, 12, 16).unwrap();
        let rows = vec![
            Event {
                start: Some(1800),
                end: Some(3600),
                title: "Later".into(),
            },
            Event {
                start: None,
                end: None,
                title: "Holiday".into(),
            },
            Event {
                start: Some(0),
                end: Some(600),
                title: "Earlier".into(),
            },
        ];
        let text = render(Outlook, rows, day).unwrap();
        assert!(text.contains("Recurring events"));
        assert!(text.contains("All day  Holiday"));
        assert!(text.find("Earlier").unwrap() < text.find("Later").unwrap());
        assert!(
            render(Google, vec![], day)
                .unwrap()
                .contains("browser account")
        );
        let bad = Event {
            start: Some(0),
            end: None,
            title: "Incomplete".into(),
        };
        assert_eq!(render(Outlook, vec![bad], day), Err(INVALID));
    }
}
