//! One Pi session per stdio pipe. The only approval sender lives in Rune.
//! No tool request can supply an AX object, a review ID or a click.
use std::io::{self, BufRead, Read, Write};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Sender};
use std::thread;
use std::time::{Duration, Instant};

use serde::Deserialize;
use serde_json::{Value, json};

use super::{Output, Result, Review, Worker};
use crate::commands::{ACTIONS, Action};
use crate::model::{Control, Rect, Services};
use crate::navigation::Target;

pub(crate) type Approval = Sender<(u64, bool)>;
pub(crate) type Presenter = Arc<dyn Fn(Option<(Review, Approval)>) + Send + Sync>;

const INVALID: &str = "Invalid hyprdrv request. Use catalog to list actions.";
const STALE: &str = "Unknown or expired control. Inspect the window again.";
const TTL: Duration = Duration::from_secs(60);
const MAX_LINE: u64 = 4096;
const MAX_RESULT: usize = 16_384;
const MAX_GOAL: usize = 512;

#[derive(Debug, Deserialize)]
#[serde(tag = "op", rename_all = "lowercase", deny_unknown_fields)]
pub(crate) enum Request {
    Catalog {
        id: u64,
    },
    Goal {
        id: u64,
        goal: String,
    },
    Inspect {
        id: u64,
        #[serde(default)]
        query: String,
        #[serde(default = "default_limit")]
        limit: usize,
    },
    Act {
        id: u64,
        action: String,
    },
    Press {
        id: u64,
        r#ref: String,
    },
}

fn default_limit() -> usize {
    24
}

impl Request {
    fn id(&self) -> u64 {
        match self {
            Self::Catalog { id }
            | Self::Goal { id, .. }
            | Self::Inspect { id, .. }
            | Self::Act { id, .. }
            | Self::Press { id, .. } => *id,
        }
    }

