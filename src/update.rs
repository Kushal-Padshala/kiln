//! Self-update check, CLI (`kiln update`), and shared forge-stage progress.

use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use crossterm::event::{Event, EventStream, KeyCode, KeyEventKind};
use crossterm::execute;
use futures::StreamExt;
use serde::{Deserialize, Serialize};

pub const REPO: &str = "ratnam1510/kiln";
pub const HOMEBREW_TAP: &str = "ratnam1510/tap/kiln";
pub const CURRENT_VERSION: &str = env!("CARGO_PKG_VERSION");
const CACHE_TTL_SECS: u64 = 12 * 3600;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReleaseAsset {
    pub name: String,
    pub url: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReleaseInfo {
    pub tag: String,
    pub version: String,
    pub url: String,
    #[serde(default)]
    pub assets: Vec<ReleaseAsset>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum InstallKind {
    Homebrew { formula: &'static str },
    Standalone { exe: PathBuf },
}

#[derive(Clone, Debug, PartialEq)]
pub enum Stage {
    Checking,
    Downloading { version: String, progress: f32 },
    Installing { detail: String, progress: f32 },
    Done { version: String, already_latest: bool },
    Failed(String),
}

impl Stage {
    pub fn progress(&self) -> f32 {
        match self {
            Stage::Checking => 0.14,
            Stage::Downloading { progress, .. } => *progress,
            Stage::Installing { progress, .. } => *progress,
            Stage::Done { .. } => 1.0,
            Stage::Failed(_) => 0.25,
        }
    }

    pub fn is_finished(&self) -> bool {
        matches!(self, Stage::Done { .. } | Stage::Failed(_))
    }

    pub fn copy(&self) -> (&'static str, String) {
        match self {
            Stage::Checking => ("checking for kiln updates", format!("current v{CURRENT_VERSION}")),
            Stage::Downloading { version, .. } => ("forging kiln update", format!("downloading v{version}")),
            Stage::Installing { detail, .. } => ("forging kiln update", detail.clone()),
            Stage::Done { version, already_latest: true } => ("kiln is up to date", format!("running latest v{version}")),
            Stage::Done { version, already_latest: false } => ("kiln reforged", format!("ready on v{version}")),
            Stage::Failed(err) => ("update could not finish", err.clone()),
        }
    }
}

#[derive(Serialize, Deserialize)]
struct CachedCheck {
    checked_at: u64,
    release: Option<ReleaseInfo>,
}

/// Strip leading `v` and parse `major.minor.patch[-pre]`.
pub fn parse_semver(s: &str) -> Option<(u64, u64, u64, String)> {
    let trimmed = s.trim().trim_start_matches(['v', 'V']);
    let (core, pre) = match trimmed.split_once('-') {
        Some((c, p)) => (c, p.to_string()),
        None => (trimmed, String::new()),
    };
    let mut parts = core.split('.');
    let major = parts.next()?.parse().ok()?;
    let minor = parts.next().unwrap_or("0").parse().ok()?;
    let patch = parts.next().unwrap_or("0").parse().ok()?;
    if parts.next().is_some() {
        return None;
    }
    Some((major, minor, patch, pre))
}

/// True when `latest` represents a strictly newer version than `current`.
pub fn is_newer(latest: &str, current: &str) -> bool {
    let (Some(a), Some(b)) = (parse_semver(latest), parse_semver(current)) else {
        return false;
    };
    let num_a = (a.0, a.1, a.2);
    let num_b = (b.0, b.1, b.2);
    if num_a != num_b {
        return num_a > num_b;
    }
    match (a.3.is_empty(), b.3.is_empty()) {
        (true, false) => true,
        (false, true) => false,
        _ => a.3 > b.3,
    }
}

/// Matches `dist-workspace.toml` targets.
pub fn target_triple() -> Option<&'static str> {
    match (std::env::consts::OS, std::env::consts::ARCH) {
        ("macos", "aarch64") => Some("aarch64-apple-darwin"),
        ("macos", "x86_64") => Some("x86_64-apple-darwin"),
        ("linux", "aarch64") => Some("aarch64-unknown-linux-gnu"),
        ("linux", "x86_64") => Some("x86_64-unknown-linux-gnu"),
        _ => None,
    }
}

pub fn detect_install_at(exe: &Path) -> InstallKind {
    let resolved = std::fs::canonicalize(exe).unwrap_or_else(|_| exe.to_path_buf());
    let s = resolved.to_string_lossy();
    if s.contains("/Cellar/kiln/") || s.contains("/Caskroom/kiln/") {
        InstallKind::Homebrew { formula: HOMEBREW_TAP }
    } else {
        InstallKind::Standalone { exe: resolved }
    }
}

pub fn pick_asset<'a>(assets: &'a [ReleaseAsset], triple: &str) -> Option<&'a ReleaseAsset> {
    let want_prefix = format!("kiln-{triple}");
    assets
        .iter()
        .find(|a| a.name.starts_with(&want_prefix) && (a.name.ends_with(".tar.xz") || a.name.ends_with(".tar.gz")))
}

