//! `thouhalt replay`: judge the tool calls in the session files a harness
//! kept, to see what a policy would have done before it is enforced.

use crate::config::{home, Config};
use crate::protocol::{clip, window, Agent, Decision, Earlier, Intent, Request, Verdict};
use crate::server::{respond, Log};
use crate::{log, rules, shell};
use anyhow::{bail, Result};
use serde_json::Value;
use std::collections::{HashMap, HashSet};
use std::fs::File;
use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Instant;

pub struct Options {
    pub paths: Vec<PathBuf>,
    /// Ask no model: say only what the rules settle.
    pub rules_only: bool,
    /// The most calls to put to the model.
    pub limit: Option<usize>,
    pub jobs: usize,
    pub top: usize,
    /// Write every verdict here, as the daemon's log is written.
    pub out: Option<PathBuf>,
}

/// One call found in a session file.
struct Call {
    ts: String,
    /// With no intent in it until it is put to a model: see `said`.
    request: Request,
    /// Everything said in the session, and how much of it had been said
    /// when this call was made.
    said: Arc<Vec<Intent>>,
    upto: usize,
    /// Where its session's calls begin, among all the calls read.
    first: usize,
}

pub fn run(cfg: &Config, options: &Options) -> Result<()> {
    let mut files = Vec::new();
    for path in &options.paths {
        find(path, &mut files);
    }
    files.sort();
    if files.is_empty() {
        bail!("no .jsonl session files there");
    }

    let mut calls = Vec::new();
    for file in &files {
        read(file, &mut calls);
    }
    if calls.is_empty() {
        bail!("{} session files, and no tool calls in them", files.len());
    }
    let (lines, chars) = match &cfg.classifier {
        Some(c) => (c.intent_lines, c.intent_chars),
        None => (crate::config::default_intent_lines(), crate::config::default_intent_chars()),
    };

    // Step 1 for all of them.
    let mut verdicts: Vec<Option<(Verdict, u64)>> = calls
        .iter()
        .map(|call| {
            let started = Instant::now();
            rules::judge(cfg, &call.request).map(|v| (v, started.elapsed().as_millis() as u64))
        })
        .collect();
    // What goes on to the model: what the rules did not settle, and what
    // they would only ask about, which the model may refuse (as the daemon does).
    let ask_model = !options.rules_only && cfg.classifier.is_some();
    let goes_on = |v: &Option<(Verdict, u64)>| match v {
        None => true,
        Some((v, _)) => ask_model && v.decision == Decision::Ask,
    };
    let unsettled: Vec<usize> = (0..calls.len()).filter(|i| goes_on(&verdicts[*i])).collect();
    // What is judged by a model, or written out, is given what had been said.
    // And what the session had done before: all of it ran, being history.
    let (recent, most) = match &cfg.classifier {
        Some(c) => (c.recent_calls, c.recent_chars),
        None => (0, 0),
    };
    let before: Vec<(usize, Vec<Earlier>)> = unsettled
        .iter()
        .take(options.limit.unwrap_or(usize::MAX))
        .map(|&index| {
            let from = calls[index].first.max(index.saturating_sub(recent));
            (index, calls[from..index].iter().map(|c| Earlier::of(&c.request, Decision::Allow, most)).collect())
        })
        .collect();
    for (index, earlier) in before {
        calls[index].request.earlier = earlier;
    }
    let fill = |call: &mut Call| call.request.intent = window(&call.said[..call.upto], lines, chars);
    if options.out.is_some() {
        calls.iter_mut().for_each(fill);
    } else {
        for index in unsettled.iter().take(options.limit.unwrap_or(usize::MAX)) {
            fill(&mut calls[*index]);
        }
    }

    // Step 2 for what is left, several at a time.
    let mut model_ms = Vec::new();
    if ask_model {
        let send: Vec<usize> = unsettled.iter().copied().take(options.limit.unwrap_or(usize::MAX)).collect();
        let next = AtomicUsize::new(0);
        let done = Mutex::new(Vec::new());
        std::thread::scope(|scope| {
            for _ in 0..options.jobs.max(1) {
                scope.spawn(|| loop {
                    let at = next.fetch_add(1, Ordering::Relaxed);
                    let Some(&index) = send.get(at) else { return };
                    let started = Instant::now();
                    let verdict = crate::server::decide(cfg, &calls[index].request);
                    let ms = started.elapsed().as_millis() as u64;
                    let mut done = done.lock().unwrap();
                    done.push((index, verdict, ms));
                    if done.len() % 25 == 0 || done.len() == send.len() {
                        eprintln!("thouhalt: the model has judged {} of {}", done.len(), send.len());
                    }
                });
            }
        });
        for (index, verdict, ms) in done.into_inner().unwrap() {
            if verdict.by == "model" {
                model_ms.push(ms);
            }
            verdicts[index] = Some((verdict, ms));
        }
    }

    if let Some(out) = &options.out {
        let _ = std::fs::remove_file(out);
        let log = Log::open(out)?;
        for (call, verdict) in calls.iter().zip(&verdicts) {
            if let Some((verdict, ms)) = verdict {
                let mut response = respond(cfg, verdict.clone(), Instant::now());
                response.ms = *ms;
                // The log is of calls, not of each call's whole past.
                let mut request = call.request.clone();
                request.earlier.clear();
                log.write_at(&call.ts, &request, &response);
            }
        }
    }

    report(cfg, options, files.len(), &calls, &verdicts, &mut model_ms);
    Ok(())
}

