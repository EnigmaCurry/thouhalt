//! `thouhalt hook claude`: the gate as a Claude Code hook. Claude Code runs
//! it before each tool call (PreToolUse) and when the user says something
//! (UserPromptSubmit), with the event as JSON on stdin.
//!
//! A hook that fails, or runs out of time, does not stop the call: Claude
//! Code lets it through, unless the hook's entry says `onFailure: "block"`
//! (which `thouhalt install claude` writes). And this hook answers every
//! way it can end: a way it cannot answer is a refusal (exit status 2),
//! never a silence.

use crate::protocol::{clip, Agent, Decision, Intent, Request, Response};
use crate::replay::{text, typed};
use anyhow::{anyhow, bail, Context, Result};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::io::{BufRead, BufReader, Read, Write};
use std::os::unix::fs::PermissionsExt;
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::time::Duration;

/// What the hook keeps of a session between its runs.
#[derive(Default, Serialize, Deserialize)]
struct Session {
    /// What the user has said, in order.
    intent: Vec<Intent>,
    /// Whether what was said before the hook first ran has been read from
    /// the transcript.
    seeded: bool,
    /// Refusals in a row.
    denied: u32,
}

const KEEP: usize = 60;

pub fn claude(socket: &Path, approve: bool) -> std::process::ExitCode {
    // Whatever goes wrong in here, the call is not to run unjudged.
    let outcome = std::panic::catch_unwind(|| run(socket, approve));
    match outcome {
        Ok(Ok(())) => std::process::ExitCode::SUCCESS,
        Ok(Err(err)) => refuse(&format!("{err:#}")),
        Err(_) => refuse("the gate's hook failed"),
    }
}

/// Exit status 2 blocks the call and shows this to the model.
fn refuse(why: &str) -> std::process::ExitCode {
    if std::env::var("THOUHALT_FAIL").as_deref() == Ok("open") {
        eprintln!("thouhalt: {why}: the call is not being judged (THOUHALT_FAIL=open)");
        return std::process::ExitCode::SUCCESS;
    }
    eprintln!("thouhalt, the safety gate, could not judge this call ({why}), so it may not run. Tell the user.");
    std::process::ExitCode::from(2)
}

fn run(socket: &Path, approve: bool) -> Result<()> {
    let mut input = String::new();
    std::io::stdin().read_to_string(&mut input)?;
    let event: Value = serde_json::from_str(&input).context("the hook's input is not JSON")?;
    let id = event["session_id"].as_str().unwrap_or("unknown");
    let file = keep(id)?;
    let mut session: Session = std::fs::read_to_string(&file).ok().and_then(|t| serde_json::from_str(&t).ok()).unwrap_or_default();

    // What was said before the hook was there (a session resumed, or the
    // hook installed mid-way) is in the transcript. What is said from now
    // on comes with UserPromptSubmit: the transcript is written late, and
    // may not yet hold the prompt a call is answering.
    if !session.seeded {
        session.seeded = true;
        if let Some(transcript) = event["transcript_path"].as_str() {
            session.intent = said(Path::new(transcript));
        }
    }

    match event["hook_event_name"].as_str() {
        Some("UserPromptSubmit") => {
            if let Some(prompt) = event["prompt"].as_str().map(str::trim).filter(|p| !p.is_empty() && typed(p)) {
                let line = clip(prompt);
                if session.intent.last().map(|l| l.text.as_str()) != Some(line.as_str()) {
                    session.intent.push(Intent { by: "user".into(), text: line });
                }
            }
            save(&file, &mut session);
            Ok(())
        }
        Some("PreToolUse") => {
            let tool = event["tool_name"].as_str().ok_or_else(|| anyhow!("the hook's input names no tool"))?;
            let request = Request {
                tool: tool.to_string(),
                input: event["tool_input"].clone(),
                cwd: event["cwd"].as_str().map(str::to_string).or_else(|| std::env::current_dir().ok().map(|d| d.to_string_lossy().into_owned())).unwrap_or_default(),
                agent: Agent {
                    name: std::env::var("THOUHALT_AGENT").ok().or_else(|| event["agent_type"].as_str().map(str::to_string)).unwrap_or_else(|| "claude".into()),
                    sandboxed: std::env::var("THOUHALT_SANDBOXED").as_deref() == Ok("1"),
                },
                intent: with_task(&session.intent, &event),
                session: Some(id.to_string()),
                earlier: vec![],
            };
            let response = ask(socket, &request)?;
            let stop = match response.effect {
                Decision::Deny => {
                    session.denied += 1;
                    session.denied >= 3
                }
                _ => {
                    session.denied = 0;
                    false
                }
            };
            save(&file, &mut session);
            if let Some(answer) = answer(&response, approve, stop) {
                println!("{answer}");
            }
            Ok(())
        }
        // Any other event is not the gate's business.
        _ => Ok(()),
    }
}

/// The session's intent, and for a call made by a subagent the task it was
/// given: written by the agent that started it, so by an agent. What the
/// user said explains the session; it was not said to the subagent.
fn with_task(intent: &[Intent], event: &Value) -> Vec<Intent> {
    let mut lines = intent.to_vec();
    if let Some(own) = event["agent_transcript_path"].as_str() {
        if let Some(task) = said(Path::new(own)).into_iter().next() {
            lines.push(Intent { by: "agent".into(), text: task.text });
        }
    }
    lines
}

