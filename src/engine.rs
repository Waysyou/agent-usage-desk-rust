//! Incremental, transactional SQLite index and dashboard snapshot builder.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use anyhow::{bail, Context, Result};
use chrono::{DateTime, Local, TimeZone};
use rusqlite::{params, Connection, TransactionBehavior};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::pricing::{display_model, price_for, price_sources, Price, PricingOverrides, PRICE_CHECKED_AT};
use crate::readers::{
    db_fingerprint, discover_antigravity, discover_codex, file_mtime_ns, load_titles,
    read_antigravity, read_codex, UNKNOWN_PROJECT,
};

pub const INDEX_VERSION: i64 = 5;
const LEGACY_VERSIONS: &[i64] = &[2, 3, 4];

#[derive(Debug, Clone, Serialize, Deserialize)]
struct StoredRow {
    day: String,
    source: String,
    model: String,
    project: String,
    session: String,
    recorded_model: String,
    price: Price,
    fresh: u64,
    cache: u64,
    write: u64,
    output: u64,
    reasoning: u64,
    cost: f64,
    unpriced: u64,
    calls: u64,
    approximate: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct SourceDiagnostic {
    pub state: String,
    pub files: usize,
    pub read: usize,
    pub errors: usize,
    pub retained: usize,
    #[serde(rename = "scannedAt")]
    pub scanned_at: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct ScanMetadata {
    #[serde(rename = "scannedAt")]
    scanned_at: String,
    sources: BTreeMap<String, SourceDiagnostic>,
    #[serde(rename = "pricesCheckedAt")]
    prices_checked_at: String,
}

#[derive(Debug, Clone, Serialize, Default)]
pub struct ScanStatus {
    pub running: bool,
    pub done: usize,
    pub total: usize,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub source: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cached: Option<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub rebuilding: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub sources: Option<BTreeMap<String, SourceDiagnostic>>,
}

struct Inner {
    status: ScanStatus,
    snapshot: Option<Value>,
}

#[derive(Clone)]
pub struct UsageIndex {
    db_path: PathBuf,
    state_dir: PathBuf,
    codex_root: PathBuf,
    agy_root: PathBuf,
    inner: Arc<Mutex<Inner>>,
}

fn local_time_iso() -> String {
    Local::now().to_rfc3339_opts(chrono::SecondsFormat::Millis, false)
}

fn day_from_timestamp(ts: f64) -> String {
    if !ts.is_finite() {
        return Local::now().format("%Y-%m-%d").to_string();
    }
    let secs = ts.floor() as i64;
    let nanos = ((ts - ts.floor()) * 1_000_000_000.0).clamp(0.0, 999_999_999.0) as u32;
    DateTime::from_timestamp(secs, nanos)
        .map(|utc| utc.with_timezone(&Local).format("%Y-%m-%d").to_string())
        .or_else(|| Local.timestamp_opt(secs, 0).single().map(|d| d.format("%Y-%m-%d").to_string()))
        .unwrap_or_else(|| Local::now().format("%Y-%m-%d").to_string())
}

fn summarize_file(source: &str, path: &Path, overrides: &PricingOverrides) -> Result<Vec<StoredRow>> {
    let events = if source == "codex" {
        read_codex(path)?
    } else {
        read_antigravity(path)?
    };
    let mut merged: BTreeMap<(String, String, String, String, String, String, String), StoredRow> =
        BTreeMap::new();

    for ev in events {
        let day = day_from_timestamp(ev.timestamp);
        let project = if ev.project.is_empty() {
            UNKNOWN_PROJECT.to_string()
        } else {
            ev.project.to_lowercase()
        };
        let amounts = [ev.fresh, ev.read, ev.write, ev.output];
        let input_sum = ev.fresh + ev.read + ev.write;
        let price = price_for(&ev.model, &day, input_sum, overrides);
        let (cost, unpriced) = price.estimate(amounts);
        let recorded = if ev.recorded_model.is_empty() {
            ev.model.clone()
        } else {
            ev.recorded_model.clone()
        };
        let session = format!("{source}:{}", ev.session);
        let price_sig = serde_json::to_string(&price)?;
        let key = (
            day.clone(),
            source.to_string(),
            ev.model.clone(),
            project.clone(),
            session.clone(),
            recorded.clone(),
            price_sig,
        );
        let approx = if ev.approximate_date {
            amounts.iter().sum()
        } else {
            0
        };
        if let Some(existing) = merged.get_mut(&key) {
            existing.fresh += ev.fresh;
            existing.cache += ev.read;
            existing.write += ev.write;
            existing.output += ev.output;
            existing.reasoning += ev.reasoning;
            existing.cost += cost;
            existing.unpriced += unpriced;
            existing.calls += 1;
            existing.approximate += approx;
        } else {
            merged.insert(
                key,
                StoredRow {
                    day,
                    source: source.to_string(),
                    model: ev.model,
                    project,
                    session,
                    recorded_model: recorded,
                    price,
                    fresh: ev.fresh,
                    cache: ev.read,
                    write: ev.write,
                    output: ev.output,
                    reasoning: ev.reasoning,
                    cost,
                    unpriced,
                    calls: 1,
                    approximate: approx,
                },
            );
        }
    }
    Ok(merged.into_values().collect())
}

fn stable_summary(
    source: &str,
    path: &Path,
    mut fingerprint: [u64; 4],
    overrides: &PricingOverrides,
) -> Result<(Vec<StoredRow>, [u64; 4])> {
    for _ in 0..2 {
        let rows = summarize_file(source, path, overrides)?;
        let current = db_fingerprint(path)?;
        if current == fingerprint {
            return Ok((rows, fingerprint));
        }
        fingerprint = current;
    }
    bail!("source changed during scan")
}

fn inspect_source<F>(root: &Path, discover: F) -> (Vec<PathBuf>, &'static str)
where
    F: FnOnce(&Path) -> Result<Vec<PathBuf>>,
{
    if !root.is_dir() {
        return (Vec::new(), "missing");
    }
    match discover(root) {
        Ok(mut paths) => {
            paths.sort_by_key(|p| std::cmp::Reverse(file_mtime_ns(p)));
            (paths, "ok")
        }
        Err(_) => (Vec::new(), "unreadable"),
    }
}

impl UsageIndex {
    pub fn new(state_dir: PathBuf, codex_root: PathBuf, agy_root: PathBuf) -> Result<Self> {
        fs::create_dir_all(&state_dir)
            .with_context(|| format!("create state dir {}", state_dir.display()))?;
        let db_path = state_dir.join("usage-index.sqlite3");
        let this = Self {
            db_path,
            state_dir,
            codex_root,
            agy_root,
            inner: Arc::new(Mutex::new(Inner {
                status: ScanStatus::default(),
                snapshot: None,
            })),
        };
        let db = this.connect()?;
        db.execute_batch("BEGIN;")?;
        let snap = this.load_snapshot(&db)?;
        let _ = db.execute_batch("ROLLBACK;");
        this.inner.lock().unwrap().snapshot = snap;
        Ok(this)
    }

    fn connect(&self) -> Result<Connection> {
        let db = Connection::open(&self.db_path)
            .with_context(|| format!("open index db {}", self.db_path.display()))?;
        db.busy_timeout(std::time::Duration::from_secs(15))?;
        db.execute_batch(
            "PRAGMA journal_mode=WAL;
             CREATE TABLE IF NOT EXISTS files (
                 source TEXT NOT NULL,
                 path TEXT PRIMARY KEY,
                 stamp TEXT NOT NULL,
                 rows TEXT NOT NULL
             );
             CREATE TABLE IF NOT EXISTS meta (
                 key TEXT PRIMARY KEY,
                 value TEXT NOT NULL
             );",
        )?;
        Ok(db)
    }

    fn db_version(db: &Connection) -> i64 {
        db.query_row("SELECT value FROM meta WHERE key='version'", [], |r| {
            r.get::<_, String>(0)
        })
        .ok()
        .and_then(|s| s.parse::<i64>().ok())
        .unwrap_or(0)
    }

    fn load_snapshot(&self, db: &Connection) -> Result<Option<Value>> {
        let version = Self::db_version(db);
        if version != INDEX_VERSION {
            return Ok(None);
        }
        let Ok(raw_meta) =
            db.query_row("SELECT value FROM meta WHERE key='scan'", [], |r| {
                r.get::<_, String>(0)
            })
        else {
            return Ok(None);
        };
        let Ok(metadata) = serde_json::from_str::<ScanMetadata>(&raw_meta) else {
            return Ok(None);
        };
        Ok(Some(self.make_snapshot(db, &metadata)?))
    }

    fn make_snapshot(&self, db: &Connection, metadata: &ScanMetadata) -> Result<Value> {
        #[derive(Default)]
        struct Agg {
            fresh: u64,
            cache: u64,
            write: u64,
            output: u64,
            reasoning: u64,
            cost: f64,
            unpriced: u64,
            calls: u64,
            approximate: u64,
            charges: BTreeMap<usize, [u64; 4]>,
        }

        let mut plans: Vec<Value> = Vec::new();
        let mut plan_ids: HashMap<String, usize> = HashMap::new();
        let mut grouped: BTreeMap<(String, String, String, String, String), Agg> = BTreeMap::new();

        let mut stmt = db.prepare("SELECT rows FROM files")?;
        let file_rows = stmt.query_map([], |r| r.get::<_, String>(0))?;
        for raw_res in file_rows {
            let raw = raw_res?;
            let Ok(rows) = serde_json::from_str::<Vec<StoredRow>>(&raw) else {
                continue;
            };
            for row in rows {
                let model = display_model(&row.model);
                let sig = serde_json::to_string(&(&row.recorded_model, &row.price))?;
                let plan_id = if let Some(&id) = plan_ids.get(&sig) {
                    id
                } else {
                    let id = plans.len();
                    plan_ids.insert(sig, id);
                    plans.push(json!({
                        "recordedModel": row.recorded_model,
                        "model": row.price.model,
                        "rates": row.price.rates,
                        "threshold": row.price.threshold,
                        "longContext": row.price.long_context,
                        "effectiveFrom": row.price.effective_from,
                        "effectiveBefore": row.price.effective_before,
                    }));
                    id
                };

                let key = (row.day, row.source, model, row.project, row.session);
                let agg = grouped.entry(key).or_default();
                agg.fresh += row.fresh;
                agg.cache += row.cache;
                agg.write += row.write;
                agg.output += row.output;
                agg.reasoning += row.reasoning;
                agg.cost += row.cost;
                agg.unpriced += row.unpriced;
                agg.calls += row.calls;
                agg.approximate += row.approximate;
                let ch = agg.charges.entry(plan_id).or_insert([0; 4]);
                ch[0] += row.fresh;
                ch[1] += row.cache;
                ch[2] += row.write;
                ch[3] += row.output;
            }
        }

        let mut all_rows: Vec<Value> = Vec::with_capacity(grouped.len());
        let mut indexed_sessions: HashSet<String> = HashSet::new();
        for ((day, source, model, project, session), agg) in grouped {
            indexed_sessions.insert(session.clone());
            let charges_json: Vec<Value> = agg
                .charges
                .into_iter()
                .map(|(pid, c)| json!([pid, c[0], c[1], c[2], c[3]]))
                .collect();
            all_rows.push(json!([
                day,
                source,
                model,
                project,
                session,
                agg.fresh,
                agg.cache,
                agg.write,
                agg.output,
                agg.reasoning,
                agg.cost,
                agg.unpriced,
                agg.calls,
                agg.approximate,
                charges_json
            ]));
        }

        let mut agy_paths = Vec::new();
        {
            let mut s = db.prepare("SELECT path FROM files WHERE source='agy'")?;
            let mapped = s.query_map([], |r| r.get::<_, String>(0))?;
            for p in mapped.flatten() {
                agy_paths.push(PathBuf::from(p));
            }
        }
        let raw_titles = load_titles(&self.codex_root, &agy_paths);
        let titles: BTreeMap<String, String> = raw_titles
            .into_iter()
            .filter(|(k, _)| indexed_sessions.contains(k))
            .collect();

        let today = Local::now().format("%Y-%m-%d").to_string();
        Ok(json!({
            "scannedAt": metadata.scanned_at,
            "sources": metadata.sources,
            "pricesCheckedAt": metadata.prices_checked_at,
            "rows": all_rows,
            "pricing": {
                "plans": plans,
                "sources": price_sources(),
                "checkedAt": metadata.prices_checked_at,
            },
            "titles": titles,
            "today": today,
        }))
    }

    pub fn start_scan(&self) -> bool {
        {
            let mut inner = self.inner.lock().unwrap();
            if inner.status.running {
                return false;
            }
            let rebuilding = inner
                .snapshot
                .as_ref()
                .map(|s| s.get("pricing").is_none_or(Value::is_null))
                .unwrap_or(false);
            inner.status = ScanStatus {
                running: true,
                done: 0,
                total: 0,
                rebuilding: Some(rebuilding),
                ..Default::default()
            };
        }
        let this = self.clone();
        std::thread::Builder::new()
            .name("local-usage-scan".to_string())
            .spawn(move || {
                let res = this.scan_blocking();
                let mut inner = this.inner.lock().unwrap();
                if let Err(err) = res {
                    let msg = err.to_string();
                    if msg.contains("incomplete rebuild") {
                        inner.status.error = Some(
                            "索引重建未完成，已保留旧报表。请检查数据源后重试。".to_string(),
                        );
                    } else {
                        inner.status.error = Some(format!("刷新未完成：{msg}"));
                    }
                }
                inner.status.running = false;
            })
            .ok();
        true
    }

    pub fn scan_blocking(&self) -> Result<Value> {
        let overrides = PricingOverrides::load(&self.state_dir);
        let overrides_stamp = {
            let p = self.state_dir.join("pricing-overrides.json");
            fs::metadata(&p)
                .map(|m| format!("{}:{}", m.len(), meta_mtime_or_zero(&m)))
                .unwrap_or_default()
        };

        let codex = inspect_source(&self.codex_root, discover_codex);
        let agy = inspect_source(&self.agy_root, discover_antigravity);
        let total = codex.0.len() + agy.0.len();
        {
            let mut inner = self.inner.lock().unwrap();
            inner.status.total = total;
        }

        let mut db = self.connect()?;
        let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let version = Self::db_version(&tx);
        if version > INDEX_VERSION {
            bail!("index was created by a newer application version");
        }
        let prev_overrides = tx
            .query_row("SELECT value FROM meta WHERE key='overrides_stamp'", [], |r| {
                r.get::<_, String>(0)
            })
            .unwrap_or_default();
        let prev_price_date = tx
            .query_row("SELECT value FROM meta WHERE key='price_checked_at'", [], |r| {
                r.get::<_, String>(0)
            })
            .unwrap_or_default();

        let rebuilding =
            version != INDEX_VERSION || prev_overrides != overrides_stamp || prev_price_date != PRICE_CHECKED_AT;

        let mut known: HashMap<String, HashMap<String, String>> = HashMap::new();
        {
            let mut stmt = tx.prepare("SELECT source, path, stamp FROM files")?;
            let rows = stmt.query_map([], |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, String>(2)?,
                ))
            })?;
            for r in rows {
                let (src, path, stamp) = r?;
                known.entry(src).or_default().insert(path, stamp);
            }
        }
        if rebuilding {
            tx.execute("DELETE FROM files", [])?;
        }

        let mut done = 0usize;
        let mut cached = 0usize;
        let mut diagnostics = BTreeMap::new();
        let mut incomplete = false;

        for (source, (paths, availability)) in [("codex", codex), ("agy", agy)] {
            let previous = known.remove(source).unwrap_or_default();
            let discovered: HashSet<String> = paths
                .iter()
                .map(|p| p.to_string_lossy().into_owned())
                .collect();
            let mut read = 0usize;
            let mut errors = 0usize;
            let mut retained = 0usize;

            for path in &paths {
                let key = path.to_string_lossy().into_owned();
                let res = (|| -> Result<(bool, [u64; 4], Option<Vec<StoredRow>>)> {
                    let fp = db_fingerprint(path)?;
                    let fp_json = serde_json::to_string(&fp)?;
                    let unchanged = !rebuilding && previous.get(&key) == Some(&fp_json);
                    if unchanged {
                        Ok((true, fp, None))
                    } else {
                        let (rows, stable_fp) = stable_summary(source, path, fp, &overrides)?;
                        Ok((false, stable_fp, Some(rows)))
                    }
                })();

                match res {
                    Ok((true, _, _)) => {
                        cached += 1;
                        read += 1;
                    }
                    Ok((false, fp, Some(rows))) => {
                        let fp_json = serde_json::to_string(&fp)?;
                        let rows_json = serde_json::to_string(&rows)?;
                        tx.execute(
                            "INSERT OR REPLACE INTO files VALUES (?1, ?2, ?3, ?4)",
                            params![source, key, fp_json, rows_json],
                        )?;
                        read += 1;
                    }
                    Ok((false, _, None)) => {}
                    Err(_) => {
                        errors += 1;
                        if previous.contains_key(&key) {
                            retained += 1;
                        }
                    }
                }
                done += 1;
                let mut inner = self.inner.lock().unwrap();
                inner.status.done = done;
                inner.status.source = Some(source.to_string());
                inner.status.cached = Some(cached);
            }

            if availability == "ok" && !rebuilding {
                for old_key in previous.keys() {
                    if !discovered.contains(old_key) {
                        tx.execute("DELETE FROM files WHERE path=?1", params![old_key])?;
                    }
                }
            } else if availability != "ok" {
                retained = previous.len();
            }

            diagnostics.insert(
                source.to_string(),
                SourceDiagnostic {
                    state: availability.to_string(),
                    files: paths.len(),
                    read,
                    errors,
                    retained,
                    scanned_at: local_time_iso(),
                },
            );
            incomplete |= errors > 0
                || availability == "unreadable"
                || (retained > 0 && availability == "missing");
        }

        {
            let mut inner = self.inner.lock().unwrap();
            inner.status.sources = Some(diagnostics.clone());
        }

        if LEGACY_VERSIONS.contains(&version) && incomplete {
            bail!("incomplete rebuild");
        }

        let metadata = ScanMetadata {
            scanned_at: local_time_iso(),
            sources: diagnostics,
            prices_checked_at: PRICE_CHECKED_AT.to_string(),
        };
        tx.execute(
            "INSERT OR REPLACE INTO meta VALUES ('version', ?1)",
            params![INDEX_VERSION.to_string()],
        )?;
        tx.execute(
            "INSERT OR REPLACE INTO meta VALUES ('overrides_stamp', ?1)",
            params![overrides_stamp],
        )?;
        tx.execute(
            "INSERT OR REPLACE INTO meta VALUES ('price_checked_at', ?1)",
            params![PRICE_CHECKED_AT],
        )?;
        tx.execute(
            "INSERT OR REPLACE INTO meta VALUES ('scan', ?1)",
            params![serde_json::to_string(&metadata)?],
        )?;

        let snapshot = self.make_snapshot(&tx, &metadata)?;
        tx.commit()?;

        self.inner.lock().unwrap().snapshot = Some(snapshot.clone());
        Ok(snapshot)
    }

