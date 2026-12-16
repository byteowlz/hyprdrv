//! Read today's primary calendar through the user's configured gog account.
//! Credentials, account selection and calendar timezone remain with gog.
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::process::Command;

use chrono::{DateTime, NaiveDate};
use serde_json::Value;

use super::Event;

const INVALID: &str = "Could not read the Google Calendar response.";
const PARTIAL: &str = "Google Calendar returned an incomplete schedule.";

fn executable() -> Option<&'static str> {
    ["/opt/homebrew/bin/gog", "/usr/local/bin/gog"]
        .into_iter()
        .find(|path| {
            Path::new(path)
                .metadata()
                .is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
        })
}

pub(super) fn available() -> bool {
    executable().is_some()
}

pub(super) fn today(cancel: &dyn Fn() -> bool) -> Result<Vec<Event>, &'static str> {
    let mut command = Command::new(executable().ok_or("Google Calendar requires gog.")?);
    // --fields is the API field mask. Keep nextPageToken so gog can fetch
    // every page. --max controls page size and does not limit the whole day.
    command.args([
        "calendar",
        "events",
        "primary",
        "--today",
        "--all-pages",
        "--json",
        "--no-input",
        "--max",
        "100",
        "--fields",
        "nextPageToken,items(status,summary,start(date,dateTime),end(date,dateTime))",
    ]);
    parse(&super::read(command, cancel)?)
}

fn parse(bytes: &[u8]) -> Result<Vec<Event>, &'static str> {
    let data: Value = serde_json::from_slice(bytes).map_err(|_| INVALID)?;
    if data.get("error").is_some() || data["nextPageToken"].as_str() != Some("") {
        return Err(PARTIAL);
    }
    let mut events = Vec::new();
    for row in data["events"].as_array().ok_or(INVALID)? {
        match row["status"].as_str() {
            Some("cancelled") => continue,
            Some("confirmed" | "tentative") => {}
            _ => return Err(INVALID),
        }
        let (start, end) = times(&row["start"], &row["end"])?;
        let summary = match row.get("summary") {
            Some(value) => value.as_str().ok_or(INVALID)?,
            None => "",
        };
        // An event title can originate outside the user's organization. Keep
        // it to one line, discard directional overrides and bound its display.
        let title: String = summary
            .trim()
            .chars()
            .take(256)
            .map(|c| {
                if c.is_control()
                    || matches!(c, '\u{061c}' | '\u{200e}' | '\u{200f}' |
                '\u{2028}'..='\u{202e}' | '\u{2066}'..='\u{2069}')
                {
                    ' '
                } else {
                    c
                }
            })
            .collect();
        events.push(Event {
            start,
            end,
            title: if title.trim().is_empty() {
                "Busy".into()
            } else {
                title
            },
        });
    }
    Ok(events)
}

fn times(start: &Value, end: &Value) -> Result<(Option<i64>, Option<i64>), &'static str> {
    match (
        start.get("dateTime"),
        end.get("dateTime"),
        start.get("date"),
        end.get("date"),
    ) {
        (Some(a), Some(b), None, None) => {
            let time = |v: &Value| {
                DateTime::parse_from_rfc3339(v.as_str()?)
                    .ok()
                    .map(|t| t.timestamp())
            };
            let (a, b) = (time(a).ok_or(INVALID)?, time(b).ok_or(INVALID)?);
            if b <= a {
                return Err(INVALID);
            }
            Ok((Some(a), Some(b)))
        }
        (None, None, Some(a), Some(b)) => {
            let date = |v: &Value| NaiveDate::parse_from_str(v.as_str()?, "%Y-%m-%d").ok();
            if date(b).ok_or(INVALID)? <= date(a).ok_or(INVALID)? {
                return Err(INVALID);
            }
            Ok((None, None))
        }
        _ => Err(INVALID),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn only_a_complete_empty_result_means_free() {
        assert!(
            parse(br#"{"events":[],"nextPageToken":""}"#)
                .unwrap()
                .is_empty()
        );
        for body in [
            "",
            "{}",
            r#"{"events":[]}"#,
            r#"{"events":[],"nextPageToken":"another"}"#,
            r#"{"events":[],"nextPageToken":"","error":"private text"}"#,
            r#"{"events":null,"nextPageToken":""}"#,
        ] {
            assert!(parse(body.as_bytes()).is_err());
        }
    }

    #[test]
    fn offsets_all_day_and_cancelled_tombstones() {
        let data = json!({"nextPageToken":"","events":[
            {"status":"cancelled"},
            {"status":"confirmed","summary":"One\nline\u{202e}","start":{"dateTime":"2026-03-29T01:30:00+01:00"},
             "end":{"dateTime":"2026-03-29T03:30:00+02:00"}},
            {"status":"tentative","start":{"date":"2026-03-29"},"end":{"date":"2026-03-31"}}
        ]});
        let events = parse(&serde_json::to_vec(&data).unwrap()).unwrap();
        assert_eq!(events.len(), 2);
        assert_eq!(events[0].end.unwrap() - events[0].start.unwrap(), 3600);
        assert_eq!(events[0].title.trim(), "One line");
        assert_eq!((events[1].start, events[1].end), (None, None));
        assert_eq!(events[1].title, "Busy");
    }

    #[test]
    fn malformed_times_never_become_all_day() {
        let start = json!({"date":"2026-03-29"});
        assert!(times(&start, &start).is_err());
        assert!(times(&start, &json!({"dateTime":"2026-03-30T00:00:00Z"})).is_err());
        assert!(times(&start, &json!({"date":"2026-02-31"})).is_err());
    }
}
