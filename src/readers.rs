//! Local usage adapters for Codex JSONL/ZST rollout logs and Antigravity SQLite DBs.
//! Only metering metadata is read and returned; prompt/response prose is never stored.

use std::collections::{BTreeSet, HashMap, HashSet};
use std::fs::{self, File};
use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use std::time::UNIX_EPOCH;

use anyhow::{bail, Context, Result};
use chrono::DateTime;
use percent_encoding::percent_decode_str;
use regex::Regex;
use rusqlite::{Connection, OpenFlags};
use serde_json::Value;
use url::Url;
use walkdir::WalkDir;

use crate::proto;

pub const UNKNOWN_MODEL: &str = "未知模型";
pub const UNKNOWN_PROJECT: &str = "未识别项目";

#[derive(Debug, Clone)]
pub struct Usage {
    pub timestamp: f64,
    pub model: String,
    pub project: String,
    pub session: String,
    pub fresh: u64,
    pub read: u64,
    pub write: u64,
    pub output: u64,
    pub reasoning: u64,
    pub approximate_date: bool,
    pub recorded_model: String,
}

fn uuid_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(r"(?i)[a-f0-9]{8}(?:-[a-f0-9]{4}){3}-[a-f0-9]{12}$").unwrap()
    })
}

fn safe_model_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"^[\w .()/:-]{1,100}$").unwrap())
}

fn drive_prefix_slash_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"^/[A-Za-z]:/").unwrap())
}

fn drive_prefix_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"^[A-Za-z]:[/\\]").unwrap())
}

fn placeholder_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"^model_placeholder_m(\d+)$").unwrap())
}

fn ag_paren_effort_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(r"\s*\((extra high|xhigh|high|medium|low)\)$").unwrap()
    })
}

fn ag_paren_other_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"\s*\([^)]*\)$").unwrap())
}

fn pbtxt_title_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r#"(?m)^\s*title:\s*("(?:[^"\\]|\\.)*")"#).unwrap())
}

pub fn truncate_chars(s: &str, max_chars: usize) -> String {
    s.chars().take(max_chars).collect()
}

pub fn parse_timestamp(value: Option<&Value>) -> Option<f64> {
    let raw = value?.as_str()?;
    if let Ok(dt) = DateTime::parse_from_rfc3339(raw) {
        let secs = dt.timestamp() as f64 + (dt.timestamp_subsec_nanos() as f64 / 1_000_000_000.0);
        if secs.is_finite() {
            return Some(secs);
        }
    }
    None
}

/// Normalize a local path string or `file://` URL, matching Python `os.path.normpath` behavior.
pub fn local_project(value: Option<&str>) -> String {
    let Some(raw) = value else {
        return String::new();
    };
    if raw.is_empty() || raw.contains('\0') {
        return String::new();
    }
    let mut s = raw.to_string();
    if s.starts_with("file://") {
        let Ok(url) = Url::parse(&s) else {
            return String::new();
        };
        let path_dec = percent_decode_str(url.path()).decode_utf8_lossy().into_owned();
        if let Some(host) = url.host_str() {
            if !host.is_empty() && !host.eq_ignore_ascii_case("localhost") {
                s = format!("//{host}{path_dec}");
            } else if drive_prefix_slash_re().is_match(&path_dec) {
                s = path_dec[1..].to_string();
            } else {
                s = path_dec;
            }
        } else if drive_prefix_slash_re().is_match(&path_dec) {
            s = path_dec[1..].to_string();
        } else {
            s = path_dec;
        }
    }

    let is_abs = drive_prefix_re().is_match(&s) || s.starts_with('/') || s.starts_with("\\\\");
    if !is_abs {
        return String::new();
    }

    let norm = normalize_windows_path(&s);
    truncate_chars(&norm, 1024)
}

fn normalize_windows_path(raw: &str) -> String {
    let replaced = raw.replace('/', "\\");
    let (prefix, rest) = if replaced.starts_with("\\\\") {
        ("\\\\", &replaced[2..])
    } else if replaced.len() >= 3
        && replaced.as_bytes()[0].is_ascii_alphabetic()
        && replaced.as_bytes()[1] == b':'
        && replaced.as_bytes()[2] == b'\\'
    {
        (&replaced[..3], &replaced[3..])
    } else if replaced.starts_with('\\') {
        ("\\", &replaced[1..])
    } else {
        ("", replaced.as_str())
    };
    let mut parts: Vec<&str> = Vec::new();
    for seg in rest.split('\\') {
        if seg.is_empty() || seg == "." {
            continue;
        }
        if seg == ".." {
            if !parts.is_empty() {
                parts.pop();
            }
        } else {
            parts.push(seg);
        }
    }
    if parts.is_empty() {
        prefix.to_string()
    } else {
        format!("{prefix}{}", parts.join("\\"))
    }
}

