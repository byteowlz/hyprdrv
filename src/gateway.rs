//! One immutable provider route per request. Local EAVS listener credentials
//! must never reach an inference gateway or an OpenAI-compatible server.
use std::io::Read;
use std::net::{IpAddr, SocketAddr};
use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use std::time::{Duration, Instant};

use reqwest::{
    Method, Url,
    blocking::{Client, RequestBuilder},
    redirect::Policy,
};
use serde::Deserialize;

use crate::fast::{self, Choice};
use crate::goal::{feedback, route};
use crate::kinglet;
use crate::planner::sequence::{Command, Decoder, Record};
use crate::planner::{self, Step};
use crate::preferences::{self, Kind, Preferences};

#[path = "stream.rs"]
mod stream;

#[derive(Deserialize)]
struct Listener {
    server: Server,
}

#[derive(Deserialize)]
struct Server {
    port: u16,
    auth_token: Option<String>,
}

#[derive(Clone)]
pub(crate) struct Gateway {
    route: Preferences,
    endpoint: Endpoint,
    local_decider: Option<u16>,
    gate: Option<kinglet::Gate>,
    pub(crate) streaming: bool,
    client: Client,
}

#[derive(Clone)]
enum Endpoint {
    ControlsOnly,
    Local { port: u16, token: String },
    Remote(Url),
    OpenAi(Url),
}

const URL_ERROR: &str = "Enter an HTTPS gateway URL without a path, login or query.";

fn remote(value: &str) -> Result<Url, &'static str> {
    let authority = value.strip_prefix("https://").ok_or(URL_ERROR)?;
    let authority = authority.strip_suffix('/').unwrap_or(authority);
    if authority.is_empty()
        || authority.contains(['/', '\\', '?', '#', '@', '%'])
        || authority.ends_with(':')
        || authority
            .chars()
            .any(|c| c.is_whitespace() || c.is_control())
    {
        return Err(URL_ERROR);
    }
    let url = Url::parse(value).map_err(|_| URL_ERROR)?;
    if url.host().is_none() || url.port() == Some(0) {
        return Err(URL_ERROR);
    }
    Ok(url)
}

pub(crate) fn same_destination(a: &str, b: &str) -> bool {
    if a.is_empty() || b.is_empty() {
        return a == b;
    }
    matches!((remote(a),remote(b)),(Ok(left),Ok(right)) if left == right)
}

const DIRECT_URL_ERROR: &str = "Enter an HTTPS API base URL or an HTTP loopback address.";

// Normalize the path before comparing saved destinations or joining endpoints.
// Parse the raw authority as well as the URL so nonliteral numeric forms such
// as 127.1 or 2130706433 never qualify for the loopback HTTP exception.
fn direct(value: &str) -> Result<(Url, bool), &'static str> {
    let rest = value
        .strip_prefix("https://")
        .or_else(|| value.strip_prefix("http://"))
        .ok_or(DIRECT_URL_ERROR)?;
    let (authority, path) = rest.split_once('/').unwrap_or((rest, ""));
    let path = path.strip_suffix('/').unwrap_or(path);
    if value.len() > 2048
        || authority.is_empty()
        || authority.ends_with(':')
        || rest.contains("//")
        || value.contains(['\\', '?', '#', '@', '%'])
        || value.chars().any(|c| c.is_control() || c.is_whitespace())
        || path.split('/').any(|part| matches!(part, "." | ".."))
    {
        return Err(DIRECT_URL_ERROR);
    }
    let mut url = Url::parse(value).map_err(|_| DIRECT_URL_ERROR)?;
    let literal = authority
        .parse::<SocketAddr>()
        .map(|addr| addr.ip())
        .or_else(|_| {
            authority
                .strip_prefix('[')
                .and_then(|s| s.strip_suffix(']'))
                .unwrap_or(authority)
                .parse::<IpAddr>()
        });
    let local = literal.is_ok_and(|ip| ip.is_loopback());
    if url.host().is_none() || url.port() == Some(0) || (url.scheme() == "http" && !local) {
        return Err(DIRECT_URL_ERROR);
    }
    if path.is_empty() {
        url.set_path("/v1/");
    } else if !url.path().ends_with('/') {
        url.path_segments_mut()
            .map_err(|_| DIRECT_URL_ERROR)?
            .push("");
    }
    Ok((url, local))
}

pub(crate) fn same_route(kind: Kind, a: &str, b: &str) -> bool {
    match kind {
        Kind::Eavs => same_destination(a, b),
        Kind::OpenAi => matches!((direct(a),direct(b)),(Ok(left),Ok(right)) if left == right),
    }
}

fn provider_id(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= 120
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
}