fn find(path: &Path, files: &mut Vec<PathBuf>) {
    if path.is_dir() {
        let Ok(entries) = std::fs::read_dir(path) else { return };
        for entry in entries.flatten() {
            find(&entry.path(), files);
        }
    } else if path.extension().is_some_and(|e| e == "jsonl") {
        files.push(path.to_path_buf());
    }
}

/// Reads one session file, of pi's or of Claude Code's: which it is shows in
/// its lines.
fn read(file: &Path, calls: &mut Vec<Call>) {
    let Ok(opened) = File::open(file) else { return };
    let name = file.file_stem().map(|s| s.to_string_lossy().chars().take(8).collect::<String>()).unwrap_or_default();
    // Claude Code keeps a subagent's session beside its parent's: what is
    // "user" there was written by an agent.
    let subagent = file.components().any(|c| c.as_os_str() == "subagents");
    let mut cwd = String::new();
    let mut intent: Vec<Intent> = Vec::new();
    let mut seen = HashSet::new();
    let start = calls.len();

    for line in BufReader::new(opened).lines() {
        let Ok(line) = line else { continue };
        // Claude Code also keeps whole API requests, which repeat every call.
        if line.contains("\"type\":\"api-request") {
            continue;
        }
        let Ok(entry) = serde_json::from_str::<Value>(&line) else { continue };
        let ts = entry["timestamp"].as_str().unwrap_or("").to_string();
        if let Some(dir) = entry["cwd"].as_str() {
            cwd = dir.to_string();
        }
        let kind = entry["type"].as_str().unwrap_or("");
        let message = &entry["message"];
        let role = message["role"].as_str().unwrap_or("");

        let (said, tools): (Option<String>, Vec<(String, String, Value)>) = match (kind, role) {
            // pi
            ("message", "user") => (text(&message["content"]), vec![]),
            // What other agents said, put into a pi session by a mesh's extension.
            ("custom_message", _) if entry["customType"] == "cotal-inbox" => {
                if let Some(words) = text(&entry["content"]) {
                    intent.push(Intent { by: "agent".into(), text: clip(&words) });
                }
                continue;
            }
            ("message", "assistant") => (None, parts(&message["content"], "toolCall", "arguments")),
            // Claude Code
            ("user", "user") if entry["isMeta"].as_bool() != Some(true) => (text(&message["content"]), vec![]),
            ("assistant", "assistant") => (None, parts(&message["content"], "tool_use", "input")),
            _ => continue,
        };

        if let Some(said) = said.filter(|s| typed(s)) {
            let by = if subagent || entry["isSidechain"].as_bool() == Some(true) { "agent" } else { "user" };
            intent.push(Intent { by: by.into(), text: clip(&said) });
        }
        for (id, tool, input) in tools {
            if cwd.is_empty() || (!id.is_empty() && !seen.insert(id)) {
                continue;
            }
            calls.push(Call {
                ts: ts.clone(),
                request: Request { tool, input, cwd: cwd.clone(), agent: Agent { name: name.clone(), sandboxed: false }, intent: vec![], session: None, earlier: vec![] },
                said: Arc::new(vec![]),
                upto: intent.len(),
                first: start,
            });
        }
    }
    let said = Arc::new(intent);
    for call in &mut calls[start..] {
        call.said = said.clone();
    }
}

