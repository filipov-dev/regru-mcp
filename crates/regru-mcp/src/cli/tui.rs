//! `regru-mcp ui` — TUI профилей на базе `mcp_kit::tui`.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use anyhow::anyhow;
use clap::Args;
use mcp_kit::approval;
use mcp_kit::call::Session;
use mcp_kit::registrations::{self, Registration, ServerIdentity};
use mcp_kit::removed;
use mcp_kit::settings::{ProfileConfig, SettingsSpec, ToolsetChoice};
use mcp_kit::tui::{self, Field, ProfileView, ServiceAdapter};
use regru_api::RegRuError;
use regru_api::credentials::{CredentialStore, KeyringStore};
use regru_mcp_core::available_toolsets;
use rmcp::model::{CallToolResult, JsonObject, Tool};

use crate::cli::serve::{Caller, Endpoints, Setup, check_config, platform_presence};
use crate::clients::claude::{self, CommandRunner, SystemRunner};
use crate::clients::{EXE_STEM, IDENTITY, Scope, ServerSpec, codex};
use crate::profiles::{Profile, ProfileRepo};
use crate::ui::CaptureUi;

const UI_HELP: &str = "\
Interactive profile editor (access, toolsets, limits), client registrations, live account \
status for CloudVPS and REG.API v2, and interactive tool test console.\n\n\
Profiles and credentials are created via `regru-mcp auth login` or `regru-mcp connect`; \
`regru-mcp auth logout --forget` removes a profile.";

#[derive(Debug, Clone, Args)]
#[command(after_help = UI_HELP)]
pub struct UiArgs {}

pub async fn run(_args: UiArgs) -> anyhow::Result<()> {
    let adapter = RegRuAdapter {
        repo: ProfileRepo::open_default()?,
        store: Arc::new(KeyringStore),
        endpoints: Endpoints::default(),
        exe: mcp_kit::exe::registration_path()
            .map_err(|err| anyhow!("cannot determine the path of {EXE_STEM}: {err}"))?,
        codex_home: codex::default_codex_home().ok(),
    };
    tui::run(&adapter).await.map_err(|err| anyhow!(err))
}

pub struct RegRuAdapter {
    pub repo: ProfileRepo,
    pub store: Arc<dyn CredentialStore>,
    pub endpoints: Endpoints,
    pub exe: PathBuf,
    pub codex_home: Option<PathBuf>,
}

impl RegRuAdapter {
    fn settings_of(&self, profile: &str) -> Result<Profile, String> {
        self.repo
            .settings(profile)
            .map_err(|err| format!("{err:#}"))
    }

    fn setup(&self, profile: &str) -> Result<Setup, String> {
        let settings = self.settings_of(profile)?;
        let approvals = approval::platform_store(EXE_STEM);
        Setup::load(
            profile,
            &settings,
            Caller::Console,
            Arc::clone(&self.store),
            approvals.as_deref(),
            &self.endpoints,
            platform_presence(),
        )
        .map_err(|err| format!("{err:#}"))
    }

    async fn session(&self, profile: &str) -> Result<Session, String> {
        let server = self
            .setup(profile)?
            .server()
            .map_err(|err| format!("{err:#}"))?;
        Session::start(server).await.map_err(|err| err.to_string())
    }

    fn profile_fields(&self, name: &str, settings: &Profile) -> Vec<Field> {
        let credentials = match self.store.load(name) {
            Ok(Some(c)) => format!(
                "CloudVPS: {}, REG.API v2: {}",
                if c.has_cloudvps() {
                    "stored"
                } else {
                    "missing"
                },
                if c.has_regru2() { "stored" } else { "missing" },
            ),
            Ok(None) => format!("missing: run `{EXE_STEM} auth login --profile {name}`"),
            Err(err) => format!("cannot read credential store: {err}"),
        };
        vec![
            Field::new("Credentials", credentials),
            Field::new(
                "Connected to",
                settings.client.clone().unwrap_or_else(|| "-".into()),
            ),
            Field::new(
                "REG.API v2 guard",
                "Touch ID / macOS owner confirmation required for all mutations",
            ),
        ]
    }
}

impl ServiceAdapter for RegRuAdapter {
    fn bin(&self) -> &str {
        EXE_STEM
    }

    fn service_name(&self) -> &str {
        "REG.RU"
    }

