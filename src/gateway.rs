//! EAVS is the only handoff to a planner. Keep both listener and virtual
//! credentials in private user configuration, outside the working directory.
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use std::time::{Duration, Instant};

use reqwest::{Url, blocking::Client, redirect::Policy};
use serde::Deserialize;

use crate::fast::{self, Choice};
use crate::planner::{self, Step};
use crate::preferences::{self, Preferences};

#[derive(Deserialize)]
struct Listener {
    server: Server,
}

#[derive(Deserialize)]
struct Server {
    port: u16,
    auth_token: Option<String>,
}

pub(crate) struct Gateway {
    route: Preferences,
    endpoint: Endpoint,
    client: Client,
}

enum Endpoint {
    Local { port: u16, token: String },
    Remote(Url),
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

fn provider_id(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= 120
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
}

pub(crate) fn validate_connection(p: &Preferences) -> Result<(), &'static str> {
    if !p.base_url.is_empty() {
        remote(&p.base_url)?;
    }
    if p.key.is_empty() || p.key.len() > 2048 || !p.key.bytes().all(|b| b.is_ascii_graphic()) {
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
    if (!p.decision_provider.is_empty() || !p.decision_model.is_empty())
        && (!provider_id(&p.decision_provider) || !model(&p.decision_model))
    {
        return Err("Fill in both decision fields or leave both empty.");
    }
    Ok(())
}

impl Endpoint {
    fn resolve(root: &Path, gateway: &str) -> Result<Self, &'static str> {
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
    ) -> Result<reqwest::blocking::RequestBuilder, &'static str> {
        if !provider_id(provider) {
            return Err(CONFIG);
        }
        let suffix = format!("{provider}/v1/{path}");
        self.build(client, reqwest::Method::POST, &suffix)
    }

    fn build(
        &self,
        client: &Client,
        method: reqwest::Method,
        suffix: &str,
    ) -> Result<reqwest::blocking::RequestBuilder, &'static str> {
        match self {
            Self::Remote(url) => {
                let target = url.join(suffix).map_err(|_| URL_ERROR)?;
                if target.origin() != url.origin() {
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

const CONFIG: &str = "Check your hyprdrv EAVS route and credentials.";
const UNAVAILABLE: &str = "No reply from EAVS. Check the proxy and model.";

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
        let endpoint = Endpoint::resolve(root, &route.base_url)?;
        let client = Self::client()?;
        Ok(Self {
            route,
            endpoint,
            client,
        })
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
        let endpoint = Endpoint::resolve(root, &p.base_url)?;
        let request = endpoint
            .build(&Self::client()?, reqwest::Method::GET, "v1/eavs/catalog")?
            .bearer_auth(&p.key)
            .timeout(Duration::from_secs(10));
        crate::catalog::parse(&Self::send(request, 4 * 1024 * 1024)?)
    }

    pub fn model(&self) -> &str {
        &self.route.model
    }

    pub fn plan(
        &self,
        goal: &str,
        observations: &[String],
        image: Option<&str>,
    ) -> Result<Step, &'static str> {
        let local_time = chrono::Local::now().to_rfc3339_opts(chrono::SecondsFormat::Secs, false);
        let body = planner::request(self.model(), goal, &local_time, observations, image)?;
        let reply = self.post(&self.route.provider, "chat/completions", &body)?;
        planner::parse(&reply)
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
        let request = self
            .endpoint
            .request(&self.client, provider, path)?
            .bearer_auth(&self.route.key)
            .json(body);
        Self::send(request, 262144)
    }

    fn send(
        request: reqwest::blocking::RequestBuilder,
        limit: u64,
    ) -> Result<serde_json::Value, &'static str> {
        let response = request.send().map_err(|_| UNAVAILABLE)?;
        match response.status().as_u16() {
            200 => {}
            401 | 403 => return Err("EAVS denied this route. Check the hyprdrv key."),
            404 => return Err(missing_route(response)),
            300..=399 => return Err("EAVS redirected the request. Enter the final HTTPS URL."),
            429 => return Err("EAVS rate limit reached."),
            _ => return Err(UNAVAILABLE),
        }
        let mut bytes = Vec::new();
        response
            .take(limit + 1)
            .read_to_end(&mut bytes)
            .map_err(|_| UNAVAILABLE)?;
        if bytes.len() as u64 > limit {
            return Err("EAVS reply too large.");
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
        if !cancelled() {
            let start = Instant::now();
            let result = self.plan(QUESTION, &[], None).map(|p| match p {
                Step::Act(a) => a.id,
                Step::Observe { .. } => "observe",
                Step::Launch(_) => "launch",
                Step::Input(_) => "input",
                Step::Wait => "wait",
                Step::Answer(_) => "answer",
                Step::Ask(_) => "ask",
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
    let api = Gateway::load()?.ok_or("Configure EAVS in hyprdrv Settings first.")?;
    let probes = api.probe(|| false);
    for p in &probes {
        let model = if p.name == "Decision" {
            &api.route.decision_model
        } else {
            &api.route.model
        };
        println!("{}  {} ms  {}", model, p.ms, p.result.unwrap_or_else(|e| e));
    }
    if probes.iter().any(|p| p.result.is_err()) {
        match Gateway::fetch_models(&config()?, &api.route) {
            Ok(catalog) => {
                println!(
                    "Scoped catalog lists {} planners and {} decision models.",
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
            "https://gateway.example.org/",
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
            .build(&client, reqwest::Method::GET, "v1/eavs/catalog")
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
                .build(&client, reqwest::Method::GET, "//other.example.org/")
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