pub fn parse_release_json(raw: &str) -> Option<ReleaseInfo> {
    let v: serde_json::Value = serde_json::from_str(raw).ok()?;
    let tag = v.get("tag_name")?.as_str()?.trim().to_string();
    if tag.is_empty() || v.get("draft").and_then(|d| d.as_bool()) == Some(true) {
        return None;
    }
    let version = tag.trim_start_matches(['v', 'V']).to_string();
    parse_semver(&version)?;
    let url = v
        .get("html_url")
        .and_then(|u| u.as_str())
        .unwrap_or("https://github.com/ratnam1510/kiln/releases/latest")
        .to_string();
    let assets = v
        .get("assets")
        .and_then(|a| a.as_array())
        .into_iter()
        .flatten()
        .filter_map(|item| {
            Some(ReleaseAsset {
                name: item.get("name")?.as_str()?.to_string(),
                url: item.get("browser_download_url")?.as_str()?.to_string(),
            })
        })
        .collect();
    Some(ReleaseInfo { tag, version, url, assets })
}

fn now_secs() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs())
}

fn cache_path(data_dir: &Path) -> PathBuf {
    data_dir.join("update.json")
}

pub fn load_cached(data_dir: &Path, now: u64) -> Option<Option<ReleaseInfo>> {
    let text = std::fs::read_to_string(cache_path(data_dir)).ok()?;
    let cached: CachedCheck = serde_json::from_str(&text).ok()?;
    if now.saturating_sub(cached.checked_at) <= CACHE_TTL_SECS {
        Some(cached.release)
    } else {
        None
    }
}

pub fn save_cached(data_dir: &Path, now: u64, release: &Option<ReleaseInfo>) {
    let _ = std::fs::create_dir_all(data_dir);
    if let Ok(json) = serde_json::to_string(&CachedCheck { checked_at: now, release: release.clone() }) {
        let _ = std::fs::write(cache_path(data_dir), json);
    }
}

pub async fn fetch_latest_release() -> anyhow::Result<Option<ReleaseInfo>> {
    let url = format!("https://api.github.com/repos/{REPO}/releases/latest");
    let out = tokio::process::Command::new("curl")
        .args([
            "-fsSL",
            "--max-time",
            "8",
            "-H",
            "Accept: application/vnd.github+json",
            "-H",
            "User-Agent: kiln-updater",
            &url,
        ])
        .output()
        .await?;
    if !out.status.success() {
        return Ok(None);
    }
    let body = String::from_utf8_lossy(&out.stdout);
    Ok(parse_release_json(&body))
}

/// Checks GitHub Releases (with a 12-hour disk cache) and returns `Some(info)` if a newer release exists.
pub async fn check_for_update(data_dir: &Path, force: bool) -> Option<ReleaseInfo> {
    if !force && std::env::var_os("KILN_NO_UPDATE_CHECK").is_some() {
        return None;
    }
    let now = now_secs();
    let rel = if !force {
        if let Some(cached) = load_cached(data_dir, now) {
            cached
        } else {
            let fetched = fetch_latest_release().await.ok().flatten();
            save_cached(data_dir, now, &fetched);
            fetched
        }
    } else {
        let fetched = fetch_latest_release().await.ok().flatten();
        save_cached(data_dir, now, &fetched);
        fetched
    };
    rel.filter(|r| is_newer(&r.version, CURRENT_VERSION))
}

/// `kiln --version` from `exe` on disk (not the running process).
async fn installed_binary_version(exe: &Path) -> Option<String> {
    let out = tokio::process::Command::new(exe).arg("--version").output().await.ok()?;
    if !out.status.success() {
        return None;
    }
    let line = String::from_utf8_lossy(&out.stdout);
    line.split_whitespace().nth(1).map(|s| s.to_string())
}

