//! `regru-mcp serve` — запуск MCP-сервера через stdio.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use anyhow::{Context, anyhow, bail};
use clap::Args;
use mcp_kit::ProfileConfig;
use mcp_kit::approval::{self, ApprovalState, ApprovalStore};
use regru_api::RegRuClient;
use regru_api::credentials::{CredentialStore, KeyringStore};
use regru_api::spec::{AccessLevel, Api, base_url};
use regru_mcp_core::{
    FilePolicy, JqRunner, Presence, RegRuServer, ServerOptions, ToolRegistry, normalize_toolsets,
};
use rmcp::ServiceExt;
use rmcp::transport::stdio;
use tracing_subscriber::EnvFilter;

use crate::cli::jq_worker;
use crate::clients::EXE_STEM;
use crate::profiles::{DEFAULT_PROFILE, PROFILE_ENV, Profile, ProfileRepo};

mod credentials_file;
mod http_server;

pub const LOG_ENV: &str = "REGRU_MCP_LOG";
pub const DEFAULT_LOG_LEVEL: &str = "warn";

#[derive(Debug, Args)]
#[command(after_help = "\
The server reads CloudVPS and/or REG.API v2 credentials from the system credential store \
(`regru-mcp auth login` or `regru-mcp connect`) and settings from profiles.toml (`regru-mcp ui`).\n\n\
On macOS, any write or destructive operation on api.reg.ru/api/regru2 always prompts for Touch ID \
or the macOS user password outside the agent before sending the HTTP request. On platforms \
without device owner confirmation, REG.API v2 mutations are blocked (fail-closed).\n\n\
HTTP mode (--http-config <FILE>): serves stateless Streamable HTTP at POST /mcp and GET /health \
(default listen 127.0.0.1:8769) using Bearer SHA-256 client tokens (`[[tokens]]`) and credentials \
from `profile` or a container secret `credentials_file` (mode 0600/0400). Interactive owner \
confirmation is unavailable in HTTP mode, so all api.reg.ru/api/regru2 mutations remain \
fail-closed blocked.")]
pub struct ServeArgs {
    /// Profile with the credentials and settings of the server [default: default].
    #[arg(long, env = PROFILE_ENV)]
    pub profile: Option<String>,
    /// Serve MCP over stateless Streamable HTTP instead of stdio using this TOML config file.
    #[arg(long, value_name = "FILE")]
    pub http_config: Option<PathBuf>,
}

pub async fn run(args: ServeArgs) -> anyhow::Result<()> {
    if let Some(path) = &args.http_config {
        if args.profile.is_some() {
            bail!(
                "--http-config cannot be used with --profile or {PROFILE_ENV}: name the \
                 profile in the HTTP config file (`profile = \"<name>\"`)"
            );
        }
        return http_server::run_from_file(path).await;
    }
    let profile = args.profile.as_deref().unwrap_or(DEFAULT_PROFILE);
    let setup = Setup::start(profile, Caller::Agent)?;
    tracing::info!(
        profile,
        access = ?setup.options.max_access,
        toolsets = ?setup.options.toolsets,
        dynamic_toolsets = setup.options.dynamic_toolsets,
        roots = %setup.files.describe_roots(),
        "запуск MCP-сервера REG.RU"
    );
    let running = setup
        .server()?
        .serve(stdio())
        .await
        .context("MCP initialization over stdio failed")?;
    running.waiting().await.context("MCP server task failed")?;
    Ok(())
}

fn log_filter(level: Option<&str>) -> anyhow::Result<EnvFilter> {
    match level {
        Some(level) => {
            EnvFilter::try_new(level).map_err(|err| anyhow!("invalid `log_level` `{level}`: {err}"))
        }
        None => Ok(EnvFilter::try_from_env(LOG_ENV)
            .or_else(|_| EnvFilter::try_from_default_env())
            .unwrap_or_else(|_| EnvFilter::new(DEFAULT_LOG_LEVEL))),
    }
}

pub fn init_logging(level: Option<&str>) -> anyhow::Result<()> {
    let _ = tracing_subscriber::fmt()
        .with_writer(std::io::stderr)
        .with_env_filter(log_filter(level)?)
        .try_init();
    Ok(())
}

fn selected_toolsets(toolsets: &[String]) -> anyhow::Result<Option<Vec<String>>> {
    let toolsets = normalize_toolsets(toolsets).map_err(|err| anyhow!(err))?;
    Ok((!toolsets.is_empty()).then_some(toolsets))
}

fn server_options(config: &ProfileConfig) -> anyhow::Result<ServerOptions> {
    config.validate().map_err(|err| anyhow!(err))?;
    if !config.tools_file.is_empty() {
        return Err(anyhow!(
            "custom tools files are not supported by {EXE_STEM}; remove them from the profile"
        ));
    }
    log_filter(config.limits.log_level.as_deref())?;
    Ok(ServerOptions {
        max_access: api_level(config.access.level),
        toolsets: selected_toolsets(&config.toolsets)?,
        dynamic_toolsets: config.dynamic_toolsets,
        ..ServerOptions::default()
    })
}

pub fn check_config(config: &ProfileConfig) -> anyhow::Result<ServerOptions> {
    let access = config.access.canonicalized()?;
    FilePolicy::new(&access.allow_path).map_err(|err| anyhow!(err))?;
    let options = server_options(config)?;
    ToolRegistry::new(&options).map_err(|err| anyhow!(err))?;
    Ok(options)
}

#[derive(Debug, Clone)]
pub struct Endpoints {
    pub cloudvps: String,
    pub regru2: String,
}

impl Default for Endpoints {
    fn default() -> Self {
        Self {
            cloudvps: base_url(Api::CloudVps).to_owned(),
            regru2: base_url(Api::RegRu2).to_owned(),
        }
    }
}

