//! Runs the better-review TypeScript API as a child process (or attaches to one that is already
//! running) and hands back an authenticated client.
//!
//! Resolution order for the server checkout:
//!   1. `BETTER_REVIEW_API_URL` + `BETTER_REVIEW_API_TOKEN` → attach, spawn nothing.
//!   2. `BETTER_REVIEW_SERVER_DIR`
//!   3. `<App>.app/Contents/Resources/server` (bundled)
//!   4. `<repo>/server` (git submodule, dev builds)
//!   5. `~/Work/better-review`
//!
//! If a dev server from that checkout is already running on :3001 (its `.better-review-api-token`
//! exists and the healthcheck answers), the app attaches to it instead of contending for the
//! server's database locks.

use std::fs;
use std::io::Read;
use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::Mutex;
use std::time::{Duration, Instant};

use crate::api::Api;

static CHILD: Mutex<Option<Child>> = Mutex::new(None);

pub fn random_bytes(buf: &mut [u8]) {
    if let Ok(mut f) = fs::File::open("/dev/urandom") {
        if f.read_exact(buf).is_ok() {
            return;
        }
    }
    // Fallback: time-seeded xorshift (never used on macOS/Linux in practice).
    let mut x = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_nanos() as u64).unwrap_or(1) | 1;
    for b in buf.iter_mut() {
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        *b = x as u8;
    }
}

pub fn data_dir() -> PathBuf {
    let home = std::env::var_os("HOME").map(PathBuf::from).unwrap_or_else(|| PathBuf::from("."));
    let dir = if cfg!(target_os = "macos") {
        home.join("Library/Application Support/BetterReview")
    } else {
        std::env::var_os("XDG_DATA_HOME").map(PathBuf::from).unwrap_or_else(|| home.join(".local/share")).join("better-review-desktop")
    };
    let _ = fs::create_dir_all(&dir);
    dir
}

pub fn log_path() -> PathBuf {
    data_dir().join("server.log")
}

fn is_server_dir(p: &Path) -> bool {
    p.join("packages/better-review/src/index.ts").is_file()
}

fn server_dir() -> Option<PathBuf> {
    let mut candidates = Vec::new();
    if let Some(d) = std::env::var_os("BETTER_REVIEW_SERVER_DIR") {
        candidates.push(PathBuf::from(d));
    }
    if let Ok(exe) = std::env::current_exe() {
        if let Some(contents) = exe.parent().and_then(Path::parent) {
            candidates.push(contents.join("Resources/server"));
        }
    }
    candidates.push(Path::new(env!("CARGO_MANIFEST_DIR")).join("../server"));
    if let Some(home) = std::env::var_os("HOME") {
        candidates.push(PathBuf::from(home).join("Work/better-review"));
    }
    let valid: Vec<PathBuf> = candidates.into_iter().filter(|p| is_server_dir(p)).collect();
    // Prefer a checkout whose dependencies are installed.
    let pick = valid.iter().find(|p| p.join("node_modules").is_dir()).or(valid.first()).cloned();
    pick.map(|p| p.canonicalize().unwrap_or(p))
}

/// GUI apps on macOS get a minimal PATH; ask the user's login shell for theirs so `node`, `gh`
/// and `git` resolve the same way they do in a terminal.
pub(crate) fn login_path() -> String {
    let current = std::env::var("PATH").unwrap_or_default();
    let shell = std::env::var("SHELL").unwrap_or_else(|_| "/bin/zsh".into());
    let out = Command::new(&shell).args(["-ilc", "printf '__PATH__%s' \"$PATH\""]).stdin(Stdio::null()).stderr(Stdio::null()).output();
    let login = match out {
        Ok(o) => {
            let s = String::from_utf8_lossy(&o.stdout);
            s.rsplit_once("__PATH__").map(|(_, p)| p.trim().to_owned()).unwrap_or_default()
        }
        Err(_) => String::new(),
    };
    // The launching environment wins (a terminal launch already has the right tools first);
    // the login shell's entries only fill in what a Finder/Dock launch lacks.
    let mut path = current;
    for extra in login.split(':').chain(["/opt/homebrew/bin", "/usr/local/bin", "/usr/bin", "/bin"]) {
        if !extra.is_empty() && !path.split(':').any(|p| p == extra) {
            if !path.is_empty() {
                path.push(':');
            }
            path.push_str(extra);
        }
    }
    path
}

fn which(bin: &str, path: &str) -> Option<PathBuf> {
    path.split(':').map(|d| Path::new(d).join(bin)).find(|p| p.is_file())
}

fn free_port() -> std::io::Result<u16> {
    Ok(TcpListener::bind("127.0.0.1:0")?.local_addr()?.port())
}

/// Exits the server when the app goes away, even after a crash: the app holds the write end
/// of the child's stdin, and the OS closes it when the app process dies.
const WATCHDOG: &str = "process.stdin.on('end', () => process.kill(process.pid, 'SIGTERM'));\nprocess.stdin.on('error', () => process.kill(process.pid, 'SIGTERM'));\nprocess.stdin.resume();\n";