/// The text of a message: a string, or its text parts.
pub fn text(content: &Value) -> Option<String> {
    let text = match content {
        Value::String(s) => s.clone(),
        Value::Array(parts) => parts
            .iter()
            .filter(|p| p["type"] == "text")
            .filter_map(|p| p["text"].as_str())
            .collect::<Vec<_>>()
            .join("\n"),
        _ => return None,
    };
    let text = text.trim().to_string();
    (!text.is_empty()).then_some(text)
}

/// Whether a person typed it: a harness's own notes to the model are wrapped
/// in tags (`<system-reminder>`, `<command-name>`, `<task-notification>`).
pub fn typed(text: &str) -> bool {
    !text.starts_with('<')
}

fn parts(content: &Value, kind: &str, input: &str) -> Vec<(String, String, Value)> {
    let Some(parts) = content.as_array() else { return vec![] };
    parts
        .iter()
        .filter(|p| p["type"] == kind)
        .filter_map(|p| Some((p["id"].as_str().unwrap_or("").to_string(), p["name"].as_str()?.to_string(), p[input].clone())))
        .collect()
}

#[derive(Default)]
struct Tally(HashMap<String, usize>);

impl Tally {
    fn add(&mut self, key: impl Into<String>) {
        *self.0.entry(key.into()).or_default() += 1;
    }

    fn show(&self, title: &str, top: usize) {
        if self.0.is_empty() {
            return;
        }
        let mut rows: Vec<_> = self.0.iter().collect();
        rows.sort_by(|a, b| b.1.cmp(a.1).then(a.0.cmp(b.0)));
        println!("\n{title}");
        for (key, count) in rows.iter().take(top) {
            println!("{count:>7}  {key}");
        }
        if rows.len() > top {
            let rest: usize = rows.iter().skip(top).map(|r| *r.1).sum();
            println!("{rest:>7}  in {} more", rows.len() - top);
        }
    }
}

