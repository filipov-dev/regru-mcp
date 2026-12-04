//! `regru-mcp auth` — управление учётными данными обоих контуров (CloudVPS и REG.API v2).

use std::sync::Arc;

use anyhow::{Context, anyhow, bail};
use clap::{Subcommand, ValueEnum};
use mcp_kit::ProfileConfig;
use mcp_kit::approval::{self, ApprovalError, ApprovalStore};
use regru_api::credentials::{
    CredentialStore, InMemoryStore, KEYRING_SERVICE, KeyringStore, RegRu2Credentials,
    RegRuCredentials, credentials_account,
};
use regru_mcp_core::{ToolRegistry, access_name};

use crate::cli::serve::{Endpoints, api_level, approval_text, check_config, regru_client};
use crate::clients::EXE_STEM;
use crate::profiles::{DEFAULT_PROFILE, ProfileRepo, validate_profile_name};
use crate::ui::{TerminalUi, Ui};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, ValueEnum)]
pub enum AuthContour {
    #[default]
    Both,
    Cloudvps,
    Regru2,
}

#[derive(Debug, Subcommand)]
pub enum AuthCommand {
    /// Show whether CloudVPS and/or REG.API v2 credentials are stored, and profile settings.
    Status {
        #[arg(long, default_value = DEFAULT_PROFILE)]
        profile: String,
    },
    /// Store CloudVPS token and/or REG.API v2 login/password in the system credential store.
    Login {
        #[arg(long, default_value = DEFAULT_PROFILE)]
        profile: String,
        #[arg(long, value_enum, default_value_t = AuthContour::Both)]
        contour: AuthContour,
        /// Store credentials without verifying them against REG.RU APIs.
        #[arg(long)]
        skip_check: bool,
    },
    /// Remove the stored credentials of the profile from the system credential store.
    Logout {
        #[arg(long, default_value = DEFAULT_PROFILE)]
        profile: String,
        /// Also remove the profile settings and macOS approved access.
        #[arg(long)]
        forget: bool,
    },
}

pub async fn run(command: AuthCommand) -> anyhow::Result<()> {
    let store = KeyringStore;
    let repo = ProfileRepo::open_default()?;
    let approvals = approval::platform_store(EXE_STEM);
    let mut ui = TerminalUi;
    match command {
        AuthCommand::Status { profile } => {
            status(&store, &repo, approvals.as_deref(), &mut ui, &profile)
        }
        AuthCommand::Login {
            profile,
            contour,
            skip_check,
        } => {
            let verifier = RegRuVerifier::default();
            let verifier = (!skip_check).then_some(&verifier);
            login(&store, &repo, verifier, &mut ui, &profile, contour).await
        }
        AuthCommand::Logout { profile, forget } => logout(
            &store,
            &repo,
            approvals.as_deref(),
            &mut ui,
            &profile,
            forget,
        ),
    }
}

pub trait CredentialVerifier {
    fn verify(
        &self,
        credentials: &RegRuCredentials,
    ) -> impl Future<Output = anyhow::Result<String>>;
}

#[derive(Debug, Default)]
pub struct RegRuVerifier {
    pub endpoints: Endpoints,
}

impl CredentialVerifier for RegRuVerifier {
    async fn verify(&self, credentials: &RegRuCredentials) -> anyhow::Result<String> {
        let store = InMemoryStore::new();
        const CHECK_PROFILE: &str = "check";
        store.save(CHECK_PROFILE, credentials)?;
        let client = regru_client(
            &self.endpoints,
            Arc::new(store),
            CHECK_PROFILE,
            &ProfileConfig::default(),
        )?;
        let mut parts = Vec::new();
        if credentials.has_cloudvps() {
            client
                .verify_cloudvps()
                .await
                .map_err(|err| anyhow!("CloudVPS sign-in failed: {err}"))?;
            parts.push("CloudVPS ok");
        }
        if credentials.has_regru2() {
            client
                .verify_regru2()
                .await
                .map_err(|err| anyhow!("REG.API v2 sign-in failed: {err}"))?;
            parts.push("REG.API v2 ok");
        }
        if parts.is_empty() {
            bail!("neither CloudVPS nor REG.API v2 credentials were provided");
        }
        Ok(parts.join(", "))
    }
}