pub fn clean_model(value: Option<&str>) -> String {
    let Some(s) = value else {
        return String::new();
    };
    let trimmed = s.trim();
    if safe_model_re().is_match(trimmed) {
        trimmed.to_string()
    } else {
        String::new()
    }
}

pub fn file_mtime_ns(path: &Path) -> u128 {
    let Ok(meta) = fs::metadata(path) else {
        return 0;
    };
    meta_mtime_ns(&meta)
}

fn meta_mtime_ns(meta: &fs::Metadata) -> u128 {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        // Windows FILETIME is 100-ns intervals since 1601-01-01; relative ordering and equality are exact.
        (meta.last_write_time() as u128) * 100
    }
    #[cfg(not(windows))]
    {
        meta.modified()
            .ok()
            .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
            .map(|d| d.as_nanos())
            .unwrap_or(0)
    }
}

pub fn meta_mtime_secs(meta: &fs::Metadata) -> f64 {
    meta.modified()
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map(|d| d.as_secs_f64())
        .unwrap_or(0.0)
}

/// Fingerprint `(size, mtime_ns, wal_size, wal_mtime_ns)` matching `0.5.0`.
pub fn db_fingerprint(path: &Path) -> std::io::Result<[u64; 4]> {
    let st = fs::metadata(path)?;
    let mut wal_name = path.file_name().unwrap_or_default().to_os_string();
    wal_name.push("-wal");
    let wal_path = path.with_file_name(wal_name);
    let (wal_size, wal_mtime) = match fs::metadata(&wal_path) {
        Ok(w) => (w.len(), (meta_mtime_ns(&w) & (u64::MAX as u128)) as u64),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => (0, 0),
        Err(e) => return Err(e),
    };
    Ok([
        st.len(),
        (meta_mtime_ns(&st) & (u64::MAX as u128)) as u64,
        wal_size,
        wal_mtime,
    ])
}

pub fn wal_path_for(path: &Path) -> PathBuf {
    let mut wal_name = path.file_name().unwrap_or_default().to_os_string();
    wal_name.push("-wal");
    path.with_file_name(wal_name)
}

pub fn discover_codex(root: &Path) -> Result<Vec<PathBuf>> {
    let mut files: HashMap<String, ((usize, bool, u128), PathBuf)> = HashMap::new();
    for (archive_rank, folder) in ["archived_sessions", "sessions"].into_iter().enumerate() {
        let base = root.join(folder);
        if !base.is_dir() {
            continue;
        }
        for entry in WalkDir::new(&base) {
            let entry = entry.with_context(|| format!("walk {}", base.display()))?;
            if !entry.file_type().is_file() {
                continue;
            }
            let Some(name) = entry.file_name().to_str() else {
                continue;
            };
            if !name.starts_with("rollout-")
                || !(name.ends_with(".jsonl") || name.ends_with(".jsonl.zst"))
            {
                continue;
            }
            let path = entry.path().to_path_buf();
            let key = name.strip_suffix(".zst").unwrap_or(name).to_string();
            let is_plain = name.ends_with(".jsonl");
            let mtime = entry.metadata().map(|m| meta_mtime_ns(&m)).unwrap_or(0);
            let rank = (archive_rank, is_plain, mtime);
            match files.get(&key) {
                Some((prev_rank, _)) if *prev_rank >= rank => {}
                _ => {
                    files.insert(key, (rank, path));
                }
            }
        }
    }
    Ok(files.into_values().map(|(_, p)| p).collect())
}

pub fn discover_antigravity(root: &Path) -> Result<Vec<PathBuf>> {
    let mut files: HashMap<String, ((u128, u64), PathBuf)> = HashMap::new();
    for folder in [
        "antigravity",
        "antigravity2",
        "antigravity-ide",
        "antigravity-cli",
        "antigravity-acp",
    ] {
        let dir = root.join(folder).join("conversations");
        if !dir.is_dir() {
            continue;
        }
        for entry in fs::read_dir(&dir)? {
            let entry = entry?;
            let path = entry.path();
            if path.extension().and_then(|e| e.to_str()) != Some("db") {
                continue;
            }
            let meta = entry.metadata()?;
            if !meta.is_file() {
                continue;
            }
            let Some(stem) = path.file_stem().and_then(|s| s.to_str()).map(str::to_string) else {
                continue;
            };
            let version = (meta_mtime_ns(&meta), meta.len());
            match files.get(&stem) {
                Some((prev_ver, _)) if *prev_ver >= version => {}
                _ => {
                    files.insert(stem, (version, path));
                }
            }
        }
    }
    Ok(files.into_values().map(|(_, p)| p).collect())
}

fn codex_counts(data: Option<&Value>) -> [u64; 5] {
    let Some(obj) = data.and_then(Value::as_object) else {
        return [0; 5];
    };
    let num = |k: &str| -> u64 {
        obj.get(k)
            .and_then(Value::as_i64)
            .map(|v| v.max(0) as u64)
            .unwrap_or(0)
    };
    let inp = num("input_tokens");
    let cached = {
        let c = num("cached_input_tokens");
        if c != 0 {
            c
        } else {
            num("cache_read_input_tokens")
        }
    };
    let written = num("cache_write_input_tokens");
    let output = num("output_tokens");
    let reasoning = num("reasoning_output_tokens");
    [inp, cached, written, output, reasoning]
}

