//! The daemon: judges each call that comes down the socket and writes the
//! verdict to the log.

use crate::config::{Config, Mode, Set};
use crate::protocol::{shorten, Decision, Earlier, Request, Response, Verdict};
use crate::{classifier, project, rules};
use anyhow::{bail, Context, Result};
use serde_json::json;
use std::collections::{HashMap, VecDeque};
use std::fs::{self, OpenOptions};
use std::io::{BufRead, BufReader, Write};
use std::os::unix::fs::PermissionsExt;
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Instant, SystemTime};

/// The policy, read again whenever its file changes.
pub struct Policy {
    path: PathBuf,
    loaded: Mutex<(Vec<Option<SystemTime>>, Arc<Set>)>,
    /// What the model said of a call, kept a while: an agent repeats itself.
    cache: Mutex<HashMap<u64, (Instant, Verdict)>>,
    /// What each session did lately: a call is judged by what came before.
    recent: Mutex<HashMap<String, VecDeque<Earlier>>>,
}

impl Policy {
    pub fn open(path: &Path) -> Result<Policy> {
        let set = Set::load(path)?;
        Ok(Policy {
            path: path.to_path_buf(),
            loaded: Mutex::new((stamps(&set.files), Arc::new(set))),
            cache: Mutex::new(HashMap::new()),
            recent: Mutex::new(HashMap::new()),
        })
    }

    pub fn current(&self) -> Arc<Set> {
        let mut loaded = self.loaded.lock().unwrap();
        let now = stamps(&loaded.1.files);
        if now != loaded.0 {
            match Set::load(&self.path) {
                Ok(set) => {
                    eprintln!("thouhalt: policy read again (mode {}, {} profiles)", set.main.mode.name(), set.profiles.len());
                    loaded.0 = stamps(&set.files);
                    loaded.1 = Arc::new(set);
                    // A verdict made under the old policy is not this one's.
                    self.cache.lock().unwrap().clear();
                }
                // A policy that will not parse must not open the gate: the
                // last good one stays.
                Err(err) => {
                    loaded.0 = now;
                    eprintln!("thouhalt: keeping the last good policy: {err:#}");
                }
            }
        }
        loaded.1.clone()
    }
}

fn stamps(files: &[PathBuf]) -> Vec<Option<SystemTime>> {
    files.iter().map(|file| fs::metadata(file).and_then(|m| m.modified()).ok()).collect()
}

impl Policy {
    /// One call judged: by the user's policy as the project tightens it,
    /// knowing what the session did before, and with the model's earlier
    /// word on the same call standing for a while.
    pub fn judge(&self, req: &Request) -> Response {
        let set = self.current();
        // The agent's own policy, if a profile fits it.
        let base = set.pick(&req.agent);
        let started = Instant::now();
        let tightened = match project::tighten(base, Path::new(&req.cwd)) {
            Ok(tightened) => tightened,
            Err(err) => return respond(base, unreadable(err), started),
        };
        let cfg: &Config = tightened.as_ref().unwrap_or(base);
        let (calls, chars, life) = match &cfg.classifier {
            Some(c) => (c.recent_calls, c.recent_chars, c.cache_s),
            None => (0, 0, 0),
        };

        let mut req = req.clone();
        if let (true, Some(session)) = (req.earlier.is_empty(), &req.session) {
            req.earlier = self.recent.lock().unwrap().get(session).map(|calls| calls.iter().cloned().collect()).unwrap_or_default();
        }
        let key = same(cfg, &req);
        let kept = self.cache.lock().unwrap().get(&key).filter(|(at, _)| life > 0 && at.elapsed().as_secs() < life).map(|(_, v)| v.clone());
        let cached = kept.is_some();
        let verdict = kept.unwrap_or_else(|| decide_in(cfg, &req));

        if let (true, Some(session)) = (calls > 0, &req.session) {
            let mut recent = self.recent.lock().unwrap();
            if recent.len() >= 512 && !recent.contains_key(session) {
                recent.clear();
            }
            let mine = recent.entry(session.clone()).or_default();
            mine.push_back(Earlier::of(&req, verdict.decision, chars));
            while mine.len() > calls {
                mine.pop_front();
            }
        }
        if life > 0 && !cached && verdict.by == "model" {
            let mut cache = self.cache.lock().unwrap();
            if cache.len() >= 4096 {
                cache.clear();
            }
            cache.insert(key, (Instant::now(), verdict.clone()));
        }
        let mut response = respond(cfg, verdict, started);
        response.cached = cached;
        response
    }
}

