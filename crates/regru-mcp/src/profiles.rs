//! Профили: настройки в `profiles.toml` каталога конфигурации, учётные данные — в
//! системном хранилище под именем профиля (`regru_api::credentials`).

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

use anyhow::{Context, bail};
use mcp_kit::settings::Limits;
use mcp_kit::{ProfileAccess, ProfileConfig};
use serde::{Deserialize, Serialize};

pub const CONFIG_DIR_ENV: &str = "REGRU_MCP_CONFIG_DIR";
pub const PROFILES_FILE: &str = "profiles.toml";
pub const DEFAULT_PROFILE: &str = "default";
pub const PROFILE_ENV: &str = "REGRU_MCP_PROFILE";
const MAX_PROFILE_LEN: usize = 64;

pub fn config_dir() -> anyhow::Result<PathBuf> {
    if let Some(dir) = std::env::var_os(CONFIG_DIR_ENV).filter(|dir| !dir.is_empty()) {
        return Ok(PathBuf::from(dir));
    }
    dirs::config_dir()
        .map(|dir| dir.join("regru-mcp"))
        .context("cannot determine the user configuration directory")
}

pub fn validate_profile_name(name: &str) -> anyhow::Result<()> {
    if name.is_empty() {
        bail!("profile name must not be empty");
    }
    if name.len() > MAX_PROFILE_LEN {
        bail!("profile name is too long (max {MAX_PROFILE_LEN} bytes)");
    }
    if !name
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
        || name.starts_with('-')
    {
        bail!(
            "invalid profile `{name}`: a profile name may contain ASCII letters, digits, `-` and \
             `_` only and must not start with `-`"
        );
    }
    Ok(())
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Profile {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub client: Option<String>,
    pub access: ProfileAccess,
    pub toolsets: Vec<String>,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub dynamic_toolsets: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub timeout: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub max_response_bytes: Option<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub log_level: Option<String>,
}

impl Profile {
    pub fn config(&self) -> ProfileConfig {
        ProfileConfig {
            access: self.access.clone(),
            toolsets: self.toolsets.clone(),
            dynamic_toolsets: self.dynamic_toolsets,
            tools_file: Vec::new(),
            limits: Limits {
                timeout: self.timeout,
                max_response_bytes: self.max_response_bytes,
                log_level: self.log_level.clone(),
            },
        }
    }

    pub fn set_config(&mut self, config: &ProfileConfig) {
        self.access = config.access.clone();
        self.toolsets = config.toolsets.clone();
        self.dynamic_toolsets = config.dynamic_toolsets;
        self.timeout = config.limits.timeout;
        self.max_response_bytes = config.limits.max_response_bytes;
        self.log_level = config.limits.log_level.clone();
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
struct ProfilesDocument {
    profiles: BTreeMap<String, Profile>,
}

#[derive(Debug, Clone)]
pub struct ProfileRepo {
    path: PathBuf,
}

impl ProfileRepo {
    pub fn in_dir(dir: impl AsRef<Path>) -> Self {
        Self {
            path: dir.as_ref().join(PROFILES_FILE),
        }
    }

    pub fn open_default() -> anyhow::Result<Self> {
        Ok(Self::in_dir(config_dir()?))
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    fn load(&self) -> anyhow::Result<ProfilesDocument> {
        let text = match fs::read_to_string(&self.path) {
            Ok(text) => text,
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
                return Ok(ProfilesDocument::default());
            }
            Err(err) => {
                return Err(err).with_context(|| format!("cannot read {}", self.path.display()));
            }
        };
        toml::from_str(&text).with_context(|| format!("cannot parse {}", self.path.display()))
    }

    fn save(&self, document: &ProfilesDocument) -> anyhow::Result<()> {
        if let Some(parent) = self.path.parent() {
            fs::create_dir_all(parent)
                .with_context(|| format!("cannot create {}", parent.display()))?;
        }
        let text = toml::to_string_pretty(document).context("cannot serialize profiles")?;
        let tmp = self.path.with_extension("toml.tmp");
        fs::write(&tmp, text).with_context(|| format!("cannot write {}", tmp.display()))?;
        fs::rename(&tmp, &self.path)
            .with_context(|| format!("cannot write {}", self.path.display()))
    }

    pub fn get(&self, name: &str) -> anyhow::Result<Option<Profile>> {
        Ok(self.load()?.profiles.remove(name))
    }

    pub fn settings(&self, name: &str) -> anyhow::Result<Profile> {
        validate_profile_name(name)?;
        Ok(self.get(name)?.unwrap_or_default())
    }

    pub fn list(&self) -> anyhow::Result<BTreeMap<String, Profile>> {
        Ok(self.load()?.profiles)
    }

    pub fn upsert(&self, name: &str, profile: Profile) -> anyhow::Result<()> {
        validate_profile_name(name)?;
        let mut document = self.load()?;
        document.profiles.insert(name.to_owned(), profile);
        self.save(&document)
    }

    pub fn ensure(&self, name: &str, client: Option<&str>) -> anyhow::Result<bool> {
        validate_profile_name(name)?;
        let mut document = self.load()?;
        let created = !document.profiles.contains_key(name);
        let profile = document.profiles.entry(name.to_owned()).or_default();
        let set_client = client.is_some() && profile.client.is_none();
        if set_client {
            profile.client = client.map(str::to_owned);
        }
        if created || set_client {
            self.save(&document)?;
        }
        Ok(created)
    }

    pub fn remove(&self, name: &str) -> anyhow::Result<bool> {
        validate_profile_name(name)?;
        let mut document = self.load()?;
        let removed = document.profiles.remove(name).is_some();
        if removed {
            self.save(&document)?;
        }
        Ok(removed)
    }
}

#[cfg(test)]
mod tests {
    use mcp_kit::AccessLevel;

    use super::*;

    #[test]
    fn missing_file_means_read_only_default() {
        let dir = tempfile::tempdir().unwrap();
        let repo = ProfileRepo::in_dir(dir.path());
        let settings = repo.settings(DEFAULT_PROFILE).unwrap();
        assert!(settings.access.is_read_only());
        assert!(repo.list().unwrap().is_empty());
    }

    #[test]
    fn profile_name_rules_and_round_trip() {
        assert!(validate_profile_name("default").is_ok());
        assert!(validate_profile_name("../evil").is_err());
        let dir = tempfile::tempdir().unwrap();
        let repo = ProfileRepo::in_dir(dir.path());
        assert!(repo.ensure("work", Some("codex")).unwrap());
        let mut profile = repo.get("work").unwrap().unwrap();
        let cfg = ProfileConfig {
            access: ProfileAccess::new(AccessLevel::Write, Vec::new()),
            toolsets: vec!["cloudvps_billing".into()],
            dynamic_toolsets: true,
            ..ProfileConfig::default()
        };
        profile.set_config(&cfg);
        repo.upsert("work", profile).unwrap();
        let loaded = repo.get("work").unwrap().unwrap();
        assert_eq!(loaded.access.level, AccessLevel::Write);
        assert!(loaded.dynamic_toolsets);
    }
}
