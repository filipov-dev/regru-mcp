//! Регистрация MCP-сервера в клиентах (Claude Code, Codex).

pub mod claude;
pub mod codex;

use std::path::Path;

use anyhow::{Context, bail};
use clap::ValueEnum;
use mcp_kit::registrations::{ServerIdentity, serve_args};

use crate::profiles::DEFAULT_PROFILE;

pub const EXE_STEM: &str = "regru-mcp";

pub const IDENTITY: ServerIdentity<'static> = ServerIdentity {
    exe_stem: EXE_STEM,
    default_profile: DEFAULT_PROFILE,
    profile_env: "",
};

#[cfg(test)]
pub(crate) const TEST_EXE: &str = if cfg!(windows) {
    r"C:\tools\regru-mcp.exe"
} else {
    "/usr/local/bin/regru-mcp"
};

pub const SERVER_NAME: &str = "regru";

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum ClientKind {
    ClaudeCode,
    Codex,
}

impl ClientKind {
    pub fn name(self) -> &'static str {
        match self {
            Self::ClaudeCode => "claude-code",
            Self::Codex => "codex",
        }
    }

    pub fn display_name(self) -> &'static str {
        match self {
            Self::ClaudeCode => "Claude Code",
            Self::Codex => "Codex",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, ValueEnum)]
pub enum Scope {
    #[default]
    User,
    Project,
}

impl Scope {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::User => "user",
            Self::Project => "project",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ServerSpec {
    pub name: String,
    pub command: String,
    pub args: Vec<String>,
}

impl ServerSpec {
    pub fn new(name: &str, exe: &Path, profile: &str) -> anyhow::Result<Self> {
        if !exe.is_absolute() {
            bail!("executable path `{}` is not absolute", exe.display());
        }
        Ok(Self {
            name: name.to_owned(),
            command: exe
                .to_str()
                .with_context(|| format!("executable path `{}` is not valid UTF-8", exe.display()))?
                .to_owned(),
            args: serve_args(profile),
        })
    }

    pub fn display(&self) -> String {
        shell_join(
            std::iter::once(self.command.as_str()).chain(self.args.iter().map(String::as_str)),
        )
    }
}

pub fn is_own_command(command: &str) -> bool {
    let file = command.rsplit(['/', '\\']).next().unwrap_or(command);
    match file.len().checked_sub(".exe".len()) {
        Some(split)
            if file.is_char_boundary(split) && file[split..].eq_ignore_ascii_case(".exe") =>
        {
            file[..split].eq_ignore_ascii_case(EXE_STEM)
        }
        _ => file == EXE_STEM,
    }
}

pub fn shell_join<'a>(args: impl IntoIterator<Item = &'a str>) -> String {
    args.into_iter()
        .map(shell_quote)
        .collect::<Vec<_>>()
        .join(" ")
}

fn shell_quote(arg: &str) -> String {
    let safe = !arg.is_empty()
        && arg.chars().all(|c| {
            c.is_ascii_alphanumeric()
                || matches!(c, '-' | '_' | '.' | '/' | ',' | ':' | '=' | '@' | '+')
        });
    if safe {
        arg.to_owned()
    } else {
        format!("'{}'", arg.replace('\'', r"'\''"))
    }
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use super::*;

    #[test]
    fn server_spec_and_own_command() {
        let spec = ServerSpec::new(SERVER_NAME, &PathBuf::from(TEST_EXE), "codex").unwrap();
        assert_eq!(spec.name, "regru");
        assert_eq!(spec.args, ["serve", "--profile", "codex"]);
        assert!(is_own_command("/opt/homebrew/bin/regru-mcp"));
        assert!(!is_own_command("/usr/bin/node"));
    }
}