    fn validate(&self) -> Result<()> {
        match self {
            Self::Goal { goal, .. }
                if goal.trim().is_empty() || goal.len() > MAX_GOAL || !plain(goal) =>
            {
                Err(INVALID)
            }
            Self::Inspect { query, limit, .. }
                if !(1..=40).contains(limit) || query.len() > 120 || !plain(query) =>
            {
                Err(INVALID)
            }
            Self::Act { action, .. } => lookup(action).map(|_| ()),
            Self::Press { r#ref, .. } if r#ref.is_empty() || r#ref.len() > 256 => Err(STALE),
            _ => Ok(()),
        }
    }
}

fn plain(s: &str) -> bool {
    !s.chars().any(|c| {
        c.is_control()
            || matches!(c, '\u{ad}' | '\u{061c}' | '\u{180e}' | '\u{200b}'..='\u{200f}'
        | '\u{2028}'..='\u{202e}' | '\u{2060}'..='\u{206f}' | '\u{feff}' | '\u{e0000}'..='\u{e007f}')
    })
}

fn lookup(id: &str) -> Result<Action> {
    ACTIONS
        .iter()
        .find(|action| action.id == id)
        .copied()
        .ok_or(INVALID)
}

fn catalog() -> Value {
    let actions: Vec<_> = ACTIONS
        .iter()
        .map(|a| json!({"id": a.id, "label": a.label}))
        .collect();
    json!({
        "version":1, "actions":actions, "ref_ttl_seconds":TTL.as_secs(),
        "goal":{"max_bytes":MAX_GOAL, "review":"Run once for a goal. Extra review may be required for sensitive steps."},
        "review":"Run required for inspect, act and press"
    })
}

// Reject duplicate IDs, truncated input, embedded extra fields and oversized
// frames. Never reflect a parse error or a request body to the client.
fn read(input: &mut impl BufRead, previous: u64) -> Result<Option<Request>> {
    let mut line = Vec::new();
    if input
        .take(MAX_LINE)
        .read_until(b'\n', &mut line)
        .map_err(|_| INVALID)?
        == 0
    {
        return Ok(None);
    }
    if line.last() != Some(&b'\n') {
        return Err(INVALID);
    }
    let req: Request = serde_json::from_slice(&line).map_err(|_| INVALID)?;
    if req.id() <= previous || req.id() > 9_007_199_254_740_991 {
        return Err(INVALID);
    }
    Ok(Some(req))
}

fn respond(id: u64, result: Result<Value>) -> Result<()> {
    let reply = match result {
        Ok(value) => json!({"id":id,"ok":true,"result":value}),
        Err(error) => json!({"id":id,"ok":false,"error":error}),
    };
    let mut output = io::stdout().lock();
    writeln!(output, "{reply}")
        .and_then(|_| output.flush())
        .map_err(|_| "Pi disconnected.")
}

// Discovery never initializes AppKit or asks macOS for permissions. Launch
// the hidden review host only when a desktop request actually needs it.
pub(crate) fn first() -> Result<Option<Request>> {
    let mut previous = 0;
    while let Some(req) = read(&mut io::stdin().lock(), previous)? {
        previous = req.id();
        let reply = match req.validate() {
            Err(error) => Err(error),
            Ok(()) => match req {
                Request::Catalog { .. } => Ok(catalog()),
                Request::Press { .. } => Err(STALE),
                _ => return Ok(Some(req)),
            },
        };
        respond(previous, reply)?;
    }
    Ok(None)
}

pub(crate) fn start(
    first: Request,
    services: Services,
    present: Presenter,
    host: rune::AppHandle<()>,
) {
    let cancelled = Arc::new(AtomicBool::new(false));
    let (send, receive) = mpsc::sync_channel(1);
    let watch = cancelled.clone();
    let dismiss = present.clone();
    let mut previous = first.id();
    // EOF revokes both pending reviews and the running goal.
    let reader = thread::Builder::new()
        .name("Pi input".into())
        .spawn(move || {
            let mut input = io::stdin().lock();
            while let Ok(Some(req)) = read(&mut input, previous) {
                previous = req.id();
                if send.try_send(req).is_err() {
                    break;
                }
            }
            watch.store(true, Ordering::Release);
            dismiss(None);
        });
    if reader.is_err() {
        host.quit();
        return;
    }
    let quit = host.clone();
    let desktop = thread::Builder::new()
        .name("Pi desktop".into())
        .spawn(move || {
            let mut desktop = Desktop {
                services,
                worker: Worker {
                    cancelled,
                    output: Output::Pi(present),
                },
                screen: None,
            };
            desktop.serve(first, receive);
            quit.quit();
        });
    if desktop.is_err() {
        host.quit();
    }
}

struct Desktop {
    services: Services,
    worker: Worker,
    screen: Option<Screen>,
}

// The retained handles never cross threads and are never serialized.
struct Screen {
    target: Target,
    controls: Vec<Control>,
    offers: Offers,
}

struct Offers {
    until: Instant,
    ids: Vec<(String, usize)>,
}

impl Offers {
    fn resolve(&self, token: &str) -> Result<usize> {
        if Instant::now() >= self.until {
            return Err(STALE);
        }
        self.ids
            .iter()
            .find(|(key, _)| key == token)
            .map(|(_, i)| *i)
            .ok_or(STALE)
    }
}

fn observation(
    controls: &[Control],
    window: Rect,
    indices: impl IntoIterator<Item = usize>,
    limit: usize,
    can_press: impl Fn(&Control) -> bool,
) -> Result<(Value, Offers)> {
    let mut rows = Vec::new();
    let mut ids = Vec::new();
    let mut nonce = [0u8; 16];
    std::fs::File::open("/dev/urandom")
        .and_then(|mut file| file.read_exact(&mut nonce))
        .map_err(|_| "Could not issue control references.")?;
    let nonce = u128::from_le_bytes(nonce);
    let mut seen = 0;
    for i in indices {
        let Some(c) = controls.get(i) else {
            continue;
        };
        if !plain(&c.name) {
            continue;
        }
        seen += 1;
        if rows.len() == limit {
            continue;
        }
        let r = c.frame.relative_to(window);
        let mut row = json!({"label":c.name,"bounds":[r.x.round() as i64,r.y.round() as i64,r.w.round() as i64,r.h.round() as i64]});
        if can_press(c) {
            let key = format!("{nonce:032x}-{i}");
            row["ref"] = json!(key);
            ids.push((key, i));
        }
        rows.push(row);
    }
    let result = json!({"controls":rows,"matches":seen,"truncated":rows.len()<seen,
        "bounds_unit":"window points [x,y,width,height]","untrusted":true});
    Ok((
        result,
        Offers {
            until: Instant::now() + TTL,
            ids,
        },
    ))
}

fn truncate_result(text: &mut String) -> bool {
    let truncated = text.len() > MAX_RESULT;
    if truncated {
        text.truncate(text.floor_char_boundary(MAX_RESULT));
    }
    truncated
}

// Approve this exact string, never a session or the next request. The
// scrollable Rune proposal displays the entire goal before any model call.
fn reviewed_goal(
    worker: &Worker,
    goal: &str,
    run: impl FnOnce(&str) -> Result<String>,
) -> Result<Value> {
    let goal = goal.trim();
    let local = if crate::retrieval::enabled() {
        " Local vqtrs can rank labels."
    } else {
        ""
    };
    let gate = if crate::kinglet::configured()?.is_some() {
        " Local Kinglet can choose navigation controls."
    } else {
        ""
    };
    worker.review(
        format!("Run automatically? The configured provider may see app names and window text. Decision models may see the goal, window titles and navigation labels. Allow navigation, clicks and typing. Pi gets the result.{local}{gate} Scroll for full goal.\n\n{goal}"),
        None,
        None,
    )?;
    worker.alive()?;
    let mut answer = run(goal)?;
    worker.alive()?;
    let truncated = truncate_result(&mut answer);
    Ok(json!({"answer":answer,"truncated":truncated,"untrusted":true}))
}

impl Desktop {
    fn serve(&mut self, first: Request, receive: mpsc::Receiver<Request>) {
        let mut req = first;
        loop {
            let id = req.id();
            let result = self.handle(req);
            if self.worker.alive().is_err() || respond(id, result).is_err() {
                return;
            }
            if let Some(screen) = &self.screen {
                let left = screen
                    .offers
                    .until
                    .saturating_duration_since(Instant::now());
                match receive.recv_timeout(left) {
                    Ok(next) => {
                        req = next;
                        continue;
                    }
                    Err(mpsc::RecvTimeoutError::Disconnected) => return,
                    Err(mpsc::RecvTimeoutError::Timeout) => self.screen = None,
                }
            }
            let Ok(next) = receive.recv() else { return };
            req = next;
        }
    }

