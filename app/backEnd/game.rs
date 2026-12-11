//! Find Shop Titans (Steam or a local copy) and start it.

use crate::types::Settings;
use std::path::{Path, PathBuf};
use std::process::{Child, Command};

pub const STEAM_APP_ID: u32 = 1258080;

/// The game's folder under `steamapps/common`, used when the Steam manifest doesn't say.
const STEAM_INSTALL_DIR: &str = "ShopTitan";
const STORE_URL: &str = "https://store.steampowered.com/app/1258080/Shop_Titans/";

#[derive(Debug, Clone, PartialEq)]
pub enum GameInstall {
    Steam,
    Local(PathBuf),
}

/// Locate the game. `Err` is a message for the user (e.g. "Shop Titans isn't installed...").
///
/// A `Settings::game_path` that points at the game wins; if it's set but wrong we still use
/// Steam when the game is installed there, and only mention the bad path if nothing works.
pub fn find(settings: &Settings) -> Result<GameInstall, String> {
    let local = settings.game_path.as_deref().map(local_game);
    if let Some(Ok(exe)) = local {
        return Ok(GameInstall::Local(exe));
    }
    if steam_game_dir().is_some() {
        return Ok(GameInstall::Steam);
    }
    let mut msg = if steam_roots().is_empty() {
        format!(
            "Shop Titans isn't installed and Steam wasn't found. Install Steam, then install \
             Shop Titans ({STORE_URL}) and press Start again."
        )
    } else {
        format!(
            "Shop Titans isn't installed. Install it from Steam ({STORE_URL}), then press \
             Start again."
        )
    };
    match local {
        Some(Err(bad_path)) => msg.push_str(&format!(" {bad_path}")),
        _ => msg.push_str(
            " If your copy isn't from Steam, set its location under Settings > Advanced > Game path.",
        ),
    }
    Err(msg)
}

/// Start the game if it isn't already running. Returns once the launch has been handed off;
/// use `screen::Screen::attach` to wait for the window.
pub fn launch(install: &GameInstall) -> Result<(), String> {
    if is_running() {
        return Ok(());
    }
    match install {
        GameInstall::Steam => launch_steam().map_err(|e| {
            format!(
                "Couldn't ask Steam to start Shop Titans ({e}). Open Steam and start the game \
                 yourself, then press Start again."
            )
        }),
        GameInstall::Local(exe) => spawn_local(exe)
            .map(reap)
            .map_err(|e| format!("Couldn't start Shop Titans from {} ({e}).", exe.display())),
    }
}

/// Force-close a frozen game so [`launch`] can start it fresh. Waits up to 10 s for it to exit.
pub fn close() -> Result<(), String> {
    if !is_running() {
        return Ok(());
    }
    let status = if cfg!(windows) {
        Command::new("taskkill")
            .args(["/F", "/IM", "ShopTitan.exe"])
            .status()
    } else {
        Command::new("pkill").args(["-f", "ShopTitan"]).status()
    };
    status.map_err(|e| format!("Couldn't close the frozen game ({e})."))?;
    for _ in 0..20 {
        if !is_running() {
            return Ok(());
        }
        std::thread::sleep(std::time::Duration::from_millis(500));
    }
    Err("The frozen game didn't close; close Shop Titans yourself and press Start.".into())
}

/// True if a Shop Titans process is running (including one Steam is still starting).
pub fn is_running() -> bool {
    imp::is_running()
}

/// The game's folder inside whichever Steam library has it, if Steam has it installed.
pub fn steam_game_dir() -> Option<PathBuf> {
    steam_roots().iter().find_map(|root| {
        library_folders_of(root).into_iter().find_map(|lib| {
            let apps = lib.join("steamapps");
            let manifest =
                std::fs::read_to_string(apps.join(format!("appmanifest_{STEAM_APP_ID}.acf")))
                    .ok()?;
            let dir =
                vdf_value(&manifest, "installdir").unwrap_or_else(|| STEAM_INSTALL_DIR.to_string());
            let dir = apps.join("common").join(dir);
            dir.is_dir().then_some(dir)
        })
    })
}

