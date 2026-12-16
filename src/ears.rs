//! One explicit hold per connection. Only eaRS receives PCM. Dropping the
//! socket cancels the session without requesting a transcript or a retry.
use std::io::{self, Read, Write};
use std::net::{Ipv4Addr, TcpStream};
use std::time::{Duration, Instant};

use serde_json::Value;
use tungstenite::{
    Error, Message, WebSocket, client::client_with_config, protocol::WebSocketConfig,
};

type Result<T> = std::result::Result<T, &'static str>;
const UNAVAILABLE: &str = "Check that eaRS is running on 127.0.0.1:8765";
const INVALID: &str = "Unexpected eaRS response";
const LOST: &str = "Lost connection to eaRS";
const CANCELLED: &str = "Cancelled";
const MAX_TEXT: usize = 4096;
const MAX_SAMPLES: usize = 30 * 24_000;

// A handshake or a fragmented message can perform multiple reads. Bound the
// whole operation, including peers that keep trickling individual bytes.
struct Socket {
    tcp: TcpStream,
    deadline: Instant,
}

impl Read for Socket {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let remaining = self.deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return Err(io::ErrorKind::TimedOut.into());
        }
        self.tcp.set_read_timeout(Some(remaining))?;
        self.tcp.read(buf)
    }
}

impl Write for Socket {
    fn write(&mut self, data: &[u8]) -> io::Result<usize> {
        self.tcp.write(data)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.tcp.flush()
    }
}

pub(super) struct Session {
    socket: WebSocket<Socket>,
    transcript: Transcript,
    samples: usize,
}

