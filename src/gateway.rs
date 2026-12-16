//! EAVS is the only handoff to a planner. Keep both listener and virtual
//! credentials in private user configuration, outside the working directory.
use std::io::Read;
use std::path::PathBuf;
use std::sync::OnceLock;
use std::time::Duration;

use reqwest::{blocking::Client, redirect::Policy};
use serde::Deserialize;

use crate::fast::{self, Choice};
use crate::planner::{self, Step};

#[derive(Deserialize)]
struct Listener {
    server: Server,
}

#[derive(Deserialize)]
struct Server {
    port: u16,
    auth_token: Option<String>,
}

#[derive(Deserialize)]
struct Route {
    provider: String,
    decision: Option<Decision>,
    model: String,
    key: String,
}

#[derive(Deserialize)]
struct Decision {
    provider: String,
    model: String,
}

pub(crate) struct Gateway {
    route: Route,
    port: u16,
    token: String,
    client: Client,
}

const CONFIG: &str = "Check your hyprdrv EAVS route and credentials.";
const UNAVAILABLE: &str = "No reply from EAVS. Check the proxy and model.";

fn config() -> Result<PathBuf, &'static str> {
    std::env::var_os("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .or_else(|| std::env::home_dir().map(|p| p.join(".config")))
        .filter(|p| p.is_absolute())
        .ok_or(CONFIG)
}

impl Gateway {
    pub fn load() -> Result<Option<Self>, &'static str> {
        let root = config()?;
        let path = root.join("hyprdrv/eavs.toml");
        if !path.try_exists().map_err(|_| CONFIG)? {
            return Ok(None);
        }
        let route: Route = toml::from_str(&std::fs::read_to_string(path).map_err(|_| CONFIG)?)
            .map_err(|_| CONFIG)?;
        if route.key.is_empty()
            || route.model.is_empty()
            || route.model.len() > 120
            || route.model.chars().any(char::is_control)
            || route.provider.is_empty()
            || !route
                .provider
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
        {
            return Err(CONFIG);
        }
        let data = std::fs::read_to_string(root.join("eavs/config.toml")).map_err(|_| CONFIG)?;
        let Listener { server } = toml::from_str(&data).map_err(|_| CONFIG)?;
        let token = std::env::var("EAVS_AUTH_TOKEN")
            .ok()
            .or(server.auth_token)
            .filter(|v| !v.is_empty() && !v.starts_with("env:"))
            .ok_or(CONFIG)?;
        static HTTP: OnceLock<Result<Client, &'static str>> = OnceLock::new();
        let client = HTTP
            .get_or_init(|| {
                Client::builder()
                    .no_proxy()
                    .redirect(Policy::none())
                    .connect_timeout(Duration::from_secs(2))
                    .timeout(Duration::from_secs(30))
                    .pool_idle_timeout(Duration::from_secs(120))
                    .build()
                    .map_err(|_| UNAVAILABLE)
            })
            .clone()?;
        Ok(Some(Self {
            route,
            token,
            port: server.port,
            client,
        }))
    }

    pub fn model(&self) -> &str {
        &self.route.model
    }

    pub fn plan(&self, goal: &str, observations: &[String]) -> Result<Step, &'static str> {
        if goal.len() > 512
            || observations.len() > 8
            || observations.iter().any(|o| o.len() > 16000)
        {
            return Err("The task needs a smaller observation.");
        }
        let reply = self.post(
            &self.route.provider,
            "chat/completions",
            &planner::request(self.model(), goal, observations),
        )?;
        planner::parse(&reply)
    }

    pub fn decide(&self, goal: &str) -> Result<Choice, &'static str> {
        let Some(d) = &self.route.decision else {
            return Ok(Choice::Plan);
        };
        let reply = self.post(&d.provider, "systemone", &fast::request(&d.model, goal))?;
        if reply["model"] != d.model {
            return Err("EAVS returned an unexpected decision model.");
        }
        fast::parse(&reply, goal)
    }

    fn post(
        &self,
        provider: &str,
        path: &str,
        body: &serde_json::Value,
    ) -> Result<serde_json::Value, &'static str> {
        if provider.is_empty()
            || !provider
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
        {
            return Err(CONFIG);
        }
        let url = format!("http://127.0.0.1:{}/{provider}/v1/{path}", self.port);
        let response = self
            .client
            .post(url)
            .header("X-Eavs-Token", &self.token)
            .bearer_auth(&self.route.key)
            .json(body)
            .send()
            .map_err(|_| UNAVAILABLE)?;
        match response.status().as_u16() {
            200 => {}
            401 | 403 => return Err("EAVS denied this route. Check the hyprdrv key."),
            429 => return Err("EAVS rate limit reached."),
            _ => return Err(UNAVAILABLE),
        }
        let mut bytes = Vec::new();
        response
            .take(262145)
            .read_to_end(&mut bytes)
            .map_err(|_| UNAVAILABLE)?;
        if bytes.len() > 262144 {
            return Err("EAVS reply too large.");
        }
        serde_json::from_slice(&bytes).map_err(|_| UNAVAILABLE)
    }
}

/// Explicit connectivity and protocol check. Fixed inputs, no desktop authority.
pub fn check() -> Result<(), String> {
    use std::time::Instant;

    let api = Gateway::load()?.ok_or("Configure hyprdrv/eavs.toml first.")?;
    let request = "What is on my schedule today?";
    let mut success = true;
    if let Some(decision) = &api.route.decision {
        let start = Instant::now();
        let outcome = match api.decide(request) {
            Ok(Choice::Act(action)) => action.id,
            Ok(Choice::Refuse) => "REFUSE",
            Ok(Choice::Plan) => "PLAN",
            Err(reason) => {
                success = false;
                reason
            }
        };
        println!(
            "{}  {} ms  {outcome}",
            decision.model,
            start.elapsed().as_millis()
        );
    }
    let start = Instant::now();
    let outcome = match api.plan(request, &[]) {
        Ok(Step::Act(action)) => action.id,
        Ok(Step::Inspect) => "inspect",
        Ok(Step::Find(_)) => "find",
        Ok(Step::Press(_)) => "press",
        Ok(Step::Answer(_)) => "answer",
        Ok(Step::Ask(_)) => "ask",
        Err(reason) => {
            success = false;
            reason
        }
    };
    println!(
        "{}  {} ms  {outcome}",
        api.model(),
        start.elapsed().as_millis()
    );
    if success {
        Ok(())
    } else {
        Err("Check failed. No actions ran.".into())
    }
}