pub fn regru_client(
    endpoints: &Endpoints,
    store: Arc<dyn CredentialStore>,
    profile: &str,
    config: &ProfileConfig,
) -> anyhow::Result<RegRuClient> {
    let client = RegRuClient::new(
        endpoints
            .cloudvps
            .parse()
            .context("invalid CloudVPS API address")?,
        endpoints
            .regru2
            .parse()
            .context("invalid REG.API v2 address")?,
        store,
        profile.to_owned(),
        config.limits.response_bytes(),
    )
    .map_err(|err| anyhow!("cannot create the REG.RU client: {err}"))?;
    Ok(client.with_timeout(Some(Duration::from_secs(config.limits.timeout_secs()))))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Caller {
    Agent,
    Console,
}

/// Платформенный механизм подтверждения владельца вне агента.
///
/// На macOS — Touch ID / Apple Watch / пароль через `mcp_kit::approval::LocalAuthPresence`.
/// На остальных платформах — *fail-closed* (`UnavailablePresence`).
pub fn platform_presence() -> Arc<dyn Presence> {
    #[cfg(target_os = "macos")]
    {
        Arc::new(MacPresence)
    }
    #[cfg(not(target_os = "macos"))]
    {
        Arc::new(regru_mcp_core::UnavailablePresence)
    }
}

#[cfg(target_os = "macos")]
struct MacPresence;

#[cfg(target_os = "macos")]
impl Presence for MacPresence {
    fn confirm(&self, reason: &str) -> Result<(), regru_mcp_core::PresenceError> {
        use mcp_kit::approval::{ApprovalError, LocalAuthPresence, Presence as KitPresence};
        LocalAuthPresence.confirm(reason).map_err(|err| match err {
            ApprovalError::Denied(msg) => regru_mcp_core::PresenceError::Denied(msg),
            other => regru_mcp_core::PresenceError::Unavailable(other.to_string()),
        })
    }
}

pub struct Setup {
    pub options: ServerOptions,
    pub files: FilePolicy,
    pub client: RegRuClient,
    pub presence: Arc<dyn Presence>,
    pub warnings: Vec<String>,
}

impl Setup {
    pub fn start(profile: &str, caller: Caller) -> anyhow::Result<Self> {
        let repo = ProfileRepo::open_default()?;
        let settings = repo.settings(profile)?;
        init_logging(settings.log_level.as_deref()).with_context(|| settings_error(profile))?;
        let approvals = approval::platform_store(EXE_STEM);
        let setup = Self::load(
            profile,
            &settings,
            caller,
            Arc::new(KeyringStore),
            approvals.as_deref(),
            &Endpoints::default(),
            platform_presence(),
        )?;
        for warning in &setup.warnings {
            eprintln!("{EXE_STEM}: {warning}");
        }
        Ok(setup)
    }

    pub fn load(
        profile: &str,
        settings: &Profile,
        caller: Caller,
        store: Arc<dyn CredentialStore>,
        approvals: Option<&dyn ApprovalStore>,
        endpoints: &Endpoints,
        presence: Arc<dyn Presence>,
    ) -> anyhow::Result<Self> {
        let invalid = || settings_error(profile);
        let mut config = settings.config();
        let verified =
            approval::verify(approvals, profile, &config.access).with_context(invalid)?;
        let warnings = verified.warning(EXE_STEM, profile).into_iter().collect();
        config.access = verified.effective;
        let files = FilePolicy::with_defaults(&config.access.allow_path)
            .map_err(|err| anyhow!(err))
            .with_context(invalid)?;
        let mut options = server_options(&config).with_context(invalid)?;
        if caller == Caller::Console {
            options.toolsets = selected_toolsets(&config.console_toolsets())?;
            options.dynamic_toolsets = false;
        }
        options.profile = Some(profile.to_owned());
        options.jq = jq_runner(std::env::current_exe().ok().as_deref());
        let client = regru_client(endpoints, store, profile, &config)?;
        Ok(Self {
            options,
            files,
            client,
            presence,
            warnings,
        })
    }

    pub fn server(self) -> anyhow::Result<RegRuServer> {
        RegRuServer::new(self.client, self.options, self.files, self.presence)
            .map_err(|err| anyhow!(err))
    }
}

fn settings_error(profile: &str) -> String {
    format!(
        "the server cannot start with the settings of profile `{profile}`; check them in `{EXE_STEM} ui`"
    )
}

pub fn api_level(level: mcp_kit::AccessLevel) -> AccessLevel {
    match level {
        mcp_kit::AccessLevel::Read => AccessLevel::Read,
        mcp_kit::AccessLevel::Write => AccessLevel::Write,
        mcp_kit::AccessLevel::Destructive => AccessLevel::Destructive,
    }
}

pub fn approval_text(state: &ApprovalState) -> String {
    match state {
        ApprovalState::NotRequired => "not used on this platform".to_owned(),
        ApprovalState::ReadOnly => "not needed (read-only)".to_owned(),
        ApprovalState::Approved => "approved on this Mac".to_owned(),
        ApprovalState::Missing => "not approved on this Mac".to_owned(),
        ApprovalState::Exceeds { approved } => {
            format!("only `{}` is approved on this Mac", approved.summary())
        }
        ApprovalState::Unavailable(reason) => format!("cannot read the keychain: {reason}"),
    }
}

fn jq_runner(executable: Option<&Path>) -> JqRunner {
    match executable {
        Some(path) => JqRunner::subprocess(path, [jq_worker::SUBCOMMAND]),
        None => {
            tracing::warn!(
                "не удалось определить путь к бинарнику: фильтры jq выполняются в процессе сервера"
            );
            JqRunner::in_process()
        }
    }
}
