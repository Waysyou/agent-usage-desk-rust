#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod engine;
mod pricing;
mod proto;
mod readers;
mod server;
mod win;

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;

use anyhow::{bail, Context, Result};
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use base64::Engine;
use clap::Parser;
use regex::Regex;
use serde_json::{json, Value};
use tokio::net::TcpListener;
use tokio::sync::Notify;

use crate::engine::UsageIndex;
use crate::server::{build_router, AppState};
use crate::win::InstanceGuard;

const APP_TITLE: &str = "Agent Usage Desk";

#[derive(Debug, Parser)]
#[command(name = "agent-usage-desk", about = "Agent Usage Desk (Rust)")]
struct Args {
    /// Run loopback server without launching the WebView2 desktop window.
    #[arg(long)]
    no_browser: bool,
    /// Start without triggering an automatic initial scan.
    #[arg(long)]
    no_scan: bool,
    /// Scan once, print a JSON summary to stdout, and exit.
    #[arg(long)]
    summary: bool,
    /// Custom state directory (defaults to %LOCALAPPDATA%\AgentUsageDesk).
    #[arg(long)]
    state: Option<PathBuf>,
    /// Custom Codex home directory (defaults to %CODEX_HOME% or ~/.codex).
    #[arg(long)]
    codex_root: Option<PathBuf>,
    /// Custom Gemini root directory (defaults to %GEMINI_CLI_HOME% or ~/.gemini).
    #[arg(long)]
    gemini_root: Option<PathBuf>,
}

fn home_dir() -> PathBuf {
    std::env::var_os("USERPROFILE")
        .or_else(|| std::env::var_os("HOME"))
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("."))
}

fn resolve_asset_root(sub: &str) -> Option<PathBuf> {
    if let Ok(exe) = std::env::current_exe() {
        if let Some(dir) = exe.parent() {
            let candidate = dir.join(sub);
            if candidate.exists() {
                return Some(candidate);
            }
            // Support running directly from target/{debug,release}/ inside the project directory.
            if let Some(root) = dir.parent().and_then(Path::parent) {
                let c2 = root.join(sub);
                if c2.exists() {
                    return Some(c2);
                }
            }
        }
    }
    let cwd_c = PathBuf::from(sub);
    if cwd_c.exists() {
        return Some(cwd_c);
    }
    None
}

fn generate_prefix() -> Result<String> {
    let mut bytes = [0u8; 24];
    getrandom::getrandom(&mut bytes).map_err(|e| anyhow::anyhow!("csprng error: {e}"))?;
    Ok(format!("/{}/", URL_SAFE_NO_PAD.encode(bytes)))
}

fn find_chromium_app_browser() -> Option<PathBuf> {
    let candidates = [
        r"C:\Program Files (x86)\Microsoft\Edge\Application\msedge.exe",
        r"C:\Program Files\Microsoft\Edge\Application\msedge.exe",
        r"C:\Program Files\Google\Chrome\Application\chrome.exe",
        r"C:\Program Files (x86)\Google\Chrome\Application\chrome.exe",
    ];
    candidates.into_iter().map(PathBuf::from).find(|p| p.is_file())
}

fn open_dashboard(url: &str, state_dir: &Path) -> Result<bool> {
    if let Some(host_dir) = resolve_asset_root("host") {
        let host_exe = host_dir.join("DeskWindow.exe");
        if host_exe.is_file() {
            let status = Command::new(&host_exe)
                .arg(url)
                .arg(state_dir.join("WebView2"))
                .status()
                .with_context(|| format!("launch {}", host_exe.display()))?;
            if !status.success() {
                bail!("窗口宿主退出异常: {status}");
            }
            return Ok(true); // Window closed -> shut down server.
        }
    }
    // Standalone fallback when running directly from a clean GitHub build without `host/`.
    if let Some(browser) = find_chromium_app_browser() {
        Command::new(browser)
            .arg(format!("--app={url}"))
            .arg(format!("--user-data-dir={}", state_dir.join("AppProfile").display()))
            .arg("--no-first-run")
            .spawn()
            .context("launch browser app window")?;
        return Ok(false); // Wait for /api/quit.
    }
    Command::new("cmd")
        .args(["/C", "start", "", url])
        .spawn()
        .context("open default browser")?;
    Ok(false)
}

