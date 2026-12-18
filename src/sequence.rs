//! Only a comma between complete items commits an early command. No ordinary
//! one-step reply, reasoning block or quoted example can enter this path.
use super::{INVALID, Step, display, parse_content};

type Result<T> = std::result::Result<T, &'static str>;

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Command {
    Target(String),
    Find,
    Query(String),
}

#[derive(Debug)]
pub(crate) enum Record {
    Single(Step),
    Sequence { command: Command, more: bool },
}

#[derive(Default)]
pub(crate) struct Decoder {
    raw: String,
    sent: usize,
    failed: bool,
}

impl Decoder {
    // When the provider replied with ordinary JSON, validate the entire
    // envelope and all its commands before yielding even the first one.
    pub(crate) fn buffered(raw: &str, emit: impl FnMut(Command) -> Result<()>) -> Result<Record> {
        if raw.len() > 16 * 1024 {
            return Err(INVALID);
        }
        Self {
            raw: raw.to_owned(),
            ..Self::default()
        }
        .finish(emit)
    }

    pub(crate) fn push(
        &mut self,
        text: &str,
        emit: impl FnMut(Command) -> Result<()>,
    ) -> Result<()> {
        if self.failed || text.len() > 16 * 1024 - self.raw.len() {
            self.failed = true;
            return Err(INVALID);
        }
        self.raw.push_str(text);
        // A comma commits an item. Once anything is queued, inspect each
        // delta so a visibly invalid suffix can revoke pending dispatch
        // even if the provider stalls before the next comma or stop.
        if self.sent > 0 || text.contains(',') {
            self.failed = true;
            if let Some(prefix) = inspect(&self.raw)? {
                self.send(prefix.ready, emit)?;
            }
            self.failed = false;
        }
        Ok(())
    }

    fn send(
        &mut self,
        ready: Vec<Command>,
        mut emit: impl FnMut(Command) -> Result<()>,
    ) -> Result<()> {
        for command in ready.into_iter().skip(self.sent) {
            emit(command)?;
            self.sent += 1;
        }
        Ok(())
    }

    pub(crate) fn finish(mut self, emit: impl FnMut(Command) -> Result<()>) -> Result<Record> {
        if self.failed {
            return Err(INVALID);
        }
        let Some(prefix) = inspect(&self.raw)? else {
            return parse_content(&self.raw).map(Record::Single);
        };
        let command = prefix.last.ok_or(INVALID)?;
        self.send(prefix.ready, emit)?;
        Ok(Record::Sequence {
            command,
            more: false,
        })
    }
}

// Consume one exact token and its trailing JSON whitespace. A partial
// match is valid only at the end of the received buffer.
fn take(tail: &mut &str, token: &str) -> Result<bool> {
    if let Some(after) = tail.strip_prefix(token) {
        *tail = ws(after);
        Ok(true)
    } else if token.starts_with(*tail) {
        Ok(false)
    } else {
        Err(INVALID)
    }
}

fn target(text: String, path: &[Command]) -> Result<Command> {
    let name = display(text, 100)?;
    let folded = name.to_lowercase();
    if name.contains("://")
        || name.starts_with("//")
        || folded.starts_with("www.")
        || reqwest::Url::parse(&name).is_ok()
        || path
            .iter()
            .any(|item| matches!(item, Command::Target(old) if old.to_lowercase() == folded))
    {
        return Err(INVALID);
    }
    Ok(Command::Target(name))
}

