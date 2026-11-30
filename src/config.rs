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
    /// How many times more a model is asked when it answers with no verdict.
    #[serde(default = "default_retries")]
    pub retries: u32,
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

fn default_retries() -> u32 {
    2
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
    /// Commands the model is always to read, even where `allow` would
    /// settle them: `allow` has "git checkout", `judge` has
    /// "git checkout --", which throws work away.
    #[serde(default)]
    pub judge: Vec<String>,
    #[serde(default)]
    pub deny: Vec<String>,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Policy {
    #[serde(default)]
    pub text: String,
    /// Whose words reach the agents this policy is for. "agent": nobody's
    /// are the user's, whatever a harness says of them. An agent that is
    /// given its work by other agents has no user to authorize anything.
    #[serde(default)]
    pub said_by: SaidBy,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum SaidBy {
    /// As the harness says of each line.
    #[default]
    User,
    Agent,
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
            shell: list(&["bash", "shell"]),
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
    /// Policies for some agents, in place of this one: the first that fits
    /// an agent is that agent's. Only the main policy has any.
    #[serde(default, rename = "profile")]
    pub profiles: Vec<Profile>,
    /// The folder the policy was read from. It is protected whatever the
    /// lists say: it is where the gate is told what to allow.
    #[serde(skip)]
    pub folder: Option<PathBuf>,
    /// The profile this is, if it is one.
    #[serde(skip)]
    pub profile: Option<String>,
}

/// Which agents a policy file is for.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Profile {
    pub name: String,
    /// The agents' names; `*` is any run of characters. None given: any name.
    #[serde(default)]
    pub agent: Vec<String>,
    /// Only agents in a sandbox, or only agents not in one.
    pub sandboxed: Option<bool>,
    /// The policy's file, beside the main one.
    pub policy: String,
}

impl Profile {
    fn fits(&self, agent: &crate::protocol::Agent) -> bool {
        (self.agent.is_empty() || self.agent.iter().any(|pattern| crate::rules::wild(pattern, &agent.name)))
            && self.sandboxed.is_none_or(|want| want == agent.sandboxed)
    }
}

/// The main policy and the profiles' own.
pub struct Set {
    pub main: Config,
    pub profiles: Vec<(Profile, Config)>,
    /// Every file read: a change to any is a change of policy.
    pub files: Vec<PathBuf>,
}

impl Set {
    pub fn load(path: &Path) -> Result<Set> {
        let main = Config::load(path)?;
        let folder = path.parent().unwrap_or(Path::new("."));
        let mut files = vec![path.to_path_buf()];
        let mut profiles = Vec::new();
        for profile in &main.profiles {
            let file = folder.join(&profile.policy);
            let mut config = Config::load(&file).with_context(|| format!("profile \"{}\"", profile.name))?;
            if !config.profiles.is_empty() {
                anyhow::bail!("{}: a profile's policy has no profiles of its own", file.display());
            }
            // What a profile's file leaves out is as the main policy has it.
            let text = std::fs::read_to_string(&file)?;
            let said: toml::Table = toml::from_str(&text)?;
            if !said.contains_key("mode") {
                config.mode = main.mode;
            }
            if !said.contains_key("classifier") {
                config.classifier = main.classifier.clone();
            }
            config.profile = Some(profile.name.clone());
            files.push(file);
            profiles.push((profile.clone(), config));
        }
        Ok(Set { main, profiles, files })
    }

    /// The policy an agent is judged by.
    pub fn pick(&self, agent: &crate::protocol::Agent) -> &Config {
        self.profiles.iter().find(|(profile, _)| profile.fits(agent)).map(|(_, config)| config).unwrap_or(&self.main)
    }

    /// A profile's policy by its name, or the main one.
    pub fn named(&self, name: Option<&str>) -> Result<&Config> {
        match name {
            None => Ok(&self.main),
            Some(name) => self
                .profiles
                .iter()
                .find(|(profile, _)| profile.name == name)
                .map(|(_, config)| config)
                .ok_or_else(|| anyhow::anyhow!("no profile \"{name}\" in the policy")),
        }
    }
}

/// The file that holds a profile's policy (the main one for none), by its
/// name in the main policy.
pub fn policy_file(path: &Path, profile: Option<&str>) -> Result<PathBuf> {
    let Some(name) = profile else { return Ok(path.to_path_buf()) };
    let main = Config::load(path)?;
    let profile = main
        .profiles
        .iter()
        .find(|profile| profile.name == name)
        .ok_or_else(|| anyhow::anyhow!("no profile \"{name}\" in the policy"))?;
    Ok(path.parent().unwrap_or(Path::new(".")).join(&profile.policy))
}

fn default_mode() -> Mode {
    Mode::Observe
}

impl Config {
    pub fn load(path: &Path) -> Result<Config> {
        let text = std::fs::read_to_string(path)
            .with_context(|| format!("cannot read {} (make one with: thouhalt init)", path.display()))?;
        let mut config: Config = toml::from_str(&text).with_context(|| format!("{} is not a valid policy", path.display()))?;
        config.folder = path.parent().map(|dir| std::fs::canonicalize(dir).unwrap_or_else(|_| dir.to_path_buf()));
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::protocol::Agent;

    fn agent(name: &str, sandboxed: bool) -> Agent {
        Agent { name: name.into(), sandboxed }
    }

    #[test]
    fn an_agent_gets_the_first_profile_that_fits_it() {
        let dir = std::env::temp_dir().join(format!("thouhalt-profiles-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(
            dir.join("config.toml"),
            r#"
            mode = "enforce"
            [classifier]
            url = "http://127.0.0.1:1/v1"
            model = "m"
            [paths]
            write = ["{workspace}"]

            [[profile]]
            name = "fleet"
            sandboxed = true
            policy = "fleet.toml"

            [[profile]]
            name = "construct"
            agent = ["*-construct", "engineer"]
            sandboxed = false
            policy = "construct.toml"
            "#,
        )
        .unwrap();
        std::fs::write(dir.join("fleet.toml"), "mode = \"strict\"\n[rules]\ndeny = [\"git push\"]\n").unwrap();
        std::fs::write(dir.join("construct.toml"), "[paths]\nwrite = [\"~/git\"]\n").unwrap();

        let set = Set::load(&dir.join("config.toml")).unwrap();
        assert_eq!(set.files.len(), 3);
        let of = |a: Agent| set.pick(&a).profile.clone();
        assert_eq!(of(agent("harper", true)), Some("fleet".into()));
        // A seat in the sandbox is the fleet's whatever it calls itself.
        assert_eq!(of(agent("glyph-construct", true)), Some("fleet".into()));
        assert_eq!(of(agent("glyph-construct", false)), Some("construct".into()));
        assert_eq!(of(agent("engineer", false)), Some("construct".into()));
        assert_eq!(of(agent("harper", false)), None);
        assert_eq!(of(agent("", false)), None);

        // What a profile leaves out is as the main policy has it.
        let fleet = set.named(Some("fleet")).unwrap();
        assert_eq!(fleet.mode, Mode::Strict);
        assert_eq!(fleet.classifier.as_ref().unwrap().model, "m");
        assert_eq!(set.named(Some("construct")).unwrap().mode, Mode::Enforce);
        assert!(set.named(Some("nobody")).is_err());
        assert_eq!(set.named(None).unwrap().profile, None);

        // A profile's mode is set in its own file, not the main one.
        let main = dir.join("config.toml");
        assert_eq!(policy_file(&main, None).unwrap(), main);
        assert_eq!(policy_file(&main, Some("construct")).unwrap(), dir.join("construct.toml"));
        assert!(policy_file(&main, Some("nobody")).is_err());

        // A profile's file with profiles of its own is refused.
        std::fs::write(dir.join("fleet.toml"), "[[profile]]\nname = \"x\"\npolicy = \"y.toml\"\n").unwrap();
        assert!(Set::load(&dir.join("config.toml")).is_err());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
