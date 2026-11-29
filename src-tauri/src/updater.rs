use serde::{Deserialize, Serialize};
use std::path::PathBuf;
use std::sync::{Mutex, OnceLock};
use tauri::{AppHandle, Emitter};

/// GitHub repository whose published releases this build updates from.
const UPDATE_REPO: &str = "jianda1013/KuroCat";
const REPO_API_LATEST: &str = "https://api.github.com/repos/jianda1013/KuroCat/releases/latest";
const REPO_RELEASES_PAGE: &str = "https://github.com/jianda1013/KuroCat/releases/latest";

const BG_UPDATE_INITIAL_DELAY_SECS: u64 = 8;
const BG_UPDATE_BASE_INTERVAL_SECS: u64 = 30 * 60;
const BG_UPDATE_JITTER_SECS: u64 = 3 * 60;
const BG_UPDATE_SLEEP_STEP_SECS: u64 = 60;

pub const CURRENT_VERSION: &str = env!("CARGO_PKG_VERSION");

static LATEST_UPDATE_CACHE: OnceLock<Mutex<Option<UpdateInfo>>> = OnceLock::new();

pub fn get_cached_update_info() -> Option<UpdateInfo> {
    LATEST_UPDATE_CACHE
        .get_or_init(|| Mutex::new(None))
        .lock()
        .ok()
        .and_then(|guard| guard.clone())
}

fn store_cached_update_info(info: &UpdateInfo) {
    if let Ok(mut guard) = LATEST_UPDATE_CACHE.get_or_init(|| Mutex::new(None)).lock() {
        *guard = Some(info.clone());
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UpdateInfo {
    pub current_version: String,
    pub latest_version: String,
    pub has_update: bool,
    pub release_url: String,
    pub asset_name: Option<String>,
    pub download_url: Option<String>,
    pub asset_sha256: Option<String>,
    pub asset_size: Option<u64>,
    pub install_kind: String,
    pub notes_summary: String,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct UpdateProgressEvent {
    pub stage: String,
    pub message: String,
    pub info: Option<UpdateInfo>,
}

#[derive(Debug, Deserialize)]
struct GhRelease {
    tag_name: String,
    html_url: Option<String>,
    body: Option<String>,
    #[serde(default)]
    assets: Vec<GhAsset>,
}

#[derive(Debug, Deserialize)]
struct GhAsset {
    name: String,
    browser_download_url: String,
    size: Option<u64>,
    digest: Option<String>,
}

pub fn parse_semver(raw: &str) -> (u64, u64, u64) {
    let clean = raw.trim().trim_start_matches(['v', 'V']);
    let main = clean.split('-').next().unwrap_or(clean);
    let mut parts = main.split('.');
    let major = parts.next().and_then(|s| s.parse::<u64>().ok()).unwrap_or(0);
    let minor = parts.next().and_then(|s| s.parse::<u64>().ok()).unwrap_or(0);
    let patch = parts.next().and_then(|s| s.parse::<u64>().ok()).unwrap_or(0);
    (major, minor, patch)
}

pub fn is_newer_version(latest: &str, current: &str) -> bool {
    parse_semver(latest) > parse_semver(current)
}

fn extract_sha256(digest: &Option<String>) -> Option<String> {
    let raw = digest.as_deref()?.trim();
    let hex = raw.strip_prefix("sha256:").unwrap_or(raw).trim().to_ascii_lowercase();
    if hex.len() == 64 && hex.chars().all(|c| c.is_ascii_hexdigit()) {
        Some(hex)
    } else {
        None
    }
}

fn detect_install_kind() -> &'static str {
    #[cfg(target_os = "macos")]
    {
        return "macos-app";
    }
}

fn select_asset<'a>(assets: &'a [GhAsset], install_kind: &str) -> Option<&'a GhAsset> {
    if install_kind != "macos-app" {
        return None;
    }
    assets
        .iter()
        .find(|a| a.name.to_ascii_lowercase().ends_with("-macos-universal.app.tar.gz"))
        .or_else(|| {
            assets
                .iter()
                .find(|a| a.name.to_ascii_lowercase().ends_with("-macos-universal.dmg"))
        })
}