pub(crate) fn validate_connection(p: &Preferences) -> Result<(), &'static str> {
    let invalid_key = p.key.len() > 2048 || !p.key.bytes().all(|b| b.is_ascii_graphic());
    if p.kind == Kind::OpenAi {
        let (_, local) = direct(&p.base_url)?;
        if invalid_key || (!local && p.key.is_empty()) {
            return Err("Enter a valid API key for this provider.");
        }
        if p.key
            .get(..5)
            .is_some_and(|s| s.eq_ignore_ascii_case("eavs-"))
        {
            return Err("Use a provider API key here. EAVS keys require an EAVS connection.");
        }
        return Ok(());
    }
    if !p.base_url.is_empty() {
        remote(&p.base_url)?;
    }
    if p.key.is_empty() || invalid_key {
        return Err("Enter a valid EAVS virtual key.");
    }
    if !p.base_url.is_empty() && (!p.key.starts_with("eavs-") || p.key.len() < 36) {
        return Err("Use a scoped EAVS virtual key for a remote gateway.");
    }
    Ok(())
}

pub(crate) fn validate(p: &Preferences) -> Result<(), &'static str> {
    validate_connection(p)?;
    let model =
        |s: &str| !s.trim().is_empty() && s.len() <= 120 && !s.chars().any(char::is_control);
    if !provider_id(&p.provider) || !model(&p.model) {
        return Err("Enter a planner provider and model ID.");
    }
    if p.kind == Kind::OpenAi
        && (p.provider != "openai"
            || !p.decision_provider.is_empty()
            || !p.decision_model.is_empty())
    {
        return Err("Choose one chat model for the OpenAI-compatible provider.");
    }
    if (!p.decision_provider.is_empty() || !p.decision_model.is_empty())
        && (!provider_id(&p.decision_provider) || !model(&p.decision_model))
    {
        return Err("Fill in both decision fields or leave both empty.");
    }
    Ok(())
}

impl Endpoint {
    fn resolve(root: &Path, route: &Preferences) -> Result<Self, &'static str> {
        let gateway = &route.base_url;
        if route.kind == Kind::OpenAi {
            return Ok(Self::OpenAi(direct(gateway)?.0));
        }
        // The inference ingress rejects operator credentials. Do not even
        // read them for a remote endpoint, including on the operator's Mac.
        if !gateway.is_empty() {
            return remote(gateway).map(Self::Remote);
        }
        let data = std::fs::read_to_string(root.join("eavs/config.toml"))
            .map_err(|_| "Enter a gateway URL or configure local EAVS.")?;
        let Listener { server } = toml::from_str(&data).map_err(|_| CONFIG)?;
        let token = std::env::var("EAVS_AUTH_TOKEN")
            .ok()
            .or(server.auth_token)
            .filter(|s| !s.is_empty() && !s.starts_with("env:"))
            .ok_or(CONFIG)?;
        Ok(Self::Local {
            port: server.port,
            token,
        })
    }

    fn request(
        &self,
        client: &Client,
        provider: &str,
        path: &str,
    ) -> Result<RequestBuilder, &'static str> {
        if !provider_id(provider) {
            return Err(CONFIG);
        }
        if matches!(self, Self::OpenAi(_)) {
            return self.build(client, Method::POST, path);
        }
        let suffix = format!("{provider}/v1/{path}");
        self.build(client, Method::POST, &suffix)
    }

    fn build(
        &self,
        client: &Client,
        method: Method,
        suffix: &str,
    ) -> Result<RequestBuilder, &'static str> {
        match self {
            Self::ControlsOnly => Err("Choose a planner in Settings for this task."),
            Self::Remote(url) | Self::OpenAi(url) => {
                if matches!(self, Self::OpenAi(_))
                    && !matches!(
                        (&method, suffix),
                        (&Method::GET, "models") | (&Method::POST, "chat/completions")
                    )
                {
                    return Err(DIRECT_URL_ERROR);
                }
                let target = url.join(suffix).map_err(|_| URL_ERROR)?;
                if target.origin() != url.origin() || !target.path().starts_with(url.path()) {
                    return Err(URL_ERROR);
                }
                Ok(client.request(method, target))
            }
            Self::Local { port, token } => Ok(client
                .request(method, format!("http://127.0.0.1:{port}/{suffix}"))
                .header("X-Eavs-Token", token)),
        }
    }
}

fn authorize(request: RequestBuilder, key: &str) -> RequestBuilder {
    if key.is_empty() {
        request
    } else {
        request.bearer_auth(key)
    }
}

const CONFIG: &str = "Check your hyprdrv provider and credentials.";
const UNAVAILABLE: &str = "No usable reply. Check the provider and model.";

pub(crate) fn config() -> Result<PathBuf, &'static str> {
    std::env::var_os("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .or_else(|| std::env::home_dir().map(|p| p.join(".config")))
        .filter(|p| p.is_absolute())
        .ok_or(CONFIG)
}