pub fn prompt_credentials(
    ui: &mut dyn Ui,
    profile: &str,
    contour: AuthContour,
    existing: Option<RegRuCredentials>,
) -> anyhow::Result<RegRuCredentials> {
    let mut merged = existing.unwrap_or_default();

    let ask_cloudvps = match contour {
        AuthContour::Cloudvps => true,
        AuthContour::Regru2 => false,
        AuthContour::Both => ui.confirm(
            "Configure CloudVPS Bearer token (api.cloudvps.reg.ru)?",
            true,
        )?,
    };
    if ask_cloudvps {
        ui.say(&format!(
            "Enter the CloudVPS API Bearer token for profile `{profile}` (from CloudVPS Settings)."
        ));
        let token = ui
            .read_password("CloudVPS Bearer token (input is hidden): ")
            .context("failed to read the CloudVPS token")?;
        let token = token.trim().to_owned();
        if token.is_empty() {
            bail!("empty CloudVPS token; nothing was stored");
        }
        merged.set_cloudvps_token(Some(token));
    }

    let ask_regru2 = match contour {
        AuthContour::Regru2 => true,
        AuthContour::Cloudvps => false,
        AuthContour::Both => ui.confirm(
            "Configure REG.API v2 credentials (api.reg.ru domains, DNS, billing)?",
            true,
        )?,
    };
    if ask_regru2 {
        ui.say(&format!(
            "Enter the REG.API v2 username and password for profile `{profile}`. \
             Your outbound IP must be allowed in REG.RU API settings."
        ));
        let username = ui
            .ask("REG.RU username: ")
            .context("failed to read the REG.RU username")?;
        let username = username.trim().to_owned();
        if username.is_empty() {
            bail!("empty REG.RU username; nothing was stored");
        }
        let password = ui
            .read_password("REG.RU password or API password (input is hidden): ")
            .context("failed to read the REG.RU password")?;
        if password.is_empty() {
            bail!("empty REG.RU password; nothing was stored");
        }
        merged.set_regru2(Some(RegRu2Credentials::new(username, password)));
    }

    if merged.is_empty() {
        bail!("no credentials were entered; nothing was stored");
    }
    Ok(merged)
}

pub async fn check_and_store<V: CredentialVerifier>(
    store: &dyn CredentialStore,
    verifier: Option<&V>,
    ui: &mut dyn Ui,
    profile: &str,
    credentials: &RegRuCredentials,
) -> anyhow::Result<()> {
    match verifier {
        Some(verifier) => {
            let seen = verifier.verify(credentials).await?;
            ui.say(&format!("Verified REG.RU credentials: {seen}."));
        }
        None => ui.say("Skipping the sign-in check (--skip-check)."),
    }
    store.save(profile, credentials)?;
    ui.say(&format!(
        "Credentials saved in the system credential store (service `{KEYRING_SERVICE}`, \
         account `{}`).",
        credentials_account(profile)
    ));
    Ok(())
}

pub async fn login<V: CredentialVerifier>(
    store: &dyn CredentialStore,
    repo: &ProfileRepo,
    verifier: Option<&V>,
    ui: &mut dyn Ui,
    profile: &str,
    contour: AuthContour,
) -> anyhow::Result<()> {
    validate_profile_name(profile)?;
    repo.list()?;
    let existing = store.load(profile).ok().flatten();
    let credentials = prompt_credentials(ui, profile, contour, existing)?;
    check_and_store(store, verifier, ui, profile, &credentials).await?;
    if repo.ensure(profile, None)? {
        ui.say(&format!(
            "Profile `{profile}` created in {} (read-only).",
            repo.path().display()
        ));
    }
    ui.say(&format!(
        "Register the server in an MCP client with `{EXE_STEM} connect claude-code --profile \
         {profile}` (or `codex`); change settings in `{EXE_STEM} ui`."
    ));
    Ok(())
}