    fn pin(&self) -> Result<Target> {
        let target =
            Target::pin(self.services.check_focus)?.with_cancel(self.worker.cancelled.clone());
        if !plain(&target.app_name()) {
            return Err("Cannot identify the active application safely.");
        }
        Ok(target)
    }

    fn inspect(&mut self, query: String, limit: usize) -> Result<Value> {
        let target = self.pin()?;
        let name = target.app_name();
        self.worker.review(
            format!("Share up to {limit} control labels and positions in {name} with Pi?"),
            None,
            None,
        )?;
        let controls = target.snapshot()?;
        let order = if query.trim().is_empty() {
            (0..controls.len()).collect()
        } else {
            (self.services.rank)(&controls, query.trim())
        };
        let (mut value, offers) = observation(&controls, target.frame(), order, limit, |c| {
            target.can_press(c)
        })?;
        target.verify()?;
        value["app"] = json!(name);
        // Keep the window pin for subsequent navigation even when no
        // toolbar buttons were eligible for a press.
        self.screen = Some(Screen {
            target,
            controls,
            offers,
        });
        Ok(value)
    }

    fn handle(&mut self, req: Request) -> Result<Value> {
        self.worker.alive()?;
        // Even a bad reference or a denied action spends the entire offer.
        let previous = if matches!(req, Request::Catalog { .. }) {
            None
        } else {
            self.screen.take()
        };
        req.validate()?;
        match req {
            Request::Catalog { .. } => Ok(catalog()),
            Request::Goal { goal, .. } => {
                drop(previous);
                reviewed_goal(&self.worker, &goal, |goal| {
                    self.worker.run(goal, self.services, &mut None)
                })
            }
            Request::Inspect { query, limit, .. } => self.inspect(query, limit),
            Request::Press { r#ref, .. } => {
                let screen = previous.ok_or(STALE)?;
                let i = screen.offers.resolve(&r#ref)?;
                let c = screen.controls.get(i).ok_or(STALE)?;
                let receipt = self.worker.press(
                    &screen.target,
                    &screen.controls,
                    c,
                    Some(screen.offers.until),
                )?;
                Ok(json!({"effect":"controls_changed","receipt":receipt}))
            }
            Request::Act { action, .. } => {
                let a = lookup(&action)?;
                let (effect, mut receipt) = if a.is_schedule() {
                    let agenda = self.worker.agenda()?;
                    (
                        if agenda.read {
                            "calendar_read"
                        } else {
                            "calendar_opened_only"
                        },
                        agenda.text,
                    )
                } else if let Some(movement) = a.movement() {
                    let target = match previous {
                        Some(screen) => screen.target,
                        None => self.pin()?,
                    };
                    (
                        "controls_changed",
                        self.worker.navigate(&target, movement, a.label)?,
                    )
                } else {
                    (
                        if a.bundle().is_some() {
                            "app_foreground"
                        } else {
                            "sent_unverified"
                        },
                        self.worker.open(a)?,
                    )
                };
                let truncated = truncate_result(&mut receipt);
                Ok(
                    json!({"action":a.id,"effect":effect,"receipt":receipt,"truncated":truncated,"untrusted":a.is_schedule()}),
                )
            }
        }
    }
}
#[cfg(test)]
mod tests {
    use super::*;

