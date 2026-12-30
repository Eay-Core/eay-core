mod connect;
mod logging;
mod service;
mod update;

use axum::{body::HttpBody, routing::get, Json};
use eay_gateway::core::engine::ActivityHub;
use eay_gateway::core::{local_usage, GatewayEngine, GatewayStore};
use eay_gateway::{gateway_router, gateway_service};
use futures::StreamExt;
use serde_json::{json, Value};
use std::env;
use std::future::IntoFuture;
use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::atomic::Ordering;

struct Config {
    host: String,
    port: u16,
    data_dir: PathBuf,
    /// Exit after this long without HTTP requests; None runs until stopped.
    idle_exit: Option<std::time::Duration>,
    /// Wait for another gateway on the same data folder instead of exiting.
    wait: bool,
    /// Started by the Windows login launcher: stop when stdin closes, and leave restarts to it.
    supervised: bool,
}

const SUPERVISED: &str = "--supervised";
/// Tells the login launcher to start the gateway again. Same as in launcher.rs.
const RESTART_EXIT_CODE: i32 = 75;

/// Per-user data folder, plus the folder older versions (Notchi Gateway) used.
fn data_dirs() -> (PathBuf, Option<PathBuf>) {
    #[cfg(target_os = "windows")]
    if let Some(appdata) = env::var("APPDATA").ok().filter(|a| !a.is_empty()) {
        let base = PathBuf::from(appdata);
        return (base.join("eay-gateway"), Some(base.join("notchi-gateway")));
    }
    match env::var("HOME").or_else(|_| env::var("USERPROFILE")).ok().filter(|h| !h.is_empty()) {
        Some(home) => {
            let home = PathBuf::from(home);
            (home.join(".eay-gateway"), Some(home.join(".notchi-gateway")))
        }
        None => (PathBuf::from(".eay-gateway"), None),
    }
}

/// The default data folder; on first run it takes over the old Notchi Gateway folder so
/// connected accounts and keys survive the rename.
fn default_data_dir() -> PathBuf {
    let (dir, legacy) = data_dirs();
    if let Some(old) = legacy.filter(|old| old.join("gateway.db").exists()) {
        if let Err(e) = adopt_legacy(&old, &dir) {
            eprintln!("could not move {} to {}: {e}; using the old folder", old.display(), dir.display());
            return old;
        }
    }
    dir
}

/// Moves the old folder to `dir`, unless `dir` is already in use. A `dir` that holds only `bin` is
/// a gateway installed by an app that has not run yet; its `bin` is kept.
fn adopt_legacy(old: &std::path::Path, dir: &std::path::Path) -> std::io::Result<()> {
    if dir.exists() {
        if std::fs::read_dir(dir)?.any(|e| e.map_or(true, |e| e.file_name() != "bin")) {
            return Ok(());
        }
        let bin = dir.join("bin");
        if bin.exists() {
            std::fs::rename(bin, old.join("bin"))?;
        }
        std::fs::remove_dir(dir)?;
    }
    std::fs::rename(old, dir)
}

/// Exclusive lock on `<data>/gateway.lock`; fails if another gateway already uses this folder.
fn lock_data_dir(dir: &std::path::Path) -> Result<std::fs::File, String> {
    std::fs::create_dir_all(dir).map_err(|e| format!("cannot create data folder {}: {e}", dir.display()))?;
    let path = dir.join("gateway.lock");
    let file = std::fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(&path)
        .map_err(|e| format!("cannot open {}: {e}", path.display()))?;
    match file.try_lock() {
        Ok(()) => Ok(file),
        Err(std::fs::TryLockError::WouldBlock) => {
            Err(format!("another eay-gateway is already using {}; use that one or pass a different --data-dir", dir.display()))
        }
        Err(std::fs::TryLockError::Error(e)) => Err(format!("cannot lock {}: {e}", path.display())),
    }
}

/// `EAY_GATEWAY_*`, falling back to the older `NOTCHI_GATEWAY_*` names.
fn env_var(name: &str) -> Option<String> {
    env::var(format!("EAY_GATEWAY_{name}")).or_else(|_| env::var(format!("NOTCHI_GATEWAY_{name}"))).ok().filter(|v| !v.is_empty())
}

fn default_port() -> u16 {
    env_var("PORT").and_then(|v| v.parse().ok()).unwrap_or(20129)
}

