//! In-app updates from GitHub Releases.
//!
//! The release workflow publishes `BetterReview-<version>-macos.zip` (the `.app`) and a
//! `.sha256` next to it. Installing downloads the zip, checks the checksum, unpacks it, checks
//! the new bundle's code signature (and, when this build is Developer ID-signed, that the new
//! one is signed by the same team), then quits; a detached shell script swaps the bundle once
//! this process has exited and opens the new version.

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::Duration;

use rune::AppHandle;
use serde::Deserialize;

use crate::state::State;

pub const REPO: &str = "loukotal/better-review-app";
pub const VERSION: &str = env!("CARGO_PKG_VERSION");
const CHECK_EVERY: Duration = Duration::from_secs(6 * 60 * 60);
const MAX_ZIP: u64 = 600 * 1024 * 1024;

#[derive(Clone, Debug)]
pub struct Release {
    pub version: String,
    pub page: String,
    zip: String,
    sha: String,
}

#[derive(Clone, Debug, Default)]
pub enum Update {
    #[default]
    Idle,
    Checking,
    UpToDate,
    Available(Release),
    Installing(Release),
    Failed(String, Option<Release>),
}

impl Update {
    pub fn release(&self) -> Option<&Release> {
        match self {
            Update::Available(r) | Update::Installing(r) | Update::Failed(_, Some(r)) => Some(r),
            _ => None,
        }
    }
}

#[derive(Deserialize)]
struct GhRelease {
    tag_name: String,
    html_url: String,
    #[serde(default)]
    draft: bool,
    #[serde(default)]
    prerelease: bool,
    #[serde(default)]
    assets: Vec<GhAsset>,
}

#[derive(Deserialize)]
struct GhAsset {
    name: String,
    browser_download_url: String,
}

/// `1.2.3` (or `v1.2.3`) as comparable numbers; pre-release suffixes are ignored.
fn parse_version(v: &str) -> Option<(u64, u64, u64)> {
    let v = v.trim().trim_start_matches('v');
    let core = v.split(['-', '+']).next()?;
    let mut it = core.split('.').map(|p| p.parse::<u64>().ok());
    Some((it.next()??, it.next().flatten().unwrap_or(0), it.next().flatten().unwrap_or(0)))
}

fn newer(candidate: &str, current: &str) -> bool {
    matches!((parse_version(candidate), parse_version(current)), (Some(a), Some(b)) if a > b)
}

fn agent(timeout: Duration) -> ureq::Agent {
    ureq::Agent::config_builder().timeout_global(Some(timeout)).user_agent(format!("better-review-app/{VERSION}")).build().into()
}

fn latest() -> Result<Option<Release>, String> {
    let url = format!("https://api.github.com/repos/{REPO}/releases/latest");
    let mut res = agent(Duration::from_secs(30)).get(&url).header("Accept", "application/vnd.github+json").call().map_err(|e| format!("Could not check for updates: {e}"))?;
    let body = res.body_mut().read_to_string().map_err(|e| format!("Could not check for updates: {e}"))?;
    let r: GhRelease = serde_json::from_str(&body).map_err(|e| format!("Unexpected release data: {e}"))?;
    if r.draft || r.prerelease || !newer(&r.tag_name, VERSION) {
        return Ok(None);
    }
    let version = r.tag_name.trim_start_matches('v').to_owned();
    let zip_name = format!("BetterReview-{version}-macos.zip");
    let find = |name: &str| r.assets.iter().find(|a| a.name == name).map(|a| a.browser_download_url.clone());
    let (Some(zip), Some(sha)) = (find(&zip_name), find(&format!("{zip_name}.sha256"))) else {
        // Release still uploading (or built without the app); try again next time.
        return Ok(None);
    };
    Ok(Some(Release { version, page: r.html_url, zip, sha }))
}

/// Checks now and then every few hours (unless turned off in Settings).
pub fn start(h: AppHandle<State>) {
    let _ = rune::task::spawn_after("update-check", Duration::from_secs(15), move || loop {
        if !crate::settings::Settings::load().no_update_check {
            run_check(&h, false);
        }
        std::thread::sleep(CHECK_EVERY);
    });
}

/// "Check for updates" in Settings.
pub fn check_now(s: &mut State) {
    if matches!(s.update, Update::Checking | Update::Installing(_)) {
        return;
    }
    s.update = Update::Checking;
    let h = s.handle.clone();
    let _ = rune::task::spawn("update-check-now", move || run_check(&h, true));
}

fn run_check(h: &AppHandle<State>, manual: bool) {
    let result = latest();
    h.update(move |s, _| {
        if matches!(s.update, Update::Installing(_)) {
            return;
        }
        s.update = match result {
            Ok(Some(r)) => Update::Available(r),
            Ok(None) => Update::UpToDate,
            // Background checks fail quietly (offline, rate limit); only a manual one says so.
            Err(e) if manual => Update::Failed(e, None),
            Err(_) => std::mem::take(&mut s.update),
        };
    });
}

/// The running `.app`, when this is a bundled build.
fn current_bundle() -> Option<PathBuf> {
    let exe = std::env::current_exe().ok()?.canonicalize().ok()?;
    let app = exe.parent()?.parent()?.parent()?;
    (app.extension().is_some_and(|e| e == "app") && cfg!(target_os = "macos")).then(|| app.to_owned())
}

/// Whether "Install" can replace the app in place (otherwise it opens the release page).
pub fn can_install() -> bool {
    current_bundle().is_some_and(|app| app.parent().is_some_and(writable))
}