    fn parse(line: &str, previous: u64) -> Result<Request> {
        let bytes = format!("{line}\n");
        let req = read(&mut bytes.as_bytes(), previous)?.ok_or(INVALID)?;
        req.validate()?;
        Ok(req)
    }

    #[test]
    fn only_a_closed_set_of_requests_crosses_the_boundary() {
        for line in [
            r#"{"id":1,"op":"approve","run":true}"#,
            r#"{"id":1,"op":"goal","goal":"Read this","approved":true}"#,
            r#"{"id":1,"op":"goal","goal":"Read this","ref":"a"}"#,
            r#"{"id":1,"op":"goal","goal":"Read this","goal":"Delete this"}"#,
            r#"{"id":1,"op":"goal","goal":"Open\u202eSafari"}"#,
            r#"{"id":1,"op":"goal","goal":"Read this\nOpen Safari"}"#,
            r#"{"id":1,"op":"goal","goal":" "}"#,
            r#"{"id":1,"op":"act","action":"schedule.today","confirmed":true}"#,
            r#"{"id":1,"op":"act","action":"open.safari; ls"}"#,
            r#"{"id":1,"op":"act","action":"open.safari","action":"open.finder"}"#,
            r#"{"id":1,"op":"press","ref":"a","x":1}"#,
            r#"{"id":1,"op":"inspect","query":"\u202e"}"#,
            r#"{"id":1,"op":"inspect","limit":0}"#,
            r#"{"id":1,"op":"inspect","limit":41}"#,
            r#"{"id":1,"op":"inspect","query":null}"#,
            r#"{"id":1,"op":"catalog","action":"open.safari"}"#,
            r#"{"id":0,"op":"catalog"}"#,
            r#"{"id":9007199254740992,"op":"catalog"}"#,
            r#"{"id":1,"op":"catalog","op":"act"}"#,
        ] {
            assert!(parse(line, 0).is_err(), "{line}");
        }
        let replay = r#"{"id":10,"op":"catalog"}"#;
        assert!(parse(replay, 10).is_err());
        assert!(read(&mut replay.as_bytes(), 0).is_err());
        assert!(parse(&format!("{}{}", " ".repeat(4096), replay), 0).is_err());
        assert!(
            parse(
                &json!({"id":1,"op":"inspect","query":"ü".repeat(61)}).to_string(),
                0
            )
            .is_err()
        );
        assert!(parse(r#"{"op":"inspect","id":9,"query":"press","limit":40}"#, 7).is_ok());
        let frame = |n| json!({"id":8,"op":"goal","goal":"ü".repeat(n)}).to_string();
        assert!(parse(&frame(256), 7).is_ok());
        assert!(parse(&frame(257), 7).is_err());
        for a in catalog()["actions"].as_array().unwrap() {
            let req = json!({"op":"act","id":1,"action":a["id"]});
            assert!(parse(&req.to_string(), 0).is_ok());
        }
    }

    #[test]
    fn goal_review_discloses_the_full_input_and_cannot_authorize_another_goal() {
        let (send, receive) = mpsc::channel();
        let first = std::sync::OnceLock::new();
        let worker = Worker {
            cancelled: Arc::new(AtomicBool::new(false)),
            output: Output::Pi(Arc::new(move |item| {
                if let Some((review, reply)) = item {
                    send.send(review.label).unwrap();
                    let id = *first.get_or_init(|| review.id);
                    reply.send((id, false)).unwrap();
                }
            })),
        };
        let goal = format!("{}xyz", "x".repeat(509));
        let value = reviewed_goal(&worker, &goal, |requested| {
            assert_eq!(requested, goal);
            Ok(format!("{}€", "a".repeat(MAX_RESULT - 1)))
        })
        .unwrap();
        let shown = receive.try_recv().unwrap();
        assert!(shown.contains("configured provider") && shown.contains("Pi gets the result"));
        assert!(shown.ends_with(&goal));
        assert_eq!(value["untrusted"], true);
        assert_eq!(value["truncated"], true);
        assert_eq!(value["answer"].as_str().unwrap().len(), MAX_RESULT - 1);
        assert_eq!(
            reviewed_goal(&worker, "Different goal", |_| panic!("Stale approval ran")),
            Err(super::super::EXPIRED)
        );
        assert!(receive.try_recv().unwrap().ends_with("Different goal"));
        assert!(receive.try_recv().is_err());
    }

    #[test]
    fn disconnect_even_with_a_matched_review_prevents_dispatch() {
        let cancelled = Arc::new(AtomicBool::new(false));
        let worker = Worker {
            cancelled: cancelled.clone(),
            output: Output::Pi(Arc::new(move |item| {
                if let Some((review, reply)) = item {
                    cancelled.store(true, Ordering::Release);
                    reply.send((review.id, false)).unwrap();
                }
            })),
        };
        assert_eq!(
            reviewed_goal(&worker, "Test", |_| panic!("Disconnected Pi ran")),
            Err(super::super::CANCEL)
        );
    }

    #[test]
    fn only_returned_and_pressable_rows_have_expiring_refs() {
        let window = Rect::new(-200., 30., 600., 300.);
        let controls =
            ["Today", "View", "Untrusted", "Skip\u{202e}", "Other"].map(|name| Control {
                name: name.into(),
                frame: Rect::new(-180., 45., 80., 30.),
                keywords: vec!["private detail".into()],
            });
        let (shown, mut offers) = observation(&controls, window, [3, 1, 2, 0], 2, |c| {
            c.name != "Untrusted"
        })
        .unwrap();
        assert_eq!(shown["matches"], 3);
        assert_eq!(shown["truncated"], true);
        assert_eq!(shown["controls"][0]["bounds"], json!([20, 15, 80, 30]));
        assert_eq!(shown["controls"][0]["label"], "View");
        assert!(shown["controls"][1].get("ref").is_none());
        assert!(!shown.to_string().contains("private detail"));
        assert_eq!(offers.ids.len(), 1);
        let token = shown["controls"][0]["ref"].as_str().unwrap();
        assert_eq!(offers.resolve(token), Ok(1));
        assert_eq!(offers.resolve("1"), Err(STALE));
        let (_, fresh) = observation(&controls, window, [1], 2, |_| true).unwrap();
        assert_eq!(fresh.resolve(token), Err(STALE));
        offers.until = Instant::now();
        assert_eq!(offers.resolve(token), Err(STALE));
    }

    #[test]
    fn catalog_and_unoffered_press_are_inert_and_denial_ends_the_action() {
        let (send, receive) = mpsc::channel();
        let mut desktop = Desktop {
            services: Services::default(),
            worker: Worker {
                cancelled: Arc::new(AtomicBool::new(false)),
                output: Output::Pi(Arc::new(move |item| {
                    if let Some((review, _reply)) = item {
                        send.send(review.label).unwrap();
                    }
                })),
            },
            screen: None,
        };
        assert_eq!(desktop.handle(Request::Catalog { id: 1 }), Ok(catalog()));
        assert_eq!(
            desktop.handle(Request::Press {
                id: 2,
                r#ref: "invented".into()
            }),
            Err(STALE)
        );
        assert!(receive.try_recv().is_err());
        assert_eq!(
            desktop.handle(Request::Act {
                id: 3,
                action: "open.safari".into()
            }),
            Err(super::super::CANCEL)
        );
        assert_eq!(receive.try_recv().unwrap(), "Open Safari");
        assert_eq!(
            desktop.handle(Request::Goal {
                id: 4,
                goal: "Summarize this window".into()
            }),
            Err(super::super::CANCEL)
        );
        assert!(
            receive
                .try_recv()
                .unwrap()
                .ends_with("Summarize this window")
        );
        assert!(receive.try_recv().is_err());
    }
}
