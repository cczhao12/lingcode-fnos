use serde_json::{json, Value};
use std::fs;
use std::io::Write;
use std::path::Path;
use std::sync::Mutex;
use std::time::{SystemTime, UNIX_EPOCH};

pub fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

pub fn ts_string() -> String {
    // Human-readable UTC timestamp without pulling in chrono.
    let secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let (days, rem) = (secs / 86400, secs % 86400);
    let (y, m, d) = civil_from_days(days as i64);
    format!(
        "{:04}-{:02}-{:02}T{:02}:{:02}:{:02}Z",
        y,
        m,
        d,
        rem / 3600,
        (rem % 3600) / 60,
        rem % 60
    )
}

fn civil_from_days(z: i64) -> (i64, u32, u32) {
    let z = z + 719468;
    let era = if z >= 0 { z } else { z - 146096 } / 146097;
    let doe = (z - era * 146097) as u64;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146096) / 365;
    let y = yoe as i64 + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    (if m <= 2 { y + 1 } else { y }, m, d)
}

pub fn app_log(msg: &str) {
    eprintln!("[{}] {}", ts_string(), msg);
}

pub struct AuditLog {
    pub path: std::path::PathBuf,
    lock: Mutex<()>,
}

impl AuditLog {
    pub fn new(logs_dir: &Path) -> Self {
        let _ = fs::create_dir_all(logs_dir);
        AuditLog {
            path: logs_dir.join("audit.log"),
            lock: Mutex::new(()),
        }
    }

    pub fn write(&self, mut entry: Value, secret: Option<&str>) {
        let _g = self.lock.lock();
        // Redact configured API key everywhere in the JSON payload.
        if let Some(sec) = secret {
            if !sec.is_empty() {
                redact_value(&mut entry, sec);
            }
        }
        entry["ts"] = json!(ts_string());
        entry["ts_ms"] = json!(now_ms());
        let mut line = serde_json::to_string(&entry).unwrap_or_else(|_| "{}".into());
        if let Some(sec) = secret {
            if !sec.is_empty() {
                line = line.replace(sec, "***");
            }
        }
        // Rotate when file exceeds 20 MiB.
        if let Ok(md) = fs::metadata(&self.path) {
            if md.len() > 20 * 1024 * 1024 {
                let rotated = self.path.with_extension("log.1");
                let _ = fs::rename(&self.path, rotated);
            }
        }
        if let Ok(mut f) = fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&self.path)
        {
            let _ = f.write_all(line.as_bytes());
            let _ = f.write_all(b"\n");
        }
    }
}

fn redact_value(v: &mut Value, secret: &str) {
    match v {
        Value::String(s) => {
            if s.contains(secret) {
                *s = s.replace(secret, "***");
            }
        }
        Value::Array(a) => {
            for x in a {
                redact_value(x, secret);
            }
        }
        Value::Object(o) => {
            for (_, x) in o.iter_mut() {
                redact_value(x, secret);
            }
        }
        _ => {}
    }
}

/// Extract a concise target description (command / path / args) from a tool call.
pub fn tool_target(_tool: &str, args: &Value) -> String {
    if let Some(cmd) = args.get("command").and_then(|v| v.as_str()) {
        return truncate(cmd, 8000);
    }
    for key in ["path", "file_path", "filePath", "url"] {
        if let Some(p) = args.get(key).and_then(|v| v.as_str()) {
            return truncate(p, 2000);
        }
    }
    truncate(&args.to_string(), 4000)
}

fn truncate(s: &str, max: usize) -> String {
    if s.chars().count() <= max {
        s.to_string()
    } else {
        let mut out: String = s.chars().take(max).collect();
        out.push_str("…(truncated)");
        out
    }
}

/// Tool name comparison helper (Ling reports "Bash", rules use lowercase).
pub fn tool_key(name: &str) -> String {
    name.to_lowercase()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn redaction_and_target() {
        let mut v = json!({"command": "curl -H 'Authorization: Bearer sk-secret123' x", "nested": ["sk-secret123"]});
        redact_value(&mut v, "sk-secret123");
        assert!(!v.to_string().contains("sk-secret123"));
        assert!(v.to_string().contains("***"));
        assert_eq!(tool_target("Bash", &json!({"command": "ls -la"})), "ls -la");
        assert_eq!(tool_target("Read", &json!({"path": "/etc/hosts"})), "/etc/hosts");
        assert_eq!(tool_key("Bash"), "bash");
    }

    #[test]
    fn ts_format() {
        let s = ts_string();
        assert_eq!(s.len(), 20);
        assert!(s.ends_with('Z'));
    }
}
