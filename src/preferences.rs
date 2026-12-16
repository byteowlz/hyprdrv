//! User-owned hyprdrv routes only. Never read or copy EAVS server credentials.
use std::fs::{self, DirBuilder, File, OpenOptions};
use std::io::{ErrorKind, Read, Write};
use std::os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use toml::{Table, Value};

type Result<T> = std::result::Result<T, &'static str>;
const INVALID: &str = "Check the format of hyprdrv/eavs.toml.";
const ACCESS: &str = "Cannot safely access hyprdrv/eavs.toml.";
const CONFLICT: &str = "Settings changed. Reopen settings before saving.";
const WRITE: &str = "Could not save hyprdrv/eavs.toml.";
const LIMIT: u64 = 256 * 1024;

#[derive(Default, Clone, PartialEq, Eq)]
pub(crate) struct Preferences {
    pub base_url: String,
    pub provider: String,
    pub model: String,
    pub key: String,
    pub decision_provider: String,
    pub decision_model: String,
}

fn field(table: &Table, name: &str) -> Result<String> {
    let value = table.get(name).and_then(Value::as_str).ok_or(INVALID)?;
    if value.trim().is_empty() || value.chars().any(char::is_control) {
        return Err(INVALID);
    }
    Ok(value.to_owned())
}

fn decode(table: &Table) -> Result<Preferences> {
    let mut prefs = Preferences {
        provider: field(table, "provider")?,
        model: field(table, "model")?,
        key: field(table, "key")?,
        ..Default::default()
    };
    if table.contains_key("base_url") {
        prefs.base_url = field(table, "base_url")?;
    }
    if let Some(value) = table.get("decision") {
        let d = value.as_table().ok_or(INVALID)?;
        if d.contains_key("provider") || d.contains_key("model") {
            prefs.decision_provider = field(d, "provider")?;
            prefs.decision_model = field(d, "model")?;
        }
    }
    Ok(prefs)
}

fn encode(mut table: Table, new: &Preferences) -> Result<String> {
    for (name, value) in [
        ("provider", &new.provider),
        ("model", &new.model),
        ("key", &new.key),
    ] {
        table.insert(name.into(), Value::String(value.clone()));
    }
    if new.base_url.is_empty() {
        table.remove("base_url");
    } else {
        table.insert("base_url".into(), Value::String(new.base_url.clone()));
    }
    if new.decision_provider.is_empty() && new.decision_model.is_empty() {
        if let Some(Value::Table(d)) = table.get_mut("decision") {
            d.remove("provider");
            d.remove("model");
            if d.is_empty() {
                table.remove("decision");
            }
        }
    } else {
        let d = table
            .entry("decision")
            .or_insert_with(|| Value::Table(Table::new()))
            .as_table_mut()
            .ok_or(INVALID)?;
        d.insert(
            "provider".into(),
            Value::String(new.decision_provider.clone()),
        );
        d.insert("model".into(), Value::String(new.decision_model.clone()));
    }
    if decode(&table)? != *new {
        return Err(INVALID);
    }
    let text = toml::to_string(&table).map_err(|_| INVALID)?;
    if text.len() as u64 > LIMIT {
        return Err(INVALID);
    }
    Ok(text)
}

fn directory(root: &Path) -> Result<PathBuf> {
    if !root.is_absolute() {
        return Err(ACCESS);
    }
    let dir = root.join("hyprdrv");
    match dir.symlink_metadata() {
        Ok(meta) if meta.is_dir() && meta.mode() & 0o022 == 0 => Ok(dir),
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(dir),
        _ => Err(ACCESS),
    }
}

fn read(path: &Path) -> Result<Option<String>> {
    let metadata = match path.symlink_metadata() {
        Err(err) if err.kind() == ErrorKind::NotFound => return Ok(None),
        Ok(m) if m.is_file() && m.nlink() == 1 => m,
        _ => return Err(ACCESS),
    };
    let file = File::open(path).map_err(|_| ACCESS)?;
    let opened = file.metadata().map_err(|_| ACCESS)?;
    if (opened.dev(), opened.ino()) != (metadata.dev(), metadata.ino()) {
        return Err(CONFLICT);
    }
    let mut text = String::new();
    file.take(LIMIT + 1)
        .read_to_string(&mut text)
        .map_err(|_| ACCESS)?;
    if text.len() as u64 > LIMIT {
        return Err(INVALID);
    }
    Ok(Some(text))
}

fn parse(text: &str) -> Result<Table> {
    toml::from_str(text).map_err(|_| INVALID)
}

pub(crate) fn load(root: &Path) -> Result<Option<Preferences>> {
    read(&directory(root)?.join("eavs.toml"))?
        .map(|s| decode(&parse(&s)?))
        .transpose()
}

