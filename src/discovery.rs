//! Passive EAVS hints only. Choosing a destination and fetching its scoped
//! catalog are separate actions. Never follow credential references here.
use std::collections::BTreeSet;
use std::fs;
use std::io::{ErrorKind, Read};
use std::path::{Path, PathBuf};

use reqwest::Url;
use serde::Deserialize;

use crate::gateway::same_destination;

const MAX_BYTES: u64 = 4 * 1024 * 1024;
const MAX_CONNECTIONS: usize = 32;

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct Candidate {
    pub name: String,
    /// An empty origin selects hyprdrv's existing loopback connector.
    pub url: String,
}

// The device registry is distinct from the versioned status/inventory output.
// Parse references only to validate the enrollment format, never resolve them.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Registry {
    connections: Vec<Connection>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Connection {
    name: String,
    url: String,
    key_env: String,
    listener_key_env: Option<String>,
    #[serde(rename = "allow_loopback_http")]
    _allow_loopback_http: bool,
}

fn valid_reference(s: &str) -> bool {
    (1..=128).contains(&s.len())
        && s.bytes()
            .enumerate()
            .all(|(i, b)| b == b'_' || b.is_ascii_alphabetic() || (i > 0 && b.is_ascii_digit()))
}

fn enrolled(path: &Path) -> Option<Vec<Connection>> {
    let meta = fs::symlink_metadata(path).ok()?;
    if !meta.is_file() || meta.len() > MAX_BYTES {
        return None;
    }
    let mut bytes = vec![];
    fs::File::open(path)
        .ok()?
        .take(MAX_BYTES + 1)
        .read_to_end(&mut bytes)
        .ok()?;
    if bytes.len() as u64 > MAX_BYTES {
        return None;
    }
    let Registry { connections } = serde_json::from_slice(&bytes).ok()?;
    if connections.len() > MAX_CONNECTIONS {
        return None;
    }
    let mut names = BTreeSet::new();
    for connection in &connections {
        let name = &connection.name;
        if !(1..=128).contains(&name.len())
            || matches!(name.as_str(), "." | "..")
            || !name
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.'))
            || !names.insert(name)
            || !valid_reference(&connection.key_env)
            || connection
                .listener_key_env
                .as_deref()
                .is_some_and(|s| !valid_reference(s))
        {
            return None;
        }
    }
    Some(connections)
}

fn add_https(out: &mut Vec<Candidate>, name: String, raw: &str) {
    if !raw.starts_with("https://") || raw.len() > 2048 {
        return;
    }
    let Ok(parsed) = Url::parse(raw) else { return };
    let url = parsed.origin().ascii_serialization();
    if same_destination(raw, &url) && !out.iter().any(|entry| entry.url == url) {
        out.push(Candidate { name, url });
    }
}

fn candidates(root: &Path, state: Option<&Path>, hint: Option<&str>) -> Vec<Candidate> {
    let mut out = Vec::new();
    // Metadata only: this file may also hold a listener or provider credential.
    if fs::symlink_metadata(root.join("eavs/config.toml"))
        .is_ok_and(|m| m.is_file() && (1..=MAX_BYTES).contains(&m.len()))
    {
        out.push(Candidate {
            name: "Local EAVS".into(),
            url: String::new(),
        });
    }
    if let Some(url) = hint {
        add_https(&mut out, "EAVS_URL".into(), url);
    }
    // Like eavs device, prefer the machine-local state file. Never migrate
    // files or resurrect a legacy enrollment when the new one is invalid.
    let registry = state
        .map(|dir| dir.join("eavs/device.json"))
        .filter(
            |path| !matches!(fs::symlink_metadata(path), Err(e) if e.kind()==ErrorKind::NotFound),
        )
        .unwrap_or_else(|| root.join("eavs/device.json"));
    for entry in enrolled(&registry).unwrap_or_default() {
        // hyprdrv uses only a virtual key for HTTPS inference ingress.
        if entry.listener_key_env.is_none() {
            add_https(&mut out, entry.name, &entry.url);
        }
    }
    out
}

