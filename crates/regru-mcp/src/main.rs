//! `regru-mcp` — MCP-сервер и CLI для REG.RU CloudVPS и REG.API v2.
//!
//! Логи и диагностика — только в stderr: stdout занят протоколом MCP.

mod cli;
mod clients;
mod profiles;
mod ui;

use std::process::ExitCode;

use clap::{Parser, Subcommand};
use mcp_kit::removed::{self, Parsed};

#[derive(Debug, Parser)]
#[command(
    name = "regru-mcp",
    version,
    about = "MCP server and CLI for REG.RU CloudVPS and REG.API v2",
    long_about = "MCP server and CLI for REG.RU CloudVPS (api.cloudvps.reg.ru) and REG.API v2 \
                  (api.reg.ru): virtual servers, plans, images, snapshots, SSH keys, IPs/PTR, \
                  VPCs, domains, DNS zones, services and billing. Credentials live only in the \
                  system credential store (`auth login` or `connect`); profile settings live in \
                  `ui`. On macOS, any write/destructive operation in REG.API v2 requires Touch ID \
                  or macOS user password confirmation outside the agent."
)]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Debug, Subcommand)]
enum Command {
    /// Run the MCP server over stdio with the settings of the profile (read-only by default).
    Serve(cli::serve::ServeArgs),
    /// Call a tool of the server from the console, with the settings of the profile.
    Call(cli::call::CallCommand),
    /// Register the server in an MCP client, storing credentials first if needed.
    Connect(cli::connect::ConnectArgs),
    /// Manage stored credentials.
    #[command(subcommand)]
    Auth(cli::auth::AuthCommand),
    /// List the toolsets that the settings can choose.
    Toolsets,
    /// Open the interactive profile editor (access, toolsets, limits, clients, tools).
    Ui(cli::tui::UiArgs),
    /// Internal: evaluate one `jq` filter for `serve`.
    #[command(name = "jq-worker", hide = true)]
    JqWorker,
}

#[tokio::main]
async fn main() -> anyhow::Result<ExitCode> {
    let command = match removed::parse::<Cli>(clients::EXE_STEM) {
        Parsed::Cli(cli) => cli.command,
        Parsed::Removed(removed) => return Ok(removed.report().await),
    };
    match &command {
        Command::Serve(_) | Command::Call(_) | Command::Ui(_) | Command::JqWorker => {}
        _ => cli::serve::init_logging(None)?,
    }

    match command {
        Command::Serve(args) => cli::serve::run(args).await.map(|()| ExitCode::SUCCESS),
        Command::Call(args) => cli::call::run(args).await,
        Command::Connect(args) => cli::connect::run(args).await.map(|()| ExitCode::SUCCESS),
        Command::Auth(command) => cli::auth::run(command).await.map(|()| ExitCode::SUCCESS),
        Command::Toolsets => cli::toolsets::run().map(|()| ExitCode::SUCCESS),
        Command::Ui(args) => cli::tui::run(args).await.map(|()| ExitCode::SUCCESS),
        Command::JqWorker => cli::jq_worker::run().map(|()| ExitCode::SUCCESS),
    }
}