fn parse_args() -> Result<Config, String> {
    let mut host = env_var("HOST").unwrap_or_else(|| "127.0.0.1".to_string());
    let mut port = default_port();
    let mut data_dir = env_var("DATA_DIR").map(PathBuf::from).unwrap_or_else(default_data_dir);
    let mut idle_exit = None;
    let mut wait = false;
    let mut supervised = false;

    let mut args = env::args().skip(1);
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "-h" | "--help" => {
                println!(
                    "eay-gateway {}\n\nUSAGE:\n  eay-gateway [OPTIONS]\n\nOPTIONS:\n  --host <HOST>          Bind host (default: 127.0.0.1, env: EAY_GATEWAY_HOST)\n  --port <PORT>          Bind port (default: 20129, env: EAY_GATEWAY_PORT)\n  --data-dir <PATH>      Data directory (default: ~/.eay-gateway, env: EAY_GATEWAY_DATA_DIR)\n  --admin-token <T>      Full admin access token (env: EAY_GATEWAY_ADMIN_TOKEN)\n  --admin-read-token <T> Read-only (GET) admin token (env: EAY_GATEWAY_ADMIN_READ_TOKEN)\n  --console-origin <O>   Browser origin(s) allowed to call the gateway, comma-separated, e.g. EAY Workspace\n                         or a custom web UI (env: EAY_GATEWAY_CONSOLE_ORIGINS). http://localhost:<port> is always allowed\n  --idle-exit <MIN>      Exit after MIN minutes without requests (for apps that share one gateway)\n  --wait                 While another gateway uses the data folder, wait for it to stop (for login items)\n  -V, --version          Print version\n  -h, --help             Print help\n\nENVIRONMENT:\n  EAY_GATEWAY_LOG        Log level on stderr: off, error, warn (default), info, debug, trace\n\nCOMMANDS:\n  service install [OPTIONS]  Start at login with these options (service uninstall | status)\n  connect [TOOL]             Use the gateway in Claude Code, Codex CLI or Antigravity (disconnect <TOOL> undoes it)\n  update                     Replace this binary with the latest signed release (not for Homebrew installs)",
                    env!("CARGO_PKG_VERSION")
                );
                std::process::exit(0);
            }
            "--host" => {
                host = args.next().ok_or("--host requires a value")?;
            }
            "--port" => {
                let val = args.next().ok_or("--port requires a value")?;
                port = val.parse().map_err(|_| format!("invalid --port value: {val}"))?;
            }
            "--data-dir" => {
                let val = args.next().ok_or("--data-dir requires a value")?;
                data_dir = PathBuf::from(val);
            }
            "--admin-token" => {
                let val = args.next().ok_or("--admin-token requires a value")?;
                std::env::set_var("EAY_GATEWAY_ADMIN_TOKEN", val);
            }
            "--admin-read-token" => {
                let val = args.next().ok_or("--admin-read-token requires a value")?;
                std::env::set_var("EAY_GATEWAY_ADMIN_READ_TOKEN", val);
            }
            "--console-origin" => {
                let val = args.next().ok_or("--console-origin requires an origin, e.g. https://nannndev.github.io")?;
                std::env::set_var("EAY_GATEWAY_CONSOLE_ORIGINS", val);
            }
            "--idle-exit" => {
                let val = args.next().ok_or("--idle-exit requires minutes")?;
                let mins: u64 = val.parse().map_err(|_| format!("invalid --idle-exit value: {val}"))?;
                idle_exit = (mins > 0).then(|| std::time::Duration::from_secs(mins * 60));
            }
            "--wait" => wait = true,
            // Not in the help: only the login launcher passes it.
            SUPERVISED => supervised = true,
            other => return Err(format!("unknown argument: {other}")),
        }
    }

    Ok(Config { host, port, data_dir, idle_exit, wait, supervised })
}

async fn root_health() -> Json<Value> {
    Json(json!({
        "status": "ok",
        "service": "eay-gateway",
        "version": env!("CARGO_PKG_VERSION"),
    }))
}

/// How long running requests may take to finish after a stop. EAY Workspace kills the process after 5 s.
const SHUTDOWN_GRACE: std::time::Duration = std::time::Duration::from_secs(3);

/// Resolves once stdin closes, or never when the gateway is not `supervised`. The login launcher holds
/// the other end, so this is how the gateway learns that its scheduled task was ended.
async fn launcher_gone(supervised: bool) {
    if !supervised {
        return std::future::pending().await;
    }
    let (tx, rx) = tokio::sync::oneshot::channel();
    // A plain thread: the runtime would wait for a blocked read when it shuts down.
    std::thread::spawn(move || {
        let _ = std::io::copy(&mut std::io::stdin(), &mut std::io::sink());
        let _ = tx.send(());
    });
    let _ = rx.await;
}