    pub fn state_dir(&self) -> &Path {
        &self.state_dir
    }

    pub fn reprice(&self) -> Result<()> {
        let overrides = PricingOverrides::load(&self.state_dir);
        let overrides_stamp = {
            let p = self.state_dir.join("pricing-overrides.json");
            fs::metadata(&p)
                .map(|m| format!("{}:{}", m.len(), meta_mtime_or_zero(&m)))
                .unwrap_or_default()
        };
        let mut db = self.connect()?;
        let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let version = Self::db_version(&tx);
        if version != INDEX_VERSION {
            return Ok(());
        }
        let Ok(raw_meta) =
            tx.query_row("SELECT value FROM meta WHERE key='scan'", [], |r| {
                r.get::<_, String>(0)
            })
        else {
            return Ok(());
        };
        let Ok(metadata) = serde_json::from_str::<ScanMetadata>(&raw_meta) else {
            return Ok(());
        };

        let mut updates: Vec<(String, String)> = Vec::new();
        {
            let mut stmt = tx.prepare("SELECT path, rows FROM files")?;
            let mapped = stmt.query_map([], |r| {
                Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))
            })?;
            for item in mapped {
                let (path, raw_rows) = item?;
                let Ok(mut rows) = serde_json::from_str::<Vec<StoredRow>>(&raw_rows) else {
                    continue;
                };
                for row in &mut rows {
                    let input_sum = row.fresh + row.cache + row.write;
                    let price = price_for(&row.model, &row.day, input_sum, &overrides);
                    let (cost, unpriced) = price.estimate([row.fresh, row.cache, row.write, row.output]);
                    row.price = price;
                    row.cost = cost;
                    row.unpriced = unpriced;
                }
                updates.push((path, serde_json::to_string(&rows)?));
            }
        }
        for (path, json_rows) in updates {
            tx.execute(
                "UPDATE files SET rows=?1 WHERE path=?2",
                params![json_rows, path],
            )?;
        }
        tx.execute(
            "INSERT OR REPLACE INTO meta VALUES ('overrides_stamp', ?1)",
            params![overrides_stamp],
        )?;
        let snapshot = self.make_snapshot(&tx, &metadata)?;
        tx.commit()?;
        self.inner.lock().unwrap().snapshot = Some(snapshot);
        Ok(())
    }

    pub fn data(&self) -> (Option<Value>, ScanStatus) {
        let inner = self.inner.lock().unwrap();
        (inner.snapshot.clone(), inner.status.clone())
    }
}

fn meta_mtime_or_zero(meta: &fs::Metadata) -> u128 {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        meta.last_write_time() as u128
    }
    #[cfg(not(windows))]
    {
        meta.modified()
            .ok()
            .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
            .map(|d| d.as_nanos())
            .unwrap_or(0)
    }
}