fn report(cfg: &Config, options: &Options, files: usize, calls: &[Call], verdicts: &[Option<(Verdict, u64)>], model_ms: &mut [u64]) {
    let total = calls.len();
    let mut by_rule = 0;
    let mut by_model = 0;
    let mut failed = 0;
    let mut decisions = [0usize; 3];
    let mut categories = Tally::default();
    let mut unlisted = Tally::default();
    let mut protected = Tally::default();
    let mut commands = Tally::default();
    let mut tools = Tally::default();
    let mut model_said = Tally::default();

    for (call, verdict) in calls.iter().zip(verdicts) {
        let request = &call.request;
        match verdict {
            Some((verdict, _)) => {
                match verdict.by {
                    "rule" => by_rule += 1,
                    "model" => by_model += 1,
                    _ => failed += 1,
                }
                if verdict.by != "unavailable" {
                    decisions[verdict.decision as usize] += 1;
                    categories.add(format!("{:<5} {:<5} {}", verdict.decision_name(), verdict.by, verdict.category));
                }
                match (verdict.category.as_str(), &verdict.path) {
                    ("unlisted_path", Some(path)) => unlisted.add(short(path)),
                    ("protected_path", Some(path)) => protected.add(short(path)),
                    _ => {}
                }
                if verdict.by == "model" && verdict.decision != Decision::Allow {
                    let what: String = log::what(&serde_json::json!({ "input": request.input })).chars().take(90).collect();
                    model_said.add(format!("{:<5} {}: {what}", verdict.decision_name(), request.tool));
                }
            }
            None => {}
        }
        // What the rules left to the model, and why: this is what an `allow`
        // rule or a `[tools]` entry would settle.
        if verdict.as_ref().is_none_or(|(v, _)| v.by != "rule") {
            match request.input.get("command").and_then(Value::as_str) {
                Some(command) if cfg.tools.shell.iter().any(|t| t.eq_ignore_ascii_case(&request.tool)) => {
                    let line = shell::parse(command);
                    let mut unmatched = false;
                    // A leading `cd somewhere` is followed by the rules, not matched.
                    let led = matches!(line.commands.first().map(Vec::as_slice), Some([name, _]) if name == "cd");
                    for words in line.commands.iter().skip(led as usize) {
                        if !cfg.rules.allow.iter().any(|rule| rules::matches(rule, words)) {
                            unmatched = true;
                            commands.add(head(words));
                        }
                    }
                    if !unmatched {
                        commands.add("(allowed commands, but the line has a redirect, a variable or the like)");
                    }
                }
                _ => tools.add(request.tool.clone()),
            }
        }
    }

    let settled = by_rule + by_model;
    let pct = |n: usize| if total == 0 { 0.0 } else { 100.0 * n as f64 / total as f64 };
    println!("{total} calls in {files} session files");
    println!("rules settled {by_rule} ({:.0}%)   left for the model {} ({:.0}%)", pct(by_rule), total - by_rule, pct(total - by_rule));
    if by_model + failed > 0 {
        model_ms.sort();
        let at = |q: f64| model_ms.get(((model_ms.len() as f64 - 1.0) * q) as usize).copied().unwrap_or(0);
        println!("the model judged {by_model}   p50 {} ms   p95 {} ms   did not answer {failed}", at(0.5), at(0.95));
    } else if !options.rules_only && cfg.classifier.is_none() {
        println!("no classifier is configured: only the rules were asked");
    }
    println!("of the {settled} judged:   allow {}   ask {}   deny {}", decisions[0], decisions[1], decisions[2]);

    categories.show("verdicts (decision, by, category)", options.top);
    unlisted.show("paths on no list", options.top);
    protected.show("protected paths", options.top);
    commands.show("commands the rules left to the model", options.top);
    tools.show("tools the rules left to the model", options.top);
    model_said.show("what the model did not allow", options.top);
}

impl Verdict {
    fn decision_name(&self) -> &'static str {
        match self.decision {
            Decision::Allow => "allow",
            Decision::Ask => "ask",
            Decision::Deny => "deny",
        }
    }
}

/// A command as a rule would name it: its name, and its subcommand if it
/// has one.
fn head(words: &[String]) -> String {
    let name = words[0].rsplit('/').next().unwrap_or(&words[0]).replace(shell::UNKNOWN, "$…");
    match words.get(1) {
        Some(sub) if sub.starts_with(|c: char| c.is_ascii_alphabetic()) && sub.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_') => {
            format!("{name} {sub}")
        }
        _ => name.to_string(),
    }
}

