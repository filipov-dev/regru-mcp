//! Claude Code: регистрация через `claude mcp add`.

use std::io;
use std::process::Command;

use anyhow::{Context, bail};
use mcp_kit::registrations::ConfigPaths;
use mcp_kit::replacement::{self, ClaudeScope, NewEntry, Replacement};

use super::{IDENTITY, Scope, ServerSpec, shell_join};
use crate::ui::Ui;

pub const CLAUDE_PROGRAM: &str = "claude";

#[derive(Debug, Clone, Default)]
pub struct CommandOutput {
    pub success: bool,
    pub stdout: String,
    pub stderr: String,
}

pub trait CommandRunner {
    fn run(&mut self, program: &str, args: &[String]) -> io::Result<CommandOutput>;
}

#[derive(Debug, Default)]
pub struct SystemRunner;

impl CommandRunner for SystemRunner {
    fn run(&mut self, program: &str, args: &[String]) -> io::Result<CommandOutput> {
        let output = match Command::new(program).args(args).output() {
            Err(err) if cfg!(windows) && err.kind() == io::ErrorKind::NotFound => {
                Command::new(format!("{program}.cmd")).args(args).output()?
            }
            result => result?,
        };
        Ok(CommandOutput {
            success: output.status.success(),
            stdout: String::from_utf8_lossy(&output.stdout).into_owned(),
            stderr: String::from_utf8_lossy(&output.stderr).into_owned(),
        })
    }
}

pub fn add_args(scope: Scope, spec: &ServerSpec) -> Vec<String> {
    let mut args: Vec<String> = ["mcp", "add", "--scope", scope.as_str(), &spec.name, "--"]
        .into_iter()
        .map(str::to_owned)
        .collect();
    args.push(spec.command.clone());
    args.extend(spec.args.iter().cloned());
    args
}

pub fn remove_args(scope: Scope, spec: &ServerSpec) -> Vec<String> {
    ["mcp", "remove", "--scope", scope.as_str(), &spec.name]
        .into_iter()
        .map(str::to_owned)
        .collect()
}

fn display(args: &[String]) -> String {
    shell_join(std::iter::once(CLAUDE_PROGRAM).chain(args.iter().map(String::as_str)))
}

pub fn ensure_available(runner: &mut dyn CommandRunner) -> anyhow::Result<()> {
    match runner.run(CLAUDE_PROGRAM, &["--version".to_owned()]) {
        Ok(output) if output.success => Ok(()),
        Ok(output) => bail!(
            "`{CLAUDE_PROGRAM} --version` failed: {}",
            output.stderr.trim()
        ),
        Err(err) if err.kind() == io::ErrorKind::NotFound => bail!(
            "Claude Code CLI `{CLAUDE_PROGRAM}` was not found in PATH; install Claude Code first"
        ),
        Err(err) => Err(err).context("failed to run Claude Code CLI"),
    }
}

pub fn is_up_to_date(paths: &ConfigPaths, scope: Scope, spec: &ServerSpec) -> anyhow::Result<bool> {
    let name = spec.name.as_str();
    let new = NewEntry {
        scope: match scope {
            Scope::User => ClaudeScope::User,
            Scope::Project => ClaudeScope::Project,
        },
        name,
        command: spec.command.as_ref(),
        args: &spec.args,
    };
    match replacement::check(paths, &IDENTITY, new) {
        Err(problem) => bail!(
            "cannot check whether Claude Code already has MCP server `{name}`: {problem}; nothing was changed"
        ),
        Ok(Replacement::Allowed) => Ok(false),
        Ok(Replacement::UpToDate) => Ok(true),
        Ok(Replacement::LosesEnv(names)) => bail!(
            "MCP server `{name}` in Claude Code ({} scope) sets environment variables ({}), and \
             a new entry would lose them; nothing was changed. Change the command by hand to `{}`",
            scope.as_str(),
            names.join(", "),
            spec.display()
        ),
    }
}

fn already_exists(output: &CommandOutput) -> bool {
    let text = format!("{}\n{}", output.stdout, output.stderr).to_ascii_lowercase();
    text.contains("already exists")
}

fn run_checked(runner: &mut dyn CommandRunner, args: &[String]) -> anyhow::Result<CommandOutput> {
    runner
        .run(CLAUDE_PROGRAM, args)
        .with_context(|| format!("failed to run `{}`", display(args)))
}

pub fn register(
    runner: &mut dyn CommandRunner,
    ui: &mut dyn Ui,
    scope: Scope,
    spec: &ServerSpec,
    yes: bool,
) -> anyhow::Result<bool> {
    let add = add_args(scope, spec);
    ui.say(&format!(
        "Claude Code ({} scope) will get MCP server `{}`:\n  {}",
        scope.as_str(),
        spec.name,
        display(&add)
    ));
    if !yes && !ui.confirm("Register the server in Claude Code?", false)? {
        return Ok(false);
    }

    let output = run_checked(runner, &add)?;
    if output.success {
        return Ok(true);
    }
    if !already_exists(&output) {
        bail!("`{}` failed: {}", display(&add), output.stderr.trim());
    }

    let remove = remove_args(scope, spec);
    ui.say(&format!(
        "Claude Code already has an MCP server named `{}` in {} scope. \
         It will be replaced:\n  {}\n  {}",
        spec.name,
        scope.as_str(),
        display(&remove),
        display(&add)
    ));
    if !yes && !ui.confirm("Replace the existing entry?", false)? {
        return Ok(false);
    }
    let output = run_checked(runner, &remove)?;
    if !output.success {
        bail!("`{}` failed: {}", display(&remove), output.stderr.trim());
    }
    let output = run_checked(runner, &add)?;
    if !output.success {
        bail!("`{}` failed: {}", display(&add), output.stderr.trim());
    }
    Ok(true)
}

#[cfg(test)]
pub mod testing {
    use std::collections::VecDeque;

    use super::*;

    #[derive(Debug, Default)]
    pub struct FakeRunner {
        pub calls: Vec<Vec<String>>,
        pub results: VecDeque<CommandOutput>,
    }

    impl CommandRunner for FakeRunner {
        fn run(&mut self, program: &str, args: &[String]) -> io::Result<CommandOutput> {
            assert_eq!(program, CLAUDE_PROGRAM);
            self.calls.push(args.to_vec());
            Ok(self.results.pop_front().unwrap_or(CommandOutput {
                success: true,
                ..Default::default()
            }))
        }
    }
}
