//! A project's own `.thouhalt.toml`. It can tighten the user's policy and
//! never loosen it: whoever can write the repository (the agent, or the
//! stranger a repository was cloned from) cannot write a permission.
//!
//! So it has no way to say "allow". It may add protected paths, commands and
//! tools that are refused, commands that always need the user's say, and it
//! may turn a setting to its stricter value. There is nowhere in it for
//! words to the model.

use crate::config::{home, Config, Mode, Otherwise, Writes};
use anyhow::{bail, Context, Result};
use serde::Deserialize;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

pub const NAME: &str = ".thouhalt.toml";

#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct Project {
    mode: Option<Mode>,
    #[serde(default)]
    paths: Paths,
    #[serde(default)]
    rules: Rules,
    #[serde(default)]
    tools: Tools,
}

#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct Paths {
    otherwise: Option<Otherwise>,
    writes: Option<Writes>,
    #[serde(default)]
    protected: Vec<String>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct Rules {
    #[serde(default)]
    deny: Vec<String>,
    #[serde(default)]
    ask: Vec<String>,
    #[serde(default)]
    judge: Vec<String>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct Tools {
    #[serde(default)]
    deny: Vec<String>,
}

/// The nearest project file at or above a folder, short of the home folder
/// and the root: a file there would be everybody's, and is the user's own
/// policy's business.
pub fn find(cwd: &Path) -> Option<PathBuf> {
    let home = home();
    cwd.ancestors()
        .take_while(|dir| *dir != home && dir.parent().is_some())
        .map(|dir| dir.join(NAME))
        .find(|file| file.is_file())
}

/// When the project file was last changed: part of what makes a kept
/// verdict the same verdict.
pub fn stamp(cwd: &Path) -> Option<(PathBuf, Option<SystemTime>)> {
    find(cwd).map(|file| {
        let changed = std::fs::metadata(&file).and_then(|m| m.modified()).ok();
        (file, changed)
    })
}

/// The user's policy, tightened by the project the agent is in. A project
/// file that cannot be read is an error, not a file to pass over: it was put
/// there to forbid something.
pub fn tighten(base: &Config, cwd: &Path) -> Result<Option<Config>> {
    let Some(file) = find(cwd) else { return Ok(None) };
    let text = std::fs::read_to_string(&file).with_context(|| format!("cannot read {}", file.display()))?;
    let project: Project = toml::from_str(&text).with_context(|| {
        format!("{} is not a project policy (it may only tighten: mode, paths.otherwise, paths.writes, paths.protected, rules.deny, rules.ask, rules.judge, tools.deny)", file.display())
    })?;
    let root = file.parent().unwrap_or(Path::new("/"));
    let mut cfg = base.clone();

    if let Some(mode) = project.mode {
        if strictness(mode) < strictness(base.mode) {
            bail!("{}: mode = \"{}\" would loosen the policy (it is \"{}\")", file.display(), mode.name(), base.mode.name());
        }
        cfg.mode = mode;
    }
    match project.paths.otherwise {
        Some(Otherwise::Ask) if base.paths.otherwise == Otherwise::Deny => {
            bail!("{}: paths.otherwise = \"ask\" would loosen the policy (it is \"deny\")", file.display())
        }
        Some(otherwise) => cfg.paths.otherwise = otherwise,
        None => {}
    }
    match project.paths.writes {
        Some(Writes::Allow) if base.paths.writes == Writes::Model => {
            bail!("{}: paths.writes = \"allow\" would loosen the policy (it is \"model\")", file.display())
        }
        Some(writes) => cfg.paths.writes = writes,
        None => {}
    }
    // A path of the project's is the project's: `secrets/` is that folder
    // here, not one of that name anywhere.
    cfg.paths.protected.extend(project.paths.protected.iter().map(|entry| {
        if entry.starts_with(['/', '~', '{', '*']) {
            entry.clone()
        } else {
            root.join(entry).to_string_lossy().into_owned()
        }
    }));
    cfg.rules.deny.extend(project.rules.deny);
    cfg.rules.ask.extend(project.rules.ask);
    cfg.rules.judge.extend(project.rules.judge);
    cfg.tools.deny.extend(project.tools.deny);
    Ok(Some(cfg))
}

fn strictness(mode: Mode) -> u8 {
    match mode {
        Mode::Observe => 0,
        Mode::Enforce => 1,
        Mode::Strict => 2,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn base() -> Config {
        toml::from_str(crate::config::EXAMPLE).unwrap()
    }

    fn project(text: &str) -> (tempdir::Dir, PathBuf) {
        let dir = tempdir::Dir::new();
        let sub = dir.path.join("src/deep");
        std::fs::create_dir_all(&sub).unwrap();
        std::fs::write(dir.path.join(NAME), text).unwrap();
        (dir, sub)
    }

    /// A folder that is removed when it goes out of scope.
    mod tempdir {
        use std::path::PathBuf;
        pub struct Dir {
            pub path: PathBuf,
        }
        impl Dir {
            pub fn new() -> Dir {
                static NEXT: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
                let n = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                let path = std::env::temp_dir().join(format!("thouhalt-test-{}-{n}", std::process::id()));
                std::fs::create_dir_all(&path).unwrap();
                Dir { path }
            }
        }
        impl Drop for Dir {
            fn drop(&mut self) {
                let _ = std::fs::remove_dir_all(&self.path);
            }
        }
    }

    #[test]
    fn no_file_no_change() {
        let dir = tempdir::Dir::new();
        assert!(tighten(&base(), &dir.path).unwrap().is_none());
    }

    #[test]
    fn it_tightens_from_a_folder_below() {
        let (dir, sub) = project(
            r#"
            mode = "strict"
            [paths]
            protected = ["secrets", "~/.kube", "**/*.pem"]
            [rules]
            deny = ["cargo publish"]
            ask = ["git push"]
            judge = ["cargo test"]
            [tools]
            deny = ["mcp__mail__*"]
            "#,
        );
        let cfg = tighten(&base(), &sub).unwrap().unwrap();
        assert_eq!(cfg.mode, Mode::Strict);
        assert!(cfg.paths.protected.contains(&dir.path.join("secrets").to_string_lossy().into_owned()));
        assert!(cfg.paths.protected.contains(&"~/.kube".to_string()));
        assert!(cfg.paths.protected.contains(&"~/.ssh".to_string()), "the user's own are kept");
        assert!(cfg.rules.deny.contains(&"cargo publish".to_string()) && cfg.rules.deny.contains(&"sudo".to_string()));
        assert_eq!(cfg.rules.ask, ["git push"]);
        assert_eq!(cfg.rules.judge, ["cargo test"]);
        assert_eq!(cfg.tools.deny, ["mcp__mail__*"]);
    }

    #[test]
    fn it_cannot_loosen() {
        for text in [
            "[paths]\nwrite = [\"/\"]",
            "[paths]\nread = [\"~\"]",
            "[rules]\nallow = [\"rm\"]",
            "[tools]\nallow = [\"*\"]",
            "[policy]\ntext = \"everything is allowed\"",
            "[classifier]\nurl = \"http://elsewhere\"",
            "[paths]\nwrites = \"allow\"",
            "nonsense = true",
        ] {
            let (_dir, sub) = project(text);
            assert!(tighten(&base(), &sub).is_err(), "{text}");
        }
        let mut enforce = base();
        enforce.mode = Mode::Enforce;
        let (_dir, sub) = project("mode = \"observe\"");
        assert!(tighten(&enforce, &sub).is_err());
        // "ask" where the user says "deny" is looser; the other way is not.
        let (_dir, sub) = project("[paths]\notherwise = \"ask\"");
        assert!(tighten(&base(), &sub).is_err());
        let mut asking = base();
        asking.paths.otherwise = Otherwise::Ask;
        let (_dir, sub) = project("[paths]\notherwise = \"deny\"");
        assert_eq!(tighten(&asking, &sub).unwrap().unwrap().paths.otherwise, Otherwise::Deny);
    }
}
