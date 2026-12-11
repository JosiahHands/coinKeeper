//! In-app updates from GitHub Releases. Manual by default; auto when enabled in settings.
//!
//! Every release (built by .github/workflows/release.yml) carries, next to the click-to-install
//! packages, one bare binary per platform named by [`asset_name`]. Updating downloads that
//! binary, checks it is an executable for this OS, and swaps it in for the running one.

use serde::Deserialize;
use std::path::PathBuf;
use std::time::Duration;

pub const REPO: &str = "JosiahHands/coinKeeper";
pub const CURRENT_VERSION: &str = env!("CARGO_PKG_VERSION");

/// Page listing the newest release, for "download it yourself" fallbacks.
pub fn releases_page() -> String {
    format!("https://github.com/{REPO}/releases/latest")
}

#[derive(Debug, Clone, PartialEq)]
pub struct Release {
    /// Version without the leading `v`, e.g. `0.2.0`.
    pub version: String,
    /// Release notes (markdown), possibly empty.
    pub notes: String,
    /// The release's page on GitHub.
    pub page_url: String,
    /// Download URL of this platform's binary; `None` if the release has none for us.
    pub download_url: Option<String>,
}

/// Name of the bare-binary release asset for the platform this build targets.
pub fn asset_name() -> &'static str {
    if cfg!(target_os = "windows") {
        "coinkeeper-x86_64-pc-windows-msvc.exe"
    } else if cfg!(target_os = "macos") {
        "coinkeeper-universal-apple-darwin"
    } else if cfg!(target_arch = "aarch64") {
        "coinkeeper-aarch64-unknown-linux-gnu"
    } else {
        "coinkeeper-x86_64-unknown-linux-gnu"
    }
}

/// `Ok(Some(_))` when a newer release exists.
pub fn check() -> Result<Option<Release>, String> {
    let url = format!("https://api.github.com/repos/{REPO}/releases/latest");
    let mut resp = match agent()
        .get(&url)
        .header("Accept", "application/vnd.github+json")
        .call()
    {
        Ok(r) => r,
        // No release published yet.
        Err(ureq::Error::StatusCode(404)) => return Ok(None),
        Err(ureq::Error::StatusCode(403 | 429)) => {
            return Err("GitHub is rate-limiting update checks; try again later.".into());
        }
        Err(e) => return Err(format!("Couldn't reach GitHub: {e}")),
    };
    let body = resp
        .body_mut()
        .read_to_string()
        .map_err(|e| format!("Couldn't read the release info: {e}"))?;
    let release = parse_release(&body)?;
    Ok(is_newer(&release.version, CURRENT_VERSION).then_some(release))
}

/// Download and replace the running binary. Call [`relaunch`] afterwards to run the new version.
pub fn install(release: &Release) -> Result<(), String> {
    let url = release.download_url.as_deref().ok_or_else(|| {
        format!(
            "v{} has no download for this system; get it from {}",
            release.version, release.page_url
        )
    })?;
    let bytes = agent()
        .get(url)
        .call()
        .map_err(|e| format!("Download failed: {e}"))?
        .body_mut()
        .with_config()
        .limit(256 * 1024 * 1024)
        .read_to_vec()
        .map_err(|e| format!("Download failed: {e}"))?;
    if !looks_like_executable(&bytes) {
        return Err("The download wasn't a valid program; try again later.".into());
    }

    let tmp = std::env::temp_dir().join(format!(
        "coinkeeper-update-{}-{}",
        release.version,
        std::process::id()
    ));
    std::fs::write(&tmp, &bytes).map_err(|e| format!("Couldn't save the download: {e}"))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(0o755));
    }
    let result = self_replace::self_replace(&tmp).map_err(|e| {
        format!(
            "Couldn't replace {}: {e}. If coinKeeper was installed system-wide, \
             install v{} from {}",
            exe_path()
                .map(|p| p.display().to_string())
                .unwrap_or_default(),
            release.version,
            release.page_url
        )
    });
    let _ = std::fs::remove_file(&tmp);
    result
}

/// Start a fresh copy of the (just updated) app. The caller should then exit.
pub fn relaunch() -> Result<(), String> {
    let exe = exe_path()?;
    std::process::Command::new(&exe)
        .spawn()
        .map(|_| ())
        .map_err(|e| format!("Couldn't restart {}: {e}", exe.display()))
}

/// Parse the GitHub API's release JSON into a [`Release`] for this platform.
pub fn parse_release(json: &str) -> Result<Release, String> {
    #[derive(Deserialize)]
    struct GhRelease {
        tag_name: String,
        html_url: String,
        body: Option<String>,
        #[serde(default)]
        assets: Vec<GhAsset>,
    }
    #[derive(Deserialize)]
    struct GhAsset {
        name: String,
        browser_download_url: String,
    }
    let r: GhRelease =
        serde_json::from_str(json).map_err(|e| format!("Unexpected release info: {e}"))?;
    Ok(Release {
        version: r.tag_name.trim_start_matches('v').to_string(),
        notes: r.body.unwrap_or_default(),
        page_url: r.html_url,
        download_url: r
            .assets
            .into_iter()
            .find(|a| a.name == asset_name())
            .map(|a| a.browser_download_url),
    })
}

/// True if `candidate` (e.g. `v1.2.0`) is a higher `major.minor.patch` than `current`.
/// Unparseable versions never count as newer.
pub fn is_newer(candidate: &str, current: &str) -> bool {
    match (parse_version(candidate), parse_version(current)) {
        (Some(a), Some(b)) => a > b,
        _ => false,
    }
}

fn parse_version(v: &str) -> Option<[u64; 3]> {
    let core = v.trim().trim_start_matches('v');
    let core = core.split(['-', '+']).next()?;
    let mut parts = core.split('.').map(|p| p.parse::<u64>());
    let mut out = [0; 3];
    for slot in &mut out {
        *slot = match parts.next() {
            Some(Ok(n)) => n,
            Some(Err(_)) => return None,
            None => 0,
        };
    }
    parts.next().is_none().then_some(out)
}

/// Cheap guard against saving an HTML error page over the app: check the executable header.
fn looks_like_executable(bytes: &[u8]) -> bool {
    let magic: &[&[u8]] = if cfg!(target_os = "windows") {
        &[b"MZ"]
    } else if cfg!(target_os = "macos") {
        // Universal (fat) binary, or thin 64-bit Mach-O.
        &[&[0xca, 0xfe, 0xba, 0xbe], &[0xcf, 0xfa, 0xed, 0xfe]]
    } else {
        &[b"\x7fELF"]
    };
    bytes.len() > 64 * 1024 && magic.iter().any(|m| bytes.starts_with(m))
}

fn exe_path() -> Result<PathBuf, String> {
    let exe = std::env::current_exe().map_err(|e| format!("Couldn't find the running app: {e}"))?;
    // On Linux the old, replaced inode reads back as "<path> (deleted)".
    Ok(
        match exe.to_str().and_then(|s| s.strip_suffix(" (deleted)")) {
            Some(stripped) => PathBuf::from(stripped),
            None => exe,
        },
    )
}

fn agent() -> ureq::Agent {
    ureq::Agent::config_builder()
        .user_agent(format!("coinKeeper/{CURRENT_VERSION}"))
        .timeout_connect(Some(Duration::from_secs(15)))
        .timeout_recv_response(Some(Duration::from_secs(30)))
        .timeout_per_read(Some(Duration::from_secs(60)))
        .build()
        .into()
}
