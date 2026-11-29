mod classifier;
mod config;
mod log;
mod protocol;
mod rules;
mod server;
mod shell;

use anyhow::{bail, Context, Result};
use clap::{Parser, Subcommand};
use protocol::Decision;
use std::io::Read;
use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;
use std::process::ExitCode;

/// A second opinion on every tool call your coding agent makes, before it runs.
#[derive(Parser)]
#[command(version)]
struct Cli {
    /// The policy file [default: ~/.config/thouhalt/config.toml]
    #[arg(long, global = true)]
    config: Option<PathBuf>,
    /// The daemon's socket [default: $XDG_RUNTIME_DIR/thouhalt.sock]
    #[arg(long, global = true)]
    socket: Option<PathBuf>,
    /// The verdict log [default: ~/.local/state/thouhalt/verdicts.jsonl]
    #[arg(long, global = true)]
    log: Option<PathBuf>,
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Write a first policy file
    Init,
    /// Run the daemon
    Serve,
    /// Judge one request (JSON on stdin). Exit status, by what is to be done: 0 allow, 2 deny, 3 ask
    Check {
        /// Judge it here, with no daemon and no log
        #[arg(long)]
        local: bool,
    },
    /// Show the mode, or set it: observe, enforce or strict
    Mode { mode: Option<String> },
    /// Show the verdicts
    Log {
        /// Only this decision: allow, ask or deny
        #[arg(long)]
        decision: Option<String>,
        /// Only this agent
        #[arg(long)]
        agent: Option<String>,
        /// Only what this decided: rule, model or unavailable
        #[arg(long)]
        by: Option<String>,
        /// Only the last while: 30m, 6h, 1d
        #[arg(long)]
        since: Option<String>,
        /// The log's own lines, as JSON
        #[arg(long)]
        json: bool,
        /// Keep showing new verdicts
        #[arg(short, long)]
        follow: bool,
    },
    /// Put thouhalt's extension where a harness loads it: pi
    Install { harness: String },
}

const PI_EXTENSION: &str = include_str!("../integrations/pi/thouhalt.ts");

fn main() -> ExitCode {
    match run(Cli::parse()) {
        Ok(code) => code,
        Err(err) => {
            eprintln!("thouhalt: {err:#}");
            ExitCode::from(1)
        }
    }
}

fn run(cli: Cli) -> Result<ExitCode> {
    let config = cli.config.unwrap_or_else(config::default_config);
    let socket = cli.socket.unwrap_or_else(config::default_socket);
    let log = cli.log.unwrap_or_else(config::default_log);

    match cli.command {
        Command::Init => {
            if config.exists() {
                bail!("{} is already there", config.display());
            }
            if let Some(dir) = config.parent() {
                std::fs::create_dir_all(dir)?;
            }
            std::fs::write(&config, config::EXAMPLE)?;
            std::fs::set_permissions(&config, std::fs::Permissions::from_mode(0o600))?;
            println!("wrote {}", config.display());
        }
        Command::Serve => server::serve(&config, &socket, &log)?,
        Command::Check { local } => {
            let mut request = String::new();
            std::io::stdin().read_to_string(&mut request)?;
            let response = if local {
                let request = serde_json::from_str(&request).context("the request is not JSON")?;
                server::judge(&config::Config::load(&config)?, &request)
            } else {
                server::check(&socket, &request)?
            };
            println!("{}", serde_json::to_string(&response)?);
            return Ok(ExitCode::from(match response.effect {
                Decision::Allow => 0,
                Decision::Deny => 2,
                Decision::Ask => 3,
            }));
        }
        Command::Mode { mode: None } => println!("{}", config::Config::load(&config)?.mode.name()),
        Command::Mode { mode: Some(mode) } => {
            if !matches!(mode.as_str(), "observe" | "enforce" | "strict") {
                bail!("{mode} is not a mode: observe, enforce or strict");
            }
            let text = std::fs::read_to_string(&config).with_context(|| format!("cannot read {}", config.display()))?;
            let mut doc: toml_edit::DocumentMut = text.parse().with_context(|| format!("{} is not TOML", config.display()))?;
            doc["mode"] = toml_edit::value(mode.as_str());
            std::fs::write(&config, doc.to_string())?;
            println!("{mode}");
        }
        Command::Log { decision, agent, by, since, json, follow } => {
            log::show(&log, &log::Filter { decision, agent, by, since, json, follow })?;
        }
        Command::Install { harness } => match harness.as_str() {
            "pi" => {
                let dir = config::home().join(".pi/agent/extensions");
                std::fs::create_dir_all(&dir)?;
                let to = dir.join("thouhalt.ts");
                std::fs::write(&to, PI_EXTENSION)?;
                println!("wrote {}: every pi session now asks thouhalt before each tool call", to.display());
            }
            other => bail!("no integration for {other} yet: pi"),
        },
    }
    Ok(ExitCode::SUCCESS)
}
