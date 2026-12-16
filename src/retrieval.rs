//! Optional ordering hint for the planner. A failed or partial ranking leaves
//! every control in its original order. No action targets are resolved here.
use std::io::Read;
use std::num::NonZeroU16;
use std::time::Duration;

use reqwest::{StatusCode, blocking::Client, redirect::Policy};
use serde::Deserialize;
use serde_json::json;

const MAX_RESPONSE: u64 = 64 * 1024;

fn configured_port() -> Option<NonZeroU16> {
    std::env::var("HYPRDRV_VQTRS_PORT")
        .ok()?
        .parse::<NonZeroU16>()
        .ok()
}
pub(crate) fn enabled() -> bool {
    configured_port().is_some()
}

pub(crate) fn rank(query: &str, labels: &[String]) -> Option<Vec<usize>> {
    let port = configured_port()?;
    if !(2..=256).contains(&labels.len())
        || query.trim().is_empty()
        || query.len() > 4096
        || labels.iter().any(|label| label.len() > 1024)
    {
        return None;
    }
    let response = Client::builder()
        .no_proxy()
        .redirect(Policy::none())
        .build()
        .ok()?
        .post(format!("http://127.0.0.1:{port}/rerank"))
        .timeout(Duration::from_millis(120))
        .json(&json!({"query":query,"documents":labels,"return_documents":false}))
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
    parse(&body, labels.len())
}

#[derive(Deserialize)]
struct Ranking {
    results: Vec<Score>,
    error: Option<serde_json::Value>,
}

#[derive(Deserialize)]
struct Score {
    index: usize,
    relevance_score: f32,
}

fn parse(body: &[u8], count: usize) -> Option<Vec<usize>> {
    if body.len() as u64 > MAX_RESPONSE {
        return None;
    }
    let ranking: Ranking = serde_json::from_slice(body).ok()?;
    if ranking.error.is_some() || ranking.results.len() != count {
        return None;
    }
    // vqtrs returns descending cross-encoder logits, not probabilities.
    let mut previous = f32::INFINITY;
    let mut seen = vec![false; count];
    let mut order = Vec::with_capacity(count);
    for Score {
        index,
        relevance_score,
    } in ranking.results
    {
        if !relevance_score.is_finite() || relevance_score > previous || *seen.get(index)? {
            return None;
        }
        seen[index] = true;
        previous = relevance_score;
        order.push(index);
    }
    Some(order)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keeps_even_low_scoring_controls() {
        let reply = br#"{"model":"test","results":[{"index":1,"relevance_score":3.4},{"index":0,"relevance_score":-7.5}]}"#;
        assert_eq!(parse(reply, 2), Some(vec![1, 0]));
        assert_eq!(parse(reply, 3), None);
    }

    #[test]
    fn rejects_bad_indices_scores_and_overflow() {
        for (index, score) in [(0, "0"), (2, "0"), (1, "null"), (1, "2"), (1, "1e90")] {
            let response = format!(
                r#"{{"results":[{{"index":0,"relevance_score":1}},{{"index":{index},"relevance_score":{score}}}]}}"#
            );
            assert!(parse(response.as_bytes(), 2).is_none());
        }
        let mut reply = br#"{"results":[]}"#.to_vec();
        reply.resize(MAX_RESPONSE as usize + 1, b' ');
        assert!(parse(&reply, 0).is_none());
    }
}
