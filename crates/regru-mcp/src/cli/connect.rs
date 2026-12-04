//! `regru-mcp connect` — подключение сервера к Claude Code или Codex.

use std::path::PathBuf;

use anyhow::Context;
use clap::Args;
use mcp_kit::registrations::ConfigPaths;
use regru_api::credentials::{CredentialStore, KeyringStore};

use crate::cli::auth::{
    AuthContour, CredentialVerifier, RegRuVerifier, check_and_store, prompt_credentials,
};
use crate::clients::claude::{self, CommandRunner, SystemRunner};
use crate::clients::{ClientKind, EXE_STEM, SERVER_NAME, Scope, ServerSpec, codex};
use crate::profiles::{ProfileRepo, validate_profile_name};
use crate::ui::{TerminalUi, Ui};

#[derive(Debug, Args)]
#[command(after_help = "\
Stores CloudVPS and/or REG.API v2 credentials in the system credential store if not present yet, \
creates a read-only profile if missing, and registers `regru-mcp serve --profile <profile>` in \
Claude Code or Codex.")]
pub struct ConnectArgs {
    #[arg(value_enum)]
    pub client: ClientKind,
    #[arg(long)]
    pub profile: Option<String>,
    #[arg(long, value_enum, default_value_t = Scope::User)]
    pub scope: Scope,
    #[arg(long, short = 'y')]
    pub yes: bool,
    #[arg(long)]
    pub skip_check: bool,
}

impl ConnectArgs {
    fn profile(&self) -> &str {
        self.profile
            .as_deref()
            .unwrap_or_else(|| self.client.name())
    }
}

pub async fn run(args: ConnectArgs) -> anyhow::Result<()> {
    let exe = mcp_kit::exe::registration_path()
        .with_context(|| format!("cannot determine the path of {EXE_STEM}"))?;
    let codex_home = match args.client {
        ClientKind::Codex => codex::default_codex_home()?,
        ClientKind::ClaudeCode => PathBuf::new(),
    };
    let repo = ProfileRepo::open_default()?;
    let verifier = RegRuVerifier::default();
    let mut env = ConnectEnv {
        store: &KeyringStore,
        repo: &repo,
        verifier: (!args.skip_check).then_some(&verifier),
        runner: &mut SystemRunner,
        ui: &mut TerminalUi,
        exe,
        paths: ConfigPaths::discover(std::env::current_dir().ok().as_deref()),
        codex_home,
    };
    connect(&mut env, &args).await
}

pub struct ConnectEnv<'a, V> {
    pub store: &'a dyn CredentialStore,
    pub repo: &'a ProfileRepo,
    pub verifier: Option<&'a V>,
    pub runner: &'a mut dyn CommandRunner,
    pub ui: &'a mut dyn Ui,
    pub exe: PathBuf,
    pub paths: ConfigPaths,
    pub codex_home: PathBuf,
}

pub async fn connect<V: CredentialVerifier>(
    env: &mut ConnectEnv<'_, V>,
    args: &ConnectArgs,
) -> anyhow::Result<()> {
    let client = args.client;
    let profile = args.profile();
    validate_profile_name(profile)?;
    let spec = ServerSpec::new(SERVER_NAME, &env.exe, profile)?;

    let up_to_date = match client {
        ClientKind::ClaudeCode => claude::is_up_to_date(&env.paths, args.scope, &spec)?,
        ClientKind::Codex => {
            codex::ensure_scope(args.scope)?;
            false
        }
    };
    if client == ClientKind::ClaudeCode && !up_to_date {
        claude::ensure_available(env.runner)?;
    }

    env.repo.list()?;

    if let Some(existing) = env.store.load(profile)? {
        env.ui.say(&format!(
            "Using stored credentials for profile `{profile}` (CloudVPS: {}, REG.API v2: {}).",
            if existing.has_cloudvps() { "yes" } else { "no" },
            if existing.has_regru2() { "yes" } else { "no" },
        ));
    } else {
        let credentials = prompt_credentials(env.ui, profile, AuthContour::Both, None)?;
        check_and_store(env.store, env.verifier, env.ui, profile, &credentials).await?;
    }

    if env.repo.ensure(profile, Some(client.name()))? {
        env.ui.say(&format!(
            "Profile `{profile}` created in {} (read-only).",
            env.repo.path().display()
        ));
    }

    let registered = match client {
        ClientKind::ClaudeCode if up_to_date => {
            env.ui.say(&format!(
                "Claude Code ({} scope) already runs `{}` as `{}`.",
                args.scope.as_str(),
                spec.display(),
                spec.name
            ));
            true
        }
        ClientKind::ClaudeCode => {
            claude::register(env.runner, env.ui, args.scope, &spec, args.yes)?
        }
        ClientKind::Codex => codex::register(env.ui, &env.codex_home, &spec, args.yes)?,
    };

    if registered {
        env.ui.say(&format!(
            "Done. Restart {} so it picks up `{}`. Change access/toolsets in `{EXE_STEM} ui`.",
            client.display_name(),
            spec.name
        ));
    } else {
        env.ui.say("Client configuration was not changed.");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use regru_api::credentials::{InMemoryStore, RegRu2Credentials, RegRuCredentials};

    use super::*;
    use crate::clients::TEST_EXE;
    use crate::clients::claude::CommandOutput;
    use crate::clients::claude::testing::FakeRunner;
    use crate::ui::testing::ScriptedUi;

    struct OkVerifier;
    impl CredentialVerifier for OkVerifier {
        async fn verify(&self, _: &RegRuCredentials) -> anyhow::Result<String> {
            Ok("ok".into())
        }
    }

    #[tokio::test]
    async fn connect_claude_stores_creds_and_registers() {
        let dir = tempfile::tempdir().unwrap();
        let store = InMemoryStore::new();
        let repo = ProfileRepo::in_dir(dir.path().join("cfg"));
        let mut runner = FakeRunner {
            results: [CommandOutput {
                success: true,
                ..Default::default()
            }]
            .into(),
            ..Default::default()
        };
        let mut ui = ScriptedUi {
            answers: [true, true].into(),
            inputs: ["user@example.com".into()].into(),
            passwords: ["tok-123".into(), "pw-123".into()].into(),
            ..Default::default()
        };
        let mut env = ConnectEnv {
            store: &store,
            repo: &repo,
            verifier: Some(&OkVerifier),
            runner: &mut runner,
            ui: &mut ui,
            exe: PathBuf::from(TEST_EXE),
            paths: ConfigPaths::default(),
            codex_home: dir.path().join("codex"),
        };
        let args = ConnectArgs {
            client: ClientKind::ClaudeCode,
            profile: None,
            scope: Scope::User,
            yes: true,
            skip_check: false,
        };
        connect(&mut env, &args).await.unwrap();
        let saved = store.load("claude-code").unwrap().unwrap();
        assert_eq!(saved.cloudvps_token(), Some("tok-123"));
        assert_eq!(
            saved.regru2(),
            Some(&RegRu2Credentials::new("user@example.com", "pw-123"))
        );
        assert_eq!(runner.calls.len(), 2);
    }
}