impl Gateway {
    pub fn load() -> Result<Option<Self>, &'static str> {
        let root = config()?;
        preferences::load(&root)?
            .map(|p| Self::connect(&root, p))
            .transpose()
    }

    pub(crate) fn connect(root: &Path, route: Preferences) -> Result<Self, &'static str> {
        validate(&route)?;
        let endpoint = Endpoint::resolve(root, &route)?;
        // Local control selection is explicitly enabled, independent of the
        // planner. Neither provider nor listener credentials go to this port.
        let local_decider = Self::local_decider()?;
        let client = Self::client()?;
        Ok(Self {
            route,
            endpoint,
            local_decider,
            gate: kinglet::configured()?,
            streaming: std::env::var("HYPRDRV_PLANNER_STREAM").as_deref() != Ok("0"),
            client,
        })
    }

    fn local_decider() -> Result<Option<u16>, &'static str> {
        std::env::var_os("HYPRDRV_D31_PORT")
            .map(|v| {
                v.to_str()
                    .and_then(|s| s.parse::<u16>().ok())
                    .filter(|p| *p > 0)
                    .ok_or("Invalid HYPRDRV_D31_PORT.")
            })
            .transpose()
    }

    // No implicit service discovery or placeholder credentials. A local
    // classifier alone can only handle explicit window navigation.
    pub(crate) fn local_controls() -> Result<Option<Self>, &'static str> {
        let Some(gate) = kinglet::configured()? else {
            return Ok(None);
        };
        let local_decider = Self::local_decider()?;
        if !gate.action && local_decider.is_none() {
            return Ok(None);
        }
        Ok(Some(Self {
            route: Preferences::default(),
            endpoint: Endpoint::ControlsOnly,
            gate: Some(gate),
            local_decider,
            streaming: false,
            client: Self::client()?,
        }))
    }

    pub(crate) fn controls_only(&self) -> bool {
        matches!(self.endpoint, Endpoint::ControlsOnly)
    }

    fn client() -> Result<Client, &'static str> {
        static HTTP: OnceLock<Result<Client, &'static str>> = OnceLock::new();
        HTTP.get_or_init(|| {
            Client::builder()
                .no_proxy()
                .redirect(Policy::none())
                .connect_timeout(Duration::from_secs(2))
                .timeout(Duration::from_secs(30))
                .pool_idle_timeout(Duration::from_secs(120))
                .build()
                .map_err(|_| UNAVAILABLE)
        })
        .clone()
    }

    pub(crate) fn fetch_models(
        root: &Path,
        p: &Preferences,
    ) -> Result<crate::catalog::Catalog, &'static str> {
        validate_connection(p)?;
        let endpoint = Endpoint::resolve(root, p)?;
        let suffix = match p.kind {
            Kind::Eavs => "v1/eavs/catalog",
            Kind::OpenAi => "models",
        };
        let request = endpoint.build(&Self::client()?, Method::GET, suffix)?;
        let request = authorize(request, &p.key).timeout(Duration::from_secs(10));
        let reply = Self::send(request, 4 * 1024 * 1024, p.kind)?;
        match p.kind {
            Kind::Eavs => crate::catalog::parse(&reply),
            Kind::OpenAi => crate::catalog::parse_openai(&reply),
        }
    }

    pub(crate) fn destination(&self) -> String {
        match &self.endpoint {
            Endpoint::ControlsOnly => "local controls".into(),
            Endpoint::Local { .. } => "local EAVS".into(),
            Endpoint::Remote(url) => format!("EAVS at {}", url.as_str().trim_end_matches('/')),
            Endpoint::OpenAi(url) => url.as_str().trim_end_matches('/').to_owned(),
        }
    }

    pub fn model(&self) -> &str {
        &self.route.model
    }

    pub(crate) fn plan(
        &self,
        goal: &str,
        observations: &[String],
        image: Option<&str>,
        mut emit: impl FnMut(Command) -> Result<(), &'static str>,
    ) -> Result<Record, &'static str> {
        let local_time = chrono::Local::now().to_rfc3339_opts(chrono::SecondsFormat::Secs, false);
        let mut body = planner::request(
            self.model(),
            goal,
            &local_time,
            observations,
            image,
            self.streaming,
        )?;
        // Provider-specific capability. Leave the field absent by default
        // and never retry a rejected request with the user's evidence.
        if std::env::var("HYPRDRV_PLANNER_REASONING").as_deref() == Ok("none") {
            body["reasoning_effort"] = "none".into();
        }
        let mut timing = crate::timing::Timing::new();
        let request =
            self.endpoint
                .request(&self.client, &self.route.provider, "chat/completions")?;
        let response = Self::response(
            authorize(request, &self.route.key).json(&body),
            self.route.kind,
        )?;
        let events = response
            .headers()
            .get(reqwest::header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok())
            .is_some_and(|s| {
                s.split(';')
                    .next()
                    .is_some_and(|mime| mime.trim().eq_ignore_ascii_case("text/event-stream"))
            });

        let mut deliver = |command| {
            timing.mark("planner_record");
            emit(command)
        };
        // A provider can ignore stream:true. Accept a complete JSON reply
        // on this same request. Never resend evidence or replay a prefix.
        let result = if events && self.streaming {
            let mut decoder = Decoder::default();
            stream::read(response, |text| decoder.push(text, &mut deliver))?;
            decoder.finish(deliver)
        } else {
            let reply = Self::json(response, 262144)?;
            let raw = planner::message(&reply)?;
            if self.streaming {
                Decoder::buffered(raw, deliver)
            } else {
                planner::parse_content(raw).map(Record::Single)
            }
        };
        timing.mark("planner_done");
        result
    }

    pub(crate) fn control_model(&self) -> Option<&str> {
        if self.local_decider.is_some() {
            Some("vllm-sr/d3.1-nano")
        } else {
            (!self.route.decision_provider.is_empty()).then_some(&self.route.decision_model)
        }
    }

    fn control_request(&self) -> Option<RequestBuilder> {
        let req = if let Some(port) = self.local_decider {
            self.client
                .post(format!("http://127.0.0.1:{port}/v1/systemone"))
        } else {
            let req = self
                .endpoint
                .request(&self.client, &self.route.decision_provider, "systemone")
                .ok()?;
            authorize(req, &self.route.key)
        };
        Some(req.timeout(Duration::from_millis(1500)))
    }

    pub(crate) fn control_gate(&self) -> bool {
        self.gate
            .is_some_and(|gate| gate.action || self.control_model().is_some())
    }

    pub(crate) fn select_control(
        &self,
        app: &str,
        target: &str,
        controls: &route::Controls,
        cancelled: impl Fn() -> bool,
    ) -> Option<usize> {
        if cancelled() {
            return None;
        }
        let mut timing = crate::timing::Timing::new();
        let slots = if let Some(gate) = self.gate {
            let order = gate.rank(&self.client, app, target, &controls.labels)?;
            timing.mark("kinglet");
            if cancelled() {
                return None;
            }
            let limit = if gate.action || self.local_decider.is_some() {
                kinglet::TOP
            } else {
                route::LIMIT
            };
            let ballot = controls.ballot(&order, limit)?;
            if gate.action {
                let picked = gate.choose(&self.client, app, target, &controls.labels, &order)?;
                timing.mark("action_model");
                return ballot.contains(&picked).then_some(picked);
            }
            ballot
        } else {
            if controls.related.is_empty() || controls.related.len() > route::LIMIT {
                return None;
            }
            controls.related.clone()
        };
        let names = slots
            .iter()
            .map(|&i| controls.name(i))
            .collect::<Option<Vec<_>>>()?;
        let picked = self.choose_control(target, &names)?;
        timing.mark("action_model");
        slots.get(picked).copied()
    }

    fn choose_control(&self, target: &str, names: &[&str]) -> Option<usize> {
        let model = self.control_model()?;
        let request = self
            .control_request()?
            .json(&route::request(model, target, names));
        let reply = Self::send(request, 16384, Kind::Eavs).ok()?;
        route::parse(&reply, model, names)
    }

    pub(crate) fn feedback(&self, evidence: &feedback::Evidence) -> Option<feedback::Hint> {
        let model = self.control_model()?;
        let req = self.control_request()?.json(&evidence.request(model));
        let reply = Self::send(req, 16384, Kind::Eavs).ok()?;
        feedback::parse(&reply, model)
    }

    pub fn decide(&self, goal: &str) -> Result<Choice, &'static str> {
        if self.route.decision_provider.is_empty() {
            return Ok(Choice::Plan);
        }
        let model = &self.route.decision_model;
        let reply = self.post(
            &self.route.decision_provider,
            "systemone",
            &fast::request(model, goal),
        )?;
        if reply["model"] != *model {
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
        let request = self.endpoint.request(&self.client, provider, path)?;
        Self::send(
            authorize(request, &self.route.key).json(body),
            262144,
            self.route.kind,
        )
    }

    fn send(
        request: RequestBuilder,
        limit: u64,
        kind: Kind,
    ) -> Result<serde_json::Value, &'static str> {
        Self::json(Self::response(request, kind)?, limit)
    }

    fn response(
        request: RequestBuilder,
        kind: Kind,
    ) -> Result<reqwest::blocking::Response, &'static str> {
        let response = request.send().map_err(|_| UNAVAILABLE)?;
        match response.status().as_u16() {
            200 => {}
            401 | 403 if kind == Kind::OpenAi => {
                return Err("Provider denied access. Check the API key.");
            }
            404 if kind == Kind::OpenAi => return Err("Check the API base URL and model ID."),
            400 | 422 if kind == Kind::OpenAi => {
                return Err("Provider rejected this request. Check model compatibility.");
            }
            401 | 403 => return Err("EAVS denied this route. Check the hyprdrv key."),
            404 => return Err(missing_route(response)),
            300..=399 => return Err("Enter the final provider URL. Redirects are disabled."),
            429 => return Err("Provider rate limit reached."),
            _ => return Err(UNAVAILABLE),
        }
        Ok(response)
    }

    fn json(response: impl Read, limit: u64) -> Result<serde_json::Value, &'static str> {
        let mut bytes = Vec::new();
        response
            .take(limit + 1)
            .read_to_end(&mut bytes)
            .map_err(|_| UNAVAILABLE)?;
        if bytes.len() as u64 > limit {
            return Err("Provider reply too large.");
        }
        serde_json::from_slice(&bytes).map_err(|_| UNAVAILABLE)
    }
}

