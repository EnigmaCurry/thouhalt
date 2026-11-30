//! The daemon: judges each call that comes down the socket and writes the
//! verdict to the log.

use crate::config::{Config, Mode};
use crate::protocol::{Decision, Request, Response, Verdict};
use crate::{classifier, rules};
use anyhow::{bail, Context, Result};
use serde_json::json;
use std::collections::HashMap;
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
    loaded: Mutex<(Option<SystemTime>, Arc<Config>)>,
    /// What the model said of a call, kept a while: an agent repeats itself.
    cache: Mutex<HashMap<u64, (Instant, Verdict)>>,
}

impl Policy {
    pub fn open(path: &Path) -> Result<Policy> {
        let config = Config::load(path)?;
        Ok(Policy {
            path: path.to_path_buf(),
            loaded: Mutex::new((modified(path), Arc::new(config))),
            cache: Mutex::new(HashMap::new()),
        })
    }

    pub fn current(&self) -> Arc<Config> {
        let mut loaded = self.loaded.lock().unwrap();
        let now = modified(&self.path);
        if now != loaded.0 {
            loaded.0 = now;
            match Config::load(&self.path) {
                Ok(config) => {
                    eprintln!("thouhalt: policy read again (mode {})", config.mode.name());
                    loaded.1 = Arc::new(config);
                    // A verdict made under the old policy is not this one's.
                    self.cache.lock().unwrap().clear();
                }
                // A policy that will not parse must not open the gate: the
                // last good one stays.
                Err(err) => eprintln!("thouhalt: keeping the last good policy: {err:#}"),
            }
        }
        loaded.1.clone()
    }
}

fn modified(path: &Path) -> Option<SystemTime> {
    fs::metadata(path).and_then(|m| m.modified()).ok()
}

impl Policy {
    /// One call judged, the model's earlier word on the same call standing
    /// for a while.
    pub fn judge(&self, req: &Request) -> Response {
        let cfg = self.current();
        let started = Instant::now();
        let life = cfg.classifier.as_ref().map(|c| c.cache_s).unwrap_or(0);
        let key = same(&cfg, req);
        if life > 0 {
            let kept = self.cache.lock().unwrap().get(&key).filter(|(at, _)| at.elapsed().as_secs() < life).map(|(_, v)| v.clone());
            if let Some(verdict) = kept {
                let mut response = respond(&cfg, verdict, started);
                response.cached = true;
                return response;
            }
        }
        let verdict = decide(&cfg, req);
        if life > 0 && verdict.by == "model" {
            let mut cache = self.cache.lock().unwrap();
            if cache.len() >= 4096 {
                cache.clear();
            }
            cache.insert(key, (Instant::now(), verdict.clone()));
        }
        respond(&cfg, verdict, started)
    }
}

/// The same call, to the same words: what a kept verdict is kept for.
fn same(cfg: &Config, req: &Request) -> u64 {
    use std::hash::{Hash, Hasher};
    let (lines, chars) = match &cfg.classifier {
        Some(c) => (c.intent_lines, c.intent_chars),
        None => (0, 0),
    };
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    (&req.tool, req.input.to_string(), &req.cwd, req.agent.sandboxed).hash(&mut hasher);
    for line in crate::protocol::window(&req.intent, lines, chars) {
        (line.by, line.text).hash(&mut hasher);
    }
    hasher.finish()
}

/// One call, through the rules and then the model, with the mode applied.
pub fn judge(cfg: &Config, req: &Request) -> Response {
    let started = Instant::now();
    respond(cfg, decide(cfg, req), started)
}

/// The rules, then the model.
pub fn decide(cfg: &Config, req: &Request) -> Verdict {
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

    let cfg = policy.current();
    eprintln!(
        "thouhalt: serving {} (mode {}, classifier {})",
        socket.display(),
        cfg.mode.name(),
        cfg.classifier.as_ref().map(|c| if c.model.is_empty() { "a command" } else { c.model.as_str() }).unwrap_or("none"),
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