/// Steam library folders listed in a `libraryfolders.vdf` file (both the current and the
/// pre-2021 format).
pub fn library_folders(vdf: &str) -> Vec<PathBuf> {
    vdf.lines()
        .filter_map(|line| {
            let tokens = vdf_tokens(line);
            match tokens.as_slice() {
                [key, value] if key == "path" => Some(PathBuf::from(value)),
                // Old format: "1"  "D:\\SteamLibrary"
                [key, value] if key.parse::<u32>().is_ok() && looks_like_path(value) => {
                    Some(PathBuf::from(value))
                }
                _ => None,
            }
        })
        .collect()
}

fn looks_like_path(s: &str) -> bool {
    s.contains('/') || s.contains('\\')
}

/// Every library of a Steam install, the install itself first.
fn library_folders_of(root: &Path) -> Vec<PathBuf> {
    let mut libs = vec![root.to_path_buf()];
    for vdf in [
        root.join("steamapps").join("libraryfolders.vdf"),
        root.join("config").join("libraryfolders.vdf"),
    ] {
        if let Ok(text) = std::fs::read_to_string(vdf) {
            for lib in library_folders(&text) {
                if !libs.contains(&lib) {
                    libs.push(lib);
                }
            }
        }
    }
    libs
}

/// First value for `key` in a Valve KeyValues (VDF/ACF) text.
fn vdf_value(text: &str, key: &str) -> Option<String> {
    text.lines()
        .find_map(|line| match vdf_tokens(line).as_slice() {
            [k, v] if k.eq_ignore_ascii_case(key) => Some(v.clone()),
            _ => None,
        })
}

/// The quoted strings on one VDF line, unescaped.
fn vdf_tokens(line: &str) -> Vec<String> {
    let mut tokens = Vec::new();
    let mut chars = line.chars();
    while let Some(c) = chars.next() {
        if c != '"' {
            continue;
        }
        let mut token = String::new();
        while let Some(c) = chars.next() {
            match c {
                '"' => break,
                '\\' => token.extend(chars.next()),
                c => token.push(c),
            }
        }
        tokens.push(token);
    }
    tokens
}

/// Steam installs on this machine that exist.
fn steam_roots() -> Vec<PathBuf> {
    let mut roots: Vec<PathBuf> = Vec::new();
    for root in imp::steam_root_candidates() {
        let Ok(canon) = root.canonicalize() else {
            continue;
        };
        if root.join("steamapps").is_dir()
            && !roots
                .iter()
                .any(|r| r.canonicalize().ok().as_ref() == Some(&canon))
        {
            roots.push(root);
        }
    }
    roots
}

/// The executable (or macOS app bundle) a user-set game path points at.
/// `Err` is a sentence for the user explaining what's wrong with it.
fn local_game(path: &Path) -> Result<PathBuf, String> {
    let bad = |why: &str| {
        Err(format!(
            "The game path in Settings ({}) {why}; fix it under Settings > Advanced > Game path.",
            path.display()
        ))
    };
    if !path.exists() {
        return bad("doesn't exist");
    }
    let is_app = |p: &Path| p.extension().is_some_and(|e| e.eq_ignore_ascii_case("app"));
    if path.is_file() || is_app(path) {
        return Ok(path.to_path_buf());
    }
    for name in [
        "ShopTitan.exe",
        "ShopTitan",
        "Shop Titans.app",
        "ShopTitan.app",
    ] {
        let candidate = path.join(name);
        if candidate.exists() {
            return Ok(candidate);
        }
    }
    bad("doesn't contain Shop Titans")
}

/// Window size the game is started with (see [`LAUNCH_ARGS`]).
pub const WINDOW_SIZE: (u32, u32) = (1600, 900);

/// Unity player flags we start the game with: windowed at [`WINDOW_SIZE`]. In its default
/// borderless-fullscreen mode Shop Titans minimizes itself whenever it loses focus, and a
/// minimized window stops rendering, which breaks Background mode. These are command-line
/// flags only; no game file or setting is edited by us (Unity remembers the choice itself).
pub const LAUNCH_ARGS: [&str; 6] = [
    "-screen-fullscreen",
    "0",
    "-screen-width",
    "1600",
    "-screen-height",
    "900",
];