fn codex_event(
    stamp: f64,
    model: &str,
    project: &str,
    session: &str,
    counts: [u64; 5],
) -> Usage {
    let [inp, mut cached, mut written, mut output, reasoning] = counts;
    cached = cached.min(inp);
    written = written.min(inp.saturating_sub(cached));
    output = output.max(reasoning);
    let fresh = inp.saturating_sub(cached).saturating_sub(written);
    Usage {
        timestamp: stamp,
        model: model.to_string(),
        project: project.to_string(),
        session: session.to_string(),
        fresh,
        read: cached,
        write: written,
        output,
        reasoning,
        approximate_date: false,
        recorded_model: String::new(),
    }
}

fn contains_bytes(haystack: &[u8], needle: &[u8]) -> bool {
    haystack
        .windows(needle.len())
        .any(|window| window == needle)
}

fn open_codex_reader(path: &Path) -> Result<Box<dyn BufRead>> {
    let file = File::open(path).with_context(|| format!("open {}", path.display()))?;
    if path.extension().and_then(|e| e.to_str()) == Some("zst") {
        let decoder = zstd::stream::read::Decoder::new(file)
            .with_context(|| format!("zstd decoder {}", path.display()))?;
        Ok(Box::new(BufReader::with_capacity(512 * 1024, decoder)))
    } else {
        Ok(Box::new(BufReader::with_capacity(256 * 1024, file)))
    }
}