async fn shutdown_signal(supervised: bool) {
    let ctrl_c = async {
        let _ = tokio::signal::ctrl_c().await;
    };

    #[cfg(unix)]
    let terminate = async {
        if let Ok(mut sig) = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate()) {
            sig.recv().await;
        } else {
            std::future::pending::<()>().await;
        }
    };

    #[cfg(not(unix))]
    let terminate = std::future::pending::<()>();

    tokio::select! {
        _ = ctrl_c => {},
        _ = terminate => {},
        _ = launcher_gone(supervised) => {},
    }
}

/// Resolves once no request has arrived for `limit`. Work that is still going counts as a request.
async fn idle_timeout(
    last_request: std::sync::Arc<std::sync::Mutex<std::time::Instant>>,
    limit: std::time::Duration,
    busy: impl Fn() -> bool,
) {
    loop {
        tokio::time::sleep(std::time::Duration::from_secs(30)).await;
        if busy() {
            if let Ok(mut t) = last_request.lock() {
                *t = std::time::Instant::now();
            }
        }
        let idle = last_request.lock().map(|t| t.elapsed()).unwrap_or_default();
        if idle >= limit {
            eprintln!("no requests for {} min; exiting", limit.as_secs() / 60);
            return;
        }
    }
}

fn touched(marker: &std::path::Path) -> Option<std::time::SystemTime> {
    std::fs::metadata(marker).and_then(|m| m.modified()).ok()
}

/// Resolves once `eay-gateway update` has touched the marker and nothing has been running for five
/// seconds, so an agent between two requests is not cut off either.
async fn replaced(marker: PathBuf, hub: ActivityHub) {
    let at_start = touched(&marker);
    let mut quiet = 0;
    while quiet < 5 {
        tokio::time::sleep(std::time::Duration::from_secs(1)).await;
        let updated = touched(&marker).is_some_and(|t| Some(t) != at_start);
        quiet = if updated && !hub.is_busy() { quiet + 1 } else { 0 };
    }
}

fn main() {
    let exe = update::this_exe();
    let runtime = match tokio::runtime::Runtime::new() {
        Ok(r) => r,
        Err(e) => {
            eprintln!("cannot start: {e}");
            std::process::exit(1);
        }
    };
    let restart = runtime.block_on(serve(exe.clone()));
    // Ends the commands the gateway started. Blocking work such as a git clone cannot be ended and would
    // hold up the stop or the restart for as long as it takes, so it only gets a moment.
    runtime.shutdown_timeout(std::time::Duration::from_secs(1));
    if let (true, Some(exe)) = (restart, exe) {
        relaunch(&exe);
    }
}

/// Runs the updated binary with the same options. On Unix it keeps this process id, so launchd and
/// systemd see one uninterrupted service. On Windows the login launcher does it, so that the scheduled
/// task keeps running with the gateway.
fn relaunch(exe: &std::path::Path) {
    if env::args_os().any(|a| a == SUPERVISED) {
        std::process::exit(RESTART_EXIT_CODE);
    }
    let mut cmd = std::process::Command::new(exe);
    cmd.args(env::args_os().skip(1));
    #[cfg(unix)]
    let failed = Some(std::os::unix::process::CommandExt::exec(&mut cmd));
    #[cfg(not(unix))]
    let failed = cmd.spawn().err();
    if let Some(e) = failed {
        eprintln!("could not start the updated gateway: {e}");
        std::process::exit(1);
    }
}

