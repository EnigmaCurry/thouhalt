//! `thouhalt log`: the verdicts, one a line.

use anyhow::{bail, Context, Result};
use chrono::{DateTime, Duration, Local};
use serde_json::Value;
use std::fs::File;
use std::io::{BufRead, BufReader, Seek, SeekFrom};
use std::path::Path;

pub struct Filter {
    pub decision: Option<String>,
    pub agent: Option<String>,
    pub by: Option<String>,
    pub since: Option<String>,
    pub json: bool,
    pub follow: bool,
}

pub fn show(path: &Path, filter: &Filter) -> Result<()> {
    let since = filter.since.as_deref().map(ago).transpose()?;
    let file = File::open(path).with_context(|| format!("no verdicts yet at {}", path.display()))?;
    let mut reader = BufReader::new(file);
    let mut line = String::new();
    loop {
        line.clear();
        if reader.read_line(&mut line)? == 0 {
            if !filter.follow {
                return Ok(());
            }
            std::thread::sleep(std::time::Duration::from_millis(250));
            // A line still being written is read again from its start.
            let at = reader.stream_position()?;
            reader.seek(SeekFrom::Start(at))?;
            continue;
        }
        if !line.ends_with('\n') {
            let back = line.len() as i64;
            reader.seek(SeekFrom::Current(-back))?;
            std::thread::sleep(std::time::Duration::from_millis(100));
            continue;
        }
        let Ok(entry) = serde_json::from_str::<Value>(&line) else { continue };
        if wanted(&entry, filter, since) {
            if filter.json {
                print!("{line}");
            } else {
                println!("{}", row(&entry));
            }
        }
    }
}

fn wanted(entry: &Value, filter: &Filter, since: Option<DateTime<Local>>) -> bool {
    let is = |want: &Option<String>, have: &Value| want.as_deref().is_none_or(|w| have.as_str() == Some(w));
    if !is(&filter.decision, &entry["response"]["decision"]) {
        return false;
    }
    if !is(&filter.agent, &entry["request"]["agent"]["name"]) || !is(&filter.by, &entry["response"]["by"]) {
        return false;
    }
    match (since, entry["ts"].as_str().and_then(|t| DateTime::parse_from_rfc3339(t).ok())) {
        (Some(since), Some(ts)) => ts >= since,
        (Some(_), None) => false,
        (None, _) => true,
    }
}

/// `30m`, `6h`, `1d`: that long ago.
fn ago(text: &str) -> Result<DateTime<Local>> {
    let (number, unit) = text.split_at(text.len().saturating_sub(1));
    let n: i64 = number.parse().with_context(|| format!("--since {text}: use a number and m, h or d (30m, 6h, 1d)"))?;
    let span = match unit {
        "m" => Duration::minutes(n),
        "h" => Duration::hours(n),
        "d" => Duration::days(n),
        _ => bail!("--since {text}: use a number and m, h or d (30m, 6h, 1d)"),
    };
    Ok(Local::now() - span)
}

fn row(entry: &Value) -> String {
    let text = |v: &Value| v.as_str().unwrap_or("").to_string();
    let time = entry["ts"].as_str().and_then(|t| t.get(11..19)).unwrap_or("");
    let (request, response) = (&entry["request"], &entry["response"]);
    let agent = match request["agent"]["name"].as_str() {
        Some(name) if !name.is_empty() => name,
        _ => "-",
    };
    format!(
        "{time}  {agent:<10} {tool:<6} {what:<44} {decision:<5} {by}: {reason}",
        tool = clip(&text(&request["tool"]), 6),
        what = clip(&what(request), 44),
        decision = text(&response["decision"]),
        by = if response["cached"] == true { "model, kept".to_string() } else { text(&response["by"]) },
        reason = text(&response["reason"]),
    )
}

/// The part of a call worth showing: the command, or the path.
pub fn what(request: &Value) -> String {
    let input = &request["input"];
    for key in ["command", "path", "file_path", "filePath", "notebook_path", "pattern", "url"] {
        if let Some(s) = input[key].as_str() {
            return s.split_whitespace().collect::<Vec<_>>().join(" ");
        }
    }
    if input.is_null() { String::new() } else { input.to_string() }
}

fn clip(text: &str, width: usize) -> String {
    if text.chars().count() <= width {
        text.to_string()
    } else {
        let mut out: String = text.chars().take(width - 1).collect();
        out.push('…');
        out
    }
}
