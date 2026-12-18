//! Optional local Kinglet gate. The service can rank the offered labels or
//! abstain. It never receives AX handles, screenshots, secrets or authority.
use std::io::Read;
use std::time::Duration;

use reqwest::{StatusCode, blocking::Client};
use serde::Deserialize;
use serde_json::json;

pub(crate) const TOP: usize = 16;
pub(crate) const SCREEN: usize = 256;
const MAX_RESPONSE: u64 = 2048;
// Calibrated by OpenDive for the published gate. A pass is permission to
// consult the action model only. The margin is wait minus best candidate.
const THRESHOLD: f64 = 5.153695106506348;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Reply {
    ready: bool,
    margin: f64,
    indices: Vec<usize>,
}

fn parse(body: &[u8], count: usize) -> Option<Reply> {
    if !(1..=SCREEN).contains(&count) || body.len() as u64 > MAX_RESPONSE {
        return None;
    }
    let reply: Reply = serde_json::from_slice(body).ok()?;
    if !reply.margin.is_finite()
        || reply.ready != (reply.margin <= THRESHOLD)
        || reply.indices.len() != count.min(TOP)
    {
        return None;
    }
    let mut seen = [false; SCREEN];
    for &slot in &reply.indices {
        if slot >= count || seen[slot] {
            return None;
        }
        seen[slot] = true;
    }
    Some(reply)
}

#[derive(Clone, Copy)]
pub(crate) struct Gate {
    pub port: u16,
    pub action: bool,
}

pub(crate) fn configured() -> Result<Option<Gate>, &'static str> {
    let action = match std::env::var("HYPRDRV_KINGLET_ACTION").as_deref() {
        Ok("1") => true,
        Err(std::env::VarError::NotPresent) | Ok("0") => false,
        _ => return Err("Use 0 or 1 for HYPRDRV_KINGLET_ACTION."),
    };
    let Some(value) = std::env::var_os("HYPRDRV_KINGLET_PORT") else {
        return if action {
            Err("Set HYPRDRV_KINGLET_PORT for the Kinglet action model.")
        } else {
            Ok(None)
        };
    };
    let port = value
        .to_str()
        .and_then(|v| v.parse::<u16>().ok())
        .filter(|&p| p != 0)
        .ok_or("Invalid HYPRDRV_KINGLET_PORT.")?;
    Ok(Some(Gate { port, action }))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Selection {
    index: Option<usize>,
    probability: f64,
}

fn selection(body: &[u8], slots: &[usize]) -> Option<usize> {
    let choice: Selection = serde_json::from_slice(body).ok()?;
    if !(0.85..=1.0).contains(&choice.probability) {
        return None;
    }
    slots.get(choice.index?).copied()
}

impl Gate {
    fn request(
        self,
        client: &Client,
        app: &str,
        goal: &str,
        labels: &[&str],
        choose: bool,
    ) -> Option<Vec<u8>> {
        let (path, ms, limit) = if choose {
            ("choose", 1500, TOP)
        } else {
            ("rank", 250, SCREEN)
        };
        if !(1..=limit).contains(&labels.len())
            || app.len() > 120
            || goal.trim().is_empty()
            || goal.len() > 512
            || labels
                .iter()
                .any(|label| label.is_empty() || label.len() > 256)
        {
            return None;
        }
        // The shared client disables proxying and redirects. Never use a
        // provider's authorization builder for local model requests.
        let response = client
            .post(format!("http://127.0.0.1:{}/{path}", self.port))
            .timeout(Duration::from_millis(ms))
            .json(&json!({"app":app, "goal":goal, "labels":labels}))
            .send()
            .ok()?;
        if response.status() != StatusCode::OK {
            return None;
        }
        let mut body = Vec::new();
        response
            .take(MAX_RESPONSE + 1)
            .read_to_end(&mut body)
            .ok()?;
        (body.len() as u64 <= MAX_RESPONSE).then_some(body)
    }

    pub(crate) fn rank(
        self,
        client: &Client,
        app: &str,
        goal: &str,
        labels: &[String],
    ) -> Option<Vec<usize>> {
        let names = labels.iter().map(String::as_str).collect::<Vec<_>>();
        let body = self.request(client, app, goal, &names, false)?;
        let reply = parse(&body, labels.len())?;
        reply.ready.then_some(reply.indices)
    }

    pub(crate) fn choose(
        self,
        client: &Client,
        app: &str,
        goal: &str,
        labels: &[String],
        order: &[usize],
    ) -> Option<usize> {
        if !self.action {
            return None;
        }
        // Preserve the original ordering of the selected elements, matching
        // Kinglet's training format. Never accept a raw desktop index.
        let mut slots = order.to_vec();
        slots.sort_unstable();
        let names = slots
            .iter()
            .map(|&i| labels.get(i).map(String::as_str))
            .collect::<Option<Vec<_>>>()?;
        let body = self.request(client, app, goal, &names, true)?;
        selection(&body, &slots)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn only_a_confident_in_range_candidate_can_be_proposed() {
        assert_eq!(
            selection(br#"{"index":1,"probability":0.92}"#, &[3, 7, 9]),
            Some(7)
        );
        for body in [
            r#"{"index":0,"probability":0.849}"#,
            r#"{"index":3,"probability":1}"#,
            r#"{"index":null,"probability":0.99}"#,
            r#"{"index":0,"probability":1.1}"#,
            r#"{"index":0,"probability":1,"key":"return"}"#,
            r#"{"index":1,"index":0,"probability":1}"#,
        ] {
            assert_eq!(selection(body.as_bytes(), &[3, 7, 9]), None);
        }
    }

    #[test]
    fn checks_order_domain_cardinality_and_wait_evidence() {
        let reply = |ready: bool, margin: f64, indices: &[usize], n| {
            parse(
                &serde_json::to_vec(&json!({"ready":ready,"margin":margin,"indices":indices}))
                    .unwrap(),
                n,
            )
        };
        assert!(reply(true, -5., &[2, 1, 0], 3).is_some());
        assert!(reply(false, 8., &[2, 1, 0], 3).is_some());
        assert!(reply(true, 8., &[2, 1, 0], 3).is_none());
        assert!(reply(true, -1., &[2, 1, 2], 3).is_none());
        assert!(reply(true, -1., &[2, 1, 3], 3).is_none());
        assert!(reply(true, -1., &[0], 2).is_none());
        assert!(reply(true, -1., &(0..TOP).collect::<Vec<_>>(), SCREEN).is_some());
        assert!(reply(true, -1., &(0..TOP).collect::<Vec<_>>(), SCREEN + 1).is_none());
        assert!(
            parse(
                br#"{"ready":true,"indices":[0],"margin":0,"action":"click"}"#,
                1
            )
            .is_none()
        );
    }
}