pub fn status(
    store: &dyn CredentialStore,
    repo: &ProfileRepo,
    approvals: Option<&dyn ApprovalStore>,
    ui: &mut dyn Ui,
    profile: &str,
) -> anyhow::Result<()> {
    validate_profile_name(profile)?;
    let saved = repo.get(profile)?;
    let creds_line = match store.load(profile) {
        Ok(Some(c)) => format!(
            "stored (CloudVPS: {}, REG.API v2: {}; service `{KEYRING_SERVICE}`)",
            if c.has_cloudvps() { "yes" } else { "no" },
            if c.has_regru2() { "yes" } else { "no" },
        ),
        Ok(None) => format!("not found: run `{EXE_STEM} auth login --profile {profile}`"),
        Err(err) => format!("cannot read the credential store: {err}"),
    };
    ui.say(&format!("Profile:      {profile}"));
    ui.say(&format!("Credentials:  {creds_line}"));
    let found = saved.is_some();
    let settings = saved.unwrap_or_default();
    ui.say(&format!(
        "Client:       {}",
        settings.client.as_deref().unwrap_or("-")
    ));
    if !found {
        ui.say("Settings:     none saved (defaults)");
    }
    let config = settings.config();
    let mut problems = Vec::new();
    match approval::verify(approvals, profile, &config.access) {
        Ok(verified) => {
            ui.say(&format!(
                "Access:       {} (configured: {}; approval: {})",
                access_name(api_level(verified.effective.level)),
                config.access.summary(),
                approval_text(&verified.state)
            ));
            let mut effective = config.clone();
            effective.access = verified.effective;
            match check_config(&effective) {
                Ok(options) => match ToolRegistry::new(&options) {
                    Ok(registry) => {
                        ui.say(&format!(
                            "Toolsets:     {}{}",
                            registry.enabled_toolsets().join(", "),
                            if registry.is_dynamic() {
                                " (on demand)"
                            } else {
                                ""
                            }
                        ));
                        ui.say(&format!("Tools:        {}", registry.len()));
                    }
                    Err(err) => problems.push(err),
                },
                Err(err) => problems.push(format!("{err:#}")),
            }
        }
        Err(err) => problems.push(err.to_string()),
    }
    let presence_kind = if cfg!(target_os = "macos") {
        "Touch ID / device owner prompt required for REG.API v2 mutations"
    } else {
        "unavailable on this platform (REG.API v2 mutations blocked)"
    };
    ui.say(&format!("REG.API v2:   {presence_kind}"));
    ui.say(&format!("Profiles:     {}", repo.path().display()));
    if !problems.is_empty() {
        bail!(
            "the server cannot start with the settings of profile `{profile}`: {}. Fix them in `{EXE_STEM} ui`",
            problems.join("; ")
        );
    }
    ui.say(&format!("Change settings in `{EXE_STEM} ui`."));
    Ok(())
}

pub fn logout(
    store: &dyn CredentialStore,
    repo: &ProfileRepo,
    approvals: Option<&dyn ApprovalStore>,
    ui: &mut dyn Ui,
    profile: &str,
    forget: bool,
) -> anyhow::Result<()> {
    validate_profile_name(profile)?;
    if !forget {
        return remove_credentials(store, ui, profile);
    }
    let removed = approval::forget_with(approvals, profile, || -> anyhow::Result<()> {
        remove_credentials(store, ui, profile)?;
        if repo.remove(profile)? {
            ui.say(&format!(
                "Profile `{profile}` removed from {}. Remove the `regru` entry in your MCP client config if no longer needed.",
                repo.path().display()
            ));
        } else {
            ui.say(&format!("Profile `{profile}` has no saved settings."));
        }
        Ok(())
    });
    removed.map_err(|err| {
        if err.is::<ApprovalError>() {
            err.context(format!(
                "cannot remove the approved access of profile `{profile}`; nothing was removed, run again"
            ))
        } else {
            err
        }
    })
}

fn remove_credentials(
    store: &dyn CredentialStore,
    ui: &mut dyn Ui,
    profile: &str,
) -> anyhow::Result<()> {
    if store.load(profile)?.is_none() {
        ui.say(&format!("No credentials stored for profile `{profile}`."));
        return Ok(());
    }
    store.delete(profile)?;
    ui.say(&format!(
        "Credentials of profile `{profile}` removed from the system credential store."
    ));
    Ok(())
}