fn summarize_notes(body: Option<&str>) -> String {
    let Some(raw) = body else {
        return String::new();
    };
    raw.lines()
        .map(|l| l.trim())
        .filter(|l| !l.is_empty() && !l.starts_with('#'))
        .take(3)
        .collect::<Vec<_>>()
        .join(" ")
        .chars()
        .take(180)
        .collect()
}

/// Update network policy: besides loopback hosts, the updater may only reach this fork's
/// GitHub release endpoints over HTTPS (the release API and release-asset downloads).
/// Every outbound request (release check + installer download) passes through here, so any
/// other host (e.g. the upstream kurocat.org mirrors) is refused before a socket opens.
fn ensure_allowed_update_url(url: &str) -> Result<(), String> {
    let lower = url.trim().to_ascii_lowercase();
    let is_https = lower.starts_with("https://");
    let rest = lower
        .strip_prefix("https://")
        .or_else(|| lower.strip_prefix("http://"))
        .ok_or_else(|| format!("Blocked non-HTTP update URL: {}", url))?;
    let authority = rest.split(['/', '?', '#']).next().unwrap_or("");
    let path = &rest[authority.len()..];
    // Drop any `user:pass@` prefix so `http://127.0.0.1@evil.com` resolves to `evil.com`.
    let host_port = authority.rsplit('@').next().unwrap_or("");
    let host = if let Some(v6) = host_port.strip_prefix('[') {
        v6.split(']').next().unwrap_or("")
    } else {
        host_port.split(':').next().unwrap_or("")
    };
    let is_loopback = host == "localhost"
        || host
            .parse::<std::net::IpAddr>()
            .map(|ip| ip.is_loopback())
            .unwrap_or(false);
    let repo = UPDATE_REPO.to_ascii_lowercase();
    let is_repo_release = is_https
        && !authority.contains('@')
        && ((authority == "api.github.com" && path.starts_with(&format!("/repos/{repo}/releases/")))
            || (authority == "github.com" && path.starts_with(&format!("/{repo}/releases/download/"))));
    if is_loopback || is_repo_release {
        Ok(())
    } else {
        eprintln!("[KuroCat] Blocked outbound network request to external host: {}", url);
        Err(format!("Blocked outbound request to external host '{}' (update policy)", host))
    }
}

fn fetch_json_from_url(url: &str, accept: &str, connect_secs: &str, max_secs: &str) -> Result<String, String> {
    use std::process::Command;

    ensure_allowed_update_url(url)?;
    let output = Command::new("/usr/bin/curl")
        .args([
            "-fsSL",
            "--proto",
            "=https,http",
            "--proto-redir",
            "=https",
            "--connect-timeout",
            connect_secs,
            "--max-time",
            max_secs,
            "-H",
            &format!("User-Agent: KuroCat/{}", CURRENT_VERSION),
            "-H",
            accept,
            "-H",
            "Cache-Control: no-cache",
            url,
        ])
        .output()
        .map_err(|e| crate::i18n::uif("native.upd_curl_failed", &[("err", e.to_string())]))?;

    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr).trim().to_string();
        return Err(if stderr.is_empty() {
            crate::i18n::ui("native.upd_network")
        } else {
            crate::i18n::uif("native.upd_check_failed", &[("err", stderr)])
        });
    }

    let text = String::from_utf8_lossy(&output.stdout).trim().to_string();
    if text.is_empty() {
        return Err(crate::i18n::ui("native.upd_empty"));
    }
    Ok(text)
}

fn fetch_latest_release_json() -> Result<String, String> {
    // Latest *published* release of this fork (drafts and pre-releases are not returned).
    fetch_json_from_url(REPO_API_LATEST, "Accept: application/vnd.github+json", "10", "20")
}

pub fn check_latest_update() -> Result<UpdateInfo, String> {
    let raw_json = fetch_latest_release_json()?;
    let rel: GhRelease = serde_json::from_str(&raw_json)
        .map_err(|e| crate::i18n::uif("native.upd_parse_failed", &[("err", e.to_string())]))?;

    let latest_clean = rel
        .tag_name
        .trim()
        .trim_start_matches(['v', 'V'])
        .to_string();
    let has_update = is_newer_version(&latest_clean, CURRENT_VERSION);
    let install_kind = detect_install_kind();
    let asset = select_asset(&rel.assets, install_kind);

    let info = UpdateInfo {
        current_version: CURRENT_VERSION.to_string(),
        latest_version: latest_clean,
        has_update,
        release_url: rel
            .html_url
            .unwrap_or_else(|| REPO_RELEASES_PAGE.to_string()),
        asset_name: asset.map(|a| a.name.clone()),
        download_url: asset.map(|a| a.browser_download_url.clone()),
        asset_sha256: asset.and_then(|a| extract_sha256(&a.digest)),
        asset_size: asset.and_then(|a| a.size),
        install_kind: install_kind.to_string(),
        notes_summary: summarize_notes(rel.body.as_deref()),
    };
    store_cached_update_info(&info);
    Ok(info)
}