/// `brew upgrade` installs a new keg and retargets `$(prefix)/bin/kiln`.
/// The running process stays the old Cellar file, so its `--version` does not move.
fn homebrew_linked_bin(exe: &Path) -> PathBuf {
    let text = exe.to_string_lossy();
    for marker in ["/Cellar/", "/Caskroom/"] {
        if let Some(idx) = text.find(marker) {
            return Path::new(&text[..idx]).join("bin").join("kiln");
        }
    }
    exe.to_path_buf()
}

/// Binary to exec after a successful update. Homebrew must relaunch the prefix
/// link: `current_exe()` is the keg brew may already have deleted.
pub fn launch_exe(current: &Path) -> PathBuf {
    let resolved = std::fs::canonicalize(current).unwrap_or_else(|_| current.to_path_buf());
    let next = match detect_install_at(&resolved) {
        InstallKind::Homebrew { .. } => homebrew_linked_bin(&resolved),
        InstallKind::Standalone { exe } => exe,
    };
    if next.is_file() { next } else { resolved }
}

fn same_release(installed: &str, release: &str) -> bool {
    match (parse_semver(installed), parse_semver(release)) {
        (Some(a), Some(b)) => a == b,
        _ => false,
    }
}

fn brew_output_error(out: &std::process::Output, fallback: &str) -> String {
    let err = String::from_utf8_lossy(&out.stderr);
    let mut msg = err.trim().to_string();
    if msg.is_empty() {
        msg = String::from_utf8_lossy(&out.stdout).trim().to_string();
    }
    if msg.is_empty() {
        return fallback.to_string();
    }
    const MAX: usize = 320;
    if msg.chars().count() > MAX {
        let tail: String = msg.chars().rev().take(MAX).collect::<String>().chars().rev().collect();
        format!("…{tail}")
    } else {
        msg
    }
}

/// `brew` exited 0. Reforged only when the linked binary is the GitHub release.
fn brew_installed_stage(installed: Option<&str>, release: &str, formula: &str, linked: &Path) -> Stage {
    match installed {
        Some(ver) if same_release(ver, release) => Stage::Done { version: release.to_string(), already_latest: false },
        Some(ver) if is_newer(release, ver) => Stage::Failed(format!(
            "brew left kiln at v{ver} (release is v{release}). Run: brew update && brew upgrade {formula}"
        )),
        Some(ver) => Stage::Done { version: ver.trim().trim_start_matches(['v', 'V']).to_string(), already_latest: true },
        None => Stage::Failed(format!("brew finished but kiln --version could not be read at {}", linked.display())),
    }
}

fn find_extracted_bin(root: &Path) -> Option<PathBuf> {
    let direct = root.join("kiln");
    if direct.is_file() {
        return Some(direct);
    }
    for entry in std::fs::read_dir(root).ok()?.flatten() {
        let path = entry.path();
        if path.is_dir() {
            let candidate = path.join("kiln");
            if candidate.is_file() {
                return Some(candidate);
            }
        }
    }
    None
}