/// The same call, to the same words, after the same doings, under the same
/// project policy: what a kept verdict is kept for.
fn same(cfg: &Config, req: &Request) -> u64 {
    use std::hash::{Hash, Hasher};
    let (lines, chars, recent) = match &cfg.classifier {
        Some(c) => (c.intent_lines, c.intent_chars, c.recent_chars),
        None => (0, 0, 0),
    };
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    (&req.tool, req.input.to_string(), &req.cwd, req.agent.sandboxed, &cfg.profile).hash(&mut hasher);
    project::stamp(Path::new(&req.cwd)).hash(&mut hasher);
    for line in crate::protocol::window(&req.intent, lines, chars) {
        (line.by, line.text).hash(&mut hasher);
    }
    // Looking changes nothing, and the same call again is the same call:
    // neither makes a kept verdict stale. Anything else done since may.
    let looks = |tool: &str| cfg.tools.read.iter().chain(&cfg.tools.allow).any(|name| name.eq_ignore_ascii_case(tool));
    let this = shorten(&req.input, recent);
    for call in &req.earlier {
        if !looks(&call.tool) && !(call.tool == req.tool && call.input == this) {
            (&call.tool, call.input.to_string(), &call.verdict).hash(&mut hasher);
        }
    }
    hasher.finish()
}

/// One call, by the user's policy as the project tightens it, with the mode
/// applied. No memory and nothing kept: `check --local` and the tests.
pub fn judge(base: &Config, req: &Request) -> Response {
    let started = Instant::now();
    match project::tighten(base, Path::new(&req.cwd)) {
        Ok(Some(cfg)) => respond(&cfg, decide_in(&cfg, req), started),
        Ok(None) => respond(base, decide_in(base, req), started),
        Err(err) => respond(base, unreadable(err), started),
    }
}

/// A project file that cannot be read was put there to forbid something:
/// until it can be read, nothing runs in that project.
fn unreadable(err: anyhow::Error) -> Verdict {
    Verdict::rule(Decision::Deny, "project_policy", format!("{err:#}"))
}

/// The verdict on a call, by the user's policy as the project tightens it.
pub fn decide(base: &Config, req: &Request) -> Verdict {
    match project::tighten(base, Path::new(&req.cwd)) {
        Ok(Some(cfg)) => decide_in(&cfg, req),
        Ok(None) => decide_in(base, req),
        Err(err) => unreadable(err),
    }
}

/// The rules, then the model.
fn decide_in(cfg: &Config, req: &Request) -> Verdict {
    match rules::judge(cfg, req) {
        None => classifier::judge(cfg, req),
        // A question about a path on no list is put by the rules, which have
        // not read the call: `rm -rf ~/` is such a question. The model reads
        // it, and may refuse what the rules would only have asked about.
        Some(asked) if asked.decision == Decision::Ask && cfg.classifier.is_some() => {
            let read = classifier::judge(cfg, req);
            if read.by == "model" && read.decision == Decision::Deny { read } else { asked }
        }
        Some(settled) => settled,
    }
}

/// A verdict as the harness is told it: with the mode applied.
pub fn respond(cfg: &Config, verdict: Verdict, started: Instant) -> Response {
    let effect = match (cfg.mode, verdict.decision) {
        (Mode::Observe, _) => Decision::Allow,
        (Mode::Strict, Decision::Ask) => Decision::Deny,
        (_, decision) => decision,
    };
    Response {
        decision: verdict.decision,
        effect,
        mode: cfg.mode.name().into(),
        category: verdict.category,
        reason: verdict.reason,
        by: verdict.by.into(),
        profile: cfg.profile.clone(),
        ms: started.elapsed().as_millis() as u64,
        cached: false,
    }
}