pub(crate) fn detect(root: &Path) -> Vec<Candidate> {
    let state = std::env::var_os("XDG_STATE_HOME")
        .map(PathBuf::from)
        .filter(|dir| dir.is_absolute())
        .or_else(|| std::env::home_dir().map(|dir| dir.join(".local/state")));
    candidates(
        root,
        state.as_deref(),
        std::env::var("EAVS_URL").ok().as_deref(),
    )
}

#[cfg(test)]
mod tests {
    use std::os::unix::fs::{DirBuilderExt, symlink};
    use std::sync::atomic::{AtomicU64, Ordering};

    use serde_json::json;

    use super::*;

    struct Scratch(PathBuf);
    impl Scratch {
        fn new() -> Self {
            static NEXT: AtomicU64 = AtomicU64::new(1);
            let dir = std::env::temp_dir().join(format!(
                "hyprdrv-discovery-test-{}-{}",
                std::process::id(),
                NEXT.fetch_add(1, Ordering::Relaxed)
            ));
            fs::DirBuilder::new().mode(0o700).create(&dir).unwrap();
            fs::create_dir(dir.join("eavs")).unwrap();
            Self(dir)
        }

        fn registry(&self) -> PathBuf {
            self.0.join("eavs/device.json")
        }
    }

    impl Drop for Scratch {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn connection(name: &str, url: &str) -> serde_json::Value {
        json!({"name":name, "url":url, "key_env":"UNUSED_REFERENCE", "allow_loopback_http":false})
    }

    #[test]
    fn local_hint_env_and_enrollments_are_unique_without_importing_keys() {
        let config = Scratch::new();
        let state = Scratch::new();
        fs::write(config.0.join("eavs/config.toml"), "[server]\nport=3033").unwrap();
        let mut operator = connection("admin", "https://admin.example");
        operator["listener_key_env"] = json!("LISTENER");
        let body = json!({"connections":[
            connection("duplicate", "https://gateway.example"),
            connection("studio", "https://studio.example:4443/"),
            connection("loopback", "http://127.0.0.1:3033"),
            operator,
        ]});
        fs::write(state.registry(), body.to_string()).unwrap();
        let result = candidates(
            &config.0,
            Some(&state.0),
            Some("https://GATEWAY.example:443/"),
        );
        assert_eq!(
            result,
            [
                Candidate {
                    name: "Local EAVS".into(),
                    url: String::new()
                },
                Candidate {
                    name: "EAVS_URL".into(),
                    url: "https://gateway.example".into()
                },
                Candidate {
                    name: "studio".into(),
                    url: "https://studio.example:4443".into()
                },
            ]
        );
    }

    #[test]
    fn malformed_env_origins_are_not_candidates() {
        let config = Scratch::new();
        for url in [
            "",
            "http://host",
            "https://host:0",
            "https://user:pass@host",
            "https://host/v1",
            "https://host/.",
            "https://host?key=value",
            "https://host#fragment",
            "https://ho\nst",
            "https://host//",
            "https:///host",
            "https://host\\bad",
        ] {
            assert!(candidates(&config.0, None, Some(url)).is_empty());
        }
    }

    #[test]
    fn state_takes_precedence_without_migrating_or_falling_back_on_errors() {
        let config = Scratch::new();
        let state = Scratch::new();
        let entry = connection("old", "https://old.example");
        let legacy = json!({"connections":[entry]}).to_string();
        fs::write(config.registry(), &legacy).unwrap();
        let read = || candidates(&config.0, Some(&state.0), None);
        assert_eq!(read()[0].name, "old");
        assert!(!state.registry().exists());
        let too_many = (0..=MAX_CONNECTIONS)
            .map(|i| connection(&i.to_string(), "https://host"))
            .collect::<Vec<_>>();
        for body in [
            "{".into(),
            json!({"connections":[entry,entry]}).to_string(),
            json!({"connections":too_many}).to_string(),
            format!("{legacy}{}", " ".repeat(MAX_BYTES as usize)),
        ] {
            fs::write(state.registry(), body).unwrap();
            assert!(read().is_empty());
        }
        fs::remove_file(state.registry()).unwrap();
        symlink(config.registry(), state.registry()).unwrap();
        symlink(config.registry(), config.0.join("eavs/config.toml")).unwrap();
        assert!(read().is_empty());
        assert_eq!(fs::read_to_string(config.registry()).unwrap(), legacy);
    }
}