fn emit_progress(app: &AppHandle, stage: &str, message: impl Into<String>, info: Option<UpdateInfo>) {
    let _ = app.emit(
        "kuro-update-status",
        UpdateProgressEvent {
            stage: stage.to_string(),
            message: message.into(),
            info,
        },
    );
}

pub fn open_url_in_browser(url: &str) {
    #[cfg(target_os = "macos")]
    {
        let _ = std::process::Command::new("/usr/bin/open").arg(url).spawn();
    }
}

#[cfg(target_os = "macos")]
fn find_current_macos_app_bundle() -> Option<PathBuf> {
    let exe = std::env::current_exe().ok()?;
    for ancestor in exe.ancestors() {
        if ancestor.extension().and_then(|s| s.to_str()) == Some("app") {
            return Some(ancestor.to_path_buf());
        }
    }
    None
}

#[cfg(target_os = "macos")]
fn install_macos_update(app: &AppHandle, info: &UpdateInfo) -> Result<(), String> {
    use std::process::Command;

    let url = info
        .download_url
        .as_deref()
        .ok_or_else(|| crate::i18n::ui("native.upd_no_asset"))?;
    let asset_name = info
        .asset_name
        .as_deref()
        .unwrap_or("KuroCat-macos-universal.app.tar.gz");

    // Only swap the app in place when GitHub supplied a SHA-256 digest to verify against;
    // otherwise send the user to the release page to download it themselves.
    if !asset_name.to_ascii_lowercase().ends_with(".tar.gz") || info.asset_sha256.is_none() {
        open_url_in_browser(&info.release_url);
        return Ok(());
    }
    ensure_allowed_update_url(url)?;

    let app_bundle = find_current_macos_app_bundle()
        .unwrap_or_else(|| PathBuf::from("/Applications/KuroCat Mac.app"));

    emit_progress(
        app,
        "downloading",
        crate::i18n::uif("native.upd_downloading", &[("ver", info.latest_version.clone())]),
        Some(info.clone()),
    );

    let temp_dir = std::env::temp_dir().join(format!("kurocat-update-{}", info.latest_version));
    let _ = std::fs::remove_dir_all(&temp_dir);
    std::fs::create_dir_all(&temp_dir).map_err(|e| e.to_string())?;
    let archive_path = temp_dir.join("KuroCat-update.app.tar.gz");

    let dl = Command::new("/usr/bin/curl")
        .args([
            "-fsSL",
            "--proto",
            "=https,http",
            "--proto-redir",
            "=https",
            "--connect-timeout",
            "15",
            "--max-time",
            "240",
            "-H",
            &format!("User-Agent: KuroCat/{}", CURRENT_VERSION),
            "-o",
            archive_path.to_str().unwrap_or("/tmp/KuroCat-update.app.tar.gz"),
            url,
        ])
        .output()
        .map_err(|e| crate::i18n::uif("native.upd_download_failed", &[("err", e.to_string())]))?;

    if !dl.status.success() {
        return Err(crate::i18n::ui("native.upd_download_pkg_failed"));
    }

    // Verify the SHA-256 digest GitHub published for the asset
    if let Some(expected_sha) = info.asset_sha256.as_deref() {
        emit_progress(
            app,
            "verifying",
            crate::i18n::ui("native.upd_verifying"),
            Some(info.clone()),
        );
        let shasum = Command::new("/usr/bin/shasum")
            .args(["-a", "256", archive_path.to_str().unwrap_or("")])
            .output()
            .map_err(|e| crate::i18n::uif("native.upd_verify_failed", &[("err", e.to_string())]))?;
        let out_str = String::from_utf8_lossy(&shasum.stdout);
        let actual = out_str.split_whitespace().next().unwrap_or("").to_ascii_lowercase();
        if actual != expected_sha.to_ascii_lowercase() {
            return Err(crate::i18n::ui("native.upd_sha_mismatch"));
        }
    }

    let extract_dir = temp_dir.join("extracted");
    std::fs::create_dir_all(&extract_dir).map_err(|e| e.to_string())?;
    let untar = Command::new("/usr/bin/tar")
        .args([
            "-xzf",
            archive_path.to_str().unwrap_or(""),
            "-C",
            extract_dir.to_str().unwrap_or(""),
        ])
        .output()
        .map_err(|e| crate::i18n::uif("native.upd_unzip_failed", &[("err", e.to_string())]))?;
    if !untar.status.success() {
        return Err(crate::i18n::ui("native.upd_unzip_pkg_failed"));
    }

    // Find the extracted .app (e.g. "KuroCat Mac.app")
    let new_app = std::fs::read_dir(&extract_dir)
        .ok()
        .and_then(|mut it| {
            it.find_map(|entry| {
                let p = entry.ok()?.path();
                if p.extension().and_then(|s| s.to_str()) == Some("app") {
                    Some(p)
                } else {
                    None
                }
            })
        })
        .ok_or_else(|| crate::i18n::ui("native.upd_no_app"))?;

    // Clear quarantine flag so macOS Gatekeeper won't block the freshly updated open-source app
    let _ = Command::new("/usr/bin/xattr")
        .args(["-dr", "com.apple.quarantine", new_app.to_str().unwrap_or("")])
        .status();

    emit_progress(
        app,
        "installing",
        crate::i18n::uif("native.upd_installing", &[("ver", info.latest_version.clone())]),
        Some(info.clone()),
    );

    let pid = std::process::id();
    let dst_str = app_bundle.to_string_lossy().replace('\'', "'\\''");
    let src_str = new_app.to_string_lossy().replace('\'', "'\\''");
    let tmp_str = temp_dir.to_string_lossy().replace('\'', "'\\''");
    let swap_sh = format!(
        "for i in $(seq 1 40); do kill -0 {pid} 2>/dev/null || break; sleep 0.2; done; \
         sleep 0.25; \
         rm -rf '{dst}.bak'; \
         if [ -d '{dst}' ]; then mv '{dst}' '{dst}.bak'; fi; \
         if mv '{src}' '{dst}'; then \
           rm -rf '{dst}.bak' '{tmp}'; \
           /usr/bin/xattr -dr com.apple.quarantine '{dst}' 2>/dev/null || true; \
           REQ=$(/usr/bin/codesign -d -r- '{dst}' 2>&1 || true); \
           if printf '%s' \"$REQ\" | /usr/bin/grep -q 'cdhash' && ! printf '%s' \"$REQ\" | /usr/bin/grep -q 'anchor apple'; then \
             /usr/bin/tccutil reset Accessibility {bundle_id} >/dev/null 2>&1 || true; \
             /usr/bin/tccutil reset ListenEvent {bundle_id} >/dev/null 2>&1 || true; \
             sleep 0.2; \
           fi; \
           /usr/bin/open -n '{dst}' --args --wait-pid {pid}; \
         else \
           if [ -d '{dst}.bak' ]; then mv '{dst}.bak' '{dst}'; fi; \
           /usr/bin/open '{url}'; \
         fi",
        pid = pid,
        dst = dst_str,
        src = src_str,
        tmp = tmp_str,
        url = info.release_url.replace('\'', "'\\''"),
        bundle_id = crate::config::APP_BUNDLE_ID,
    );

    Command::new("/bin/sh")
        .args(["-c", &swap_sh])
        .spawn()
        .map_err(|e| crate::i18n::uif("native.upd_script_failed", &[("err", e.to_string())]))?;

    // Immediately pause hooks, close overlays & release the single-instance lock so the
    // NSIS installer or restarted portable binary never hits a file/mutex race (#73, #74).
    crate::input_hook::set_hooks_paused(true);
    crate::shutdown_pet_windows();

    let app_clone = app.clone();
    std::thread::spawn(move || {
        std::thread::sleep(std::time::Duration::from_millis(80));
        app_clone.exit(0);
    });

    Ok(())
}