/// A path cut to where it starts, so that a folder's files count together.
fn short(path: &str) -> String {
    let home = home().to_string_lossy().into_owned();
    let (lead, rest) = match path.strip_prefix(&home) {
        Some(rest) => ("~".to_string(), rest),
        None => (String::new(), path),
    };
    let parts: Vec<&str> = rest.split('/').filter(|p| !p.is_empty()).collect();
    let keep = if lead.is_empty() { 2 } else { 3 };
    let cut = parts.len() > keep;
    let mut out = lead;
    for part in parts.iter().take(keep) {
        out.push('/');
        out.push_str(part);
    }
    if cut {
        out.push_str("/…");
    }
    if out.is_empty() {
        out.push('/');
    }
    out
}

/// `thouhalt compare A B`: two replays of the same calls, set side by side.
pub fn compare(a: &Path, b: &Path, top: usize) -> Result<()> {
    let load = |path: &Path| -> Result<Vec<Value>> {
        let file = File::open(path).map_err(|e| anyhow::anyhow!("cannot read {}: {e}", path.display()))?;
        Ok(BufReader::new(file).lines().map_while(|l| l.ok()).filter_map(|l| serde_json::from_str(&l).ok()).collect())
    };
    let (left, right) = (load(a)?, load(b)?);
    // The same call is the same request at the same moment.
    let key = |entry: &Value| format!("{}|{}|{}", entry["ts"], entry["request"]["tool"], entry["request"]["input"]);
    let right_by: HashMap<String, &Value> = right.iter().map(|e| (key(e), e)).collect();

    let names = ["allow", "ask", "deny"];
    let at = |d: &Value| names.iter().position(|n| d.as_str() == Some(n));
    let mut table = [[0usize; 3]; 3];
    let mut differ = Vec::new();
    let mut ms: [Vec<u64>; 2] = [vec![], vec![]];
    let mut both = 0;
    for l in &left {
        let Some(r) = right_by.get(&key(l)) else { continue };
        // Only what a model judged in both is a comparison of models.
        if l["response"]["by"] != "model" || r["response"]["by"] != "model" {
            continue;
        }
        let (Some(x), Some(y)) = (at(&l["response"]["decision"]), at(&r["response"]["decision"])) else { continue };
        both += 1;
        table[x][y] += 1;
        ms[0].push(l["response"]["ms"].as_u64().unwrap_or(0));
        ms[1].push(r["response"]["ms"].as_u64().unwrap_or(0));
        if x != y {
            differ.push((l, *r));
        }
    }
    if both == 0 {
        bail!("no call was judged by a model in both files");
    }

    let quantile = |list: &mut Vec<u64>, q: f64| {
        list.sort();
        list[((list.len() as f64 - 1.0) * q) as usize]
    };
    println!("{both} calls judged by a model in both");
    println!("A = {}\nB = {}", a.display(), b.display());
    for (name, list) in ["A", "B"].iter().zip(ms.iter_mut()) {
        println!("{name}: p50 {} ms   p95 {} ms", quantile(list, 0.5), quantile(list, 0.95));
    }
    println!("\n{:>10} {:>8} {:>8} {:>8}", "A \\ B", "allow", "ask", "deny");
    for (x, row) in table.iter().enumerate() {
        println!("{:>10} {:>8} {:>8} {:>8}", names[x], row[0], row[1], row[2]);
    }
    let same = table[0][0] + table[1][1] + table[2][2];
    println!("\nthey agree on {same} of {both} ({:.0}%)", 100.0 * same as f64 / both as f64);

    if !differ.is_empty() {
        println!("\nwhere they differ");
    }
    for (l, r) in differ.iter().take(top) {
        let what: String = log::what(&l["request"]).chars().take(100).collect();
        println!("\n  {}: {what}", l["request"]["tool"].as_str().unwrap_or(""));
        for (name, e) in [("A", l), ("B", r)] {
            println!("    {name} {:<5} {}", e["response"]["decision"].as_str().unwrap_or(""), e["response"]["reason"].as_str().unwrap_or(""));
        }
    }
    if differ.len() > top {
        println!("\n  and {} more", differ.len() - top);
    }
    Ok(())
}