fn writable(dir: &Path) -> bool {
    let probe = dir.join(format!(".better-review-update-{}", std::process::id()));
    let ok = std::fs::write(&probe, b"").is_ok();
    let _ = std::fs::remove_file(&probe);
    ok
}

pub fn install(s: &mut State) {
    let Some(r) = s.update.release().cloned() else { return };
    if !can_install() {
        crate::state::open_external(&r.page);
        return;
    }
    s.update = Update::Installing(r.clone());
    let h = s.handle.clone();
    let _ = rune::task::spawn("update-install", move || match prepare(&r) {
        Ok(new_app) => h.update(move |s, _| {
            if let Err(e) = swap_and_relaunch(&new_app) {
                s.update = Update::Failed(e, Some(r));
                return;
            }
            crate::sidecar::stop();
            s.handle.quit();
        }),
        Err(e) => h.update(move |s, _| s.update = Update::Failed(e, Some(r))),
    });
}

fn run(cmd: &mut Command) -> Result<String, String> {
    let out = cmd.stdin(Stdio::null()).output().map_err(|e| e.to_string())?;
    let text = format!("{}{}", String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr));
    if out.status.success() { Ok(text) } else { Err(text.trim().to_owned()) }
}

/// The signing team of a bundle, or None for ad-hoc / unsigned builds.
fn team_id(app: &Path) -> Option<String> {
    let out = run(Command::new("codesign").arg("-dv").arg("--verbose=2").arg(app)).ok()?;
    out.lines().find_map(|l| l.strip_prefix("TeamIdentifier=")).map(str::trim).filter(|t| !t.is_empty() && *t != "not set").map(str::to_owned)
}

/// Downloads, verifies and unpacks the release; returns the new `.app`.
fn prepare(r: &Release) -> Result<PathBuf, String> {
    use sha2::{Digest, Sha256};
    let dir = crate::sidecar::data_dir().join("updates");
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    let http = agent(Duration::from_secs(15 * 60));

    let expected = http.get(&r.sha).call().and_then(|mut res| res.body_mut().read_to_string()).map_err(|e| format!("Could not download the checksum: {e}"))?;
    let expected = expected.split_whitespace().next().unwrap_or("").to_lowercase();
    if expected.len() != 64 {
        return Err("The release's checksum file is malformed".into());
    }

    let mut res = http.get(&r.zip).call().map_err(|e| format!("Could not download the update: {e}"))?;
    let bytes = res.body_mut().with_config().limit(MAX_ZIP).read_to_vec().map_err(|e| format!("Download failed: {e}"))?;
    let actual = Sha256::digest(&bytes).iter().map(|b| format!("{b:02x}")).collect::<String>();
    if actual != expected {
        return Err("The download doesn't match the release checksum".into());
    }
    let zip = dir.join("update.zip");
    std::fs::write(&zip, &bytes).map_err(|e| e.to_string())?;
    let out = dir.join("unpacked");
    run(Command::new("ditto").arg("-x").arg("-k").arg(&zip).arg(&out)).map_err(|e| format!("Could not unpack the update: {e}"))?;
    let new_app = std::fs::read_dir(&out)
        .map_err(|e| e.to_string())?
        .filter_map(|e| e.ok().map(|e| e.path()))
        .find(|p| p.extension().is_some_and(|e| e == "app"))
        .ok_or("The update doesn't contain an app")?;

    run(Command::new("codesign").args(["--verify", "--deep", "--strict"]).arg(&new_app)).map_err(|e| format!("The update's signature is invalid: {e}"))?;
    // Once releases are Developer ID-signed, only the same team may replace this app.
    if let Some(ours) = current_bundle().and_then(|a| team_id(&a)) {
        if team_id(&new_app).as_deref() != Some(ours.as_str()) {
            return Err("The update isn't signed by the same developer as this app".into());
        }
    }
    Ok(new_app)
}

/// Swaps the bundle once this process exits (keeping the old one if the copy fails), then
/// opens the new version.
const SWAP: &str = r#"
pid="$1"; dest="$2"; new="$3"
while kill -0 "$pid" 2>/dev/null; do sleep 0.2; done
rm -rf "$dest.old"
if mv "$dest" "$dest.old" && ditto "$new" "$dest"; then
  rm -rf "$dest.old"
else
  rm -rf "$dest"; mv "$dest.old" "$dest"
fi
open "$dest"
"#;

fn swap_and_relaunch(new_app: &Path) -> Result<(), String> {
    use std::os::unix::process::CommandExt;
    let dest = current_bundle().ok_or("Not running from an app bundle")?;
    Command::new("/bin/sh")
        .arg("-c")
        .arg(SWAP)
        .arg("better-review-update")
        .arg(std::process::id().to_string())
        .arg(&dest)
        .arg(new_app)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .process_group(0)
        .spawn()
        .map(|_| ())
        .map_err(|e| format!("Could not start the installer: {e}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn versions() {
        assert!(newer("v0.2.0", "0.1.9"));
        assert!(newer("1.0.0", "0.9.9"));
        assert!(newer("0.1.10", "0.1.9"));
        assert!(!newer("v0.1.0", "0.1.0"));
        assert!(!newer("0.0.9", "0.1.0"));
        assert!(!newer("nightly", "0.1.0"));
        assert_eq!(parse_version("v1.2"), Some((1, 2, 0)));
        assert_eq!(parse_version("1.2.3-beta.1"), Some((1, 2, 3)));
    }
}