pub struct Started {
    pub api: Api,
    pub attached: bool,
}

pub fn start(on_progress: impl Fn(&str)) -> Result<Started, String> {
    if let (Ok(url), Ok(token)) = (std::env::var("BETTER_REVIEW_API_URL"), std::env::var("BETTER_REVIEW_API_TOKEN")) {
        let api = Api::new(url.trim_end_matches('/').to_owned(), token);
        on_progress("Connecting to the configured server…");
        wait_healthy(&api, Duration::from_secs(20))?;
        return Ok(Started { api, attached: true });
    }

    let dir = server_dir().ok_or_else(|| {
        "Could not find the better-review server. Set BETTER_REVIEW_SERVER_DIR to a better-review checkout (with `pnpm install` done).".to_string()
    })?;

    // Attach to a running `pnpm start` from the same checkout rather than fight over its locks.
    if let Ok(token) = fs::read_to_string(dir.join(".better-review-api-token")) {
        let api = Api::new("http://127.0.0.1:3001".into(), token.trim().to_owned());
        if api.health() {
            on_progress("Attached to the running better-review server");
            return Ok(Started { api, attached: true });
        }
    }

    on_progress("Starting the review server…");
    let path = login_path();
    let node = which("node", &path).ok_or("Node.js 24+ was not found on your PATH. Install it (e.g. `brew install node`).")?;
    if !dir.join("node_modules").is_dir() {
        return Err(format!("Server dependencies are missing. Run `pnpm install` in {}", dir.display()));
    }
    let port = free_port().map_err(|e| e.to_string())?;
    let mut token = [0u8; 32];
    random_bytes(&mut token);
    let token: String = token.iter().map(|b| format!("{b:02x}")).collect();

    let watchdog = data_dir().join("watchdog.mjs");
    fs::write(&watchdog, WATCHDOG).map_err(|e| e.to_string())?;
    let log = fs::File::create(log_path()).map_err(|e| e.to_string())?;
    let log2 = log.try_clone().map_err(|e| e.to_string())?;

    let pkg = dir.join("packages/better-review");
    let mut cmd = Command::new(&node);
    cmd.current_dir(&pkg)
        .arg("--import")
        .arg("tsx")
        .arg("--import")
        .arg(format!("file://{}", watchdog.display()))
        .arg("src/index.ts")
        .env("PATH", &path)
        .env("NODE_ENV", "production")
        .env("API_HOST", "127.0.0.1")
        .env("API_PORT", port.to_string())
        .env("BETTER_REVIEW_API_TOKEN", &token)
        .env_remove("BETTER_REVIEW_SUPERVISOR_URL")
        .env_remove("BETTER_REVIEW_SUPERVISOR_TOKEN")
        .stdin(Stdio::piped())
        .stdout(log)
        .stderr(log2);
    // The installer records which review sandbox the bundled server uses (`native` when it
    // leaves Microsandbox out). An explicit BETTER_REVIEW_SANDBOX still wins.
    if std::env::var_os("BETTER_REVIEW_SANDBOX").is_none() {
        if let Ok(provider) = fs::read_to_string(dir.join(".sandbox")) {
            cmd.env("BETTER_REVIEW_SANDBOX", provider.trim());
        }
    }
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        cmd.process_group(0);
    }
    let child = cmd.spawn().map_err(|e| format!("Could not start node: {e}"))?;
    *CHILD.lock().unwrap() = Some(child);

    let api = Api::new(format!("http://127.0.0.1:{port}"), token);
    wait_healthy(&api, Duration::from_secs(90)).map_err(|e| format!("{e}\nSee {}", log_path().display()))?;
    Ok(Started { api, attached: false })
}

fn wait_healthy(api: &Api, limit: Duration) -> Result<(), String> {
    let start = Instant::now();
    while start.elapsed() < limit {
        if api.health() {
            return Ok(());
        }
        if let Some(child) = CHILD.lock().unwrap().as_mut() {
            if let Ok(Some(status)) = child.try_wait() {
                return Err(format!("The review server exited during startup ({status})."));
            }
        }
        std::thread::sleep(Duration::from_millis(250));
    }
    Err("The review server did not become healthy in time.".into())
}

/// SIGTERM (the server runs its Effect finalizers), then SIGKILL after 5 s.
pub fn stop() {
    let Some(mut child) = CHILD.lock().unwrap().take() else { return };
    #[cfg(unix)]
    {
        let pid = child.id() as i32;
        unsafe {
            libc::kill(pid, libc::SIGTERM);
        }
        let start = Instant::now();
        while start.elapsed() < Duration::from_secs(5) {
            if let Ok(Some(_)) = child.try_wait() {
                return;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
    }
    let _ = child.kill();
    let _ = child.wait();
}