pub(crate) fn save(root: &Path, original: Option<&Preferences>, new: &Preferences) -> Result<()> {
    let dir = directory(root)?;
    DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(&dir)
        .map_err(|_| WRITE)?;
    let path = dir.join("eavs.toml");
    let snapshot = read(&path)?;
    let table = snapshot.as_deref().map(parse).transpose()?;
    if table.as_ref().map(decode).transpose()?.as_ref() != original {
        return Err(CONFLICT);
    }
    // Merge into the most recent table to retain edits to unrelated values.
    let text = encode(table.unwrap_or_default(), new)?;
    static NEXT: AtomicU64 = AtomicU64::new(1);
    let temp = dir.join(format!(
        ".eavs-{}-{}.tmp",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    ));
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&temp)
        .map_err(|_| WRITE)?;
    let result = (|| {
        file.set_permissions(fs::Permissions::from_mode(0o600))
            .map_err(|_| WRITE)?;
        file.write_all(text.as_bytes()).map_err(|_| WRITE)?;
        file.sync_all().map_err(|_| WRITE)?;
        if read(&path)? != snapshot {
            return Err(CONFLICT);
        }
        if snapshot.is_none() {
            // Publish only if the destination still does not exist.
            fs::hard_link(&temp, &path).map_err(|e| {
                if e.kind() == ErrorKind::AlreadyExists {
                    CONFLICT
                } else {
                    WRITE
                }
            })?;
        } else {
            fs::rename(&temp, &path).map_err(|_| WRITE)?;
        }
        Ok(())
    })();
    if result.is_err() || snapshot.is_none() {
        let _ = fs::remove_file(temp);
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Scratch(PathBuf);

    impl Scratch {
        fn new() -> Self {
            static NEXT: AtomicU64 = AtomicU64::new(1);
            let dir = std::env::temp_dir().join(format!(
                "hyprdrv-pref-test-{}-{}",
                std::process::id(),
                NEXT.fetch_add(1, Ordering::Relaxed)
            ));
            DirBuilder::new().mode(0o700).create(&dir).unwrap();
            Self(dir)
        }
        fn path(&self) -> PathBuf {
            self.0.join("hyprdrv/eavs.toml")
        }
    }

    impl Drop for Scratch {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn route() -> Preferences {
        Preferences {
            provider: "local".into(),
            model: "planner".into(),
            key: "dummy test value".into(),
            ..Default::default()
        }
    }

    #[test]
    fn private_creation_and_optional_routes_round_trip() {
        let dir = Scratch::new();
        assert!(load(&dir.0).unwrap().is_none());
        let local = route();
        save(&dir.0, None, &local).unwrap();
        assert!(load(&dir.0).unwrap().as_ref() == Some(&local));
        assert_eq!(dir.path().metadata().unwrap().mode() & 0o777, 0o600);
        let remote = Preferences {
            base_url: "https://gateway.invalid".into(),
            decision_provider: "decider".into(),
            decision_model: "fast".into(),
            ..local.clone()
        };
        save(&dir.0, Some(&local), &remote).unwrap();
        assert!(load(&dir.0).unwrap().as_ref() == Some(&remote));
        assert_eq!(dir.path().metadata().unwrap().mode() & 0o777, 0o600);
        save(&dir.0, Some(&remote), &local).unwrap();
        assert!(load(&dir.0).unwrap().as_ref() == Some(&local));
        assert_eq!(
            fs::read_dir(dir.path().parent().unwrap()).unwrap().count(),
            1
        );
    }

    #[test]
    fn unrelated_data_survives_and_stale_changes_are_refused() {
        let dir = Scratch::new();
        let original = route();
        save(&dir.0, None, &original).unwrap();
        let text = format!(
            "other = 17\n{}\n[decision]\nextra = true\n",
            fs::read_to_string(dir.path()).unwrap()
        );
        fs::write(dir.path(), text).unwrap();
        let mut edited = original.clone();
        edited.model = "other".into();
        save(&dir.0, Some(&original), &edited).unwrap();
        assert_eq!(save(&dir.0, Some(&original), &original), Err(CONFLICT));
        assert_eq!(save(&dir.0, None, &original), Err(CONFLICT));
        let table = parse(&fs::read_to_string(dir.path()).unwrap()).unwrap();
        assert_eq!(table["other"].as_integer(), Some(17));
        assert_eq!(table["decision"]["extra"].as_bool(), Some(true));
        assert!(load(&dir.0).unwrap().as_ref() == Some(&edited));
    }

    #[test]
    fn invalid_toml_and_incomplete_decisions_cannot_be_overwritten() {
        let dir = Scratch::new();
        let original = route();
        save(&dir.0, None, &original).unwrap();
        let valid = fs::read_to_string(dir.path()).unwrap();
        for bad in [
            "[".into(),
            "provider = 1".into(),
            format!("{valid}\n[decision]\nmodel = 'only'"),
        ] {
            fs::write(dir.path(), &bad).unwrap();
            assert!(load(&dir.0).is_err());
            assert!(save(&dir.0, Some(&original), &original).is_err());
            assert_eq!(fs::read_to_string(dir.path()).unwrap(), bad);
        }
    }

    #[test]
    fn linked_files_are_not_followed() {
        let dir = Scratch::new();
        let external = dir.0.join("outside");
        fs::create_dir(dir.path().parent().unwrap()).unwrap();
        fs::write(&external, "untouched").unwrap();
        std::os::unix::fs::symlink(&external, dir.path()).unwrap();
        assert!(load(&dir.0).is_err());
        assert!(save(&dir.0, None, &route()).is_err());
        assert_eq!(fs::read_to_string(external).unwrap(), "untouched");
    }
}
