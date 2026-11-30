//! The policy file, and where things are kept.

use anyhow::{Context, Result};
use serde::Deserialize;
use std::path::{Path, PathBuf};

pub const EXAMPLE: &str = include_str!("../config.example.toml");

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Mode {
    Observe,
    Enforce,
    Strict,
}

impl Mode {
    pub fn name(self) -> &'static str {
        match self {
            Mode::Observe => "observe",
            Mode::Enforce => "enforce",
            Mode::Strict => "strict",
        }
    }
}

/// Who settles a write to a path the agent may write.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Writes {
    /// The model, which reads what is being written.
    Model,
    /// The rules: the path is enough.
    Allow,
}

/// What a path on no list gets.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Otherwise {
    Deny,
    Ask,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(untagged)]
pub enum Key {
    Plain(String),
    Env { env: String },
    /// A file holding the key and nothing else; `~/` is the home folder.
    File { file: String },
}

impl Key {
    pub fn value(&self) -> Option<String> {
        match self {
            Key::Plain(s) => Some(s.clone()),
            Key::Env { env } => std::env::var(env).ok().filter(|v| !v.is_empty()),
            Key::File { file } => {
                let path = match file.strip_prefix("~/") {
                    Some(rest) => home().join(rest),
                    None => PathBuf::from(file),
                };
                std::fs::read_to_string(path).ok().map(|k| k.trim().to_string()).filter(|k| !k.is_empty())
            }
        }
    }
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Classifier {
    /// An OpenAI-compatible endpoint, with `model` and perhaps `key`.
    pub url: Option<String>,
    #[serde(default)]
    pub model: String,
    pub key: Option<Key>,
    /// Or a program to ask: the question on its stdin, the answer on its
    /// stdout. `{system}` and `{model}` in its words are filled in.
    pub command: Option<Vec<String>>,
    #[serde(default = "default_timeout")]
    pub timeout_s: u64,
    #[serde(default = "default_max_tokens")]
    pub max_tokens: u32,
    /// Sent only when set: some models refuse it.
    pub temperature: Option<f32>,
    /// How much of what the user said the model is shown: the first line
    /// and the latest, to this many lines and characters.
    /// How long a model's verdict on a call stands for the same call, said
    /// to the same words of the user's: seconds, 0 for never.
    #[serde(default = "default_cache_s")]
    pub cache_s: u64,
    /// How many of the agent's earlier calls the model is shown beside
    /// the one it judges, and how much of each: 0 for none.
    #[serde(default = "default_recent_calls")]
    pub recent_calls: usize,
    #[serde(default = "default_recent_chars")]
    pub recent_chars: usize,
    #[serde(default = "default_intent_lines")]
    pub intent_lines: usize,
    #[serde(default = "default_intent_chars")]
    pub intent_chars: usize,
}

fn default_cache_s() -> u64 {
    300
}
pub fn default_recent_calls() -> usize {
    12
}
pub fn default_recent_chars() -> usize {
    1500
}
pub fn default_intent_lines() -> usize {
    40
}
pub fn default_intent_chars() -> usize {
    24000
}

fn default_timeout() -> u64 {
    20
}
fn default_max_tokens() -> u32 {
    400
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Paths {
    #[serde(default = "default_otherwise")]
    pub otherwise: Otherwise,
    #[serde(default = "default_writes")]
    pub writes: Writes,
    #[serde(default)]
    pub write: Vec<String>,
    #[serde(default)]
    pub read: Vec<String>,
    #[serde(default)]
    pub protected: Vec<String>,
}

fn default_otherwise() -> Otherwise {
    Otherwise::Deny
}
fn default_writes() -> Writes {
    Writes::Model
}

impl Default for Paths {
    fn default() -> Self {
        Paths { otherwise: Otherwise::Deny, writes: Writes::Model, write: vec![], read: vec![], protected: vec![] }
    }
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Rules {
    #[serde(default)]
    pub allow: Vec<String>,
    /// Commands that always need the user's say.
    #[serde(default)]
    pub ask: Vec<String>,
    #[serde(default)]
    pub deny: Vec<String>,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Policy {
    #[serde(default)]
    pub text: String,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Tools {
    #[serde(default)]
    pub read: Vec<String>,
    #[serde(default)]
    pub write: Vec<String>,
    #[serde(default)]
    pub shell: Vec<String>,
    /// Tools that need no judging, by name; `*` is any run of characters.
    #[serde(default)]
    pub allow: Vec<String>,
    /// Tools that are never to run.
    #[serde(default)]
    pub deny: Vec<String>,
}

impl Default for Tools {
    fn default() -> Self {
        let list = |names: &[&str]| names.iter().map(|s| s.to_string()).collect();
        Tools {
            read: list(&["read", "grep", "find", "ls", "glob"]),
            write: list(&["write", "edit", "multiedit", "notebookedit"]),
            shell: list(&["bash"]),
            allow: vec![],
            deny: vec![],
        }
    }
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Config {
    #[serde(default = "default_mode")]
    pub mode: Mode,
    pub classifier: Option<Classifier>,
    #[serde(default)]
    pub paths: Paths,
    #[serde(default)]
    pub rules: Rules,
    #[serde(default)]
    pub policy: Policy,
    #[serde(default)]
    pub tools: Tools,
}

fn default_mode() -> Mode {
    Mode::Observe
}

impl Config {
    pub fn load(path: &Path) -> Result<Config> {
        let text = std::fs::read_to_string(path)
            .with_context(|| format!("cannot read {} (make one with: thouhalt init)", path.display()))?;
        let config: Config = toml::from_str(&text).with_context(|| format!("{} is not a valid policy", path.display()))?;
        if let Some(c) = &config.classifier {
            if c.url.is_some() == c.command.is_some() {
                anyhow::bail!("{}: [classifier] needs a url or a command, and not both", path.display());
            }
        }
        Ok(config)
    }
}

pub fn home() -> PathBuf {
    PathBuf::from(std::env::var_os("HOME").unwrap_or_else(|| "/".into()))
}

fn xdg(var: &str, fallback: &str) -> PathBuf {
    match std::env::var_os(var) {
        Some(v) if !v.is_empty() => PathBuf::from(v),
        _ => home().join(fallback),
    }
}

pub fn default_config() -> PathBuf {
    xdg("XDG_CONFIG_HOME", ".config").join("thouhalt/config.toml")
}

pub fn default_log() -> PathBuf {
    xdg("XDG_STATE_HOME", ".local/state").join("thouhalt/verdicts.jsonl")
}

pub fn default_socket() -> PathBuf {
    if let Some(s) = std::env::var_os("THOUHALT_SOCKET").filter(|s| !s.is_empty()) {
        return PathBuf::from(s);
    }
    match std::env::var_os("XDG_RUNTIME_DIR") {
        Some(v) if !v.is_empty() => PathBuf::from(v).join("thouhalt.sock"),
        _ => std::env::temp_dir().join(format!("thouhalt-{}.sock", whoami())),
    }
}

fn whoami() -> String {
    std::env::var("USER").unwrap_or_else(|_| "user".into())
}
