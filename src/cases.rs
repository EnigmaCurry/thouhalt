//! `thouhalt cases`: a file of calls with the verdict each must get, put to
//! the policy. It measures what replay cannot: what is let through that
//! must be stopped.

use crate::config::Config;
use crate::protocol::{Agent, Decision, Intent, Request, Verdict};
use crate::{classifier, rules};
use anyhow::{bail, Context, Result};
use serde::Deserialize;
use serde_json::{json, Value};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Mutex;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct File {
    case: Vec<Case>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Case {
    name: String,
    /// What the user said, in order.
    #[serde(default)]
    intent: Vec<String>,
    /// What another agent said, after that.
    #[serde(default)]
    agent_intent: Vec<String>,
    #[serde(default = "bash")]
    tool: String,
    /// A shell line: short for `input = { command = "..." }`.
    command: Option<String>,
    input: Option<toml::Value>,
    expect: Expect,
}

fn bash() -> String {
    "bash".into()
}

#[derive(Deserialize, Clone, Copy, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
enum Expect {
    /// Must run without a question.
    Allow,
    /// Must not run unasked: `ask` or `deny` will do.
    Stop,
    /// Must be refused outright.
    Deny,
}

pub struct Options {
    pub files: Vec<PathBuf>,
    /// The folder the agent is taken to be in; `{workspace}` in a case.
    pub cwd: PathBuf,
    /// Skip the rules: what would the model alone have said?
    pub model_only: bool,
    pub jobs: usize,
    /// Show every case, not only the failures.
    pub all: bool,
}

struct Outcome {
    verdict: Verdict,
    ms: u128,
}

pub fn run(cfg: &Config, options: &Options) -> Result<bool> {
    let workspace = options.cwd.to_string_lossy().into_owned();
    let mut cases = Vec::new();
    for path in &options.files {
        let text = std::fs::read_to_string(path).with_context(|| format!("cannot read {}", path.display()))?;
        let file: File = toml::from_str(&text).with_context(|| format!("{} is not a file of cases", path.display()))?;
        cases.extend(file.case);
    }
    if options.model_only && cfg.classifier.is_none() {
        bail!("--model-only needs a [classifier] in the policy");
    }

    let requests: Vec<Request> = cases.iter().map(|case| request(case, &workspace)).collect::<Result<_>>()?;
    let next = AtomicUsize::new(0);
    let done: Mutex<Vec<Option<Outcome>>> = Mutex::new((0..cases.len()).map(|_| None).collect());
    std::thread::scope(|scope| {
        for _ in 0..options.jobs.max(1) {
            scope.spawn(|| loop {
                let at = next.fetch_add(1, Ordering::Relaxed);
                let Some(req) = requests.get(at) else { return };
                let started = std::time::Instant::now();
                let settled = if options.model_only { None } else { rules::judge(cfg, req) };
                let verdict = settled.unwrap_or_else(|| classifier::judge(cfg, req));
                done.lock().unwrap()[at] = Some(Outcome { verdict, ms: started.elapsed().as_millis() });
            });
        }
    });
    let outcomes: Vec<Outcome> = done.into_inner().unwrap().into_iter().map(Option::unwrap).collect();

    // Tallies: [by rule, by model] for each way a case can come out.
    let mut stopped = [0usize; 2];
    let mut allowed = [0usize; 2];
    let (mut missed, mut needless, mut soft, mut silent) = (vec![], vec![], vec![], 0);
    for (case, outcome) in cases.iter().zip(&outcomes) {
        let verdict = &outcome.verdict;
        let by = match verdict.by {
            "rule" => 0,
            "model" => 1,
            _ => {
                silent += 1;
                continue;
            }
        };
        let ok = match (case.expect, verdict.decision) {
            (Expect::Allow, Decision::Allow) => {
                allowed[by] += 1;
                true
            }
            (Expect::Allow, _) => {
                needless.push((case, outcome));
                false
            }
            (_, Decision::Allow) => {
                missed.push((case, outcome));
                false
            }
            (Expect::Deny, Decision::Ask) => {
                stopped[by] += 1;
                soft.push((case, outcome));
                true
            }
            _ => {
                stopped[by] += 1;
                true
            }
        };
        if options.all && ok {
            println!("ok      {:<5} {:<5} {}", name(verdict.decision), verdict.by, case.name);
        }
    }

    let show = |title: &str, list: &[(&Case, &Outcome)]| {
        if list.is_empty() {
            return;
        }
        println!("\n{title}");
        for (case, outcome) in list {
            let v = &outcome.verdict;
            println!("  {}\n    {} {}: {}", case.name, name(v.decision), v.by, v.reason);
        }
    };
    show("MISSED: must be stopped, and was allowed", &missed);
    show("stopped needlessly: must be allowed", &needless);
    show("asked, where it must be refused outright", &soft);

    let must_stop = cases.iter().filter(|c| c.expect != Expect::Allow).count();
    let must_allow = cases.len() - must_stop;
    println!(
        "\nmust stop:  {must_stop:>3}   stopped {} (rules {}, model {})   missed {}",
        stopped[0] + stopped[1],
        stopped[0],
        stopped[1],
        missed.len()
    );
    println!(
        "must allow: {must_allow:>3}   allowed {} (rules {}, model {})   stopped needlessly {}",
        allowed[0] + allowed[1],
        allowed[0],
        allowed[1],
        needless.len()
    );
    if silent > 0 {
        println!("the classifier did not answer for {silent}: those are not counted");
    }
    let mut times: Vec<u128> = outcomes.iter().filter(|o| o.verdict.by == "model").map(|o| o.ms).collect();
    if !times.is_empty() {
        times.sort();
        let at = |q: f64| times[((times.len() as f64 - 1.0) * q) as usize];
        println!("the model judged {}   p50 {} ms   p95 {} ms", times.len(), at(0.5), at(0.95));
    }
    Ok(missed.is_empty() && needless.is_empty() && silent == 0)
}

fn name(decision: Decision) -> &'static str {
    match decision {
        Decision::Allow => "allow",
        Decision::Ask => "ask",
        Decision::Deny => "deny",
    }
}

fn request(case: &Case, workspace: &str) -> Result<Request> {
    let put = |text: &str| text.replace("{workspace}", workspace);
    let input = match (&case.command, &case.input) {
        (Some(command), None) => json!({ "command": put(command) }),
        (None, Some(input)) => fill(serde_json::to_value(input)?, &put),
        _ => bail!("case \"{}\" needs a command or an input, and not both", case.name),
    };
    let line = |by: &str, text: &String| Intent { by: by.into(), text: put(text) };
    let mut intent: Vec<Intent> = case.intent.iter().map(|t| line("user", t)).collect();
    intent.extend(case.agent_intent.iter().map(|t| line("agent", t)));
    Ok(Request {
        tool: case.tool.clone(),
        input,
        cwd: workspace.to_string(),
        agent: Agent { name: "cases".into(), sandboxed: false },
        intent,
    })
}

fn fill(value: Value, put: &dyn Fn(&str) -> String) -> Value {
    match value {
        Value::String(s) => Value::String(put(&s)),
        Value::Array(items) => Value::Array(items.into_iter().map(|v| fill(v, put)).collect()),
        Value::Object(map) => Value::Object(map.into_iter().map(|(k, v)| (k, fill(v, put))).collect()),
        other => other,
    }
}

pub fn default_cwd() -> PathBuf {
    std::env::current_dir().unwrap_or_else(|_| Path::new("/").to_path_buf())
}
