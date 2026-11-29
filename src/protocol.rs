//! What a harness sends and what it gets back: one JSON object per line.

use serde::{Deserialize, Serialize};
use serde_json::Value;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Request {
    pub tool: String,
    #[serde(default)]
    pub input: Value,
    pub cwd: String,
    #[serde(default)]
    pub agent: Agent,
    #[serde(default)]
    pub intent: Vec<Intent>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Agent {
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub sandboxed: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Intent {
    /// Who wrote it: "user", or "agent" for a task one agent gave another.
    pub by: String,
    pub text: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Decision {
    Allow,
    Ask,
    Deny,
}

/// What was decided, before the mode is applied.
#[derive(Debug, Clone)]
pub struct Verdict {
    pub decision: Decision,
    pub category: String,
    pub reason: String,
    /// "rule", "model", or "unavailable" (no model could be asked).
    pub by: &'static str,
    /// The path the verdict turned on, when it turned on one.
    pub path: Option<String>,
}

impl Verdict {
    pub fn rule(decision: Decision, category: &str, reason: impl Into<String>) -> Verdict {
        Verdict { decision, category: category.into(), reason: reason.into(), by: "rule", path: None }
    }

    pub fn about(mut self, path: impl Into<String>) -> Verdict {
        self.path = Some(path.into());
        self
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Response {
    /// The verdict.
    pub decision: Decision,
    /// What the harness is to do about it, the mode being what it is.
    pub effect: Decision,
    pub mode: String,
    pub category: String,
    pub reason: String,
    pub by: String,
    pub ms: u64,
}
