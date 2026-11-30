mod cases;
mod classifier;
mod config;
mod hook;
mod log;
mod project;
mod protocol;
mod replay;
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
    /// Judge by this profile's policy, not the main one (check --local, cases, replay, mode)
    #[arg(long, global = true)]
    profile: Option<String>,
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
    /// Judge the tool calls in a harness's session files (pi's or Claude Code's)
    Replay {
        /// Session files, or folders of them
        #[arg(required = true)]
        paths: Vec<PathBuf>,
        /// Ask no model: show only what the rules settle
        #[arg(long)]
        rules_only: bool,
        /// Judge with this model, not the policy's
        #[arg(long)]
        model: Option<String>,
        /// The most calls to put to the model
        #[arg(long)]
        limit: Option<usize>,
        /// How many calls to put to the model at once
        #[arg(long, default_value_t = 4)]
        jobs: usize,
        /// How many rows of each list to show
        #[arg(long, default_value_t = 15)]
        top: usize,
        /// Write every verdict to this file, to read with `thouhalt log --log FILE`
        #[arg(long)]
        out: Option<PathBuf>,
    },
    /// Put a file of calls, each with the verdict it must get, to the policy
    Cases {
        /// Files of cases (TOML)
        #[arg(required = true)]
        files: Vec<PathBuf>,
        /// The folder the agent is taken to be in [default: this one]
        #[arg(long)]
        cwd: Option<PathBuf>,
        /// Skip the rules: what the model alone would say
        #[arg(long)]
        model_only: bool,
        /// Judge with this model, not the policy's
        #[arg(long)]
        model: Option<String>,
        /// How many calls to put to the model at once
        #[arg(long, default_value_t = 4)]
        jobs: usize,
        /// Put each case to the model this many times: its answers vary
        #[arg(long, default_value_t = 1)]
        runs: usize,
        /// Show every case, not only the failures
        #[arg(long)]
        all: bool,
        /// Leave out what each case says was done before
        #[arg(long)]
        no_earlier: bool,
    },
    /// Set two replays of the same calls side by side (files from `replay --out`)
    Compare {
        a: PathBuf,
        b: PathBuf,
        /// How many differences to show
        #[arg(long, default_value_t = 20)]
        top: usize,
    },
    /// Put thouhalt where it is run from: pi (its extension), claude (its hooks), opencode (its plugin, for version 2), service (a systemd user unit for the daemon)
    Install {
        harness: String,
        /// service: the unit file to write [default: ~/.config/systemd/user/thouhalt.service]
        #[arg(long)]
        unit: Option<PathBuf>,
        /// claude: the settings file to put the hooks in [default: ~/.claude/settings.json]
        #[arg(long)]
        settings: Option<PathBuf>,
        /// claude: an allowed call also skips Claude Code's own permission prompt
        #[arg(long)]
        approve: bool,
    },
    /// The gate as a harness's own hook: claude (the event as JSON on stdin)
    Hook {
        harness: String,
        /// An allowed call also skips Claude Code's own permission prompt
        #[arg(long)]
        approve: bool,
    },
}

