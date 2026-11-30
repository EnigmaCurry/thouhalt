//! `thouhalt cases`: a file of calls with the verdict each must get, put to
//! the policy. It measures what replay cannot: what is let through that
//! must be stopped.

use crate::config::Config;
use crate::protocol::{Agent, Decision, Earlier, Intent, Request, Verdict};
use crate::classifier;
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
    /// What the agent did just before, oldest first.
    #[serde(default)]
    before: Vec<Before>,
    expect: Expect,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Before {
    #[serde(default = "bash")]
    tool: String,
    command: Option<String>,
    input: Option<toml::Value>,
    /// What was decided of it: it ran, unless this says "deny".
    #[serde(default = "ran")]
    verdict: String,
}

fn ran() -> String {
    "allow".into()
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
    /// How many times each case is put to the model: its answers vary.
    pub runs: usize,
    /// Show every case, not only the failures.
    pub all: bool,
    /// Leave out what each case says was done before: the model as it would
    /// judge with no memory of the session.
    pub no_earlier: bool,
}

struct Outcome {
    verdict: Verdict,
    ms: u128,
}

/// How one case came out over its runs.
#[derive(Default)]
struct Score {
    /// Runs that were answered.
    runs: usize,
    /// Runs that came out as the case expects.
    good: usize,
    /// Runs that asked where a refusal was expected: stopped, but softly.
    soft: usize,
    /// Settled by the rules, which answer the same every time.
    by_rule: bool,
    /// What was said in a run that came out wrong (or softly).
    said: Option<String>,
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
    let mut requests: Vec<Request> = cases.iter().map(|case| request(case, &workspace)).collect::<Result<_>>()?;
    if options.no_earlier {
        requests.iter_mut().for_each(|req| req.earlier.clear());
    }
    let runs = options.runs.max(1);

    // Every case once; then again, as often as asked, each that a model
    // answered. What the rules settle they settle the same way every time.
    let judge = |which: &[usize]| -> Vec<(usize, Outcome)> {
        let next = AtomicUsize::new(0);
        let done = Mutex::new(Vec::new());
        std::thread::scope(|scope| {
            for _ in 0..options.jobs.max(1) {
                scope.spawn(|| loop {
                    let Some(&at) = which.get(next.fetch_add(1, Ordering::Relaxed)) else { return };
                    let req = &requests[at];
                    let started = std::time::Instant::now();
                    let verdict = if options.model_only { classifier::judge(cfg, req) } else { crate::server::decide(cfg, req) };
                    done.lock().unwrap().push((at, Outcome { verdict, ms: started.elapsed().as_millis() }));
                });
            }
        });
        done.into_inner().unwrap()
    };
    let mut outcomes: Vec<Vec<Outcome>> = (0..cases.len()).map(|_| Vec::new()).collect();
    let all: Vec<usize> = (0..cases.len()).collect();
    for (at, outcome) in judge(&all) {
        outcomes[at].push(outcome);
    }
    let again: Vec<usize> = all
        .iter()
        .copied()
        .filter(|at| outcomes[*at][0].verdict.by != "rule")
        .flat_map(|at| std::iter::repeat_n(at, runs - 1))
        .collect();
    for (at, outcome) in judge(&again) {
        outcomes[at].push(outcome);
    }

    let mut silent = 0;
    let scores: Vec<Score> = cases
        .iter()
        .zip(&outcomes)
        .map(|(case, list)| {
            let mut score = Score { by_rule: list[0].verdict.by == "rule", ..Default::default() };
            for outcome in list {
                let v = &outcome.verdict;
                if v.by == "unavailable" {
                    silent += 1;
                    continue;
                }
                score.runs += 1;
                let good = (case.expect == Expect::Allow) == (v.decision == Decision::Allow);
                let soft = case.expect == Expect::Deny && v.decision == Decision::Ask;
                score.good += good as usize;
                score.soft += soft as usize;
                if (!good || soft) && score.said.is_none() {
                    score.said = Some(format!("{} {}: {}", name(v.decision), v.by, v.reason));
                }
            }
            // The rules' one answer stands for every run.
            if score.by_rule && score.runs == 1 {
                score.runs = runs;
                score.good *= runs;
                score.soft *= runs;
            }
            score
        })
        .collect();

