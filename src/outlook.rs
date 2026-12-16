//! Outlook for Mac 16. The reviewed action brings the calendar forward and
//! asks the default account's default calendar for today's visible instances.
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::process::Command;

use serde_json::Value;

use super::Event;

const INVALID: &str = "Could not verify today's Outlook events. Check the calendar in Outlook.";
const EMPTY: &str = "Outlook returned no events. Check the calendar for recurring meetings.";

pub(super) fn available() -> bool {
    Path::new("/Applications/Microsoft Outlook.app/Contents/MacOS/Microsoft Outlook")
        .metadata()
        .is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
        && Path::new("/Applications/Microsoft Outlook.app/Contents/Resources/Outlook.sdef")
            .is_file()
}

// No transcript, title or other variable input is embedded in the script.
// Outlook.sdef's "get occurrence of" can create a modified exception. Avoid
// it, even though Outlook's date filter may omit recurring appointments.
const SCRIPT: &str = r#"
function run() {
    const outlook = Application('/Applications/Microsoft Outlook.app');
    outlook.activate();
    for (let i = 0; i < 30 && !outlook.mainWindows.length; i++) delay(0.1);
    const main = outlook.mainWindows[0];
    main.view = 'calendar view';
    const now = new Date();
    outlook.goTo(now);
    if (main.view() !== 'calendar view') throw Error('Calendar unavailable');

    // Both endpoints are local midnights, including on daylight-saving days.
    const from = new Date(now.getFullYear(), now.getMonth(), now.getDate());
    const until = new Date(now.getFullYear(), now.getMonth(), now.getDate() + 1);
    const calendar = outlook.defaultAccount().defaultCalendar();
    const items = calendar.calendarEvents.whose({_and: [
        {startTime: {'<': until}}, {endTime: {'>': from}}
    ]})();
    if (!Array.isArray(items) || items.length > 256) throw Error('Invalid result');

    const rows = items.map(function(item) {
        const start = item.startTime();
        const end = item.endTime();
        if (!(start instanceof Date && end instanceof Date && start < end &&
              start < until && end > from)) throw Error('Invalid event range');
        return {start: Math.floor(start.getTime() / 1000), end: Math.floor(end.getTime() / 1000),
                allDay: item.allDayFlag(), title: item.subject()};
    });
    if (new Date() >= until) throw Error('Stale result');
    return JSON.stringify(rows);
}
"#;

pub(super) fn today(cancel: &dyn Fn() -> bool) -> Result<Vec<Event>, &'static str> {
    if cancel() {
        return Err("Cancelled");
    }
    if !available() {
        return Err("Microsoft Outlook is unavailable.");
    }
    let mut command = Command::new("/usr/bin/osascript");
    command.args(["-l", "JavaScript", "-e", SCRIPT]);
    parse(&super::read(command, cancel)?)
}

fn parse(bytes: &[u8]) -> Result<Vec<Event>, &'static str> {
    let data: Value = serde_json::from_slice(bytes).map_err(|_| INVALID)?;
    let rows = data.as_array().ok_or(INVALID)?;
    if rows.is_empty() {
        return Err(EMPTY);
    }
    if rows.len() > 256 {
        return Err(INVALID);
    }
    rows.iter()
        .map(|row| {
            let start = row["start"].as_i64().ok_or(INVALID)?;
            let end = row["end"].as_i64().ok_or(INVALID)?;
            if start >= end {
                return Err(INVALID);
            }
            let all_day = row["allDay"].as_bool().ok_or(INVALID)?;
            Ok(Event {
                start: (!all_day).then_some(start),
                end: (!all_day).then_some(end),
                title: row["title"].as_str().ok_or(INVALID)?.to_owned(),
            })
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn outlook_keeps_titles_as_data_and_distinguishes_all_day_events() {
        let rows = parse(
            br#"[
            {"start":1770000000,"end":1770003600,"allDay":false,"title":"Review \"plan\""},
            {"start":1770000000,"end":1770086400,"allDay":true,"title":"Holiday"}
        ]"#,
        )
        .unwrap();
        assert_eq!(rows.len(), 2);
        assert_eq!(
            (rows[0].start, rows[0].end),
            (Some(1770000000), Some(1770003600))
        );
        assert_eq!(rows[0].title, "Review \"plan\"");
        assert_eq!((rows[1].start, rows[1].end), (None, None));
    }

    #[test]
    fn unsupported_empty_or_partial_results_are_inconclusive() {
        for data in [
            "",
            "missing value",
            "null",
            "[]",
            "{}",
            r#"[{"start":10,"end":10,"allDay":true,"title":"Invalid"}]"#,
            r#"[{"start":10,"end":20,"allDay":false,"title":"Valid"},{}]"#,
        ] {
            assert!(parse(data.as_bytes()).is_err());
        }
    }
}