/// Runs the command line. Returns true when this program is to be started again, from a binary that
/// may have been updated; by then the port and the data folder are free.
async fn serve(exe: Option<PathBuf>) -> bool {
    let argv: Vec<String> = env::args().skip(1).collect();
    if argv.first().map(String::as_str) == Some("service") {
        std::process::exit(service::run(&argv[1..]));
    }
    if let Some(command @ ("connect" | "disconnect")) = argv.first().map(String::as_str) {
        std::process::exit(connect::run(command, &argv[1..], default_port()));
    }
    if matches!(argv.first().map(String::as_str), Some("-V" | "--version")) {
        println!("eay-gateway {}", env!("CARGO_PKG_VERSION"));
        return false;
    }
    if argv.first().map(String::as_str) == Some("update") {
        let Some(exe) = exe else {
            eprintln!("error: cannot find this program's path");
            std::process::exit(1);
        };
        std::process::exit(update::run(&exe).await);
    }
    let cfg = match parse_args() {
        Ok(c) => c,
        Err(e) => {
            eprintln!("error: {e}");
            std::process::exit(2);
        }
    };

    if let Err(e) = logging::init(env_var("LOG").as_deref()) {
        eprintln!("error: {e}");
        std::process::exit(2);
    }

    let addr: SocketAddr = match format!("{}:{}", cfg.host, cfg.port).parse() {
        Ok(a) => a,
        Err(e) => {
            eprintln!("invalid bind address {}:{}: {e}", cfg.host, cfg.port);
            std::process::exit(2);
        }
    };

    // Two gateways sharing a data folder would refresh the same OAuth tokens and invalidate each
    // other's; hold an exclusive lock for the life of the process (released by the OS on exit).
    let _lock = match lock_data_dir(&cfg.data_dir) {
        Ok(f) => f,
        Err(e) if cfg.wait => {
            eprintln!("{e}; waiting for it to stop");
            let marker = exe.as_deref().map(update::restart_marker);
            let at_start = marker.as_deref().and_then(touched);
            let mut stopped = std::pin::pin!(launcher_gone(cfg.supervised));
            loop {
                tokio::select! {
                    _ = tokio::time::sleep(std::time::Duration::from_secs(2)) => {},
                    _ = &mut stopped => return false,
                }
                // Updated meanwhile: start afresh, which also lets go of the old file on Windows.
                if marker.as_deref().and_then(touched) != at_start {
                    return true;
                }
                if let Ok(f) = lock_data_dir(&cfg.data_dir) {
                    // A new process would no longer belong to the scheduled task, so `/End` could not stop it.
                    if cfg!(windows) {
                        break f;
                    }
                    // Homebrew updates do not touch the marker, so start afresh here too.
                    return true;
                }
            }
        }
        Err(e) => {
            eprintln!("{e}");
            std::process::exit(3);
        }
    };

    let store = match GatewayStore::new(&cfg.data_dir) {
        Ok(s) => s,
        Err(e) => {
            eprintln!("failed to initialize gateway store at {}: {e}", cfg.data_dir.display());
            std::process::exit(1);
        }
    };
    store.seed_default_skills();
    if let Err(e) = eay_gateway::core::control::seed_assistant(&store) {
        eprintln!("failed to seed the workspace assistant: {e}");
    }

    let engine = GatewayEngine::new(store);
    engine.restore_subagent_history();
    {
        // Keep provider model lists fresh: check hourly, refetch lists older than a day.
        let engine = engine.clone();
        tokio::spawn(async move {
            loop {
                eay_gateway::core::models::sync_stale_models(&engine).await;
                tokio::time::sleep(std::time::Duration::from_secs(3600)).await;
            }
        });
    }
    {
        let store = engine.store.clone();
        tokio::spawn(async move {
            loop {
                let store = store.clone();
                let import = move || local_usage::enabled(&store).then(|| local_usage::import(&store));
                let _ = tokio::task::spawn_blocking(import).await;
                tokio::time::sleep(std::time::Duration::from_secs(600)).await;
            }
        });
    }
    tokio::spawn(eay_gateway::telegram::run(engine.clone()));
    // Apps that start the gateway on demand pass --idle-exit, so it outlives any one app but
    // still goes away once nobody uses it.
    let last_request = std::sync::Arc::new(std::sync::Mutex::new(std::time::Instant::now()));
    let touch = last_request.clone();
    let hub = engine.activity.clone();
    let store = engine.store.clone();
    let working = hub.clone();
    let app = gateway_router(engine).route("/health", get(root_health)).layer(axum::middleware::from_fn(
        move |req: axum::extract::Request, next: axum::middleware::Next| {
            if let Ok(mut t) = touch.lock() {
                *t = std::time::Instant::now();
            }
            // GET is health checks, lists and the event stream, which stays open for as long as an app does.
            let work = (req.method() != axum::http::Method::GET).then(|| working.begin_work());
            async move {
                let resp = next.run(req).await;
                if work.is_none() || resp.body().size_hint().exact().is_some() {
                    return resp;
                }
                let (parts, body) = resp.into_parts();
                let stream = body.into_data_stream().map(move |chunk| {
                    let _ = &work; // busy until the answer has been streamed
                    chunk
                });
                axum::response::Response::from_parts(parts, axum::body::Body::from_stream(stream))
            }
        },
    ));

    let listener = match tokio::net::TcpListener::bind(addr).await {
        Ok(l) => l,
        Err(e) => {
            eprintln!("failed to bind {addr}: {e}");
            std::process::exit(1);
        }
    };

    let _ = std::io::Write::write_fmt(
        &mut std::io::stderr(),
        format_args!("eay-gateway v{} listening on http://{} (data: {})\n", env!("CARGO_PKG_VERSION"), addr, cfg.data_dir.display()),
    );

    let updated = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let restarting = updated.clone();
    let idled = std::sync::Arc::new(tokio::sync::Notify::new());
    let idling = idled.clone();
    let hub_after = hub.clone();
    // The peer address tells callers on this machine from remote ones that claim `Host: localhost`.
    let service =
        axum::ServiceExt::<axum::extract::Request>::into_make_service_with_connect_info::<std::net::SocketAddr>(gateway_service(app));
    let server = axum::serve(listener, service).with_graceful_shutdown(async move {
        let idle = async {
            match cfg.idle_exit {
                Some(limit) => idle_timeout(last_request, limit, || hub.is_busy() || eay_gateway::telegram::connected(&store)).await,
                None => std::future::pending().await,
            }
        };
        let new_binary = async {
            match exe {
                Some(exe) => replaced(update::restart_marker(&exe), hub.clone()).await,
                None => std::future::pending().await,
            }
        };
        tokio::select! {
            _ = shutdown_signal(cfg.supervised) => {},
            _ = idle => idling.notify_one(),
            _ = new_binary => restarting.store(true, Ordering::Relaxed),
        }
    });
    tokio::select! {
        result = server.into_future() => {
            if let Err(e) = result {
                eprintln!("server error: {e}");
                std::process::exit(1);
            }
            // With no app connected the server ends at once, also when it is to start again.
            updated.load(Ordering::Relaxed)
        }
        // Event streams never end by themselves, so open connections only get a short time to finish.
        // Listens for the signal itself, so a stop also works while a restart waits for running work.
        _ = async {
            tokio::select! {
                _ = shutdown_signal(cfg.supervised) => {},
                _ = idled.notified() => {},
            }
            tokio::time::sleep(SHUTDOWN_GRACE).await;
        } => false,
        // For the same reason a restart waits only for real work.
        _ = async {
            loop {
                tokio::time::sleep(std::time::Duration::from_millis(500)).await;
                if updated.load(Ordering::Relaxed) && !hub_after.is_busy() {
                    break;
                }
            }
        } => true,
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::{adopt_legacy, lock_data_dir};

    #[test]
    fn the_old_folder_moves_even_when_an_app_installed_the_binary_first() {
        let home = tempfile::tempdir().unwrap();
        let (old, dir) = (home.path().join("old"), home.path().join("new"));
        std::fs::create_dir_all(&old).unwrap();
        std::fs::create_dir_all(dir.join("bin")).unwrap();
        std::fs::write(old.join("gateway.db"), "accounts").unwrap();
        std::fs::write(dir.join("bin/eay-gateway"), "binary").unwrap();
        adopt_legacy(&old, &dir).unwrap();
        assert_eq!(std::fs::read_to_string(dir.join("gateway.db")).unwrap(), "accounts");
        assert_eq!(std::fs::read_to_string(dir.join("bin/eay-gateway")).unwrap(), "binary");
        assert!(!old.exists());
    }

    #[test]
    fn a_folder_in_use_is_not_replaced_by_the_old_one() {
        let home = tempfile::tempdir().unwrap();
        let (old, dir) = (home.path().join("old"), home.path().join("new"));
        for d in [&old, &dir] {
            std::fs::create_dir_all(d).unwrap();
            std::fs::write(d.join("gateway.db"), d.file_name().unwrap().to_str().unwrap()).unwrap();
        }
        adopt_legacy(&old, &dir).unwrap();
        assert_eq!(std::fs::read_to_string(dir.join("gateway.db")).unwrap(), "new");
        assert!(old.exists());
    }

    #[test]
    fn a_second_lock_on_the_same_data_dir_is_refused() {
        let dir = tempfile::tempdir().unwrap();
        let _first = lock_data_dir(dir.path()).unwrap();
        assert!(lock_data_dir(dir.path()).is_err());
    }

    #[test]
    fn the_lock_is_free_again_once_released() {
        let dir = tempfile::tempdir().unwrap();
        drop(lock_data_dir(dir.path()).unwrap());
        assert!(lock_data_dir(dir.path()).is_ok());
    }
}