// Do not display server-provided error messages. They may contain private
// upstream URLs, model names or instructions meant for the gateway operator.
fn missing_route(response: impl Read) -> &'static str {
    let code = serde_json::from_reader::<_, serde_json::Value>(response.take(8192));
    match code {
        Ok(body) if body["error"]["code"] == "model_unavailable" => "Model unavailable.",
        _ => "Check the gateway URL and provider names.",
    }
}

pub(crate) struct Probe {
    pub name: &'static str,
    pub ms: u128,
    pub result: Result<&'static str, &'static str>,
}

impl Gateway {
    /// Fixed input for both the Settings and CLI checks. No desktop capability.
    pub(crate) fn probe(&self, cancelled: impl Fn() -> bool) -> Vec<Probe> {
        const QUESTION: &str = "What is on my schedule today?";
        let mut probes = Vec::new();
        if !self.route.decision_provider.is_empty() && !cancelled() {
            let start = Instant::now();
            let result = self.decide(QUESTION).map(|d| match d {
                Choice::Act(a) => a.id,
                Choice::Plan => "PLAN",
                Choice::Refuse => "REFUSE",
            });
            probes.push(Probe {
                name: "Decision",
                ms: start.elapsed().as_millis(),
                result,
            });
        }
        if let Some(gate) = self.gate
            && !cancelled()
        {
            let start = Instant::now();
            let labels = [
                "AXLink Inbox",
                "AXLink Drafts",
                "AXLink Archives",
                "AXLink Projects",
                "AXLink Outbox",
                "AXLink All Mail",
            ]
            .map(String::from);
            let result = gate
                .rank(&self.client, "Mail", "open inbox", &labels)
                .filter(|order| {
                    order.first() == Some(&0)
                        && (!gate.action
                            || (!cancelled()
                                && gate.choose(&self.client, "Mail", "open inbox", &labels, order)
                                    == Some(0)))
                })
                .map(|_| "Inbox")
                .ok_or("Kinglet unavailable, waiting or wrong first control.");
            probes.push(Probe {
                name: "Kinglet",
                ms: start.elapsed().as_millis(),
                result,
            });
        }
        if self.local_decider.is_some() && !cancelled() {
            let start = Instant::now();
            let result = self
                .choose_control("Today", &["Today"])
                .filter(|&index| index == 0)
                .map(|_| "Today")
                .ok_or("Local control check failed or abstained.");
            probes.push(Probe {
                name: "Local controls",
                ms: start.elapsed().as_millis(),
                result,
            });
        }
        if !self.controls_only() && !cancelled() {
            let start = Instant::now();
            let result = self.plan(QUESTION, &[], None, |_| Ok(())).map(|record| {
                let Record::Single(p) = record else {
                    return "sequence";
                };
                match p {
                    Step::Act(a) => a.id,
                    Step::Observe { .. } => "observe",
                    Step::Navigate { .. } => "navigate",
                    Step::Launch(_) => "launch",
                    Step::Input(_) => "input",
                    Step::Wait => "wait",
                    Step::Answer(_) => "answer",
                    Step::Ask(_) => "ask",
                }
            });
            probes.push(Probe {
                name: "Planner",
                ms: start.elapsed().as_millis(),
                result,
            });
        }
        probes
    }
}