/// Upgrades the running `kiln` binary via Homebrew or a GitHub release archive.
pub async fn perform_upgrade(on_stage: impl Fn(Stage) + Send + Sync) -> Stage {
    on_stage(Stage::Checking);
    let rel = match fetch_latest_release().await {
        Ok(Some(r)) => r,
        Ok(None) => {
            let s = Stage::Failed("no published GitHub release found yet".into());
            on_stage(s.clone());
            return s;
        }
        Err(e) => {
            let s = Stage::Failed(format!("could not reach GitHub releases: {e}"));
            on_stage(s.clone());
            return s;
        }
    };
    if !is_newer(&rel.version, CURRENT_VERSION) {
        let s = Stage::Done { version: CURRENT_VERSION.into(), already_latest: true };
        on_stage(s.clone());
        return s;
    }

    let exe = match std::env::current_exe() {
        Ok(p) => p,
        Err(e) => {
            let s = Stage::Failed(format!("cannot locate kiln binary: {e}"));
            on_stage(s.clone());
            return s;
        }
    };
    match detect_install_at(&exe) {
        InstallKind::Homebrew { formula } => {
            on_stage(Stage::Installing {
                detail: "refreshing Homebrew taps".into(),
                progress: 0.40,
            });
            let updated = tokio::process::Command::new("brew")
                .args(["update", "--quiet"])
                .output()
                .await;
            match updated {
                Err(e) => {
                    let s = Stage::Failed(format!("could not run brew: {e}"));
                    on_stage(s.clone());
                    return s;
                }
                Ok(o) if !o.status.success() => {
                    let s = Stage::Failed(brew_output_error(&o, "brew update failed"));
                    on_stage(s.clone());
                    return s;
                }
                Ok(_) => {}
            }
            on_stage(Stage::Installing {
                detail: format!("brew upgrade {formula}"),
                progress: 0.55,
            });
            let out = tokio::process::Command::new("brew")
                .env("HOMEBREW_NO_AUTO_UPDATE", "1")
                .env("HOMEBREW_NO_ENV_HINTS", "1")
                .args(["upgrade", formula])
                .output()
                .await;
            let linked = homebrew_linked_bin(&exe);
            match out {
                Ok(o) if o.status.success() => {
                    let installed = installed_binary_version(&linked).await;
                    let s = brew_installed_stage(installed.as_deref(), &rel.version, formula, &linked);
                    on_stage(s.clone());
                    s
                }
                Ok(o) => {
                    let s = Stage::Failed(brew_output_error(&o, "brew upgrade failed"));
                    on_stage(s.clone());
                    s
                }
                Err(e) => {
                    let s = Stage::Failed(format!("could not run brew: {e}"));
                    on_stage(s.clone());
                    s
                }
            }
        }
        InstallKind::Standalone { exe } => {
            let Some(triple) = target_triple() else {
                let s = Stage::Failed("unsupported OS/architecture for prebuilt binaries".into());
                on_stage(s.clone());
                return s;
            };
            let Some(asset) = pick_asset(&rel.assets, triple) else {
                let s = Stage::Failed(format!("no release asset matched {triple}"));
                on_stage(s.clone());
                return s;
            };
            let Ok(tmp) = tempfile::tempdir() else {
                let s = Stage::Failed("could not create temporary download directory".into());
                on_stage(s.clone());
                return s;
            };
            let archive = tmp.path().join(&asset.name);
            on_stage(Stage::Downloading { version: rel.version.clone(), progress: 0.42 });
            let dl = tokio::process::Command::new("curl")
                .args(["-fsSL", "--max-time", "90", "-o"])
                .arg(&archive)
                .arg(&asset.url)
                .output()
                .await;
            if !dl.is_ok_and(|o| o.status.success()) {
                let s = Stage::Failed(format!("download failed for {}", asset.name));
                on_stage(s.clone());
                return s;
            }
            on_stage(Stage::Installing { detail: format!("unpacking {}", asset.name), progress: 0.74 });
            let unpack = tokio::process::Command::new("tar")
                .arg("-xf")
                .arg(&archive)
                .arg("-C")
                .arg(tmp.path())
                .output()
                .await;
            if !unpack.is_ok_and(|o| o.status.success()) {
                let s = Stage::Failed(format!("failed to extract {}", asset.name));
                on_stage(s.clone());
                return s;
            }
            let Some(new_bin) = find_extracted_bin(tmp.path()) else {
                let s = Stage::Failed("kiln binary missing from release archive".into());
                on_stage(s.clone());
                return s;
            };
            on_stage(Stage::Installing { detail: format!("installing v{}", rel.version), progress: 0.90 });
            let parent = exe.parent().unwrap_or_else(|| Path::new("/tmp"));
            let staged = parent.join(format!(".kiln-update-{}", std::process::id()));
            if let Err(e) = std::fs::copy(&new_bin, &staged) {
                let _ = std::fs::remove_file(&staged);
                let s = Stage::Failed(format!("cannot stage binary in {}: {e}", parent.display()));
                on_stage(s.clone());
                return s;
            }
            let _ = std::fs::set_permissions(&staged, std::fs::Permissions::from_mode(0o755));
            if let Err(e) = std::fs::rename(&staged, &exe) {
                let _ = std::fs::remove_file(&staged);
                let s = Stage::Failed(format!("cannot replace {}: {e}", exe.display()));
                on_stage(s.clone());
                return s;
            }
            let s = Stage::Done { version: rel.version, already_latest: false };
            on_stage(s.clone());
            s
        }
    }
}