pub fn read_codex(path: &Path) -> Result<Vec<Usage>> {
    let mut model = UNKNOWN_MODEL.to_string();
    let mut project = String::new();
    let file_name = path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or_default();
    let basename = file_name
        .strip_suffix(".zst")
        .unwrap_or(file_name);
    let basename = basename.strip_suffix(".jsonl").unwrap_or(basename);
    let mut session = uuid_re()
        .find(basename)
        .map(|m| m.as_str().to_string())
        .unwrap_or_else(|| basename.to_string());

    let mut seen_totals: HashSet<(u64, [u64; 5])> = HashSet::new();
    let mut previous: Option<[u64; 5]> = None;
    let mut fork_start: Option<f64> = None;
    let mut pending: HashMap<String, (Usage, [u64; 5], [u64; 5])> = HashMap::new();
    let mut markers: HashMap<String, (f64, String, String, String, Option<Value>)> = HashMap::new();
    let mut accounted: HashSet<String> = HashSet::new();
    let mut last_response: Option<String> = None;
    let mut out = Vec::new();

    let mut reader = open_codex_reader(path)?;
    let mut line = Vec::with_capacity(4096);

    loop {
        line.clear();
        let n = reader
            .read_until(b'\n', &mut line)
            .with_context(|| format!("read {}", path.display()))?;
        if n == 0 {
            break;
        }
        if !contains_bytes(&line, br#""token_count""#)
            && !contains_bytes(&line, br#""turn_context""#)
            && !contains_bytes(&line, br#""session_meta""#)
            && !contains_bytes(&line, br#""compacted""#)
            && !contains_bytes(&line, br#""token_usage_record""#)
        {
            continue;
        }

        let Ok(record) = serde_json::from_slice::<Value>(&line) else {
            continue;
        };
        let Some(rec_obj) = record.as_object() else {
            continue;
        };
        let Some(kind) = rec_obj.get("type").and_then(Value::as_str) else {
            continue;
        };
        let Some(payload) = rec_obj.get("payload").and_then(Value::as_object) else {
            continue;
        };

        if kind == "session_meta" {
            let p = local_project(payload.get("cwd").and_then(Value::as_str));
            if !p.is_empty() {
                project = p;
            }
            if let Some(id_val) = payload.get("id").and_then(Value::as_str) {
                if !id_val.is_empty() {
                    session = truncate_chars(id_val, 100);
                }
            } else if let Some(id_val) = payload.get("id") {
                if !id_val.is_null() {
                    let s = id_val.to_string();
                    if !s.is_empty() && s != "\"\"" {
                        session = truncate_chars(&s, 100);
                    }
                }
            }
            if payload.get("forked_from_id").is_some_and(|v| !v.is_null()) {
                fork_start = parse_timestamp(payload.get("timestamp"))
                    .or_else(|| parse_timestamp(rec_obj.get("timestamp")));
            }
            continue;
        }

        if kind == "turn_context" {
            let m = clean_model(payload.get("model").and_then(Value::as_str));
            if !m.is_empty() {
                model = m;
            }
            let p = local_project(payload.get("cwd").and_then(Value::as_str));
            if !p.is_empty() {
                project = p;
            }
            continue;
        }

        let Some(stamp) = parse_timestamp(rec_obj.get("timestamp")) else {
            continue;
        };
        if let Some(fs_ts) = fork_start {
            if stamp < fs_ts {
                continue;
            }
        }

        if kind == "token_usage_record" {
            let Some(response_id) = payload.get("response_id").and_then(Value::as_str) else {
                continue;
            };
            if response_id.is_empty() || accounted.contains(response_id) {
                continue;
            }
            let counts = codex_counts(payload.get("usage"));
            if counts.iter().all(|&v| v == 0) {
                continue;
            }
            let rec_model = clean_model(payload.get("model").and_then(Value::as_str));
            let effective_model = if !rec_model.is_empty() {
                rec_model
            } else {
                model.clone()
            };
            let ev = codex_event(stamp, &effective_model, &project, &session, counts);
            last_response = Some(response_id.to_string());
            if markers.contains_key(response_id) {
                out.push(ev);
                accounted.insert(response_id.to_string());
            } else {
                let thread_total = codex_counts(payload.get("thread_token_usage"));
                pending.insert(response_id.to_string(), (ev, counts, thread_total));
            }
            continue;
        }

        if kind == "compacted" {
            let Some(response_id) = payload
                .get("compaction_response_id")
                .and_then(Value::as_str)
            else {
                continue;
            };
            if response_id.is_empty() || accounted.contains(response_id) {
                continue;
            }
            let stored = payload.get("latest_token_usage_record").cloned();
            markers.insert(
                response_id.to_string(),
                (stamp, model.clone(), project.clone(), session.clone(), stored),
            );
            if let Some((ev, _, _)) = pending.remove(response_id) {
                out.push(ev);
                accounted.insert(response_id.to_string());
            }
            continue;
        }

        if kind != "event_msg" || payload.get("type").and_then(Value::as_str) != Some("token_count") {
            continue;
        }
        let Some(info) = payload.get("info").and_then(Value::as_object) else {
            continue;
        };
        let cumulative = info.get("total_token_usage");
        let has_cum = cumulative.is_some_and(|v| match v {
            Value::Null => false,
            Value::Object(m) => !m.is_empty(),
            _ => false,
        });
        let total = codex_counts(cumulative);
        let last = info.get("last_token_usage");
        let has_last = last.is_some_and(|v| match v {
            Value::Null => false,
            Value::Object(m) => !m.is_empty(),
            _ => false,
        });
        let stamp_bits = stamp.to_bits();
        if has_cum && (previous == Some(total) || seen_totals.contains(&(stamp_bits, total))) {
            continue;
        }
        if !has_last && !has_cum {
            continue;
        }
        let counts = if has_last {
            codex_counts(last)
        } else if let Some(prev) = previous {
            if total.iter().zip(prev.iter()).all(|(a, b)| a >= b) {
                [
                    total[0] - prev[0],
                    total[1] - prev[1],
                    total[2] - prev[2],
                    total[3] - prev[3],
                    total[4] - prev[4],
                ]
            } else {
                total
            }
        } else {
            total
        };
        if has_cum {
            previous = Some(total);
            seen_totals.insert((stamp_bits, total));
            if let Some(ref lr) = last_response {
                let matched = pending
                    .get(lr)
                    .is_some_and(|(_, p_counts, p_total)| *p_counts == counts || *p_total == total);
                if matched {
                    accounted.insert(lr.clone());
                    pending.remove(lr);
                }
            }
        }
        if counts.iter().all(|&v| v == 0) {
            continue;
        }
        let info_model = clean_model(
            info.get("model")
                .and_then(Value::as_str)
                .or_else(|| payload.get("model").and_then(Value::as_str)),
        );
        let recorded_model = if !info_model.is_empty() {
            info_model
        } else {
            model.clone()
        };
        out.push(codex_event(stamp, &recorded_model, &project, &session, counts));
    }

    for (response_id, (stamp, m, proj, sess, stored_opt)) in markers {
        if accounted.contains(&response_id) {
            continue;
        }
        let Some(stored) = stored_opt.as_ref().and_then(Value::as_object) else {
            continue;
        };
        if stored.get("response_id").and_then(Value::as_str) != Some(response_id.as_str()) {
            continue;
        }
        let counts = codex_counts(stored.get("usage"));
        if counts.iter().all(|&v| v == 0) {
            continue;
        }
        let sm = clean_model(stored.get("model").and_then(Value::as_str));
        let eff = if !sm.is_empty() { sm } else { m };
        out.push(codex_event(stamp, &eff, &proj, &sess, counts));
    }

    Ok(out)
}

fn orchestrator_label(field19_lower: &str, field21_lower: &str) -> Option<&'static str> {
    match (field19_lower, field21_lower) {
        ("gemini-flash-worker-agy", "gemini 4 hydrogen (orchestrator)") => {
            Some("gemini-4-hydrogen")
        }
        ("gemini-pro-orchestrator-g1-pro", "orchestrator (argon)") => Some("gemini-4-argon"),
        _ => None,
    }
}

fn model_id_name(id: u64) -> Option<&'static str> {
    let s = match id {
        246 => "gemini-2.5-pro",
        281 | 282 => "claude-sonnet-4",
        290 | 291 => "claude-opus-4",
        312 => "gemini-2.5-flash",
        313 | 329 => "gemini-2.5-flash-thinking",
        330 => "gemini-2.5-flash-lite",
        333 | 334 => "claude-sonnet-4-5",
        340 | 341 => "claude-haiku-4-5",
        342 => "gpt-oss-120b",
        1016 | 1018 | 1084 => "gemini-3-flash-preview",
        1020 => "gemini-3.5-flash-medium",
        1026 => "claude-sonnet-4-6",
        1035 | 1036 | 1037 => "gemini-3.1-pro",
        1047 | 1132 => "gemini-3.5-flash-high",
        1050 => "gemini-3.1-flash-lite",
        1071 => "gemini-3.6-flash-high",
        1072 => "gemini-3.6-flash-medium",
        1073 => "gemini-3.6-flash-low",
        1133 => "gemini-3.5-flash-extra-low",
        1187 => "claude-opus-4-6",
        1298 => "gemini-3.7-flash-high",
        1299 => "gemini-3.7-flash-medium",
        1300 => "gemini-3.7-flash-low",
        1318 => "gemini-3.8-flash-high",
        1319 => "gemini-3.8-flash-medium",
        1320 => "gemini-3.8-flash-low",
        1400 => "claude-opus-5-5-low",
        1402 => "claude-opus-5-5",
        1403 => "claude-sonnet-5-5-low",
        1405 => "claude-sonnet-5-5-high",
        1417 | 1418 | 1419 => "gemini-4-argon",
        1525 => "gemini-4-hydrogen-high",
        1528 => "gemini-4-hydrogen-xhigh",
        1530 => "gemini-4-hydrogen-tiered-high",
        1532 => "gemini-4-neon-high",
        1533 => "gemini-4-neon-medium",
        1534 => "gemini-4-neon-low",
        1535 => "gemini-4-neon-xhigh",
        1556 => "gemini-4-helium-high",
        1559 => "gemini-4-helium-xhigh",
        _ => return None,
    };
    Some(s)
}

pub fn ag_model(label: &str, mut identifier: u64) -> String {
    let mut cleaned = clean_model(Some(label)).to_lowercase();
    if let Some(caps) = placeholder_re().captures(&cleaned) {
        if let Ok(n) = caps[1].parse::<u64>() {
            identifier = 1000 + n;
        }
        cleaned.clear();
    }
    if !cleaned.is_empty() {
        cleaned = ag_paren_effort_re().replace(&cleaned, "-$1").into_owned();
        cleaned = ag_paren_other_re().replace(&cleaned, "").into_owned();
        cleaned = cleaned.replace(' ', "-");
        return match cleaned.as_str() {
            "gemini-pro-default" | "gemini-pro-agent" => "gemini-3.1-pro".to_string(),
            "gemini-3-flash-agent" => "gemini-3.5-flash-high".to_string(),
            "model_openai_gpt_oss_120b_medium" => "gpt-oss-120b".to_string(),
            "gemini-helium" => "gemini-4-helium".to_string(),
            s if s.starts_with("gemini-helium-") => {
                s.replacen("gemini-helium-", "gemini-4-helium-", 1)
            }
            _ => cleaned,
        };
    }
    if let Some(name) = model_id_name(identifier) {
        name.to_string()
    } else if identifier != 0 {
        format!("模型 ID {identifier}")
    } else {
        UNKNOWN_MODEL.to_string()
    }
}

fn model_rank(model: &str) -> u8 {
    if model == UNKNOWN_MODEL {
        0
    } else if model.starts_with("模型 ID ") || model.starts_with("model_") {
        1
    } else {
        2
    }
}

#[derive(Debug, Clone)]
struct Generation {
    counts: [u64; 5], // [inp, cached, written, visible, reasoning]
    identity: BTreeSet<(u64, String)>,
    model: String,
    stamp: Option<f64>,
    recorded_model: String,
}

fn usage_fields(blob: &[u8]) -> Result<([u64; 7], BTreeSet<(u64, String)>)> {
    let data = proto::fields(blob)?;
    let numbers = [
        proto::first_varint(&data, 1),
        proto::first_varint(&data, 2),
        proto::first_varint(&data, 3),
        proto::first_varint(&data, 4),
        proto::first_varint(&data, 5),
        proto::first_varint(&data, 9),
        proto::first_varint(&data, 10),
    ];
    let mut identities = BTreeSet::new();
    for key in [7u64, 11, 12] {
        let s = proto::string(&data, key);
        if !s.is_empty() {
            identities.insert((key, s));
        }
    }
    Ok((numbers, identities))
}

#[allow(clippy::too_many_arguments)]
fn extract_generations(
    data: &proto::Fields<'_>,
    primary_key: u64,
    retry_key: u64,
    model: &str,
    model_id: u64,
    stamp: Option<f64>,
    fallback: &BTreeSet<(u64, String)>,
    recorded_model: &str,
) -> Result<Vec<Generation>> {
    let primary_blob = proto::first_bytes(data, primary_key);
    let primary = if !primary_blob.is_empty() {
        Some(usage_fields(primary_blob)?)
    } else {
        None
    };

    let mut retries = Vec::new();
    if let Some(list) = data.get(&retry_key) {
        for raw in list {
            if let proto::WireValue::Bytes(bytes) = raw {
                let inner = proto::fields(bytes)?;
                let blob = proto::first_bytes(&inner, 2);
                if !blob.is_empty() {
                    retries.push(usage_fields(blob)?);
                }
            }
        }
    }

    if let Some((p_nums, ref p_ids)) = primary {
        if let Some(pos) = retries
            .iter()
            .position(|(r_nums, r_ids)| *r_nums == p_nums && r_ids.is_subset(p_ids))
        {
            retries.remove(pos);
        }
    }

    let has_primary = primary.is_some();
    let mut combined = Vec::with_capacity(retries.len() + usize::from(has_primary));
    if let Some(p) = primary {
        combined.push(p);
    }
    combined.extend(retries);

    let mut out = Vec::new();
    for (ordinal, (values, keys)) in combined.into_iter().enumerate() {
        let [identifier, inp, output, written, cached, mut reasoning, mut visible] = values;
        if inp == 0 && output == 0 && written == 0 && cached == 0 && reasoning == 0 && visible == 0 {
            continue;
        }
        let mut candidate = if identifier != 0 {
            ag_model("", identifier)
        } else {
            model.to_string()
        };
        if identifier == model_id && model_rank(model) > model_rank(&candidate) {
            candidate = model.to_string();
        }
        if model_rank(&candidate) == 0 {
            candidate = model.to_string();
        }
        visible = visible.max(output.saturating_sub(reasoning));
        reasoning = reasoning.max(output.saturating_sub(visible));

        let mut original = if candidate == model {
            recorded_model.to_string()
        } else {
            String::new()
        };
        if original.is_empty() && identifier != 0 {
            original = format!("模型 ID {identifier}");
        }
        let identity = if !keys.is_empty() {
            keys
        } else if has_primary && ordinal == 0 {
            fallback.clone()
        } else {
            BTreeSet::new()
        };
        out.push(Generation {
            counts: [inp, cached, written, visible, reasoning],
            identity,
            model: candidate,
            stamp,
            recorded_model: original,
        });
    }
    Ok(out)
}

fn dedupe_generations(items: Vec<Generation>) -> Vec<Generation> {
    let mut slots: Vec<Option<Generation>> = Vec::new();
    let mut lookup: HashMap<(u64, String), usize> = HashMap::new();

    for mut item in items {
        let mut match_set: BTreeSet<usize> = BTreeSet::new();
        for key in &item.identity {
            if let Some(&idx) = lookup.get(key) {
                match_set.insert(idx);
            }
        }
        let index = if match_set.is_empty() {
            let idx = slots.len();
            slots.push(Some(item.clone()));
            idx
        } else {
            let matches: Vec<usize> = match_set.into_iter().collect();
            let first_idx = matches[0];
            let mut group = Vec::with_capacity(matches.len() + 1);
            for &m in &matches {
                if let Some(existing) = slots[m].take() {
                    group.push(existing);
                }
            }
            group.push(item);

            // Pick first element achieving maximum model_rank (matches Python max()).
            let mut winner_idx = 0usize;
            let mut best_rank = model_rank(&group[0].model);
            for (i, g) in group.iter().enumerate().skip(1) {
                let r = model_rank(&g.model);
                if r > best_rank {
                    best_rank = r;
                    winner_idx = i;
                }
            }
            let winner_model = group[winner_idx].model.clone();
            let labels: Vec<&str> = group
                .iter()
                .filter(|g| g.model == winner_model && !g.recorded_model.is_empty())
                .map(|g| g.recorded_model.as_str())
                .collect();
            let label = labels
                .iter()
                .copied()
                .find(|v| !v.starts_with("模型 ID "))
                .or_else(|| labels.first().copied())
                .unwrap_or("")
                .to_string();

            let mut max_counts = [0u64; 5];
            let mut identity = BTreeSet::new();
            let mut min_stamp: Option<f64> = None;
            for g in group {
                for (dst, src) in max_counts.iter_mut().zip(g.counts.into_iter()) {
                    *dst = (*dst).max(src);
                }
                identity.extend(g.identity);
                if let Some(st) = g.stamp {
                    min_stamp = Some(match min_stamp {
                        Some(cur) => cur.min(st),
                        None => st,
                    });
                }
            }
            item = Generation {
                counts: max_counts,
                identity,
                model: winner_model,
                stamp: min_stamp,
                recorded_model: label,
            };
            slots[first_idx] = Some(item.clone());
            first_idx
        };

        for key in &item.identity {
            lookup.insert(key.clone(), index);
        }
    }

    slots.into_iter().flatten().collect()
}

struct AntigravityMetadata {
    rows: Vec<(i64, Vec<u8>)>,
    steps: Vec<(i64, Vec<u8>)>,
    trajectory: Vec<u8>,
}

fn antigravity_metadata(path: &Path) -> Result<AntigravityMetadata> {
    let current = db_fingerprint(path)?;
    let wal_exists = wal_path_for(path).exists();
    let immutable = !wal_exists;

    let mut uri = Url::from_file_path(path)
        .map_err(|_| anyhow::anyhow!("cannot convert path to file URI: {}", path.display()))?
        .to_string();
    uri.push_str("?mode=ro");
    if immutable {
        uri.push_str("&immutable=1");
    }

    let db = Connection::open_with_flags(
        uri,
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_URI,
    )
    .with_context(|| format!("open sqlite {}", path.display()))?;
    db.busy_timeout(std::time::Duration::from_secs(2))?;
    db.execute_batch("PRAGMA query_only=ON; BEGIN;")?;

    let mut tables = HashSet::new();
    {
        let mut stmt = db.prepare("SELECT name FROM sqlite_master WHERE type='table'")?;
        let names = stmt.query_map([], |row| row.get::<_, String>(0))?;
        for n in names {
            tables.insert(n?);
        }
    }

    if !tables.contains("gen_metadata") {
        let _ = db.execute_batch("ROLLBACK;");
        return Ok(AntigravityMetadata {
            rows: Vec::new(),
            steps: Vec::new(),
            trajectory: Vec::new(),
        });
    }

    let mut rows = Vec::new();
    {
        let mut stmt = db.prepare("SELECT idx, data FROM gen_metadata ORDER BY idx")?;
        let mapped = stmt.query_map([], |row| {
            let idx: i64 = row.get(0)?;
            let blob: Option<Vec<u8>> = row.get(1)?;
            Ok((idx, blob.unwrap_or_default()))
        })?;
        for item in mapped {
            rows.push(item?);
        }
    }

    let mut steps = Vec::new();
    if tables.contains("steps") {
        let mut stmt = db.prepare(
            "SELECT idx, metadata FROM steps WHERE metadata IS NOT NULL ORDER BY idx",
        )?;
        let mapped = stmt.query_map([], |row| {
            let idx: i64 = row.get(0)?;
            let blob: Vec<u8> = row.get(1)?;
            Ok((idx, blob))
        })?;
        for item in mapped {
            steps.push(item?);
        }
    }

    let trajectory = if tables.contains("trajectory_metadata_blob") {
        db.query_row(
            "SELECT data FROM trajectory_metadata_blob LIMIT 1",
            [],
            |row| row.get::<_, Option<Vec<u8>>>(0),
        )
        .ok()
        .flatten()
        .unwrap_or_default()
    } else {
        Vec::new()
    };

    let _ = db.execute_batch("ROLLBACK;");
    drop(db);

    if immutable && (wal_path_for(path).exists() || db_fingerprint(path)? != current) {
        bail!("Antigravity database changed during immutable read");
    }

    Ok(AntigravityMetadata {
        rows,
        steps,
        trajectory,
    })
}

pub fn read_antigravity(path: &Path) -> Result<Vec<Usage>> {
    let meta = antigravity_metadata(path)?;
    let root = if meta.trajectory.is_empty() {
        HashMap::new()
    } else {
        proto::fields(&meta.trajectory)?
    };
    let project = {
        let p1 = local_project(Some(&proto::string(&proto::message(&root, 1)?, 1)));
        if !p1.is_empty() {
            p1
        } else {
            local_project(Some(&proto::string(&root, 7)))
        }
    };
    let start_stamp = proto::proto_time(&proto::message(&root, 2)?);
    let file_stamp = fs::metadata(path).map(|m| meta_mtime_secs(&m)).unwrap_or(0.0);
    let stem = path
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or_default()
        .to_string();

    struct Prepared {
        index: i64,
        blob: Vec<u8>,
        identifier: u64,
        model: String,
        stamp: Option<f64>,
        linked: Vec<u64>,
        label: String,
    }

    let mut prepared = Vec::with_capacity(meta.rows.len());
    for (index, blob) in &meta.rows {
        let row = proto::fields(blob)?;
        let data = proto::message(&row, 1)?;
        let identifier = proto::first_varint(&data, 3);
        let label = proto::string(&data, 19);
        let display = proto::string(&data, 21);
        let model = orchestrator_label(&label.to_lowercase(), &display.to_lowercase())
            .map(str::to_string)
            .unwrap_or_else(|| {
                let preferred = if !label.is_empty() { &label } else { &display };
                ag_model(preferred, identifier)
            });
        let stamp = proto::proto_time(&proto::message(&proto::message(&data, 9)?, 4)?);
        let linked = proto::packed_varints(&row, 2)?;
        let raw_label = if !label.is_empty() { &label } else { &display };
        prepared.push(Prepared {
            index: *index,
            blob: blob.clone(),
            identifier,
            model,
            stamp,
            linked,
            label: clean_model(Some(raw_label)),
        });
    }

    let recent_model = prepared
        .iter()
        .rev()
        .find(|p| model_rank(&p.model) > 0)
        .map(|p| p.model.clone())
        .unwrap_or_else(|| UNKNOWN_MODEL.to_string());

    let mut items = Vec::new();

    for (index, blob) in &meta.steps {
        let data = proto::fields(blob)?;
        let mi = proto::message(&data, 24)?;
        let identifier = proto::first_varint(&mi, 1);
        let label = {
            let l12 = proto::string(&mi, 12);
            if !l12.is_empty() {
                l12
            } else {
                proto::string(&mi, 8)
            }
        };
        let model = if !label.is_empty() || identifier != 0 {
            ag_model(&label, identifier)
        } else {
            recent_model.clone()
        };
        let stamp = match proto::proto_time(&proto::message(&data, 8)?) {
            Some(t) => Some(t),
            None => proto::proto_time(&proto::message(&data, 1)?),
        };
        let mut fallback = BTreeSet::new();
        fallback.insert((0u64, format!("step:{index}")));
        items.extend(extract_generations(
            &data,
            9,
            28,
            &model,
            identifier,
            stamp,
            &fallback,
            &clean_model(Some(&label)),
        )?);
    }

    let mut current_model = UNKNOWN_MODEL.to_string();
    for p in &prepared {
        if model_rank(&p.model) > 0 {
            current_model = p.model.clone();
        }
        let row = proto::fields(&p.blob)?;
        let data = proto::message(&row, 1)?;
        let mut identities = BTreeSet::new();
        for step_idx in &p.linked {
            identities.insert((0u64, format!("step:{step_idx}")));
        }
        if identities.is_empty() {
            identities.insert((0u64, format!("generation:{}", p.index)));
        }
        let rec_label = if current_model == p.model {
            p.label.as_str()
        } else {
            ""
        };
        items.extend(extract_generations(
            &data,
            4,
            17,
            &current_model,
            p.identifier,
            p.stamp,
            &identities,
            rec_label,
        )?);
    }

    let mut out = Vec::new();
    for ev in dedupe_generations(items) {
        let [inp, cached, written, visible, reasoning] = ev.counts;
        let ts = ev.stamp.or(start_stamp).unwrap_or(file_stamp);
        out.push(Usage {
            timestamp: ts,
            model: ev.model,
            project: project.clone(),
            session: stem.clone(),
            fresh: inp,
            read: cached,
            write: written,
            output: visible + reasoning,
            reasoning,
            approximate_date: ev.stamp.is_none(),
            recorded_model: ev.recorded_model,
        });
    }
    Ok(out)
}

pub fn load_titles(codex_root: &Path, antigravity_paths: &[PathBuf]) -> HashMap<String, String> {
    let mut result = HashMap::new();

    let session_index = codex_root.join("session_index.jsonl");
    if let Ok(file) = File::open(session_index) {
        let reader = BufReader::new(file);
        for line in reader.lines().map_while(Result::ok) {
            let Ok(Value::Object(obj)) = serde_json::from_str::<Value>(&line) else {
                continue;
            };
            let Some(name) = obj.get("thread_name").and_then(Value::as_str) else {
                continue;
            };
            let Some(id_val) = obj.get("id") else {
                continue;
            };
            let id = match id_val {
                Value::String(s) if !s.is_empty() => s.clone(),
                Value::Null => continue,
                other => other.to_string(),
            };
            result.insert(format!("codex:{id}"), truncate_chars(name, 200));
        }
    }

    let mut roots = HashSet::new();
    for path in antigravity_paths {
        if let Some(root) = path.parent().and_then(Path::parent) {
            roots.insert(root.to_path_buf());
        }
    }
    for root in roots {
        let ann = root.join("annotations");
        let Ok(entries) = fs::read_dir(ann) else {
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if path.extension().and_then(|e| e.to_str()) != Some("pbtxt") {
                continue;
            }
            let Ok(meta) = entry.metadata() else {
                continue;
            };
            if meta.len() > 64_000 {
                continue;
            }
            let Ok(raw) = fs::read_to_string(&path) else {
                continue;
            };
            let Some(caps) = pbtxt_title_re().captures(&raw) else {
                continue;
            };
            let Ok(decoded) = serde_json::from_str::<String>(&caps[1]) else {
                continue;
            };
            if let Some(stem) = path.file_stem().and_then(|s| s.to_str()) {
                result.insert(format!("agy:{stem}"), truncate_chars(&decoded, 200));
            }
        }
    }
    result
}