pub fn check() -> Result<(), String> {
    let api = match Gateway::load()? {
        Some(api) => api,
        None => {
            Gateway::local_controls()?.ok_or("Choose a provider and planner in Settings first.")?
        }
    };
    let probes = api.probe(|| false);
    for p in &probes {
        let model = match p.name {
            "Decision" => &api.route.decision_model,
            "Kinglet" => p.name,
            "Local controls" => api.control_model().unwrap_or(p.name),
            _ => &api.route.model,
        };
        println!("{}  {} ms  {}", model, p.ms, p.result.unwrap_or_else(|e| e));
    }
    if probes.iter().any(|p| p.result.is_err()) {
        if api.controls_only() {
            return Err("Local control check failed. No actions ran.".into());
        }
        match Gateway::fetch_models(&config()?, &api.route) {
            Ok(catalog) => {
                println!(
                    "Model catalog lists {} planners and {} decision models.",
                    catalog.planners.len(),
                    catalog.decisions.len()
                );
                for m in catalog.planners.iter().take(12) {
                    println!("Planner candidate   {} / {}", m.provider, m.model);
                }
            }
            Err(e) => eprintln!("Model discovery failed. {e}"),
        }
        return Err("Check failed. No actions ran.".into());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    fn provider(url: &str, key: &str) -> Preferences {
        Preferences {
            kind: Kind::OpenAi,
            provider: "openai".into(),
            model: "example/model".into(),
            base_url: url.into(),
            key: key.into(),
            ..Default::default()
        }
    }

    #[test]
    fn kinglet_ranking_is_private_and_decision_slots_map_back_to_the_offered_labels() {
        use std::io::{BufRead, BufReader, Write};
        use std::net::TcpListener;
        let gate = TcpListener::bind("127.0.0.1:0").unwrap();
        let action = TcpListener::bind("127.0.0.1:0").unwrap();
        let mut api = Gateway::connect(
            Path::new("/no-listener"),
            provider("https://example.org/v1", "test-api-key"),
        )
        .unwrap();
        api.local_decider = Some(action.local_addr().unwrap().port());
        api.gate = Some(kinglet::Gate {
            port: gate.local_addr().unwrap().port(),
            action: false,
        });
        let serve = std::thread::spawn(move || {
            for (listener, path) in [(gate, "/rank"), (action, "/v1/systemone")] {
                let (mut client, _) = listener.accept().unwrap();
                client
                    .set_read_timeout(Some(Duration::from_secs(3)))
                    .unwrap();
                let mut reader = BufReader::new(&client);
                let mut header = String::new();
                while !header.ends_with("\r\n\r\n") {
                    assert!(reader.read_line(&mut header).unwrap() > 0);
                }
                let header = header.to_lowercase();
                assert!(header.starts_with(&format!("post {path} ")));
                assert!(!header.contains("authorization:") && !header.contains("x-eavs-token:"));
                let length = header
                    .lines()
                    .find_map(|s| s.strip_prefix("content-length: "))
                    .unwrap();
                let mut bytes = vec![0; length.parse().unwrap()];
                reader.read_exact(&mut bytes).unwrap();
                let body: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
                let reply=if path=="/rank" {
                    assert_eq!(body,serde_json::json!({"app":"Mail","goal":"open personal invoices",
                        "labels":["AXLink Vendor invoices","AXLink Personal invoices","AXTab Inbox"]}));
                    serde_json::json!({"ready":true,"indices":[2,1,0],"margin":-2.})
                } else {
                    assert_eq!(body["questions"]["control"]["criteria"],serde_json::json!({
                        "C0":"Personal invoices","C1":"Vendor invoices","NONE":"Missing, uncertain or ambiguous"}));
                    serde_json::json!({"model":"vllm-sr/d3.1-nano","answers":{"control":{
                        "type":"choice","choice":"C0","probabilities":{"C0":0.98,"C1":0.01,"NONE":0.01},"confidence":0.97}}})
                }.to_string();
                write!(
                    client,
                    "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    reply.len(),
                    reply
                )
                .unwrap();
            }
        });
        let controls = route::Controls {
            related: vec![0, 1],
            labels: vec![
                "AXLink Vendor invoices".into(),
                "AXLink Personal invoices".into(),
                "AXTab Inbox".into(),
            ],
        };
        assert_eq!(
            api.select_control("Mail", "open personal invoices", &controls, || false),
            Some(1)
        );
        serve.join().unwrap();
    }

    #[test]
    fn loopback_controls_never_inherit_planner_keys_or_listener_tokens() {
        let mut api = Gateway::connect(
            Path::new("/no-listener"),
            provider("https://example.org/v1", "test-api-key"),
        )
        .unwrap();
        api.local_decider = Some(18000);
        api.endpoint = Endpoint::Local {
            port: 18001,
            token: "other-token".into(),
        };
        assert_eq!(api.control_model(), Some("vllm-sr/d3.1-nano"));
        let request = api.control_request().unwrap().build().unwrap();
        assert_eq!(
            request.url().as_str(),
            "http://127.0.0.1:18000/v1/systemone"
        );
        assert!(!request.headers().contains_key("authorization"));
        assert!(!request.headers().contains_key("x-eavs-token"));
        assert_eq!(request.timeout(), Some(&Duration::from_millis(1500)));
    }

    #[test]
    fn direct_routes_preserve_prefix_and_never_receive_eavs_secrets() {
        let root = Path::new("/no-listener");
        let p = provider("https://example.org/api/v1", "test-api-key");
        let api = Gateway::connect(root, p).unwrap();
        assert_eq!(api.destination(), "https://example.org/api/v1");
        assert!(
            api.endpoint
                .request(&api.client, "openai", "systemone")
                .is_err()
        );
        assert!(
            api.endpoint
                .build(&api.client, Method::GET, "../models")
                .is_err()
        );
        let request = api
            .endpoint
            .request(&api.client, "openai", "chat/completions")
            .unwrap();
        let request = authorize(request, &api.route.key).build().unwrap();
        assert_eq!(
            request.url().as_str(),
            "https://example.org/api/v1/chat/completions"
        );
        assert_eq!(request.headers()["authorization"], "Bearer test-api-key");
        assert!(!request.headers().contains_key("X-Eavs-Token"));
        let mut v = api.route.clone();
        v.decision_provider = "system-one".into();
        v.decision_model = "tiny".into();
        assert!(validate(&v).is_err());
        for key in ["", "eavs-virtual", "EAVS-bearer", "bad\nkey"] {
            assert!(validate_connection(&provider("https://example.org", key)).is_err());
        }
    }

    #[test]
    fn only_literal_loopback_can_skip_https_or_authentication() {
        for url in [
            "http://127.0.0.1:8080",
            "http://[::1]:11434/v1",
            "http://[::1]",
            "https://127.0.0.1",
        ] {
            assert!(validate(&provider(url, "")).is_ok(), "{url}");
        }
        for url in [
            "",
            "http://127.1",
            "http://2130706433",
            "http://localhost:5000",
            "http://127.0.0.1@other.invalid",
            "http://example.org",
            "http://10.2.3.4",
            "https:///example.org",
            "https://example.org:0",
            "https://@example.org",
            "https://example.org//",
            "https://example.org/api/../v1",
            "https://example.org/%2E%2e/v1",
            "https://example.org?token=xx",
            "https://example.org#bar",
            "https://example.org\\@host",
            "https://a b",
        ] {
            assert!(validate(&provider(url, "test-api-key")).is_err(), "{url}");
        }
        let same = |a: &str, b: &str| same_route(Kind::OpenAi, a, b);
        assert!(same("https://EXAMPLE.org:443", "https://example.org/v1/"));
        assert!(same(
            "https://example.org/api/v1",
            "https://example.org/api/v1/"
        ));
        assert!(!same(
            "https://example.org/api/v1",
            "https://example.org/v1"
        ));
        assert!(!same("https://example.org", "https://example.org:1443"));
        assert!(!same_route(
            Kind::Eavs,
            "https://example.org",
            "https://example.org/v1"
        ));
    }

    #[test]
    fn local_keyless_planning_and_opt_in_feedback_use_their_own_endpoints() {
        use std::io::{BufRead, BufReader, Write};
        use std::net::TcpListener;
        let server = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = server.local_addr().unwrap();
        let p = provider(&format!("http://{addr}"), "");
        const MODEL: &str = "vllm-sr/d3.1-nano";
        let serve = std::thread::spawn(move || {
            for (route, reply) in [
                (
                    "GET /v1/models HTTP/1.1",
                    serde_json::json!({"data":[{"id":"example/model"}]}),
                ),
                (
                    "POST /v1/chat/completions HTTP/1.1",
                    serde_json::json!({"choices":[
                        {"message":{"role":"assistant","content":r#"{"step":"wait"}"#}}
                    ]}),
                ),
                (
                    "POST /v1/systemone HTTP/1.1",
                    serde_json::json!({"model": MODEL, "answers":{"outcome":{
                        "type":"choice", "choice":"WAIT", "confidence":0.875,
                        "probabilities":{"WAIT":0.9,"COMPLETE":0.025,"PROGRESS":0.025,
                            "AMBIGUOUS":0.025,"REPLAN":0.025},
                    }}}),
                ),
            ] {
                let (mut client, _) = server.accept().unwrap();
                client
                    .set_read_timeout(Some(Duration::from_secs(3)))
                    .unwrap();
                let mut reader = BufReader::new(&client);
                let mut header = String::new();
                while !header.ends_with("\r\n\r\n") {
                    assert!(reader.read_line(&mut header).unwrap() > 0);
                }
                assert_eq!(header.lines().next(), Some(route));
                let lower = header.to_lowercase();
                assert!(!lower.contains("authorization:"));
                assert!(!lower.contains("x-eavs-token:"));
                if route.starts_with("POST") {
                    let len = lower
                        .lines()
                        .find_map(|s| s.strip_prefix("content-length: "))
                        .unwrap();
                    let mut body = vec![0; len.parse().unwrap()];
                    reader.read_exact(&mut body).unwrap();
                    let body: serde_json::Value = serde_json::from_slice(&body).unwrap();
                    if route.starts_with("POST /v1/systemone") {
                        assert_eq!(body["model"], MODEL);
                        assert_eq!(body["questions"]["outcome"]["type"], "choice");
                        assert_eq!(body["state"]["changed"], false);
                    } else {
                        assert_eq!(body["model"], "example/model");
                    }
                }
                let body = reply.to_string();
                write!(
                    client,
                    "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    body.len(),
                    body
                )
                .unwrap();
            }
        });
        let root = Path::new("/no-listener");
        let catalog = Gateway::fetch_models(root, &p).unwrap();
        assert_eq!(catalog.planners[0].model, p.model);
        let api = Gateway::connect(root, p).unwrap();
        assert_eq!(api.decide("example"), Ok(Choice::Plan));
        assert!(matches!(
            api.plan("example", &[], None, |_| panic!("unexpected sequence")),
            Ok(Record::Single(Step::Wait))
        ));
        let window = crate::cua::Window {
            pid: 7,
            id: 21,
            app: "Reader".into(),
            bundle: "example.reader".into(),
            active: true,
        };
        let frame =
            crate::cua::Frame::synthetic(window, r#"{"title":"Loading","elements":[]}"#.into());
        let action = crate::goal::Action::Scroll {
            direction: "down".into(),
            amount: 1,
        };
        let evidence =
            feedback::Evidence::capture("Read details", &action, &frame, &frame).unwrap();
        let mut api = api;
        api.local_decider = None;
        assert_eq!(api.feedback(&evidence), None);
        api.local_decider = Some(addr.port());
        api.route.key = "do-not-forward".into();
        assert_eq!(api.feedback(&evidence), Some(feedback::Hint::Wait));
        serve.join().unwrap();
    }

    #[test]
    fn unavailable_models_are_distinct_from_unknown_routes() {
        let reply = br#"{"error":{"code":"model_unavailable","message":"private host"}}"#;
        assert_eq!(missing_route(reply.as_slice()), "Model unavailable.");
        let other = br#"{"error":{"message":"model_unavailable"}}"#;
        for body in [other.as_slice(), b"Not found", &[b' '; 8193]] {
            assert_eq!(
                missing_route(body),
                "Check the gateway URL and provider names."
            );
        }
    }

    #[test]
    fn restrict_remote_to_a_single_https_origin() {
        for input in [
            "http://example.org",
            "https://",
            "https://user@example.org",
            "https://@example.org",
            "https://example.org/a/..",
            "https://example.org/?foo",
            "https://example.org#bar",
            "https://example.org:0",
            "https:///example.org",
            "https://a\\b",
            "https://a b",
        ] {
            assert!(remote(input).is_err(), "{input}");
        }
        assert!(same_destination(
            "https://example.org:443/",
            "https://EXAMPLE.org"
        ));
        assert!(!same_destination(
            "https://example.org",
            "https://example.org:3044"
        ));
        assert!(!same_destination("", "https://example.org"));
    }

    #[test]
    fn remote_request_never_uses_local_server_or_listener_token() {
        let endpoint = Endpoint::resolve(
            Path::new("/no-server-config"),
            &Preferences {
                base_url: "https://gateway.example.org/".into(),
                ..Default::default()
            },
        )
        .unwrap();
        let client = Client::builder().no_proxy().build().unwrap();
        for path in ["systemone", "chat/completions"] {
            let req = endpoint
                .request(&client, "my-provider", path)
                .unwrap()
                .build()
                .unwrap();
            assert_eq!(
                req.url().as_str(),
                format!("https://gateway.example.org/my-provider/v1/{path}")
            );
            assert!(!req.headers().contains_key("X-Eavs-Token"));
        }
        assert!(endpoint.request(&client, "../other", "systemone").is_err());
        let req = endpoint
            .build(&client, Method::GET, "v1/eavs/catalog")
            .unwrap()
            .build()
            .unwrap();
        assert_eq!(
            req.url().as_str(),
            "https://gateway.example.org/v1/eavs/catalog"
        );
        assert!(!req.headers().contains_key("X-Eavs-Token"));
        assert!(
            endpoint
                .build(&client, Method::GET, "//other.example.org/")
                .is_err()
        );
        let local = Endpoint::Local {
            port: 3033,
            token: "test-listener".into(),
        };
        let req = local
            .request(&client, "test", "systemone")
            .unwrap()
            .build()
            .unwrap();
        assert_eq!(
            req.url().as_str(),
            "http://127.0.0.1:3033/test/v1/systemone"
        );
        assert!(req.headers().contains_key("X-Eavs-Token"));
    }
}