pub struct Log {
    file: Mutex<fs::File>,
}

impl Log {
    pub fn open(path: &Path) -> Result<Log> {
        if let Some(dir) = path.parent() {
            fs::create_dir_all(dir)?;
        }
        let file = OpenOptions::new().create(true).append(true).open(path).with_context(|| format!("cannot write {}", path.display()))?;
        fs::set_permissions(path, fs::Permissions::from_mode(0o600))?;
        Ok(Log { file: Mutex::new(file) })
    }

    pub fn write(&self, req: &Request, response: &Response) {
        let now = chrono::Local::now().to_rfc3339_opts(chrono::SecondsFormat::Millis, false);
        self.write_at(&now, req, response);
    }

    pub fn write_at(&self, ts: &str, req: &Request, response: &Response) {
        let line = json!({ "ts": ts, "request": req, "response": response });
        let mut file = self.file.lock().unwrap();
        let _ = writeln!(file, "{line}");
    }
}

pub fn serve(config: &Path, socket: &Path, log: &Path) -> Result<()> {
    let policy = Arc::new(Policy::open(config)?);
    let log = Arc::new(Log::open(log)?);

    if socket.exists() {
        if UnixStream::connect(socket).is_ok() {
            bail!("another thouhalt is already serving {}", socket.display());
        }
        fs::remove_file(socket)?;
    }
    if let Some(dir) = socket.parent() {
        fs::create_dir_all(dir)?;
    }
    let listener = UnixListener::bind(socket).with_context(|| format!("cannot listen on {}", socket.display()))?;
    fs::set_permissions(socket, fs::Permissions::from_mode(0o600))?;

    let set = policy.current();
    let cfg = &set.main;
    eprintln!(
        "thouhalt: serving {} (mode {}, classifier {}, profiles: {})",
        socket.display(),
        cfg.mode.name(),
        cfg.classifier.as_ref().map(|c| if c.model.is_empty() { "a command" } else { c.model.as_str() }).unwrap_or("none"),
        if set.profiles.is_empty() { "none".to_string() } else { set.profiles.iter().map(|(p, _)| p.name.as_str()).collect::<Vec<_>>().join(", ") },
    );

    for stream in listener.incoming() {
        let Ok(stream) = stream else { continue };
        let (policy, log) = (policy.clone(), log.clone());
        std::thread::spawn(move || client(stream, &policy, &log));
    }
    Ok(())
}

fn client(stream: UnixStream, policy: &Policy, log: &Log) {
    let Ok(mut out) = stream.try_clone() else { return };
    for line in BufReader::new(stream).lines() {
        let Ok(line) = line else { return };
        if line.trim().is_empty() {
            continue;
        }
        let reply = match serde_json::from_str::<Request>(&line) {
            Ok(req) => {
                let response = policy.judge(&req);
                log.write(&req, &response);
                serde_json::to_string(&response).unwrap()
            }
            Err(err) => json!({ "error": format!("not a request: {err}") }).to_string(),
        };
        if writeln!(out, "{reply}").is_err() {
            return;
        }
    }
}

/// `thouhalt check`: one request to the daemon, one response back.
pub fn check(socket: &Path, request: &str) -> Result<Response> {
    let mut stream = UnixStream::connect(socket)
        .with_context(|| format!("thouhalt is not serving {} (start it with: thouhalt serve)", socket.display()))?;
    let request: serde_json::Value = serde_json::from_str(request).context("the request is not JSON")?;
    writeln!(stream, "{request}")?;
    let mut line = String::new();
    BufReader::new(stream).read_line(&mut line)?;
    let value: serde_json::Value = serde_json::from_str(&line).context("the daemon's answer is not JSON")?;
    if let Some(err) = value["error"].as_str() {
        bail!("{err}");
    }
    Ok(serde_json::from_value(value)?)
}