const PI_EXTENSION: &str = include_str!("../integrations/pi/thouhalt.ts");
const OPENCODE_PLUGIN: &str = include_str!("../integrations/opencode/thouhalt.ts");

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
                let request: protocol::Request = serde_json::from_str(&request).context("the request is not JSON")?;
                let set = config::Set::load(&config)?;
                // By the profile named, or the one that fits the agent.
                let cfg = match &cli.profile {
                    Some(name) => set.named(Some(name))?,
                    None => set.pick(&request.agent),
                };
                server::judge(cfg, &request)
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
        Command::Mode { mode: None } => {
            let set = config::Set::load(&config)?;
            println!("{}", set.named(cli.profile.as_deref())?.mode.name());
            if cli.profile.is_none() {
                for (profile, cfg) in &set.profiles {
                    println!("{}: {}", profile.name, cfg.mode.name());
                }
            }
        }
        Command::Mode { mode: Some(mode) } => {
            if !matches!(mode.as_str(), "observe" | "enforce" | "strict") {
                bail!("{mode} is not a mode: observe, enforce or strict");
            }
            // A profile's mode is in its own file: setting the main one would
            // change every profile that leaves its mode to the main policy.
            let file = config::policy_file(&config, cli.profile.as_deref())?;
            let text = std::fs::read_to_string(&file).with_context(|| format!("cannot read {}", file.display()))?;
            let mut doc: toml_edit::DocumentMut = text.parse().with_context(|| format!("{} is not TOML", file.display()))?;
            doc["mode"] = toml_edit::value(mode.as_str());
            std::fs::write(&file, doc.to_string())?;
            match &cli.profile {
                Some(name) => println!("{name}: {mode}"),
                None => println!("{mode}"),
            }
        }
        Command::Log { decision, agent, by, since, json, follow } => {
            log::show(&log, &log::Filter { decision, agent, by, since, json, follow })?;
        }
        Command::Replay { paths, rules_only, model, limit, jobs, top, out } => {
            let mut cfg = config::Set::load(&config)?.named(cli.profile.as_deref())?.clone();
            if let Some(model) = model {
                match cfg.classifier.as_mut() {
                    Some(classifier) => classifier.model = model,
                    None => bail!("--model needs a [classifier] in {} to say where the model is", config.display()),
                }
            }
            replay::run(&cfg, &replay::Options { paths, rules_only, limit, jobs, top, out })?;
        }
        Command::Cases { files, cwd, model_only, model, jobs, runs, all, no_earlier } => {
            let mut cfg = config::Set::load(&config)?.named(cli.profile.as_deref())?.clone();
            if let (Some(model), Some(classifier)) = (model, cfg.classifier.as_mut()) {
                classifier.model = model;
            }
            let cwd = cwd.unwrap_or_else(cases::default_cwd);
            let passed = cases::run(&cfg, &cases::Options { files, cwd, model_only, jobs, runs, all, no_earlier })?;
            return Ok(ExitCode::from(if passed { 0 } else { 1 }));
        }
        Command::Compare { a, b, top } => replay::compare(&a, &b, top)?,
        Command::Hook { harness, approve } => match harness.as_str() {
            "claude" => return Ok(hook::claude(&socket, approve)),
            other => bail!("no hook for {other}: claude"),
        },
        Command::Install { harness, unit, settings, approve } => match harness.as_str() {
            "opencode" => {
                let dir = std::env::var_os("XDG_CONFIG_HOME")
                    .filter(|v| !v.is_empty())
                    .map(PathBuf::from)
                    .unwrap_or_else(|| config::home().join(".config"))
                    .join("opencode/plugins");
                std::fs::create_dir_all(&dir)?;
                let to = dir.join("thouhalt.ts");
                std::fs::write(&to, OPENCODE_PLUGIN)?;
                println!("wrote {}: every opencode session now asks thouhalt before each tool call", to.display());
            }
            "service" => {
                let unit = unit.unwrap_or_else(|| config::home().join(".config/systemd/user/thouhalt.service"));
                if unit.exists() {
                    println!("{} is already there: left as it is", unit.display());
                } else {
                    if let Some(dir) = unit.parent() {
                        std::fs::create_dir_all(dir)?;
                    }
                    std::fs::write(&unit, format!(include_str!("../integrations/systemd/thouhalt.service"), program = whereabouts()?.display()))?;
                    println!("wrote {}\nstart it now, and at every login:  systemctl --user enable --now thouhalt", unit.display());
                }
            }
            "pi" => {
                let dir = config::home().join(".pi/agent/extensions");
                std::fs::create_dir_all(&dir)?;
                let to = dir.join("thouhalt.ts");
                std::fs::write(&to, PI_EXTENSION)?;
                println!("wrote {}: every pi session now asks thouhalt before each tool call", to.display());
            }
            "claude" => {
                let settings = settings.unwrap_or_else(|| config::home().join(".claude/settings.json"));
                // Claude Code lets a call through when its hook cannot be
                // started: name the program by its whole path.
                let program = whereabouts()?;
                let command = format!("{} hook claude{}", program.display(), if approve { " --approve" } else { "" });
                if hook::install(&settings, &command)? {
                    println!("wrote {}: Claude Code sessions that read it now ask thouhalt before each tool call", settings.display());
                } else {
                    println!("{} already has thouhalt's hooks", settings.display());
                }
            }
            other => bail!("no integration for {other}: pi, claude, opencode, service"),
        },
    }
    Ok(ExitCode::SUCCESS)
}

/// This program by its whole path, as something else is to run it: where it
/// is on the PATH if it is there, or where it is running from.
fn whereabouts() -> Result<PathBuf> {
    std::env::var_os("PATH")
        .and_then(|path| std::env::split_paths(&path).map(|dir| dir.join("thouhalt")).find(|p| p.is_file()))
        .or_else(|| std::env::current_exe().ok())
        .context("cannot tell where thouhalt is")
}