// Check the key against the path even when its value is still arriving.
// Only a single field can precede the closing brace. Let serde decode
// strings, including escaped quotes and commas, without scanning inside.
fn item(tail: &mut &str, path: &[Command]) -> Result<Option<Command>> {
    if !take(tail, "{")? {
        return Ok(None);
    }
    let keys: &[&str] = match path {
        [] => &[r#""target""#, r#""find""#],
        [Command::Find] => &[r#""query""#],
        _ => &[r#""target""#],
    };
    let key = keys
        .iter()
        .copied()
        .find(|key| tail.starts_with(*key) || key.starts_with(*tail))
        .ok_or(INVALID)?;
    if !take(tail, key)? || !take(tail, ":")? || tail.is_empty() {
        return Ok(None);
    }
    let command = if key == r#""find""# {
        if !take(tail, "true")? {
            return Ok(None);
        }
        Command::Find
    } else {
        if !tail.starts_with('"') {
            return Err(INVALID);
        }
        let source = *tail;
        let mut strings = serde_json::Deserializer::from_str(source).into_iter::<String>();
        let text = match strings.next().ok_or(INVALID)? {
            Ok(text) => text,
            Err(e) if e.is_eof() => return Ok(None),
            Err(_) => return Err(INVALID),
        };
        *tail = ws(&source[strings.byte_offset()..]);
        if key == r#""query""# {
            Command::Query(display(text, 1024)?)
        } else {
            target(text, path)?
        }
    };
    Ok(take(tail, "}")?.then_some(command))
}

#[derive(Default)]
struct Prefix {
    ready: Vec<Command>,
    last: Option<Command>,
}

fn ws(s: &str) -> &str {
    s.trim_start_matches([' ', '\t', '\n', '\r'])
}

// None is reserved for ordinary replies. Once the header matches, a broken
// stream can never fall back to another parser or be retried as a single step.
fn inspect(raw: &str) -> Result<Option<Prefix>> {
    let Some(mut tail) = ws(raw)
        .strip_prefix('{')
        .and_then(|s| ws(s).strip_prefix(r#""steps""#))
    else {
        return Ok(None);
    };
    let mut prefix = Prefix::default();
    tail = ws(tail);
    if !take(&mut tail, ":")? || !take(&mut tail, "[")? {
        return Ok(Some(prefix));
    }
    while let Some(item) = item(&mut tail, &prefix.ready)? {
        if tail.is_empty() {
            break;
        }
        if let Some(next) = tail.strip_prefix(',') {
            if prefix.ready.len() >= 4 || matches!(item, Command::Query(_)) {
                return Err(INVALID);
            }
            prefix.ready.push(item);
            tail = ws(next);
            continue;
        }
        let end = ws(tail.strip_prefix(']').ok_or(INVALID)?);
        if prefix.ready.is_empty() {
            return Err(INVALID);
        }
        if end.is_empty() {
            break;
        }
        if !ws(end.strip_prefix('}').ok_or(INVALID)?).is_empty() {
            return Err(INVALID);
        }
        prefix.last = Some(item);
        break;
    }
    Ok(Some(prefix))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn commits_once_at_delimiters_and_holds_last_until_finish() {
        let wire =
            r#" { "steps" : [ {"target":"München"}, {"target":"A\"},["} , {"target":"C"} ] } "#;
        let mut decoder = Decoder::default();
        let mut early = Vec::new();
        for (i, c) in wire.char_indices() {
            decoder
                .push(&c.to_string(), |cmd| {
                    early.push(cmd);
                    Ok(())
                })
                .unwrap();
            let received = &wire[..i + c.len_utf8()];
            let count =
                usize::from(received.contains("n\"},")) + usize::from(received.contains("[\"} ,"));
            assert_eq!(early.len(), count);
        }
        assert_eq!(
            early,
            [
                Command::Target("München".into()),
                Command::Target("A\"},[".into())
            ]
        );
        assert!(
            matches!(decoder.finish(|_| Err("unexpected")), Ok(Record::Sequence{command:Command::Target(name),more:false}) if name=="C")
        );
    }

    #[test]
    fn find_query_works_across_every_split() {
        let wire = "{\"steps\":[\r\n{\"find\":true},\t{\"query\":\"one, \\u00e9\"}]}";
        for i in 0..=wire.len() {
            let mut decoder = Decoder::default();
            let mut early = Vec::new();
            for chunk in [&wire[..i], &wire[i..]] {
                decoder
                    .push(chunk, |cmd| {
                        early.push(cmd);
                        Ok(())
                    })
                    .unwrap();
            }
            assert_eq!(early, [Command::Find]);
            assert!(
                matches!(decoder.finish(|_| Err("unexpected")), Ok(Record::Sequence{command:Command::Query(query),more:false}) if query=="one, é")
            );
        }
    }

    #[test]
    fn ordinary_replies_never_stream() {
        let mut decoder = Decoder::default();
        decoder
            .push("<think>{\"steps\":[{\"find\":true},", |_| Err("unexpected"))
            .unwrap();
        decoder
            .push(
                "</think>\n```json\n{\"step\":\"answer\",\"text\":\"a,b\"}\n```",
                |_| Err("unexpected"),
            )
            .unwrap();
        assert!(
            matches!(decoder.finish(|_|Err("unexpected")),Ok(Record::Single(Step::Answer(text))) if text=="a,b")
        );
    }

    #[test]
    fn rejects_visible_errors_before_any_dispatch() {
        for wire in [
            r#"{"steps":[]}"#,
            r#"{"steps":[{"target":"A"}]}"#,
            r#"{"steps":[{"target":"A"},{"target":" a "}]}"#,
            r#"{"steps":[{"target":"A"},{"target":"B"},{"target":"C"},{"target":"D"},{"target":"E"},"#,
            r#"{"steps":[{"target":"A"},{"target":"https://example.org"}]}"#,
            r#"{"steps":[{"target":"A"},{"target":"B","target":"C"}]}"#,
            r#"{"steps":[{"target":"A","extra":0},{"target":"B"}]}"#,
            r#"{"steps":[{"target":"A"},{"query":"B"}]}"#,
            r#"{"steps":[{"find":false},{"query":"B"}]}"#,
            r#"{"steps":[{"find":true},{"target":"B"}]}"#,
            r#"{"steps":[{"find":true},{"query":" "}]}"#,
            r#"{"steps":[{"find":true},{"query":"x\n"}]}"#,
            r#"{"steps":[{"find":true},{"query":"x\u202e"}]}"#,
            r#"{"steps":[{"find":true},{"query":"x"},"#,
            r#"{"steps":[{"find":true},{"query":"x"}],"steps":[]}"#,
            r#"{"steps":[{"find":true},{"query":"x"}]}{}"#,
            r#"{"steps":[{"find":true},{"t"#,
            r#"{"steps":[{"target":"A"},{"target":"A""#,
            r#"{"steps":[{"target":"A"},{"query":"#,
            r#"{"steps":[{"find":true},!}"#,
            r#"{"steps":[{"find":true},]}"#,
            r#"{"x":0,"steps":[{"find":true},{"query":"x"}]}"#,
            &format!(
                r#"{{"steps":[{{"find":true}},{{"query":"{}"}}]}}"#,
                "x".repeat(1025)
            ),
            &format!(
                r#"{{"steps":[{{"target":"{}"}},{{"target":"B"}}]}}"#,
                "x".repeat(101)
            ),
        ] {
            let mut decoder = Decoder::default();
            let result = decoder
                .push(wire, |_| panic!("early dispatch for {wire}"))
                .and_then(|()| decoder.finish(|_| panic!("late dispatch for {wire}")));
            assert!(result.is_err(), "{wire}");
        }
    }

    #[test]
    fn incomplete_buffered_json_never_dispatches_a_prefix() {
        assert!(
            Decoder::buffered(r#"{"steps":[{"find":true},"#, |_| panic!("unexpected")).is_err()
        );
    }

    #[test]
    fn truncated_cancelled_and_oversized_plans_fail_closed() {
        let mut invalid = Decoder::default();
        invalid
            .push(r#"{"steps":[{"find":true},"#, |_| Ok(()))
            .unwrap();
        assert!(invalid.push("]}", |_| panic!("unexpected")).is_err());
        let mut incomplete = Decoder::default();
        incomplete
            .push(r#"{"steps":[{"find":true},{"query":"x"}]"#, |_| Ok(()))
            .unwrap();
        assert!(incomplete.finish(|_| Err("unexpected")).is_err());
        let mut cancelled = Decoder::default();
        assert_eq!(
            cancelled.push(r#"{"steps":[{"find":true},{"query":"x"}]}"#, |_| Err(
                "cancel"
            )),
            Err("cancel")
        );
        assert!(cancelled.finish(|_| panic!("retry")).is_err());
        let mut oversized = Decoder::default();
        oversized.push(&" ".repeat(16384), |_| Ok(())).unwrap();
        assert!(oversized.push("x", |_| Ok(())).is_err());
    }
}
