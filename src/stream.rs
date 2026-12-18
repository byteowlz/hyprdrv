//! OpenAI-compatible chat completions. A complete SSE event can carry just
//! part of a proposal. Only the planner can decide when a record is complete.
use std::io::{BufRead, BufReader, Read};

use serde::Deserialize;

const INVALID: &str = "The planner stream was invalid or incomplete.";
const LARGE: &str = "Provider reply too large.";
const MAX_WIRE: usize = 262_144;
const MAX_EVENT: usize = 128 * 1024;
const MAX_CONTENT: usize = 16 * 1024;

type Result<T> = std::result::Result<T, &'static str>;

// Deserialize directly so duplicate routing and content fields fail. Unit
// fields accept only null or absence. Flattened metadata requires JSON objects
// instead of allowing positional arrays to masquerade as named fields.
#[derive(Deserialize)]
struct Chunk {
    #[serde(flatten)]
    _metadata: serde::de::IgnoredAny,
    #[serde(default, rename = "error")]
    _error: (),
    choices: Vec<Choice>,
    usage: Option<serde_json::Map<String, serde_json::Value>>,
}

#[derive(Deserialize)]
struct Choice {
    #[serde(flatten)]
    _metadata: serde::de::IgnoredAny,
    index: u32,
    delta: Delta,
    finish_reason: Option<String>,
}

#[derive(Deserialize)]
struct Delta {
    #[serde(flatten)]
    _metadata: serde::de::IgnoredAny,
    role: Option<String>,
    content: Option<String>,
    #[serde(default, rename = "refusal")]
    _refusal: (),
    #[serde(default, rename = "function_call")]
    _function_call: (),
    #[serde(rename = "tool_calls")]
    _tool_calls: Option<[(); 0]>,
}