    fn identity(&self) -> ServerIdentity<'_> {
        IDENTITY
    }

    fn load_profiles(&self) -> Result<Vec<ProfileView>, String> {
        let profiles = self.repo.list().map_err(|err| format!("{err:#}"))?;
        Ok(profiles
            .iter()
            .map(|(name, settings)| ProfileView {
                name: name.clone(),
                config: settings.config(),
                fields: self.profile_fields(name, settings),
            })
            .collect())
    }

    fn settings(&self) -> SettingsSpec {
        SettingsSpec {
            toolsets: available_toolsets()
                .into_iter()
                .map(|toolset| ToolsetChoice {
                    slug: toolset.slug.to_owned(),
                    description: format!("{} ({} tools)", toolset.description, toolset.operations),
                    default: toolset.default,
                })
                .collect(),
            dynamic_toolsets: true,
            grants: Vec::new(),
        }
    }

    fn check_config(&self, config: &ProfileConfig) -> Result<(), String> {
        check_config(config)
            .map(|_| ())
            .map_err(|err| format!("{err:#}"))
    }

    fn save_config(&self, profile: &str, config: &ProfileConfig) -> Result<(), String> {
        let mut settings = self.settings_of(profile)?;
        settings.set_config(config);
        self.repo
            .upsert(profile, settings)
            .map_err(|err| format!("{err:#}"))
    }

    async fn check_account(&self, profile: &str) -> Result<Vec<Field>, String> {
        let setup = self.setup(profile)?;
        let cloud_status = match setup.client.verify_cloudvps().await {
            Ok(_) => "valid".to_owned(),
            Err(RegRuError::NoCredentials { .. }) => "not configured".to_owned(),
            Err(err) => format!("failed: {err}"),
        };
        let regru2_status = match setup.client.verify_regru2().await {
            Ok(_) => "valid".to_owned(),
            Err(RegRuError::NoCredentials { .. }) => "not configured".to_owned(),
            Err(err) => format!("failed: {err}"),
        };
        Ok(vec![
            Field::new("CloudVPS", cloud_status),
            Field::new("REG.API v2", regru2_status),
        ])
    }

    async fn tools(&self, profile: &str) -> Result<Vec<Tool>, String> {
        let session = self.session(profile).await?;
        let tools = session.tools().await.map_err(|err| err.to_string());
        session.close().await;
        tools
    }

    async fn call_tool(
        &self,
        profile: &str,
        tool: &str,
        arguments: JsonObject,
    ) -> Result<CallToolResult, String> {
        let session = self.session(profile).await?;
        let result = session
            .call(tool, arguments)
            .await
            .map_err(|err| err.to_string());
        session.close().await;
        result
    }

    fn reregister(&self, registration: &Registration) -> Result<String, String> {
        reregister(
            registration,
            &self.exe,
            self.codex_home.as_deref(),
            std::env::current_dir().ok().as_deref(),
            &mut SystemRunner,
        )
    }
}

fn reregister(
    registration: &Registration,
    exe: &Path,
    codex_home: Option<&Path>,
    cwd: Option<&Path>,
    runner: &mut dyn CommandRunner,
) -> Result<String, String> {
    let name = &registration.name;
    if !registration.is_stdio_serve() {
        return Err(format!(
            "`{name}` does not run `{EXE_STEM} serve` over stdio; change it by hand"
        ));
    }
    let spec = ServerSpec::new(name, exe, &registration.serve.profile)
        .map_err(|err| format!("{err:#}"))?;
    let removed = if registration.serve.removed.is_empty() {
        String::new()
    } else {
        format!(
            ". Removed options: {}",
            removed::describe(&registration.serve.removed)
        )
    };
    let by_hand = |reason: &str| {
        format!(
            "`{name}` {reason}; change its command there by hand to `{}`{removed}",
            spec.display()
        )
    };

    let mut ui = CaptureUi::default();
    let done = match registration.client {
        registrations::Client::ClaudeCode => {
            let scope = match &registration.scope {
                registrations::Scope::User => Scope::User,
                registrations::Scope::Project(dir) if Some(dir.as_path()) == cwd => Scope::Project,
                other => return Err(by_hand(&format!("is registered for {other}"))),
            };
            if !registration.env_names.is_empty() {
                return Err(by_hand(&format!(
                    "has environment variables ({}) that a new registration would lose",
                    registration.env_names.join(", ")
                )));
            }
            claude::register(runner, &mut ui, scope, &spec, true)
        }
        registrations::Client::Codex => {
            let home = codex_home.ok_or("cannot determine $CODEX_HOME")?;
            codex::register(&mut ui, home, &spec, true)
        }
    }
    .map_err(|err| format!("{err:#}"))?;
    if !done {
        return Err(ui
            .lines
            .last()
            .cloned()
            .unwrap_or_else(|| "not changed".into()));
    }
    Ok(format!(
        "{} now runs `{}` as `{name}`; restart the client to pick it up{removed}",
        registration.client.display_name(),
        spec.display(),
    ))
}

#[cfg(test)]
mod tests {
    use regru_api::credentials::{InMemoryStore, RegRu2Credentials, RegRuCredentials};
    use serde_json::json;
    use wiremock::matchers::{method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    use super::*;
    use crate::clients::TEST_EXE;

    #[tokio::test]
    async fn adapter_loads_profiles_and_checks_both_contours() {
        let dir = tempfile::tempdir().unwrap();
        let repo = ProfileRepo::in_dir(dir.path().join("cfg"));
        repo.ensure("work", Some("codex")).unwrap();

        let mock = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/v1/balance_data"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({"balance": 10})))
            .mount(&mock)
            .await;
        Mock::given(method("POST"))
            .and(path("/api/regru2/user/get_balance"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({"result": "success"})))
            .mount(&mock)
            .await;

        let store = InMemoryStore::new();
        store
            .save(
                "work",
                &RegRuCredentials::new(Some("tok".into()), Some(RegRu2Credentials::new("u", "p"))),
            )
            .unwrap();

        let adapter = RegRuAdapter {
            repo,
            store: Arc::new(store),
            endpoints: Endpoints {
                cloudvps: mock.uri(),
                regru2: format!("{}/api/regru2", mock.uri()),
            },
            exe: PathBuf::from(TEST_EXE),
            codex_home: Some(dir.path().join("codex")),
        };

        let profiles = adapter.load_profiles().unwrap();
        assert_eq!(profiles.len(), 1);
        let fields = adapter.check_account("work").await.unwrap();
        assert_eq!(fields[0].value, "valid");
        assert_eq!(fields[1].value, "valid");
        let tools = adapter.tools("work").await.unwrap();
        assert!(!tools.is_empty());
    }
}