/// CLI entrypoint for `kiln update [--check|--demo]`.
pub async fn cli(args: &[String]) -> anyhow::Result<()> {
    if args.iter().any(|a| a == "-h" || a == "--help") {
        println!(
            "kiln update [options]\n\nOptions:\n  --check   check GitHub releases without installing\n  --demo    preview the kiln update animation locally"
        );
        return Ok(());
    }
    let check_only = args.iter().any(|a| a == "--check");
    let demo = args.iter().any(|a| a == "--demo");
    if check_only {
        match fetch_latest_release().await? {
            Some(r) if is_newer(&r.version, CURRENT_VERSION) => {
                println!("kiln update available: v{CURRENT_VERSION} -> v{}\n{}", r.version, r.url);
            }
            Some(r) => println!("kiln v{CURRENT_VERSION} is up to date (latest release: {})", r.tag),
            None => println!("kiln v{CURRENT_VERSION} (no GitHub releases published yet)"),
        }
        return Ok(());
    }

    if !std::io::IsTerminal::is_terminal(&std::io::stdout()) && !demo {
        let stage = perform_upgrade(|s| {
            let (title, detail) = s.copy();
            println!("{title}: {detail}");
        })
        .await;
        if let Stage::Failed(e) = stage {
            anyhow::bail!("{e}");
        }
        return Ok(());
    }

    let state = Arc::new(Mutex::new(Stage::Checking));
    if demo {
        let st = Arc::clone(&state);
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(650)).await;
            *st.lock().unwrap() = Stage::Downloading { version: "0.2.0".into(), progress: 0.44 };
            tokio::time::sleep(Duration::from_millis(900)).await;
            *st.lock().unwrap() = Stage::Installing { detail: "swapping binary cleanly".into(), progress: 0.84 };
            tokio::time::sleep(Duration::from_millis(900)).await;
            *st.lock().unwrap() = Stage::Done { version: "0.2.0".into(), already_latest: false };
        });
    } else {
        let st = Arc::clone(&state);
        tokio::spawn(async move {
            perform_upgrade(|s| *st.lock().unwrap() = s).await;
        });
    }

    let pal = if std::env::var("KILN_THEME").is_ok_and(|v| v == "day") {
        crate::theme::Pal::day()
    } else {
        crate::theme::Pal::night()
    };
    let mut terminal = ratatui::init();
    let _ = execute!(std::io::stdout(), crossterm::terminal::EnterAlternateScreen);
    let mut events = EventStream::new();
    let mut frame_tick = tokio::time::interval(Duration::from_millis(16));
    let start = Instant::now();
    let mut done_at: Option<Instant> = None;
    let res = loop {
        let cur = state.lock().unwrap().clone();
        if cur.is_finished() && done_at.is_none() {
            done_at = Some(Instant::now());
        }
        let clock = start.elapsed().as_secs_f32();
        let (title, detail) = cur.copy();
        let hint = if cur.is_finished() { "press Enter or Esc to exit" } else { "Ctrl-C to cancel" };
        terminal.draw(|f| {
            let area = f.area();
            let buf = f.buffer_mut();
            buf.set_style(area, ratatui::style::Style::new().bg(pal.ground));
            crate::entrance::render_forge(buf, area, &pal, clock, cur.progress(), title, &detail, hint);
        })?;
        if demo && done_at.is_some_and(|t| t.elapsed() >= Duration::from_secs(1)) {
            break cur;
        }
        tokio::select! {
            _ = frame_tick.tick() => {}
            ev = events.next() => {
                if let Some(Ok(Event::Key(k))) = ev {
                    if k.kind == KeyEventKind::Press && matches!(k.code, KeyCode::Esc | KeyCode::Enter | KeyCode::Char('q' | 'c')) {
                        break cur;
                    }
                }
            }
        }
    };
    ratatui::restore();
    if let Stage::Failed(e) = res {
        anyhow::bail!("{e}");
    }
    let (title, detail) = res.copy();
    println!("{title}: {detail}");
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn semver_ordering_handles_v_prefix_and_prereleases() {
        assert!(is_newer("v0.2.0", "0.1.0"));
        assert!(is_newer("0.1.1", "0.1.0"));
        assert!(is_newer("0.2.0", "0.2.0-rc.1"));
        assert!(!is_newer("0.1.0", "0.1.0"));
        assert!(!is_newer("0.0.9", "0.1.0"));
        assert!(!is_newer("0.2.0-rc.1", "0.2.0"));
    }

    #[test]
    fn release_json_and_asset_matching_follow_cargo_dist_conventions() {
        let json = r#"{
            "tag_name": "v0.2.0",
            "html_url": "https://github.com/ratnam1510/kiln/releases/tag/v0.2.0",
            "draft": false,
            "assets": [
                {"name": "kiln-aarch64-apple-darwin.tar.xz", "browser_download_url": "https://example.com/mac-arm.tar.xz"},
                {"name": "kiln-x86_64-unknown-linux-gnu.tar.gz", "browser_download_url": "https://example.com/linux.tar.gz"}
            ]
        }"#;
        let info = parse_release_json(json).expect("valid release");
        assert_eq!(info.version, "0.2.0");
        assert_eq!(
            pick_asset(&info.assets, "aarch64-apple-darwin").map(|a| a.name.as_str()),
            Some("kiln-aarch64-apple-darwin.tar.xz")
        );
        assert_eq!(
            pick_asset(&info.assets, "x86_64-unknown-linux-gnu").map(|a| a.name.as_str()),
            Some("kiln-x86_64-unknown-linux-gnu.tar.gz")
        );
        assert!(pick_asset(&info.assets, "x86_64-pc-windows-msvc").is_none());
    }

    #[test]
    fn homebrew_success_requires_the_linked_binary_version() {
        let link = Path::new("/opt/homebrew/bin/kiln");
        assert!(matches!(
            brew_installed_stage(Some("0.1.2"), "0.1.3", HOMEBREW_TAP, link),
            Stage::Failed(msg) if msg.contains("v0.1.2") && msg.contains("v0.1.3")
        ));
        assert_eq!(
            brew_installed_stage(Some("v0.1.3"), "0.1.3", HOMEBREW_TAP, link),
            Stage::Done { version: "0.1.3".into(), already_latest: false }
        );
        assert!(matches!(
            brew_installed_stage(None, "0.1.3", HOMEBREW_TAP, link),
            Stage::Failed(msg) if msg.contains("/opt/homebrew/bin/kiln")
        ));
    }

    #[test]
    fn launch_exe_restarts_the_homebrew_link_not_the_old_keg() {
        let tmp = tempfile::tempdir().unwrap();
        let keg = tmp.path().join("Cellar/kiln/0.1.2/bin");
        std::fs::create_dir_all(&keg).unwrap();
        let old = keg.join("kiln");
        std::fs::write(&old, b"old").unwrap();
        let bin = tmp.path().join("bin");
        std::fs::create_dir_all(&bin).unwrap();
        let link = bin.join("kiln");
        std::fs::write(&link, b"new").unwrap();
        assert_eq!(launch_exe(&old), link.canonicalize().unwrap());
        let solo = tmp.path().join("kiln-standalone");
        std::fs::write(&solo, b"solo").unwrap();
        assert_eq!(launch_exe(&solo), solo.canonicalize().unwrap());
    }

    #[test]
    fn homebrew_version_check_follows_the_link_brew_retargets() {
        assert_eq!(
            homebrew_linked_bin(Path::new("/opt/homebrew/Cellar/kiln/0.1.2/bin/kiln")),
            PathBuf::from("/opt/homebrew/bin/kiln")
        );
        assert_eq!(
            homebrew_linked_bin(Path::new("/usr/local/Cellar/kiln/0.1.2/bin/kiln")),
            PathBuf::from("/usr/local/bin/kiln")
        );
        assert_eq!(
            homebrew_linked_bin(Path::new("/home/linuxbrew/.linuxbrew/Cellar/kiln/0.1.2/bin/kiln")),
            PathBuf::from("/home/linuxbrew/.linuxbrew/bin/kiln")
        );
        let link = Path::new("/opt/homebrew/bin/kiln");
        assert_eq!(homebrew_linked_bin(link), link);
    }

    #[test]
    fn install_kind_detects_homebrew_cellar_vs_standalone() {
        assert_eq!(
            detect_install_at(Path::new("/opt/homebrew/Cellar/kiln/0.1.0/bin/kiln")),
            InstallKind::Homebrew { formula: HOMEBREW_TAP }
        );
        assert!(matches!(
            detect_install_at(Path::new("/usr/local/bin/kiln")),
            InstallKind::Standalone { .. }
        ));
    }
}