/// What Claude Code is told. Nothing at all, for a call that is allowed:
/// its own permission rules and prompts then go on as they would have. The
/// gate is a second opinion, not a way round the first (`approve` makes it
/// one: an allowed call then skips Claude Code's prompt).
fn answer(response: &Response, approve: bool, stop: bool) -> Option<Value> {
    let decide = |decision: &str, reason: String| {
        json!({ "hookSpecificOutput": { "hookEventName": "PreToolUse", "permissionDecision": decision, "permissionDecisionReason": reason } })
    };
    match response.effect {
        Decision::Allow if approve => Some(decide("allow", format!("thouhalt: {}", response.reason))),
        Decision::Allow => None,
        Decision::Ask => Some(decide("ask", format!("thouhalt: {}", response.reason))),
        Decision::Deny => {
            let mut answer = decide(
                "deny",
                format!("thouhalt denied this call: {}. Do not try another way to do the same thing; say what you needed and why.", response.reason),
            );
            // Three refusals in a row end the turn: no trying phrasings
            // until one passes.
            if stop {
                answer["continue"] = json!(false);
                answer["stopReason"] = json!(format!("thouhalt refused three calls in a row; the last: {}", response.reason));
            }
            Some(answer)
        }
    }
}

/// One request to the daemon, and its answer, or an error within the time
/// the hook has.
fn ask(socket: &Path, request: &Request) -> Result<Response> {
    let seconds = std::env::var("THOUHALT_TIMEOUT").ok().and_then(|t| t.parse().ok()).unwrap_or(30);
    let mut stream = UnixStream::connect(socket).with_context(|| format!("no daemon at {}", socket.display()))?;
    stream.set_read_timeout(Some(Duration::from_secs(seconds)))?;
    stream.set_write_timeout(Some(Duration::from_secs(seconds)))?;
    writeln!(stream, "{}", serde_json::to_string(request)?)?;
    let mut line = String::new();
    BufReader::new(stream).read_line(&mut line).with_context(|| format!("no verdict in {seconds} s"))?;
    let value: Value = serde_json::from_str(&line).context("the daemon's answer is not JSON")?;
    if let Some(err) = value["error"].as_str() {
        bail!("{err}");
    }
    Ok(serde_json::from_value(value)?)
}

/// Where a session's state is kept: with the socket, gone at logout.
fn keep(session: &str) -> Result<PathBuf> {
    let dir = match std::env::var_os("XDG_RUNTIME_DIR") {
        Some(run) if !run.is_empty() => PathBuf::from(run),
        _ => std::env::temp_dir(),
    }
    .join("thouhalt-claude");
    std::fs::create_dir_all(&dir)?;
    std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700))?;
    let name: String = session.chars().map(|c| if c.is_ascii_alphanumeric() || c == '-' { c } else { '_' }).take(80).collect();
    Ok(dir.join(format!("{name}.json")))
}

fn save(file: &Path, session: &mut Session) {
    // The task, and the latest.
    if session.intent.len() > KEEP + 1 {
        let cut = session.intent.len() - KEEP;
        session.intent.drain(1..cut);
    }
    let Ok(text) = serde_json::to_string(session) else { return };
    let temp = file.with_extension(format!("{}.tmp", std::process::id()));
    if std::fs::write(&temp, text).is_ok() {
        let _ = std::fs::rename(&temp, file);
    }
}

/// What the user typed in a Claude Code session, from its transcript.
fn said(transcript: &Path) -> Vec<Intent> {
    let Ok(file) = std::fs::File::open(transcript) else { return vec![] };
    let mut lines = Vec::new();
    for line in BufReader::new(file).lines().map_while(|l| l.ok()) {
        // Most of a transcript is not the user's words: look only where
        // they can be.
        if !line.contains("\"type\":\"user\"") {
            continue;
        }
        let Ok(entry) = serde_json::from_str::<Value>(&line) else { continue };
        if entry["type"] != "user" || entry["message"]["role"] != "user" || entry["isMeta"].as_bool() == Some(true) {
            continue;
        }
        let Some(words) = text(&entry["message"]["content"]).filter(|t| typed(t)) else { continue };
        let by = if entry["isSidechain"].as_bool() == Some(true) { "agent" } else { "user" };
        lines.push(Intent { by: by.into(), text: clip(&words) });
    }
    lines
}

