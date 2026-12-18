//! One explicit hold per connection. Only eaRS receives PCM. Dropping the
//! socket cancels the session without requesting a transcript or a retry.
use std::env;
use std::io::{self, Read, Write};
use std::net::{Ipv4Addr, TcpStream};
use std::time::{Duration, Instant};

use serde_json::Value;
use tungstenite::{
    Error, Message, WebSocket, client::client_with_config, protocol::WebSocketConfig,
};

type Result<T> = std::result::Result<T, &'static str>;
const UNAVAILABLE: &str = "Check the local eaRS server and HYPRDRV_EARS_PORT";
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

#[derive(Clone, Copy)]
pub(super) struct Options {
    pub(super) port: u16,
    pub(super) pad_ms: u16,
}

impl Options {
    pub(super) fn load() -> Result<Self> {
        fn number(name: &str, default: u16) -> Result<u16> {
            match env::var(name) {
                Err(env::VarError::NotPresent) => Ok(default),
                Ok(s) if s.bytes().all(|b| b.is_ascii_digit()) => {
                    s.parse().map_err(|_| "Invalid eaRS setting")
                }
                _ => Err("Invalid eaRS setting"),
            }
        }
        let port = number("HYPRDRV_EARS_PORT", 8765)?;
        let pad_ms = number("HYPRDRV_EARS_PAD_MS", 0)?;
        if port == 0 || pad_ms > 240 {
            return Err("Use eaRS port 1–65535 and padding 0–240 ms");
        }
        Ok(Self { port, pad_ms })
    }
}

pub(super) struct Final {
    pub(super) text: String,
    pub(super) final_at: Instant,
    pub(super) ack_at: Instant,
}

pub(super) struct Session {
    pad_ms: u16,
    socket: WebSocket<Socket>,
    transcript: Transcript,
    samples: usize,
}

impl Session {
    pub(super) fn connect(options: Options) -> Result<Self> {
        let timeout = Duration::from_secs(2);
        let deadline = Instant::now() + timeout;
        let tcp = TcpStream::connect_timeout(&(Ipv4Addr::LOCALHOST, options.port).into(), timeout)
            .map_err(|_| UNAVAILABLE)?;
        tcp.set_write_timeout(Some(Duration::from_millis(150)))
            .map_err(|_| UNAVAILABLE)?;
        tcp.set_nodelay(true).map_err(|_| UNAVAILABLE)?;
        let config = WebSocketConfig::default()
            .max_message_size(Some(128 * 1024))
            .max_frame_size(Some(128 * 1024));
        // Explicit TCP peer and handshake. No DNS, proxies or redirects.
        let (mut socket, _) = client_with_config(
            format!("ws://127.0.0.1:{}/", options.port),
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
            pad_ms: options.pad_ms,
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
        // A preview must not block a release or the next packet. Restore
        // bounded blocking I/O before any audio write or terminal read.
        self.socket
            .get_mut()
            .tcp
            .set_nonblocking(true)
            .map_err(|_| LOST)?;
        let result = self.previews();
        self.socket
            .get_mut()
            .tcp
            .set_nonblocking(false)
            .map_err(|_| LOST)?;
        result
    }

    fn previews(&mut self) -> Result<Option<String>> {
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

    pub(super) fn finish(
        mut self,
        cancelled: impl Fn() -> bool,
        after_drain: impl FnOnce(),
    ) -> Result<Final> {
        if cancelled() {
            return Err(CANCELLED);
        }
        if self.samples == 0 {
            return Err("No microphone input");
        }
        // Some streaming decoders need right context at abrupt cutoffs.
        // Never wait or read from the microphone beyond the release time.
        if self.pad_ms != 0 {
            self.send(&vec![0.; usize::from(self.pad_ms) * 24])?;
            if cancelled() {
                return Err(CANCELLED);
            }
        }
        // Exactly one drain per connection, so its connection-local ID is 1.
        self.socket
            .send(Message::text(r#"{"type":"drain","request_id":1}"#))
            .map_err(|_| LOST)?;
        let deadline = Instant::now() + Duration::from_secs(10);
        after_drain();
        let mut final_at = None;
        while Instant::now() < deadline {
            if cancelled() {
                return Err(CANCELLED);
            }
            let Some(frame) =
                self.read(deadline.min(Instant::now() + Duration::from_millis(20)))?
            else {
                continue;
            };
            let at = Instant::now();
            if at >= deadline {
                break;
            }
            if let Some(text) = self.transcript.accept(&frame, true)? {
                return if cancelled() {
                    Err(CANCELLED)
                } else {
                    Ok(Final {
                        text,
                        final_at: final_at.ok_or(INVALID)?,
                        ack_at: at,
                    })
                };
            }
            if self.transcript.terminal.is_some() {
                final_at = Some(at);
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

    fn peer(
        pad_ms: u16,
        check: impl FnOnce(WebSocket<TcpStream>) + Send + 'static,
    ) -> (Session, std::thread::JoinHandle<()>) {
        let listener = std::net::TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let port = listener.local_addr().unwrap().port();
        let handle = std::thread::spawn(move || {
            let (stream, _) = listener.accept().unwrap();
            stream
                .set_read_timeout(Some(Duration::from_secs(2)))
                .unwrap();
            let mut ws = tungstenite::accept(stream).unwrap();
            assert_eq!(ws.read().unwrap(), Message::text(r#"{"type":"getstatus"}"#));
            ws.send(Message::text(
                r#"{"type":"capabilities","features":["dictation-drain/1"]}"#,
            ))
            .unwrap();
            check(ws);
        });
        (Session::connect(Options { port, pad_ms }).unwrap(), handle)
    }

    #[test]
    fn padding_precedes_the_single_drain() {
        for pad_ms in [0, 120, 240] {
            let (mut session, server) = peer(pad_ms, move |mut ws| {
                assert_eq!(
                    ws.read().unwrap(),
                    Message::binary(0.5_f32.to_le_bytes().to_vec())
                );
                let mut bytes = usize::from(pad_ms) * 24 * 4;
                while bytes > 0 {
                    let chunk = bytes.min(2400 * 4);
                    assert_eq!(ws.read().unwrap(), Message::binary(vec![0; chunk]));
                    bytes -= chunk;
                }
                assert_eq!(
                    ws.read().unwrap(),
                    Message::text(r#"{"type":"drain","request_id":1}"#)
                );
                ws.send(Message::text(r#"{"type":"final","text":"Go back"}"#))
                    .unwrap();
                ws.send(Message::text(r#"{"type":"drained","request_id":1}"#))
                    .unwrap();
                assert!(ws.read().is_err());
            });
            assert!(session.poll().unwrap().is_none());
            session.send(&[0.5]).unwrap();
            let result = session.finish(|| false, || {}).unwrap();
            assert_eq!(result.text, "Go back");
            assert!(result.ack_at >= result.final_at);
            server.join().unwrap();
        }
    }

    #[test]
    fn no_audio_or_cancellation_sends_no_padding_or_drain() {
        for cancelled in [false, true] {
            let (mut session, server) = peer(120, move |mut ws| {
                if cancelled {
                    assert!(ws.read().unwrap().is_binary());
                }
                assert!(ws.read().is_err());
            });
            if cancelled {
                session.send(&[0.5]).unwrap();
            }
            let reason = session
                .finish(|| cancelled, || panic!("unexpected drain"))
                .err();
            assert_eq!(
                reason,
                Some(if cancelled {
                    CANCELLED
                } else {
                    "No microphone input"
                })
            );
            server.join().unwrap();
        }
    }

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