pub fn perform_update_install(app: &AppHandle, info: UpdateInfo) -> Result<(), String> {
    if !info.has_update {
        emit_progress(
            app,
            "up_to_date",
            crate::i18n::uif("toast.up_to_date", &[("ver", info.current_version.clone())]),
            Some(info),
        );
        return Ok(());
    }

    #[cfg(target_os = "macos")]
    {
        return install_macos_update(app, &info);
    }

}

fn next_background_check_interval_secs(rng: &mut u64) -> u64 {
    *rng = rng
        .wrapping_mul(6364136223846793005)
        .wrapping_add(1442695040888963407);
    let min_secs = BG_UPDATE_BASE_INTERVAL_SECS.saturating_sub(BG_UPDATE_JITTER_SECS);
    let span = BG_UPDATE_JITTER_SECS.saturating_mul(2).saturating_add(1);
    min_secs + ((*rng >> 16) % span)
}

fn should_notify_background_update(last_notified_ver: &mut Option<String>, latest_ver: &str) -> bool {
    if last_notified_ver.as_deref() == Some(latest_ver) {
        return false;
    }
    *last_notified_ver = Some(latest_ver.to_string());
    true
}

/// Sleeps for `target_secs` in short slices while checking wall-clock elapsed time so waking
/// a laptop after overnight sleep triggers a fresh update check within <= 60s instead of
/// waiting out the entire pre-sleep remainder.
fn sleep_interval_with_wake_detect(target_secs: u64) {
    let start_wall = std::time::SystemTime::now();
    let mut slept_secs: u64 = 0;
    while slept_secs < target_secs {
        let step = (target_secs - slept_secs).min(BG_UPDATE_SLEEP_STEP_SECS).max(1);
        std::thread::sleep(std::time::Duration::from_secs(step));
        slept_secs = slept_secs.saturating_add(step);
        if let Ok(wall_elapsed) = std::time::SystemTime::now().duration_since(start_wall) {
            if wall_elapsed.as_secs() >= target_secs {
                break;
            }
        }
    }
}