pub(super) fn read(input: impl Read, mut delta: impl FnMut(&str) -> Result<()>) -> Result<()> {
    let mut reader = BufReader::new(input);
    let mut line = String::new();
    let mut event = String::new();
    let mut wire = 0;
    let mut content = 0;
    let mut stopped = false;
    loop {
        line.clear();
        // Limit before allocating even if the peer never sends a newline.
        let limit = MAX_EVENT.min(MAX_WIRE - wire);
        let n = reader
            .by_ref()
            .take(limit as u64 + 1)
            .read_line(&mut line)
            .map_err(|_| INVALID)?;
        if n > limit {
            return Err(LARGE);
        }
        wire += n;
        let field = line.strip_suffix('\n').ok_or(INVALID)?;
        let field = field.strip_suffix('\r').unwrap_or(field);
        if field.contains('\r') {
            return Err(INVALID);
        }
        if !field.is_empty() {
            let (name, value) = field.split_once(':').ok_or(INVALID)?;
            let value = value.strip_prefix(' ').unwrap_or(value);
            match name {
                "" | "id" | "retry" => {}
                "event" if value == "message" => {}
                "data" => {
                    if event.len() + value.len() + 1 > MAX_EVENT {
                        return Err(LARGE);
                    }
                    event.push_str(value);
                    event.push('\n');
                }
                _ => return Err(INVALID),
            }
            continue;
        }
        if event.is_empty() {
            continue;
        }
        if event.trim() == "[DONE]" {
            return if stopped && content > 0 {
                Ok(())
            } else {
                Err(INVALID)
            };
        }
        let chunk: Chunk = serde_json::from_str(&event).map_err(|_| INVALID)?;
        event.clear();
        // EAVS may send usage before stop, other providers send it after.
        if chunk.choices.is_empty() && chunk.usage.is_some() {
            continue;
        }
        let [choice] = chunk.choices.as_slice() else {
            return Err(INVALID);
        };
        if stopped
            || choice.index != 0
            || choice
                .delta
                .role
                .as_deref()
                .is_some_and(|r| r != "assistant")
        {
            return Err(INVALID);
        }
        stopped = match choice.finish_reason.as_deref() {
            None => false,
            Some("stop") => true,
            _ => return Err(INVALID),
        };
        if let Some(text) = &choice.delta.content
            && !text.is_empty()
        {
            content += text.len();
            if content > MAX_CONTENT {
                return Err(LARGE);
            }
            delta(text)?;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io;

    const TEXT: &str = "data: {\"choices\":[{\"index\":0,\"delta\":{\"content\":\"ok\"}}]}\n\n";
    const STOP: &str =
        "data: {\"choices\":[{\"index\":0,\"delta\":{},\"finish_reason\":\"stop\"}]}\n\n";
    const DONE: &str = "data: [DONE]\n\n";
    const USAGE: &str = "data: {\"choices\":[],\"usage\":{\"total_tokens\":7}}\n\n";

    struct Fragmented<'a>(&'a [u8]);

    impl Read for Fragmented<'_> {
        fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
            let n = buf.len().min(1);
            self.0.read(&mut buf[..n])
        }
    }

    #[test]
    fn fragmented_crlf_utf8_comments_and_usage() {
        let wire = format!(
            ": heartbeat\n\nevent: message\ndata: {{\"choices\":[\ndata: {{\"index\":0,\"delta\":{{\"role\":\"assistant\",\"content\":\"Öffne \"}}}}]}}\n\n{TEXT}{USAGE}{STOP}{USAGE}{DONE}"
        ).replace('\n', "\r\n");
        let mut parts = Vec::new();
        read(Fragmented(wire.as_bytes()), |text| {
            parts.push(text.to_owned());
            Ok(())
        })
        .unwrap();
        assert_eq!(parts, ["Öffne ", "ok"]);
    }

    #[test]
    fn can_cancel_after_one_event_before_any_terminal_bytes() {
        let wire = format!("{TEXT}{STOP}{DONE}");
        let mut bytes = Fragmented(wire.as_bytes());
        assert_eq!(read(&mut bytes, |_| Err("cancelled")), Err("cancelled"));
        assert_eq!(bytes.0, format!("{STOP}{DONE}").as_bytes());
    }

    #[test]
    fn must_have_stop_then_done_and_no_later_choices() {
        for wire in [
            format!("{TEXT}{DONE}"),
            format!("{TEXT}{STOP}"),
            format!("{TEXT}{STOP}data: [DONE]\n"),
            format!("{TEXT}{STOP}{TEXT}{DONE}"),
            format!("{TEXT}{STOP}{STOP}{DONE}"),
            format!("{STOP}{DONE}"),
            format!("{TEXT}event: error\ndata: private\n\n{STOP}{DONE}"),
            format!("{TEXT}data: {{\"error\":{{\"message\":\"private\"}}}}\n\n{STOP}{DONE}"),
        ] {
            assert_eq!(read(wire.as_bytes(), |_| Ok(())), Err(INVALID));
        }
    }

    #[test]
    fn invalid_events_never_reach_the_callback() {
        for bad in [
            TEXT.replace("0,", "1,"),
            TEXT.replace(r#"{"content":"ok"}"#, r#"[null,"ok",null,null,null]"#),
            TEXT.replace(
                r#"{"index":0,"delta":{"content":"ok"}}"#,
                r#"[0,{"content":"ok"},null]"#,
            ),
            TEXT.replace("\"ok\"", "false"),
            TEXT.replace("\"ok\"", "\"ok\",\"content\":\"other\""),
            TEXT.replace("\"ok\"", "\"ok\",\"role\":\"user\""),
            TEXT.replace("\"ok\"", "\"ok\",\"refusal\":\"no\""),
            TEXT.replace("\"ok\"", "\"ok\",\"function_call\":{}"),
            TEXT.replace("\"ok\"", "\"ok\",\"tool_calls\":[{}]"),
            TEXT.replace("]}", ",{\"index\":1,\"delta\":{}}]}"),
            TEXT.replace("0,", "0,\"finish_reason\":\"length\","),
            TEXT.replace("0,", "0,\"finish_reason\":\"content_filter\","),
            TEXT.replace("\"choices\"", "\"error\":{},\"choices\""),
            TEXT.trim_end().to_owned(),
        ] {
            assert_eq!(
                read(bad.as_bytes(), |_| panic!("unexpected content")),
                Err(INVALID)
            );
        }
    }

    #[test]
    fn bounds_both_transport_and_decoded_content() {
        assert_eq!(read(io::repeat(b'x'), |_| Ok(())), Err(LARGE));
        let noise = ":\n".repeat(MAX_WIRE / 2 + 1);
        assert_eq!(read(noise.as_bytes(), |_| Ok(())), Err(LARGE));
        let big = TEXT.replace("ok", &"x".repeat(MAX_CONTENT));
        let mut count = 0;
        assert_eq!(
            read(format!("{big}{TEXT}").as_bytes(), |_| {
                count += 1;
                Ok(())
            }),
            Err(LARGE)
        );
        assert_eq!(count, 1);
    }
}