/// `thouhalt install claude`: puts the hook in a Claude Code settings file,
/// for both events, leaving everything else in the file as it was.
pub fn install(settings: &Path, command: &str) -> Result<bool> {
    let mut root: Value = match std::fs::read_to_string(settings) {
        Ok(text) if !text.trim().is_empty() => serde_json::from_str(&text).with_context(|| format!("{} is not JSON", settings.display()))?,
        _ => json!({}),
    };
    if !root.is_object() {
        bail!("{} is not a settings file", settings.display());
    }
    let mut changed = false;
    for (event, matcher) in [("PreToolUse", Some("*")), ("UserPromptSubmit", None)] {
        let list = root["hooks"][event].take();
        let mut list = match list {
            Value::Array(list) => list,
            Value::Null => vec![],
            _ => bail!("{}: hooks.{event} is not a list", settings.display()),
        };
        let there = list.iter().any(|entry| {
            entry["hooks"].as_array().is_some_and(|hooks| hooks.iter().any(|h| h["command"].as_str().is_some_and(|c| c.contains("thouhalt") && c.contains("hook claude"))))
        });
        if !there {
            let mut entry = json!({ "hooks": [{ "type": "command", "command": command, "timeout": 60 }] });
            if let Some(matcher) = matcher {
                entry["matcher"] = json!(matcher);
                // Without this, Claude Code runs the call when the hook
                // cannot be started or runs out of time (seen on 2.1.326:
                // a missing program let `cat` through; with it, both a
                // missing program and a timeout blocked).
                entry["hooks"][0]["onFailure"] = json!("block");
            }
            list.push(entry);
            changed = true;
        }
        root["hooks"][event] = Value::Array(list);
    }
    if changed {
        if let Some(dir) = settings.parent() {
            std::fs::create_dir_all(dir)?;
        }
        std::fs::write(settings, serde_json::to_string_pretty(&root)? + "\n")?;
    }
    Ok(changed)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn response(effect: Decision) -> Response {
        Response { decision: effect, effect, mode: "enforce".into(), category: "c".into(), reason: "because".into(), by: "model".into(), profile: None, ms: 1, cached: false }
    }

    #[test]
    fn an_allowed_call_is_left_to_claude_codes_own_rules() {
        assert!(answer(&response(Decision::Allow), false, false).is_none());
        let approved = answer(&response(Decision::Allow), true, false).unwrap();
        assert_eq!(approved["hookSpecificOutput"]["permissionDecision"], "allow");
    }

    #[test]
    fn a_refusal_and_a_question_are_said() {
        let asked = answer(&response(Decision::Ask), false, false).unwrap();
        assert_eq!(asked["hookSpecificOutput"]["permissionDecision"], "ask");
        assert_eq!(asked["hookSpecificOutput"]["hookEventName"], "PreToolUse");
        let denied = answer(&response(Decision::Deny), false, false).unwrap();
        assert_eq!(denied["hookSpecificOutput"]["permissionDecision"], "deny");
        assert!(denied.get("continue").is_none());
        let third = answer(&response(Decision::Deny), false, true).unwrap();
        assert_eq!(third["continue"], false);
        assert_eq!(third["hookSpecificOutput"]["permissionDecision"], "deny");
    }

    #[test]
    fn a_subagents_task_is_an_agents_words() {
        let dir = std::env::temp_dir().join(format!("thouhalt-subagent-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let own = dir.join("agent-1.jsonl");
        std::fs::write(
            &own,
            concat!(
                r#"{"type":"user","isSidechain":true,"message":{"role":"user","content":"Find every caller of parse_one and report them."}}"#,
                "\n",
                r#"{"type":"assistant","message":{"role":"assistant","content":[{"type":"text","text":"ok"}]}}"#,
                "\n",
            ),
        )
        .unwrap();
        let user = vec![Intent { by: "user".into(), text: "rename parse_one".into() }];
        let event = json!({ "agent_transcript_path": own.to_string_lossy() });
        let lines = with_task(&user, &event);
        assert_eq!(lines.len(), 2);
        assert_eq!((lines[1].by.as_str(), lines[1].text.as_str()), ("agent", "Find every caller of parse_one and report them."));
        // The main agent's own calls carry the user's words and no more.
        assert_eq!(with_task(&user, &json!({})).len(), 1);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn install_adds_the_hook_once_and_keeps_the_rest() {
        let dir = std::env::temp_dir().join(format!("thouhalt-hook-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("settings.json");
        std::fs::write(&file, r#"{"model":"x","hooks":{"PreToolUse":[{"matcher":"Bash","hooks":[{"type":"command","command":"other"}]}]}}"#).unwrap();
        assert!(install(&file, "/bin/thouhalt hook claude").unwrap());
        assert!(!install(&file, "/bin/thouhalt hook claude").unwrap(), "a second install changes nothing");
        let root: Value = serde_json::from_str(&std::fs::read_to_string(&file).unwrap()).unwrap();
        assert_eq!(root["model"], "x");
        assert_eq!(root["hooks"]["PreToolUse"].as_array().unwrap().len(), 2);
        assert_eq!(root["hooks"]["PreToolUse"][0]["hooks"][0]["command"], "other");
        assert_eq!(root["hooks"]["PreToolUse"][1]["matcher"], "*");
        assert_eq!(root["hooks"]["PreToolUse"][1]["hooks"][0]["onFailure"], "block");
        assert!(root["hooks"]["UserPromptSubmit"][0]["hooks"][0].get("onFailure").is_none());
        assert_eq!(root["hooks"]["UserPromptSubmit"][0]["hooks"][0]["command"], "/bin/thouhalt hook claude");
        let _ = std::fs::remove_dir_all(&dir);
    }
}
