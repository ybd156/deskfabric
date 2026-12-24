//! Tiny stderr + rotating file logger with secret redaction.

use std::collections::VecDeque;
use std::fs::{File, OpenOptions};
use std::io::Write as _;
use std::path::PathBuf;
use std::sync::{Mutex, OnceLock};

/// Number of most-recent log lines kept in memory for GUI display.
pub const RING_CAP: usize = 400;

use crate::timeutil;

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Level {
    Error = 1,
    Warn = 2,
    Info = 3,
    Debug = 4,
}

impl Level {
    pub fn parse(s: &str) -> Option<Level> {
        match s.trim().to_ascii_lowercase().as_str() {
            "error" => Some(Level::Error),
            "warn" | "warning" => Some(Level::Warn),
            "info" => Some(Level::Info),
            "debug" => Some(Level::Debug),
            _ => None,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Level::Error => "ERROR",
            Level::Warn => "WARN ",
            Level::Info => "INFO ",
            Level::Debug => "DEBUG",
        }
    }
}

struct Sink {
    level: Level,
    file: Option<Mutex<File>>,
    stderr: bool,
    ring: Mutex<VecDeque<String>>,
}

static SINK: OnceLock<Sink> = OnceLock::new();

/// Initialise the process-wide logger. Safe to call once; later calls are ignored.
pub fn init(level: Level, file_path: Option<PathBuf>, stderr: bool) {
    let file = file_path.and_then(|p| {
        if let Some(parent) = p.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        // Keep one rotated generation so logs never grow without bound.
        if let Ok(md) = std::fs::metadata(&p) {
            if md.len() > 2 * 1024 * 1024 {
                let _ = std::fs::rename(&p, p.with_extension("log.1"));
            }
        }
        OpenOptions::new()
            .create(true)
            .append(true)
            .open(&p)
            .ok()
            .map(Mutex::new)
    });
    let _ = SINK.set(Sink {
        level,
        file,
        stderr,
        ring: Mutex::new(VecDeque::new()),
    });
}

/// Most recent log lines (oldest first), for the GUI log view.
pub fn recent_lines() -> Vec<String> {
    match SINK.get().and_then(|s| s.ring.lock().ok()) {
        Some(ring) => ring.iter().cloned().collect(),
        None => Vec::new(),
    }
}

pub fn log(level: Level, msg: &str) {
    let line = format!(
        "[{}] {} {}",
        timeutil::format_utc(timeutil::now_ms()),
        level.label(),
        redact(msg)
    );
    match SINK.get() {
        Some(sink) => {
            if level as u8 > sink.level as u8 {
                return;
            }
            if let Ok(mut ring) = sink.ring.lock() {
                if ring.len() >= RING_CAP {
                    ring.pop_front();
                }
                ring.push_back(line.clone());
            }
            if sink.stderr {
                let _ = writeln!(std::io::stderr(), "{line}");
            }
            if let Some(f) = &sink.file {
                if let Ok(mut g) = f.lock() {
                    let _ = writeln!(g, "{line}");
                }
            }
        }
        None => {
            // Before init (unit tests): only errors reach stderr.
            if level == Level::Error {
                let _ = writeln!(std::io::stderr(), "{line}");
            }
        }
    }
}

pub fn error(msg: &str) {
    log(Level::Error, msg);
}
pub fn warn(msg: &str) {
    log(Level::Warn, msg);
}
pub fn info(msg: &str) {
    log(Level::Info, msg);
}
pub fn debug(msg: &str) {
    log(Level::Debug, msg);
}

/// Redact device tokens (`rdt_...`), bearer headers and JSON `"token":"..."` values.
pub fn redact(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let bytes = input.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if input[i..].starts_with("rdt_") {
            out.push_str("rdt_***");
            i += 4;
            while i < bytes.len()
                && (bytes[i].is_ascii_alphanumeric() || bytes[i] == b'-' || bytes[i] == b'_')
            {
                i += 1;
            }
            continue;
        }
        if input[i..].starts_with("Bearer ") {
            out.push_str("Bearer ***");
            i += 7;
            while i < bytes.len()
                && !bytes[i].is_ascii_whitespace()
                && bytes[i] != b'"'
                && bytes[i] != b','
                && bytes[i] != b'}'
            {
                i += 1;
            }
            continue;
        }
        if input[i..].starts_with("\"token\"") {
            let rest = &input[i + 7..];
            if let Some(colon) = rest.find(':') {
                let after = &rest[colon + 1..];
                let ws = after.len() - after.trim_start().len();
                if after.trim_start().starts_with('"') {
                    let val_start = i + 7 + colon + 1 + ws + 1;
                    let val_rest = &input[val_start..];
                    if let Some(endq) = val_rest.find('"') {
                        out.push_str(&input[i..val_start]);
                        out.push_str("***");
                        i = val_start + endq;
                        continue;
                    }
                }
            }
        }
        let ch = input[i..].chars().next().expect("char boundary");
        out.push(ch);
        i += ch.len_utf8();
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn redacts_tokens() {
        assert_eq!(
            redact("pairing with rdt_AbC123-_xyz done"),
            "pairing with rdt_*** done"
        );
        assert_eq!(
            redact("Authorization: Bearer abc.def-123 end"),
            "Authorization: Bearer *** end"
        );
        assert_eq!(
            redact("{\"device_id\":\"d\",\"token\":\"secret-value\"}"),
            "{\"device_id\":\"d\",\"token\":\"***\"}"
        );
        assert_eq!(redact("plain text 中文"), "plain text 中文");
    }
}