fn print_summary(snapshot: &Value) {
    let rows = snapshot
        .get("rows")
        .and_then(Value::as_array)
        .map(Vec::as_slice)
        .unwrap_or(&[]);

    #[derive(Default, serde::Serialize)]
    struct ModelAgg {
        sources: Vec<String>,
        fresh: u64,
        cache: u64,
        write: u64,
        output: u64,
        reasoning: u64,
        total_tokens: u64,
        cost_usd: f64,
        unpriced_tokens: u64,
        calls: u64,
    }

    let mut by_model: BTreeMap<String, ModelAgg> = BTreeMap::new();
    let mut total_tokens = 0u64;
    let mut total_cost = 0.0f64;
    let mut total_unpriced = 0u64;

    for row in rows {
        let Some(arr) = row.as_array() else {
            continue;
        };
        if arr.len() < 14 {
            continue;
        }
        let source = arr[1].as_str().unwrap_or("");
        let model = arr[2].as_str().unwrap_or("");
        let fresh = arr[5].as_u64().unwrap_or(0);
        let cache = arr[6].as_u64().unwrap_or(0);
        let write = arr[7].as_u64().unwrap_or(0);
        let output = arr[8].as_u64().unwrap_or(0);
        let reasoning = arr[9].as_u64().unwrap_or(0);
        let cost = arr[10].as_f64().unwrap_or(0.0);
        let unpriced = arr[11].as_u64().unwrap_or(0);
        let calls = arr[12].as_u64().unwrap_or(0);
        let tok = fresh + cache + write + output;

        total_tokens += tok;
        total_cost += cost;
        total_unpriced += unpriced;

        let entry = by_model.entry(model.to_string()).or_default();
        if !entry.sources.iter().any(|s| s == source) {
            entry.sources.push(source.to_string());
        }
        entry.fresh += fresh;
        entry.cache += cache;
        entry.write += write;
        entry.output += output;
        entry.reasoning += reasoning;
        entry.total_tokens += tok;
        entry.cost_usd += cost;
        entry.unpriced_tokens += unpriced;
        entry.calls += calls;
    }

    let out = json!({
        "scannedAt": snapshot.get("scannedAt"),
        "pricesCheckedAt": snapshot.get("pricesCheckedAt"),
        "sources": snapshot.get("sources"),
        "totals": {
            "tokens": total_tokens,
            "costUsd": total_cost,
            "unpricedTokens": total_unpriced,
            "rowCount": rows.len(),
        },
        "models": by_model,
    });
    println!(
        "{}",
        serde_json::to_string_pretty(&out).unwrap_or_else(|_| out.to_string())
    );
}

fn run(args: Args) -> Result<()> {
    let home = home_dir();
    let state_dir = args.state.unwrap_or_else(|| {
        std::env::var_os("LOCALAPPDATA")
            .map(PathBuf::from)
            .unwrap_or_else(|| home.clone())
            .join("AgentUsageDesk")
    });
    std::fs::create_dir_all(&state_dir)
        .with_context(|| format!("create {}", state_dir.display()))?;

    let codex_root = args
        .codex_root
        .or_else(|| std::env::var_os("CODEX_HOME").filter(|v| !v.is_empty()).map(PathBuf::from))
        .unwrap_or_else(|| home.join(".codex"));
    let gemini_root = args
        .gemini_root
        .or_else(|| {
            std::env::var_os("GEMINI_CLI_HOME")
                .filter(|v| !v.is_empty())
                .map(PathBuf::from)
        })
        .unwrap_or_else(|| home.join(".gemini"));

    let codex_root = std::fs::canonicalize(&codex_root).unwrap_or(codex_root);
    let gemini_root = std::fs::canonicalize(&gemini_root).unwrap_or(gemini_root);

    if args.summary {
        let index = UsageIndex::new(state_dir, codex_root, gemini_root)?;
        let snapshot = index.scan_blocking()?;
        print_summary(&snapshot);
        return Ok(());
    }

    let Some(_guard) = InstanceGuard::acquire(&state_dir)? else {
        if !args.no_browser && !win::focus_dashboard(APP_TITLE) {
            let active_file = state_dir.join("active-url.txt");
            if let Ok(url) = std::fs::read_to_string(&active_file) {
                let url = url.trim();
                let re = Regex::new(r"^http://127\.0\.0\.1:\d{1,5}/[A-Za-z0-9_-]+/$").unwrap();
                if re.is_match(url) {
                    let _ = open_dashboard(url, &state_dir);
                }
            }
        }
        return Ok(());
    };

    let active_file = state_dir.join("active-url.txt");
    let preference_path = state_dir.join("appearance.txt");
    let index = UsageIndex::new(state_dir.clone(), codex_root, gemini_root)?;
    let prefix = generate_prefix()?;

    let rt = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()?;

    let shutdown = Arc::new(Notify::new());
    let (port, server_handle) = rt.block_on(async {
        let listener = TcpListener::bind(("127.0.0.1", 0)).await?;
        let port = listener.local_addr()?.port();
        let state = AppState::new(
            index.clone(),
            prefix.clone(),
            port,
            preference_path,
            shutdown.clone(),
        );
        let router = build_router(state);
        let sd = shutdown.clone();
        let handle = tokio::spawn(async move {
            let _ = axum::serve(listener, router)
                .with_graceful_shutdown(async move {
                    sd.notified().await;
                })
                .await;
        });
        Ok::<_, anyhow::Error>((port, handle))
    })?;

    let url = format!("http://127.0.0.1:{port}{prefix}");
    let _ = std::fs::write(&active_file, &url);

    let run_result = (|| -> Result<()> {
        if !args.no_scan {
            index.start_scan();
        }
        if args.no_browser {
            println!("{url}");
            rt.block_on(server_handle)?;
        } else {
            match open_dashboard(&url, &state_dir) {
                Ok(true) => {
                    shutdown.notify_one();
                    let _ = rt.block_on(server_handle);
                }
                Ok(false) => {
                    rt.block_on(server_handle)?;
                }
                Err(err) => {
                    shutdown.notify_one();
                    let _ = rt.block_on(server_handle);
                    return Err(err);
                }
            }
        }
        Ok(())
    })();

    let _ = std::fs::remove_file(&active_file);
    run_result
}

fn main() {
    let args = Args::parse();
    let gui_dialog = !args.no_browser && !args.summary;
    if args.no_browser || args.summary {
        win::attach_parent_console_if_needed();
    }
    if let Err(err) = run(args) {
        win::error_message(
            APP_TITLE,
            &format!("无法启动本地看板。\n\n{err:#}"),
            gui_dialog,
        );
        std::process::exit(1);
    }
}
