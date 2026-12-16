//! Offline routing on the command worker. A proposal only names a catalog entry.
use std::io::{Read, Write};
use std::process::{Child, Command, Stdio};
use std::thread;
use std::time::{Duration, Instant};

use serde_json::{Map, Value, json};

use crate::commands::{ACTIONS, Action};

const INVALID: &str = "Invalid local decision";
const FAILED: &str = "Check dcsnmkr and its offline D3 model";
const REFUSE: &str = "REFUSE";
const MAX_OUTPUT: u64 = 64 * 1024;

// Every early return, including cancellation during pipe I/O, stops the model.
// Child::kill is a no-op after try_wait has reaped a successful child.
struct Worker(Child);

impl Drop for Worker {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

pub(crate) fn propose(
    input: &str,
    cancelled: impl Fn() -> bool,
) -> Result<Option<Action>, &'static str> {
    let deadline = Instant::now() + Duration::from_secs(30);
    let check = || {
        if cancelled() {
            Err("Cancelled")
        } else if Instant::now() >= deadline {
            Err("Local decision timed out")
        } else {
            Ok(())
        }
    };
    if input.len() > 256 || input.trim().is_empty() || input.chars().any(char::is_control) {
        return Ok(None);
    }
    let mut criteria: Map<_, _> = ACTIONS
        .iter()
        .map(|a| (a.id.to_owned(), json!(a.label)))
        .collect();
    criteria.insert(
        REFUSE.into(),
        json!(
            "Unrelated, negated, quoted, conditional, ambiguous, multiple or unsupported requests"
        ),
    );
    let request = json!({
        "state": input,
        "questions": {"route": {
            "type": "choice",
            "instructions": "Choose one listed Mac action requested by the user. Choose REFUSE unless exactly one listed action fully satisfies the request.",
            "criteria": criteria
        }}
    }).to_string();

    let home = std::env::home_dir()
        .filter(|p| p.is_absolute())
        .ok_or(FAILED)?;
    let mut command = Command::new(home.join(".cargo/bin/dcsnmkr"));
    command.current_dir("/").env_clear().env("HOME", home);
    for key in [
        "HF_HOME",
        "HF_HUB_CACHE",
        "HUGGINGFACE_HUB_CACHE",
        "XDG_CACHE_HOME",
        "XDG_CONFIG_HOME",
    ] {
        if let Some(value) = std::env::var_os(key) {
            command.env(key, value);
        }
    }
    check()?;
    let mut worker = Worker(
        command
            .args([
                "decide",
                "--engine",
                "d3",
                "--offline",
                "--format",
                "native",
                "--request",
                "-",
            ])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .map_err(|_| FAILED)?,
    );
    check()?;
    let mut stdin = worker.0.stdin.take().ok_or(FAILED)?;
    let stdout = worker.0.stdout.take().ok_or(FAILED)?;
    // Neither a stalled reader nor a stalled writer should block cancellation.
    let pipes = thread::Builder::new()
        .spawn(move || {
            stdin.write_all(request.as_bytes()).map_err(|_| FAILED)?;
            drop(stdin);
            let mut bytes = Vec::new();
            stdout
                .take(MAX_OUTPUT + 1)
                .read_to_end(&mut bytes)
                .map_err(|_| FAILED)?;
            if bytes.len() as u64 > MAX_OUTPUT {
                return Err(INVALID);
            }
            Ok(bytes)
        })
        .map_err(|_| FAILED)?;
    while !pipes.is_finished() {
        check()?;
        thread::sleep(Duration::from_millis(10));
    }
    let bytes = pipes.join().map_err(|_| FAILED)??;
    loop {
        check()?;
        if let Some(status) = worker.0.try_wait().map_err(|_| FAILED)? {
            if !status.success() {
                return Err(FAILED);
            }
            break;
        }
        thread::sleep(Duration::from_millis(10));
    }
    let action = parse(&serde_json::from_slice(&bytes).map_err(|_| INVALID)?)?;
    check()?;
    Ok(action)
}

fn parse(result: &Value) -> Result<Option<Action>, &'static str> {
    let route = &result["answers"]["route"];
    let choice = route["value"].as_str().ok_or(INVALID)?;
    let scores = route["probabilities"].as_object().ok_or(INVALID)?;
    if route["kind"] != "choice"
        || scores.len() != ACTIONS.len() + 1
        || !scores.contains_key(choice)
    {
        return Err(INVALID);
    }
    let mut total = 0.;
    let mut best = 0.;
    let mut other = 0_f64;
    for id in ACTIONS.iter().map(|a| a.id).chain([REFUSE]) {
        let p = scores
            .get(id)
            .and_then(Value::as_f64)
            .filter(|p| (0.0..=1.0).contains(p))
            .ok_or(INVALID)?;
        total += p;
        if id == choice {
            best = p;
        } else {
            other = other.max(p);
        }
    }
    if (total - 1.).abs() > 0.001 || best < other {
        return Err(INVALID);
    }
    // Local suggestion thresholds only. Execution requires independent review.
    if choice == REFUSE || best < 0.60 || best - other < 0.25 {
        return Ok(None);
    }
    Ok(ACTIONS.iter().copied().find(|a| a.id == choice))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn answer(p: f64) -> Value {
        let mut scores: Map<_, _> = ACTIONS
            .iter()
            .map(|a| (a.id.to_owned(), json!(0.)))
            .collect();
        scores.insert(ACTIONS[0].id.into(), json!(p));
        scores.insert(REFUSE.into(), json!(1. - p));
        json!({"answers":{"route":{"kind":"choice","value":ACTIONS[0].id,"probabilities":scores}}})
    }

    #[test]
    fn only_a_clear_catalog_winner_is_suggested() {
        assert_eq!(parse(&answer(0.92)), Ok(Some(ACTIONS[0])));
        assert_eq!(parse(&answer(0.6)), Ok(None));
        assert_eq!(parse(&answer(0.5)), Ok(None));
        let mut rejected = answer(0.02);
        rejected["answers"]["route"]["value"] = json!(REFUSE);
        assert_eq!(parse(&rejected), Ok(None));
    }

    #[test]
    fn invalid_envelopes_fail_closed() {
        assert!(parse(&answer(0.08)).is_err());
        assert!(parse(&answer(1.1)).is_err());
        let mut bad = answer(0.92);
        bad["answers"]["route"]["probabilities"][REFUSE] = json!(0.);
        assert!(parse(&bad).is_err());
        let mut bad = answer(0.92);
        bad["answers"]["route"]["value"] = json!("foreign");
        assert!(parse(&bad).is_err());
        let mut bad = answer(0.92);
        let scores = bad["answers"]["route"]["probabilities"]
            .as_object_mut()
            .unwrap();
        scores.remove(REFUSE);
        scores.insert("foreign".into(), json!(0.08));
        assert!(parse(&bad).is_err());
    }
}
