//! In-app updates from GitHub Releases. Manual by default; auto when enabled in settings.
//!
//! Every release (built by .github/workflows/ci.yml) carries, next to the click-to-install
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
    /// Download URL of the release's `SHA256SUMS.txt`, which every download is checked against.
    pub sums_url: Option<String>,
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
    let sums_url = release
        .sums_url
        .as_deref()
        .ok_or("This release has no checksums, so it wasn't installed.")?;
    let sums = agent()
        .get(sums_url)
        .call()
        .map_err(|e| format!("Download failed: {e}"))?
        .body_mut()
        .read_to_string()
        .map_err(|e| format!("Download failed: {e}"))?;
    if expected_sha256(&sums, asset_name()) != Some(sha256_hex(&bytes)) {
        return Err(
            "The download didn't match the release's checksum, so it wasn't installed.".into(),
        );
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
    let result = replace_exe(&tmp).map_err(|e| {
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

/// Swap `new` in for the running executable without ever leaving the install without one.
/// Windows: copy next to the exe first (fails cleanly on a full disk), then rename the running
/// exe aside and the new one into place, rolling back if the second rename fails. The old
/// copy is deleted by [`cleanup_old`] on the next start.
#[cfg(windows)]
fn replace_exe(new: &std::path::Path) -> std::io::Result<()> {
    let exe = exe_path().map_err(std::io::Error::other)?;
    let staged = exe.with_extension("new.exe");
    let old = exe.with_extension("old.exe");
    std::fs::copy(new, &staged)?;
    let _ = std::fs::remove_file(&old);
    if let Err(e) = std::fs::rename(&exe, &old) {
        let _ = std::fs::remove_file(&staged);
        return Err(e);
    }
    if let Err(e) = std::fs::rename(&staged, &exe) {
        let _ = std::fs::rename(&old, &exe);
        let _ = std::fs::remove_file(&staged);
        return Err(e);
    }
    Ok(())
}

/// Unix: `self_replace` copies next to the exe and renames over it atomically.
#[cfg(not(windows))]
fn replace_exe(new: &std::path::Path) -> std::io::Result<()> {
    self_replace::self_replace(new)
}

/// Remove the previous version left behind by a Windows update. Safe to call at every start;
/// it quietly does nothing if there's nothing to remove or the old copy is still running.
pub fn cleanup_old() {
    if cfg!(windows)
        && let Ok(exe) = exe_path()
    {
        let _ = std::fs::remove_file(exe.with_extension("old.exe"));
    }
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
    let url_of = |name: &str| {
        r.assets
            .iter()
            .find(|a| a.name == name)
            .map(|a| a.browser_download_url.clone())
    };
    Ok(Release {
        version: r.tag_name.trim_start_matches('v').to_string(),
        download_url: url_of(asset_name()),
        sums_url: url_of("SHA256SUMS.txt"),
        notes: r.body.unwrap_or_default(),
        page_url: r.html_url,
    })
}

/// A line of release notes, as the app shows them.
#[derive(Debug, Clone, PartialEq)]
pub enum Note {
    Heading(String),
    Bullet(String),
    Text(String),
}

/// What changed in a release, from its notes (GitHub markdown) as plain lines. The install
/// instructions above "What's Changed" are left out (the app updates itself), and so are code
/// blocks, the "Full Changelog" link, and the "by @user in <link>" after each change.
pub fn release_notes(body: &str) -> Vec<Note> {
    let start = body.lines().position(|l| {
        l.trim_start_matches('#')
            .trim()
            .eq_ignore_ascii_case("what's changed")
    });
    let mut out = Vec::new();
    let mut code = false;
    for line in body.lines().skip(start.unwrap_or(0)) {
        let t = line.trim();
        if t.starts_with("```") {
            code = !code;
            continue;
        }
        if code || t.is_empty() || t.starts_with("**Full Changelog**") {
            continue;
        }
        let note = if t.starts_with('#') {
            Note::Heading(plain(t.trim_start_matches('#')))
        } else if let Some(b) = t.strip_prefix("* ").or_else(|| t.strip_prefix("- ")) {
            let b = b.rfind(" by @").map_or(b, |i| &b[..i]);
            Note::Bullet(plain(b))
        } else {
            Note::Text(plain(t))
        };
        out.push(note);
    }
    out
}

/// Markdown `s` as plain text: no bold or code marks, `[text](link)` as its text.
fn plain(s: &str) -> String {
    let mut out = String::new();
    let mut rest = s.trim();
    while let Some(open) = rest.find('[') {
        let link = rest[open..].find("](").and_then(|mid| {
            let close = rest[open + mid..].find(')')?;
            Some((open + mid, open + mid + close))
        });
        let Some((mid, close)) = link else { break };
        out.push_str(&rest[..open]);
        out.push_str(&rest[open + 1..mid]);
        rest = &rest[close + 1..];
    }
    out.push_str(rest);
    out.replace("**", "").replace('`', "").trim().to_string()
}

/// The lowercase hex SHA-256 listed for `file` in `sha256sum` output (`<hash>  <name>`).
pub fn expected_sha256(sums: &str, file: &str) -> Option<String> {
    sums.lines().find_map(|line| {
        let (hash, name) = line.trim().split_once(char::is_whitespace)?;
        (name.trim().trim_start_matches('*') == file).then(|| hash.to_ascii_lowercase())
    })
}

pub fn sha256_hex(bytes: &[u8]) -> String {
    use sha2::{Digest, Sha256};
    Sha256::digest(bytes)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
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