impl Session {
    pub(super) fn connect() -> Result<Self> {
        let timeout = Duration::from_secs(2);
        let deadline = Instant::now() + timeout;
        let tcp = TcpStream::connect_timeout(&(Ipv4Addr::LOCALHOST, 8765).into(), timeout)
            .map_err(|_| UNAVAILABLE)?;
        tcp.set_write_timeout(Some(Duration::from_millis(150)))
            .map_err(|_| UNAVAILABLE)?;
        tcp.set_nodelay(true).map_err(|_| UNAVAILABLE)?;
        let config = WebSocketConfig::default()
            .max_message_size(Some(128 * 1024))
            .max_frame_size(Some(128 * 1024));
        // Explicit TCP peer and handshake. No DNS, proxies or redirects.
        let (mut socket, _) = client_with_config(
            "ws://127.0.0.1:8765/",
            Socket { tcp, deadline },
            Some(config),
        )
        .map_err(|_| UNAVAILABLE)?;
        // eaRS waits for the first frame before it allocates an engine.
        socket
            .send(Message::text(r#"{"type":"getstatus"}"#))
            .map_err(|_| LOST)?;
        let mut session = Self {
            socket,
            transcript: Transcript::default(),
            samples: 0,
        };
        while Instant::now() < deadline {
            let Some(frame) = session.read(deadline)? else {
                continue;
            };
            match frame["type"].as_str() {
                Some("enginechanged" | "status") => continue,
                Some("capabilities") => {
                    let features = frame["features"].as_array().ok_or(INVALID)?;
                    if features.iter().any(|f| f == "dictation-drain/1") {
                        return Ok(session);
                    }
                    return Err("This eaRS engine lacks ordered finalization");
                }
                Some("error") => return Err("eaRS could not start a session"),
                _ => return Err(INVALID),
            }
        }
        Err(UNAVAILABLE)
    }

    fn read(&mut self, deadline: Instant) -> Result<Option<Value>> {
        self.socket.get_mut().deadline = deadline;
        match self.socket.read() {
            Ok(Message::Text(data)) => serde_json::from_str(&data).map(Some).map_err(|_| INVALID),
            Ok(Message::Ping(_) | Message::Pong(_)) => Ok(None),
            Err(Error::Io(e))
                if matches!(
                    e.kind(),
                    io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut
                ) =>
            {
                Ok(None)
            }
            _ => Err(LOST),
        }
    }

    pub(super) fn send(&mut self, pcm: &[f32]) -> Result<()> {
        if pcm.len() > MAX_SAMPLES - self.samples || pcm.iter().any(|v| !v.is_finite()) {
            return Err("Invalid or oversized microphone input");
        }
        self.samples += pcm.len();
        for block in pcm.chunks(2400) {
            let bytes: Vec<u8> = block
                .iter()
                .flat_map(|x| x.clamp(-1., 1.).to_le_bytes())
                .collect();
            self.socket.send(Message::binary(bytes)).map_err(|_| LOST)?;
        }
        Ok(())
    }

    pub(super) fn poll(&mut self) -> Result<Option<String>> {
        let deadline = Instant::now() + Duration::from_millis(2);
        let mut latest = None;
        while Instant::now() < deadline {
            let Some(frame) = self.read(deadline)? else {
                break;
            };
            if let Some(text) = self.transcript.accept(&frame, false)? {
                latest = Some(text);
            }
        }
        Ok(latest)
    }

    pub(super) fn finish(&mut self, cancelled: impl Fn() -> bool) -> Result<String> {
        if cancelled() {
            return Err(CANCELLED);
        }
        if self.samples == 0 {
            return Err("No microphone input");
        }
        // Exactly one drain per connection, so its connection-local ID is 1.
        self.socket
            .send(Message::text(r#"{"type":"drain","request_id":1}"#))
            .map_err(|_| LOST)?;
        let deadline = Instant::now() + Duration::from_secs(10);
        while Instant::now() < deadline {
            if cancelled() {
                return Err(CANCELLED);
            }
            let Some(frame) =
                self.read(deadline.min(Instant::now() + Duration::from_millis(20)))?
            else {
                continue;
            };
            if let Some(text) = self.transcript.accept(&frame, true)? {
                return if cancelled() {
                    Err(CANCELLED)
                } else {
                    Ok(text)
                };
            }
        }
        Err("eaRS timed out finishing the transcript")
    }
}

#[derive(Default)]
struct Transcript {
    words: String,
    terminal: Option<String>,
}

fn bounded(value: &Value) -> Result<&str> {
    value
        .as_str()
        .filter(|s| s.len() <= MAX_TEXT)
        .ok_or(INVALID)
}

impl Transcript {
    // Before drain return only previews. During drain return only the
    // cumulative final text acknowledged by the matching barrier.
    fn accept(&mut self, frame: &Value, draining: bool) -> Result<Option<String>> {
        let kind = frame["type"].as_str().ok_or(INVALID)?;
        if self.terminal.is_some() && kind != "drained" {
            return Err(INVALID);
        }
        match kind {
            "word" => {
                let word = bounded(&frame["word"])?;
                if !self.words.is_empty() {
                    self.words.push(' ');
                }
                self.words.push_str(word);
                if self.words.len() > MAX_TEXT {
                    return Err(INVALID);
                }
                Ok((!draining).then(|| self.words.clone()))
            }
            "interim" => {
                let text = bounded(&frame["text"])?;
                Ok((!draining).then(|| text.to_owned()))
            }
            "final" if draining => {
                let text = bounded(&frame["text"])?.trim();
                let mut tokens = text.split_whitespace();
                if self
                    .words
                    .split_whitespace()
                    .any(|w| tokens.next() != Some(w))
                {
                    return Err(INVALID);
                }
                self.terminal = Some(text.to_owned());
                Ok(None)
            }
            "drained" if draining && frame["request_id"].as_u64() == Some(1) => {
                let text = self.terminal.take().ok_or(INVALID)?;
                if text.is_empty() {
                    return Err("No speech detected");
                }
                Ok(Some(text))
            }
            "speech" | "pause" | "status" => Ok(None),
            "error" => Err("eaRS could not complete transcription"),
            _ => Err(INVALID),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn revisable_preview_and_ordered_cumulative_final() {
        let mut t = Transcript::default();
        for (frame, preview) in [
            (json!({"type":"word","word":"show"}), "show"),
            (json!({"type":"interim","text":"show tea"}), "show tea"),
            (json!({"type":"word","word":"the"}), "show the"),
        ] {
            assert_eq!(t.accept(&frame, false).unwrap().as_deref(), Some(preview));
        }
        let final_text = json!({"type":"final","text":"show the timeline"});
        assert_eq!(t.accept(&final_text, true), Ok(None));
        let ack = json!({"type":"drained","request_id":1});
        assert_eq!(t.accept(&ack, true), Ok(Some("show the timeline".into())));
    }

    #[test]
    fn missing_early_mismatched_and_oversized_results_fail() {
        let mut t = Transcript::default();
        let correct = json!({"type":"final","text":"show"});
        assert!(
            t.accept(&json!({"type":"drained","request_id":1}), true)
                .is_err()
        );
        assert!(t.accept(&correct, false).is_err());
        assert!(
            t.accept(
                &json!({"type":"interim","text":"a".repeat(MAX_TEXT + 1)}),
                false
            )
            .is_err()
        );
        t.accept(&json!({"type":"word","word":"show"}), false)
            .unwrap();
        assert!(
            t.accept(&json!({"type":"final","text":"hide"}), true)
                .is_err()
        );
        t.accept(&correct, true).unwrap();
        assert!(
            t.accept(&json!({"type":"drained","request_id":2}), true)
                .is_err()
        );
    }
}