/// Start the game through Steam: `steam -applaunch` so we can pass [`LAUNCH_ARGS`], falling
/// back to the `steam://` URL (no arguments) if the Steam client can't be run directly.
fn launch_steam() -> Result<(), String> {
    let steam = imp::steam_exe();
    if let Some(steam) = steam
        && let Ok(child) = Command::new(&steam)
            .arg("-applaunch")
            .arg(STEAM_APP_ID.to_string())
            .args(LAUNCH_ARGS)
            .spawn()
    {
        reap(child);
        return Ok(());
    }
    open_url(&format!("steam://rungameid/{STEAM_APP_ID}"))
}

fn spawn_local(exe: &Path) -> std::io::Result<Child> {
    let dir = exe.parent().unwrap_or(Path::new("."));
    let is_ext = |ext: &str| exe.extension().is_some_and(|e| e.eq_ignore_ascii_case(ext));
    if cfg!(target_os = "macos") && is_ext("app") {
        return Command::new("open")
            .arg(exe)
            .arg("--args")
            .args(LAUNCH_ARGS)
            .spawn();
    }
    if cfg!(target_os = "linux") && is_ext("exe") {
        return Command::new("wine")
            .arg(exe)
            .args(LAUNCH_ARGS)
            .current_dir(dir)
            .spawn();
    }
    Command::new(exe).args(LAUNCH_ARGS).current_dir(dir).spawn()
}

/// Wait for a child in the background so it doesn't linger as a zombie on Unix.
fn reap(mut child: Child) {
    std::thread::spawn(move || child.wait());
}

#[cfg(not(windows))]
fn open_url(url: &str) -> Result<(), String> {
    let openers: &[&str] = if cfg!(target_os = "macos") {
        &["open"]
    } else {
        &["xdg-open", "steam"]
    };
    let mut last_err = String::from("no URL opener found");
    for opener in openers {
        match Command::new(opener).arg(url).spawn() {
            Ok(child) => {
                reap(child);
                return Ok(());
            }
            Err(e) => last_err = format!("{opener}: {e}"),
        }
    }
    Err(last_err)
}

#[cfg(windows)]
fn open_url(url: &str) -> Result<(), String> {
    use windows::Win32::UI::Shell::ShellExecuteW;
    use windows::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;
    use windows::core::{HSTRING, PCWSTR, w};
    // SAFETY: all string arguments are valid, NUL-terminated wide strings for the call.
    let result = unsafe {
        ShellExecuteW(
            None,
            w!("open"),
            &HSTRING::from(url),
            PCWSTR::null(),
            PCWSTR::null(),
            SW_SHOWNORMAL,
        )
    };
    // ShellExecute reports success as a value > 32.
    if result.0 as usize > 32 {
        Ok(())
    } else {
        Err(format!("ShellExecute error {}", result.0 as usize))
    }
}

#[cfg(windows)]
mod imp {
    use std::path::PathBuf;
    use windows::Win32::Foundation::{CloseHandle, ERROR_SUCCESS};
    use windows::Win32::System::Diagnostics::ToolHelp::{
        CreateToolhelp32Snapshot, PROCESSENTRY32W, Process32FirstW, Process32NextW,
        TH32CS_SNAPPROCESS,
    };
    use windows::Win32::System::Registry::{
        HKEY, HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE, RRF_RT_REG_SZ, RegGetValueW,
    };
    use windows::core::HSTRING;

    pub fn steam_exe() -> Option<PathBuf> {
        super::steam_roots()
            .into_iter()
            .map(|r| r.join("steam.exe"))
            .find(|p| p.is_file())
    }

    pub fn steam_root_candidates() -> Vec<PathBuf> {
        let mut roots: Vec<PathBuf> = [
            (HKEY_CURRENT_USER, r"Software\Valve\Steam", "SteamPath"),
            (
                HKEY_LOCAL_MACHINE,
                r"SOFTWARE\WOW6432Node\Valve\Steam",
                "InstallPath",
            ),
            (HKEY_LOCAL_MACHINE, r"SOFTWARE\Valve\Steam", "InstallPath"),
        ]
        .into_iter()
        .filter_map(|(root, key, value)| reg_string(root, key, value))
        .map(PathBuf::from)
        .collect();
        for var in ["ProgramFiles(x86)", "ProgramFiles"] {
            if let Some(dir) = std::env::var_os(var) {
                roots.push(PathBuf::from(dir).join("Steam"));
            }
        }
        roots
    }