pub fn start_background_update_checker(app: AppHandle) {
    std::thread::spawn(move || {
        // Gentle initial delay after launch so startup stays instant & quiet
        std::thread::sleep(std::time::Duration::from_secs(BG_UPDATE_INITIAL_DELAY_SECS));
        let mut rng = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos() as u64)
            .unwrap_or(0x9E37_79B9_7F4A_7C15)
            ^ ((std::process::id() as u64).wrapping_mul(0x517C_C1B7_2722_0A95));
        let mut last_notified_ver: Option<String> = None;

        loop {
            if let Ok(info) = check_latest_update() {
                if info.has_update
                    && should_notify_background_update(&mut last_notified_ver, &info.latest_version)
                {
                    emit_progress(
                        &app,
                        "available",
                        crate::i18n::uif("toast.available", &[("ver", info.latest_version.clone())]),
                        Some(info),
                    );
                }
            }
            // Re-check every ~30 minutes (27-33 min with jitter) while running, and promptly after sleep wake
            let wait_secs = next_background_check_interval_secs(&mut rng);
            sleep_interval_with_wake_detect(wait_secs);
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn semver_comparison_works() {
        assert!(is_newer_version("4.4.0", "4.3.0"));
        assert!(is_newer_version("v4.10.0", "4.4.0"));
        assert!(is_newer_version("5.0.0", "4.9.9"));
        assert!(!is_newer_version("4.4.0", "4.4.0"));
        assert!(!is_newer_version("v4.3.9", "4.4.0"));
    }

    #[test]
    fn sha256_extraction_validates_hex() {
        let valid = Some("sha256:05c1be2c444f5303770f6d59e216bc0ed7b69321fc44368e4ec231405570f950".to_string());
        assert_eq!(
            extract_sha256(&valid).as_deref(),
            Some("05c1be2c444f5303770f6d59e216bc0ed7b69321fc44368e4ec231405570f950")
        );
        assert_eq!(extract_sha256(&Some("sha256:short".to_string())), None);
    }

    #[test]
    fn fork_release_json_parses_assets_and_digest() {
        let sample = r#"{
            "tag_name": "v9.9.9",
            "html_url": "https://github.com/jianda1013/KuroCat/releases/tag/v9.9.9",
            "body": "Performance & UX update",
            "assets": [
                {
                    "name": "KuroCat-Mac-v9.9.9-macos-universal.app.tar.gz",
                    "browser_download_url": "https://github.com/jianda1013/KuroCat/releases/download/v9.9.9/KuroCat-Mac-v9.9.9-macos-universal.app.tar.gz",
                    "size": 3100000,
                    "digest": "sha256:05c1be2c444f5303770f6d59e216bc0ed7b69321fc44368e4ec231405570f950"
                }
            ]
        }"#;
        let rel: GhRelease = serde_json::from_str(sample).expect("parse release json");
        assert!(is_newer_version(&rel.tag_name, CURRENT_VERSION));
        let mac_asset = select_asset(&rel.assets, "macos-app").expect("select mac tar.gz");
        assert!(mac_asset.name.ends_with(".app.tar.gz"));
        assert!(ensure_allowed_update_url(&mac_asset.browser_download_url).is_ok());
        assert_eq!(
            extract_sha256(&mac_asset.digest).as_deref(),
            Some("05c1be2c444f5303770f6d59e216bc0ed7b69321fc44368e4ec231405570f950")
        );
    }

    #[test]
    fn background_check_interval_stays_within_jitter_bounds() {
        let mut seed: u64 = 0x1234_5678_9ABC_DEF0;
        let min_secs = BG_UPDATE_BASE_INTERVAL_SECS - BG_UPDATE_JITTER_SECS;
        let max_secs = BG_UPDATE_BASE_INTERVAL_SECS + BG_UPDATE_JITTER_SECS;
        let mut seen_distinct = std::collections::HashSet::new();
        for _ in 0..64 {
            let secs = next_background_check_interval_secs(&mut seed);
            assert!(
                (min_secs..=max_secs).contains(&secs),
                "interval {}s out of [{}s, {}s]",
                secs,
                min_secs,
                max_secs
            );
            seen_distinct.insert(secs);
        }
        assert!(seen_distinct.len() > 16, "jitter should spread across range");
    }

    #[test]
    fn background_update_notification_dedupes_same_version() {
        let mut last = None;
        assert!(should_notify_background_update(&mut last, "5.2.0"));
        assert!(!should_notify_background_update(&mut last, "5.2.0"));
        assert!(should_notify_background_update(&mut last, "5.2.1"));
        assert!(!should_notify_background_update(&mut last, "5.2.1"));
    }

    #[test]
    #[ignore = "requires live internet access to GitHub API"]
    fn live_check_latest_update_uses_native_http() {
        let info = check_latest_update().expect("GitHub release check should succeed");
        assert!(!info.latest_version.is_empty());
        assert!(info.download_url.is_some());
    }

    #[test]
    fn update_guard_allows_only_this_repo_and_loopback() {
        for url in [
            "https://kurocat.org/releases/latest.json",
            "https://qianyi.one/kurocat/releases/latest.json",
            "https://api.github.com/repos/qianyiai/KuroCat/releases/latest",
            "https://github.com/qianyiai/KuroCat/releases/download/v1/x.dmg",
            "https://api.github.com/repos/jianda1013/KuroCat-evil/releases/latest",
            "http://api.github.com/repos/jianda1013/KuroCat/releases/latest",
            "https://user@api.github.com/repos/jianda1013/KuroCat/releases/latest",
            "https://api.github.com.evil.example/repos/jianda1013/KuroCat/releases/latest",
            "https://evil.example/x",
            "http://127.0.0.1@evil.example/x",
            "http://127.0.0.1.evil.example/x",
            "http://localhost.evil.example/",
            "http://10.0.0.5/x",
            "ftp://127.0.0.1/x",
        ] {
            assert!(ensure_allowed_update_url(url).is_err(), "should block {url}");
        }
        for url in [
            REPO_API_LATEST,
            "https://github.com/jianda1013/KuroCat/releases/download/v5.2.0/KuroCat-Mac-v5.2.0-macos-universal.app.tar.gz",
            "http://127.0.0.1:8080/dl?v=1",
            "http://localhost/latest.json",
            "https://[::1]:9000/x",
            "http://127.0.0.1",
        ] {
            assert!(ensure_allowed_update_url(url).is_ok(), "should allow {url}");
        }
    }

}