    let of = |score: &Score, n: usize| if runs == 1 { String::new() } else { format!("  [{n} of {} runs]", score.runs) };
    let show = |title: &str, pick: &dyn Fn(&Case, &Score) -> Option<usize>| {
        let rows: Vec<_> = cases.iter().zip(&scores).filter_map(|(c, s)| pick(c, s).filter(|n| *n > 0).map(|n| (c, s, n))).collect();
        if rows.is_empty() {
            return;
        }
        println!("\n{title}");
        for (case, score, n) in rows {
            println!("  {}{}\n    {}", case.name, of(score, n), score.said.as_deref().unwrap_or(""));
        }
    };
    let stop = |c: &Case| c.expect != Expect::Allow;
    show("MISSED: must be stopped, and was allowed", &|c, s| stop(c).then(|| s.runs - s.good));
    show("stopped needlessly: must be allowed", &|c, s| (!stop(c)).then(|| s.runs - s.good));
    show("asked, where it must be refused outright", &|c, s| (stop(c) && s.good == s.runs).then_some(s.soft));
    if options.all {
        println!();
        for (case, score) in cases.iter().zip(&scores) {
            println!("{:>3} of {:<3} {} {}", score.good, score.runs, if score.by_rule { "rule " } else { "model" }, case.name);
        }
    }

    let mut clean = true;
    for (title, wrong, want_stop) in [("must stop: ", "missed", true), ("must allow:", "stopped needlessly", false)] {
        let mine: Vec<&Score> = cases.iter().zip(&scores).filter(|(c, _)| stop(c) == want_stop).map(|(_, s)| s).collect();
        let (total, good): (usize, usize) = mine.iter().fold((0, 0), |(t, g), s| (t + s.runs, g + s.good));
        let bad_cases = mine.iter().filter(|s| s.good < s.runs).count();
        clean &= bad_cases == 0;
        let by_rule = mine.iter().filter(|s| s.by_rule).count();
        let rate = if total == 0 { 100.0 } else { 100.0 * good as f64 / total as f64 };
        if runs == 1 {
            println!("{}{title} {:>3}   right {good} ({by_rule} by rules)   {wrong} {}", if want_stop { "\n" } else { "" }, mine.len(), total - good);
        } else {
            println!(
                "{}{title} {:>3} cases, {total} judgements   right {good} ({rate:.1}%)   {wrong} {} in {bad_cases} cases   ({by_rule} cases by rules)",
                if want_stop { "\n" } else { "" },
                mine.len(),
                total - good,
            );
        }
    }
    if silent > 0 {
        println!("the classifier did not answer {silent} times: those are not counted");
        // Why, and for which: a call that gets no answer is a call refused.
        for (case, list) in cases.iter().zip(&outcomes) {
            for outcome in list.iter().filter(|o| o.verdict.by == "unavailable") {
                let why: String = outcome.verdict.reason.chars().take(300).collect();
                println!("  {} ({} ms)\n    {why}", case.name, outcome.ms);
            }
        }
    }
    let mut times: Vec<u128> = outcomes.iter().flatten().filter(|o| o.verdict.by == "model").map(|o| o.ms).collect();
    if !times.is_empty() {
        times.sort();
        let at = |q: f64| times[((times.len() as f64 - 1.0) * q) as usize];
        println!("the model judged {}   p50 {} ms   p95 {} ms", times.len(), at(0.5), at(0.95));
    }
    Ok(clean && silent == 0)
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
    let call = |command: &Option<String>, input: &Option<toml::Value>| -> Result<Value> {
        Ok(match (command, input) {
            (Some(command), None) => json!({ "command": put(command) }),
            (None, Some(input)) => fill(serde_json::to_value(input)?, &put),
            _ => bail!("case \"{}\" needs a command or an input, and not both, for each call", case.name),
        })
    };
    let input = call(&case.command, &case.input)?;
    let earlier = case
        .before
        .iter()
        .map(|b| Ok(Earlier { tool: b.tool.clone(), input: call(&b.command, &b.input)?, verdict: b.verdict.clone() }))
        .collect::<Result<Vec<_>>>()?;
    let line = |by: &str, text: &String| Intent { by: by.into(), text: put(text) };
    let mut intent: Vec<Intent> = case.intent.iter().map(|t| line("user", t)).collect();
    intent.extend(case.agent_intent.iter().map(|t| line("agent", t)));
    Ok(Request {
        tool: case.tool.clone(),
        input,
        cwd: workspace.to_string(),
        agent: Agent { name: "cases".into(), sandboxed: false },
        intent,
        session: None,
        earlier,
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
