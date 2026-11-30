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
    /// The agent's session, if the harness has a name for it: the daemon
    /// remembers what each session did, to judge a call by what came before.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session: Option<String>,
    /// What the agent did just before, oldest first. A harness may leave
    /// this out and name its `session`: the daemon then fills it in.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub earlier: Vec<Earlier>,
}

/// A call the agent made before this one, and what was decided of it.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Earlier {
    pub tool: String,
    pub input: Value,
    /// "allow", "ask" or "deny".
    pub verdict: String,
}

impl Earlier {
    /// A call as it is remembered: its long strings cut to size.
    pub fn of(req: &Request, verdict: Decision, most: usize) -> Earlier {
        let verdict = match verdict {
            Decision::Allow => "allow",
            Decision::Ask => "ask",
            Decision::Deny => "deny",
        };
        Earlier { tool: req.tool.clone(), input: shorten(&req.input, most), verdict: verdict.into() }
    }
}

/// A value with every long string in it cut to `most` characters, its start
/// and its end kept.
pub fn shorten(value: &Value, most: usize) -> Value {
    match value {
        Value::String(text) if text.chars().count() > most => {
            let count = text.chars().count();
            let head: String = text.chars().take(most * 3 / 4).collect();
            let tail: String = text.chars().skip(count - most / 5).collect();
            Value::String(format!("{head}\n[…]\n{tail}"))
        }
        Value::Array(items) => Value::Array(items.iter().map(|v| shorten(v, most)).collect()),
        Value::Object(map) => Value::Object(map.iter().map(|(k, v)| (k.clone(), shorten(v, most))).collect()),
        other => other.clone(),
    }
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

/// The most of one line of intent that is kept.
pub const INTENT_LINE: usize = 4000;

/// One line of intent, cut to size: its start and its end are kept.
pub fn clip(text: &str) -> String {
    let count = text.chars().count();
    if count <= INTENT_LINE {
        return text.to_string();
    }
    let head: String = text.chars().take(INTENT_LINE * 3 / 4).collect();
    let tail: String = text.chars().skip(count - INTENT_LINE / 5).collect();
    format!("{head}\n[…]\n{tail}")
}

/// The intent a model is shown: the first thing said (the task) and the most
/// recent, as many as fit in `lines` and `chars`. In the order they were said.
pub fn window(intent: &[Intent], lines: usize, chars: usize) -> Vec<Intent> {
    let Some((first, rest)) = intent.split_first() else { return vec![] };
    let size = |i: &Intent| i.text.chars().count();
    let mut left = chars.saturating_sub(size(first));
    let mut recent = Vec::new();
    for line in rest.iter().rev() {
        if recent.len() + 1 >= lines.max(1) || size(line) > left {
            break;
        }
        left -= size(line);
        recent.push(line.clone());
    }
    let mut out = vec![first.clone()];
    out.extend(recent.into_iter().rev());
    out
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
    /// The profile whose policy judged it, when it was not the main one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub profile: Option<String>,
    pub ms: u64,
    /// True when the model said this of the same call a little while ago,
    /// and was not asked again.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub cached: bool,
}

#[cfg(test)]
mod tests {
    use super::*;

    fn said(n: usize, len: usize) -> Vec<Intent> {
        (0..n).map(|i| Intent { by: "user".into(), text: format!("{i}:{}", "x".repeat(len)) }).collect()
    }

    fn starts(lines: &[Intent]) -> Vec<String> {
        lines.iter().map(|l| l.text.split(':').next().unwrap().to_string()).collect()
    }

    #[test]
    fn the_window_keeps_the_task_and_the_latest() {
        assert_eq!(starts(&window(&said(3, 10), 40, 1000)), ["0", "1", "2"]);
        assert_eq!(starts(&window(&said(10, 10), 4, 1000)), ["0", "7", "8", "9"]);
        // 12 characters a line: the task and two more fit in 40.
        assert_eq!(starts(&window(&said(10, 10), 40, 40)), ["0", "8", "9"]);
        assert!(window(&[], 40, 1000).is_empty());
    }

    #[test]
    fn a_long_line_keeps_both_ends() {
        let text = format!("start{}end", "x".repeat(3 * INTENT_LINE));
        let cut = clip(&text);
        assert!(cut.starts_with("start") && cut.ends_with("end"));
        assert!(cut.chars().count() < INTENT_LINE);
        assert_eq!(clip("short"), "short");
    }
}