    fn reg_string(root: HKEY, key: &str, value: &str) -> Option<String> {
        let mut buf = vec![0u16; 1024];
        let mut bytes = (buf.len() * 2) as u32;
        // SAFETY: `buf` is writable for `bytes` bytes and both strings are NUL-terminated.
        let status = unsafe {
            RegGetValueW(
                root,
                &HSTRING::from(key),
                &HSTRING::from(value),
                RRF_RT_REG_SZ,
                None,
                Some(buf.as_mut_ptr().cast()),
                Some(&mut bytes),
            )
        };
        if status != ERROR_SUCCESS {
            return None;
        }
        let len = (bytes as usize / 2).min(buf.len());
        let s = String::from_utf16_lossy(&buf[..len]);
        let s = s.trim_end_matches('\0').to_string();
        (!s.is_empty()).then_some(s)
    }

    pub fn is_running() -> bool {
        // SAFETY: plain Toolhelp snapshot walk; the entry struct is sized as the API requires.
        unsafe {
            let Ok(snap) = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) else {
                return false;
            };
            let mut entry = PROCESSENTRY32W {
                dwSize: size_of::<PROCESSENTRY32W>() as u32,
                ..Default::default()
            };
            let mut found = false;
            let mut ok = Process32FirstW(snap, &mut entry).is_ok();
            while ok {
                let len = entry.szExeFile.iter().position(|&c| c == 0).unwrap_or(0);
                let name = String::from_utf16_lossy(&entry.szExeFile[..len]);
                if name.eq_ignore_ascii_case("ShopTitan.exe") {
                    found = true;
                    break;
                }
                ok = Process32NextW(snap, &mut entry).is_ok();
            }
            let _ = CloseHandle(snap);
            found
        }
    }
}

#[cfg(target_os = "linux")]
mod imp {
    use std::path::PathBuf;

    /// The `steam` command; if it isn't on PATH the spawn fails and we fall back to the URL.
    pub fn steam_exe() -> Option<PathBuf> {
        Some(PathBuf::from("steam"))
    }

    pub fn steam_root_candidates() -> Vec<PathBuf> {
        let Some(home) = dirs::home_dir() else {
            return Vec::new();
        };
        [
            ".steam/steam",
            ".steam/root",
            ".local/share/Steam",
            ".var/app/com.valvesoftware.Steam/.local/share/Steam",
            "snap/steam/common/.local/share/Steam",
        ]
        .iter()
        .map(|p| home.join(p))
        .collect()
    }

    pub fn is_running() -> bool {
        let Ok(procs) = std::fs::read_dir("/proc") else {
            return false;
        };
        procs.flatten().any(|p| {
            let cmdline = std::fs::read(p.path().join("cmdline")).unwrap_or_default();
            let cmdline = String::from_utf8_lossy(&cmdline).to_ascii_lowercase();
            cmdline.contains("shoptitan.exe")
        })
    }
}

#[cfg(target_os = "macos")]
mod imp {
    use std::path::PathBuf;
    use std::process::Command;

    /// On macOS we launch through the `steam://` URL.
    pub fn steam_exe() -> Option<PathBuf> {
        None
    }

    pub fn steam_root_candidates() -> Vec<PathBuf> {
        dirs::home_dir()
            .map(|h| vec![h.join("Library/Application Support/Steam")])
            .unwrap_or_default()
    }

    pub fn is_running() -> bool {
        Command::new("pgrep")
            .args(["-i", "-f", "shop ?titans?\\.app|shoptitan\\.exe"])
            .output()
            .is_ok_and(|o| o.status.success())
    }
}

#[cfg(not(any(windows, target_os = "linux", target_os = "macos")))]
mod imp {
    use std::path::PathBuf;

    pub fn steam_exe() -> Option<PathBuf> {
        None
    }

    pub fn steam_root_candidates() -> Vec<PathBuf> {
        Vec::new()
    }

    pub fn is_running() -> bool {
        false
    }
}
