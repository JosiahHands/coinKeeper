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

/// Memory this app uses, in MB (Windows: private bytes; elsewhere: resident), if the system
/// tells.
pub fn memory_mb() -> Option<u64> {
    imp::memory_mb()
}

/// Threads this app has running now, if the system tells.
pub fn thread_count() -> Option<u32> {
    imp::thread_count()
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

    pub fn memory_mb() -> Option<u64> {
        use windows::Win32::System::ProcessStatus::{
            GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS, PROCESS_MEMORY_COUNTERS_EX,
        };
        use windows::Win32::System::Threading::GetCurrentProcess;
        let mut c = PROCESS_MEMORY_COUNTERS_EX {
            cb: size_of::<PROCESS_MEMORY_COUNTERS_EX>() as u32,
            ..Default::default()
        };
        // SAFETY: the counters struct is sized as `cb` says; the pseudo handle needs no closing.
        unsafe {
            GetProcessMemoryInfo(
                GetCurrentProcess(),
                (&raw mut c).cast::<PROCESS_MEMORY_COUNTERS>(),
                c.cb,
            )
        }
        .ok()?;
        Some(c.PrivateUsage as u64 / 1_000_000)
    }

    pub fn thread_count() -> Option<u32> {
        let me = std::process::id();
        // SAFETY: plain Toolhelp snapshot walk; the entry struct is sized as the API requires.
        unsafe {
            let snap = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0).ok()?;
            let mut entry = PROCESSENTRY32W {
                dwSize: size_of::<PROCESSENTRY32W>() as u32,
                ..Default::default()
            };
            let mut found = None;
            let mut ok = Process32FirstW(snap, &mut entry).is_ok();
            while ok {
                if entry.th32ProcessID == me {
                    found = Some(entry.cntThreads);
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

    pub fn memory_mb() -> Option<u64> {
        let status = std::fs::read_to_string("/proc/self/status").ok()?;
        let line = status.lines().find(|l| l.starts_with("VmRSS:"))?;
        let kb: u64 = line.split_whitespace().nth(1)?.parse().ok()?;
        Some(kb / 1000)
    }

    pub fn thread_count() -> Option<u32> {
        let status = std::fs::read_to_string("/proc/self/status").ok()?;
        let line = status.lines().find(|l| l.starts_with("Threads:"))?;
        line.split_whitespace().nth(1)?.parse().ok()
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

    pub fn memory_mb() -> Option<u64> {
        let out = Command::new("ps")
            .args(["-o", "rss=", "-p", &std::process::id().to_string()])
            .output()
            .ok()?;
        let kb: u64 = String::from_utf8_lossy(&out.stdout).trim().parse().ok()?;
        Some(kb / 1000)
    }

    pub fn thread_count() -> Option<u32> {
        // `ps -M` lists the process's threads, one line each after a header line.
        let out = Command::new("ps")
            .args(["-M", "-p", &std::process::id().to_string()])
            .output()
            .ok()?;
        let lines = String::from_utf8_lossy(&out.stdout).lines().count() as u32;
        (lines > 1).then(|| lines - 1)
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

    pub fn memory_mb() -> Option<u64> {
        None
    }

    pub fn thread_count() -> Option<u32> {
        None
    }
}

pub mod screen {
    //! See the game window and click on it, in Background or Idle mode.
    //!
    //! - **Background** plays while the user keeps using the PC: it never clicks anything but the
    //!   game and never fights the user for the mouse. How it gets a click in depends on the OS
    //!   ([`background_style`]): *seamless* (focus never changes) or a *brief focus hop*.
    //!   - Windows (seamless): a persistent Windows Graphics Capture session; clicks are window messages
    //!     sent to the game. Shop Titans (Unity) only acts on them while it believes it is the
    //!     active app, and then reads the press position from the *real* cursor
    //!     (`GetCursorPos`), so for one click (about two game frames, a few tens of ms) the
    //!     game is told it is active and the cursor is lent to it, then put back. That only
    //!     happens once the user's mouse has been still for [`BACKGROUND_STILL_FOR`] (and no
    //!     button or modifier key is down), and while it lasts low-level mouse and keyboard
    //!     hooks hold back anything the user does and replay it afterwards in order, each mouse
    //!     event where they made it, so no click or key lands in the wrong place.
    //!     Side effect: if another window covers that spot of the game, it sees the cursor
    //!     hover over it for that moment (a mouse move, never a click).
    //!   - Linux, game on its own X display (gamescope, Xephyr, Xvfb; seamless): there it is
    //!     the only window, so XTEST clicks on that display can't reach the user's apps or focus.
    //!   - macOS, and Linux with the game on the user's display (brief focus hop): Shop Titans
    //!     only takes clicks while it's the active app, and there the only way to make it
    //!     active is to really activate it. So once the user has paused for
    //!     [`BACKGROUND_STILL_FOR`], their mouse and keyboard are held back, the game is
    //!     activated (which also raises it), clicked with system-level input, and the
    //!     previously active app is reactivated, all within about a tenth of a second; then the
    //!     user's held keys, buttons and scrolls are replayed in order, each where their
    //!     pointer was at the time, and the cursor goes where they left it (plus whatever they
    //!     moved meanwhile). Nothing they type or click reaches the game: if their app can't
    //!     be made active again, held input is dropped rather than replayed. macOS: an event
    //!     tap holds input, `NSRunningApplication` activates (the accessibility API and System
    //!     Events as fallbacks), `CGEvent`s click. Linux: XInput2 device grabs hold input,
    //!     `_NET_ACTIVE_WINDOW` activates, XTEST clicks.
    //!
    //! [`Screen::click_checked`] is [`Screen::click`] that can be called off (on Stop, or when
    //! the play mode changes) and re-validated against a fresh frame right before the press.
    //! - **Idle** uses the real mouse (brings the game to the front, moves the cursor, clicks) on
    //!   every OS, and reports [`Screen::user_active`] so the bot can pause while the user is
    //!   at the PC.
    //!
    //! All coordinates are pixels relative to the game window's client area (no title bar or
    //! borders), the same space as [`Frame`].

    use crate::types::PlayMode;
    use std::time::{Duration, Instant};

    /// One captured frame of the game window's client area, RGBA8.
    pub struct Frame {
        pub width: u32,
        pub height: u32,
        pub rgba: Vec<u8>,
    }

    impl Frame {
        /// The RGBA pixel at `(x, y)`, or `None` outside the frame.
        pub fn pixel(&self, x: u32, y: u32) -> Option<[u8; 4]> {
            if x >= self.width || y >= self.height {
                return None;
            }
            let i = (y as usize * self.width as usize + x as usize) * 4;
            self.rgba.get(i..i + 4).map(|p| [p[0], p[1], p[2], p[3]])
        }
    }

    /// In Idle mode the user counts as active until they've left mouse and keyboard alone this long.
    pub const USER_IDLE_AFTER: Duration = Duration::from_secs(10);

    /// Error text `Screen::click` returns in Idle mode when the user is using the PC.
    pub const USER_ACTIVE_ERR: &str = "Paused: you're using the mouse or keyboard.";

    /// `Ok(())` if Background mode works on this machine, else the reason to show in the GUI.
    pub fn background_supported() -> Result<(), String> {
        imp::background_supported()
    }

    /// How Background mode gets a click into the game (see the module docs).
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub enum BackgroundStyle {
        /// The user's focus never changes (Windows; Linux with the game on its own X display).
        Seamless,
        /// Each click briefly activates the game and then the user's app again (macOS; Linux
        /// with the game on the user's display).
        FocusHop,
    }

    impl BackgroundStyle {
        /// Short name for the GUI: `"seamless"` or `"brief focus hop"`.
        pub fn label(self) -> &'static str {
            match self {
                Self::Seamless => "seamless",
                Self::FocusHop => "brief focus hop",
            }
        }

        /// One or two sentences the GUI can show next to Background mode.
        pub fn describe(self) -> &'static str {
            match self {
                Self::Seamless => {
                    "Clicks reach Shop Titans without changing which window you're using."
                }
                Self::FocusHop if cfg!(target_os = "linux") => {
                    "Brief focus hop: for each click Shop Titans comes to the front for about a \
                     tenth of a second, then your window is back; your mouse and keys are held \
                     meanwhile and replayed after. For seamless clicks, run the game in \
                     gamescope: set its Steam launch options to \
                     `gamescope -W 1600 -H 900 -- %command%`."
                }
                Self::FocusHop => {
                    "Brief focus hop: for each click Shop Titans comes to the front for about a \
                     tenth of a second, then your app is back; your mouse and keys are held \
                     meanwhile and replayed after."
                }
            }
        }
    }

    /// How Background mode clicks on this machine; the GUI shows [`BackgroundStyle::label`] /
    /// [`BackgroundStyle::describe`] next to the mode. On Linux it depends on where the game
    /// runs right now (its own display or the user's), so it looks for the game window: call
    /// it when showing the mode, not every frame.
    pub fn background_style() -> BackgroundStyle {
        imp::background_style()
    }

    /// Background mode: the user's mouse must have been still this long before a click borrows
    /// the cursor for a moment.
    pub const BACKGROUND_STILL_FOR: Duration = Duration::from_millis(250);

    /// Background mode on Windows: the last look before a click starts this much before the
    /// user's mouse has been still for [`BACKGROUND_STILL_FOR`], about as long as it takes
    /// (30 ms, capture and read). See [`settle`].
    pub const BACKGROUND_LOOK_AHEAD: Duration = Duration::from_millis(30);

    /// What a Background click does next while the user's mouse comes to rest (see [`settle`]).
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub enum Settle {
        /// Not still yet: ask again after this long.
        Wait(Duration),
        /// Nearly still: take the last look (which shows and moves nothing) now.
        Look,
        /// The user moved after the last look began: it no longer counts.
        Moved,
        /// Still for [`BACKGROUND_STILL_FOR`], and looked: go on to the press.
        Press,
    }

    /// The next step to a Background click, with the user's mouse and keyboard left alone for
    /// `still_for` (`None`: something else is in the way, like a button held down), and the
    /// last look begun `looked` ago, if it was taken.
    ///
    /// The look comes at the end of the wait, not after it. Measured live with the user at the
    /// PC: when it came after, 23 of the 118 clicks that had waited for the mouse and got it
    /// still lost it again before the press, and waited 102 s more for the next pause (of
    /// 350 s spent pressing over 1114 gaps). What the user could notice (the stand-in cursor, the
    /// loan) still waits for the whole [`BACKGROUND_STILL_FOR`].
    pub fn settle(still_for: Option<Duration>, looked: Option<Duration>) -> Settle {
        let look_at = BACKGROUND_STILL_FOR - BACKGROUND_LOOK_AHEAD;
        let nap = |left: Duration| Settle::Wait(left.min(Duration::from_millis(15)));
        match (still_for, looked) {
            (Some(still), Some(ago)) if still >= look_at && still >= ago => {
                if still >= BACKGROUND_STILL_FOR {
                    Settle::Press
                } else {
                    nap(BACKGROUND_STILL_FOR - still)
                }
            }
            (_, Some(_)) => Settle::Moved,
            (Some(still), None) if still >= look_at => Settle::Look,
            (still, None) => nap(look_at - still.unwrap_or_default()),
        }
    }

    /// Where on the desktop a click goes, and how big the game's window (its client area) is.
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub struct Aim {
        pub at: (i32, i32),
        pub size: (i32, i32),
    }

    /// Right before a Background press: is the game's window still where the click was `aimed`
    /// and as big, going by a fresh aim `now` (none: that part of it is off the screen, or it
    /// closed)? The game takes the press where the cursor is, and lays its screen out by the
    /// window's size: after either changed, the press would land on something else.
    pub fn in_place(aimed: Aim, now: Option<Aim>) -> bool {
        now == Some(aimed)
    }

    /// Background mode: how long [`Screen::click`] waits for the mouse to be still before it
    /// gives up with [`USER_BUSY_ERR`] (the bot just tries again later).
    pub const BACKGROUND_STILL_WAIT: Duration = Duration::from_secs(2);

    /// Error text [`Screen::click`] returns in Background mode while the user is in the middle
    /// of using the mouse (moving it, holding a button, playing something fullscreen).
    pub const USER_BUSY_ERR: &str = "Waiting for a pause in your mouse use.";

    /// Error text [`Screen::click_checked`] returns when it was called off before the press.
    pub const CLICK_CANCELLED_ERR: &str = "Click called off before it was pressed.";

    /// Error text [`Screen::click_checked`] returns when its check rejected the fresh frame
    /// taken right before the press (the game changed while the click waited).
    pub const CLICK_STALE_ERR: &str = "Click skipped: the game changed before it was pressed.";

    /// Did a click that failed with `err` end before anything was sent to the game?
    pub fn never_sent(err: &str) -> bool {
        [
            CLICK_CANCELLED_ERR,
            CLICK_STALE_ERR,
            USER_BUSY_ERR,
            USER_ACTIVE_ERR,
        ]
        .contains(&err)
    }

    /// The live view, kept moving while a click runs (see [`Screen::click_viewed`]): a click
    /// takes several of the game's frames (in Background mode: lining up with its frames,
    /// lending the cursor, press, release), too long for the picture to stand still (live,
    /// v0.5.0 dev: 100 to 150 ms gaps at every click).
    pub trait View {
        /// A picture is wanted now (each costs a capture).
        fn due(&self) -> bool;
        fn show(&mut self, frame: &Frame);
    }

    /// No live view.
    pub struct NoView;

    impl View for NoView {
        fn due(&self) -> bool {
            false
        }
        fn show(&mut self, _: &Frame) {}
    }

    /// A pause within a click takes a picture for the live view only with this much of it left
    /// (a capture takes a few ms; a pause never runs over).
    #[cfg_attr(not(windows), allow(dead_code))]
    const VIEW_PAUSE_MIN: Duration = Duration::from_millis(5);

    /// A click's check of the frame taken right before the press, given a way to keep the live
    /// view moving while it reads.
    type FrameCheck<'a> = dyn FnMut(&Frame, &mut dyn FnMut()) -> bool + 'a;

    /// What a click checks on its way to the press: whether it was called off, and a check of
    /// a fresh frame; and the live view to show pictures meanwhile.
    #[derive(Default)]
    struct Guard<'a> {
        cancel: Option<&'a dyn Fn() -> bool>,
        check: Option<&'a mut FrameCheck<'a>>,
        view: Option<&'a mut dyn View>,
    }

    impl Guard<'_> {
        /// `Err(CLICK_CANCELLED_ERR)` once the click is called off.
        fn cancelled(&self) -> Result<(), String> {
            match self.cancel {
                Some(cancel) if cancel() => Err(CLICK_CANCELLED_ERR.into()),
                _ => Ok(()),
            }
        }

        /// A picture for the live view, if it wants one now.
        #[cfg_attr(not(windows), allow(dead_code))]
        fn show(&mut self, capture: impl FnOnce() -> Result<Frame, String>) {
            show_in(&mut self.view, capture);
        }

        /// Sleep `d`, showing the live view pictures meanwhile (never past `d`).
        #[cfg_attr(not(windows), allow(dead_code))]
        fn pause(&mut self, d: Duration, mut capture: impl FnMut() -> Result<Frame, String>) {
            let end = Instant::now() + d;
            loop {
                let left = end.saturating_duration_since(Instant::now());
                if left < VIEW_PAUSE_MIN {
                    std::thread::sleep(left);
                    return;
                }
                self.show(&mut capture);
                let left = end.saturating_duration_since(Instant::now());
                std::thread::sleep(left.min(Duration::from_millis(4)));
            }
        }

        /// Right before the press: not called off, and the caller's check passes on a frame
        /// captured now (also shown in the live view, which the check keeps moving).
        fn confirm(
            &mut self,
            mut capture: impl FnMut() -> Result<Frame, String>,
        ) -> Result<(), String> {
            self.cancelled()?;
            if let Some(check) = self.check.as_mut() {
                let frame = capture()?;
                if let Some(view) = self.view.as_mut() {
                    view.show(&frame);
                }
                let view = &mut self.view;
                if !check(&frame, &mut || show_in(view, &mut capture)) {
                    return Err(CLICK_STALE_ERR.into());
                }
                self.cancelled()?;
            }
            Ok(())
        }
    }

    /// A picture for `view`, if there is one and it wants one now.
    fn show_in(view: &mut Option<&mut dyn View>, capture: impl FnOnce() -> Result<Frame, String>) {
        if let Some(view) = view.as_mut()
            && view.due()
            && let Ok(frame) = capture()
        {
            view.show(&frame);
        }
    }

    /// Handle to the running game window. Coordinates are relative to its client area.
    pub struct Screen {
        pub mode: PlayMode,
        win: imp::Window,
    }

    impl Screen {
        /// Attach to the game window. `Err` if the window isn't open.
        pub fn attach(mode: PlayMode) -> Result<Self, String> {
            if mode == PlayMode::Background {
                background_supported()?;
            }
            Ok(Self {
                mode,
                win: imp::Window::attach(mode)?,
            })
        }

        /// The current picture of the game's client area. If the game minimized itself, it is
        /// restored without taking focus first (a minimized window has nothing to capture).
        pub fn capture(&mut self) -> Result<Frame, String> {
            self.win.capture()
        }

        /// Left-click at client coordinates. Background: nothing but the game is clicked, and
        /// focus is either never changed or only for a brief hop (see the module docs and
        /// [`background_style`]); refuses with
        /// [`USER_BUSY_ERR`] if the user doesn't pause their mouse within
        /// [`BACKGROUND_STILL_WAIT`]. Idle: real mouse; refuses with [`USER_ACTIVE_ERR`] while
        /// [`Self::user_active`] so the bot never fights the user for the mouse.
        pub fn click(&mut self, x: u32, y: u32) -> Result<(), String> {
            self.click_with(x, y, Guard::default())
        }

        /// [`Self::click`] that can still be called off, and re-validated, until the press:
        ///
        /// - `cancel`: asked until the press (also while waiting for the user to pause their
        ///   mouse, and last right before the press, after the game was brought forward and
        ///   the cursor moved); once it returns true (e.g. the bot is stopping) the click gives
        ///   up with [`CLICK_CANCELLED_ERR`] instead of pressing, and puts back the focus and
        ///   cursor it changed on the way.
        /// - `still_valid`: right before the press (after any waiting) a fresh frame of the
        ///   game, as [`Self::capture`] returns it, is passed to it; if it returns false the
        ///   click gives up with [`CLICK_STALE_ERR`] and nothing is pressed.
        ///
        /// Every other error is the same as [`Self::click`]'s.
        pub fn click_checked(
            &mut self,
            x: u32,
            y: u32,
            cancel: impl Fn() -> bool,
            mut still_valid: impl FnMut(&Frame) -> bool,
        ) -> Result<(), String> {
            self.click_viewed(x, y, cancel, |f, _| still_valid(f), &mut NoView)
        }

        /// [`Self::click_checked`] that keeps `view` (the live view) moving while it runs: it
        /// is shown the frame checked before the press, and pictures taken during the click's
        /// waits.
        pub fn click_viewed(
            &mut self,
            x: u32,
            y: u32,
            cancel: impl Fn() -> bool,
            mut still_valid: impl FnMut(&Frame, &mut dyn FnMut()) -> bool,
            view: &mut dyn View,
        ) -> Result<(), String> {
            let guard = Guard {
                cancel: Some(&cancel),
                check: Some(&mut still_valid),
                view: Some(view),
            };
            self.click_with(x, y, guard)
        }

        fn click_with(&mut self, x: u32, y: u32, mut guard: Guard) -> Result<(), String> {
            guard.cancelled()?;
            let (w, h) = self.win.client_size()?;
            if x >= w || y >= h {
                // (The window got smaller since the click was decided on: nothing was sent.)
                return Err(CLICK_STALE_ERR.into());
            }
            match self.mode {
                PlayMode::Background => self.win.background_click(x, y, &mut guard),
                PlayMode::Idle => {
                    if self.user_active() {
                        return Err(USER_ACTIVE_ERR.into());
                    }
                    self.win.real_click(x, y, &mut guard)
                }
            }
        }

        /// Idle mode only: true while the user is using the mouse/keyboard.
        pub fn user_active(&self) -> bool {
            self.mode == PlayMode::Idle && self.user_idle_for() < USER_IDLE_AFTER
        }

        /// How long since the user (not the bot's own clicks) last touched mouse or keyboard.
        /// `Duration::MAX` if this OS can't tell.
        pub fn user_idle_for(&self) -> Duration {
            self.win.user_idle_for()
        }

        /// Size of the game's client area in pixels.
        pub fn client_size(&self) -> Result<(u32, u32), String> {
            self.win.client_size()
        }

        /// False once the game window has closed.
        pub fn is_open(&self) -> bool {
            self.win.is_open()
        }
    }

    const GAME_CLOSED: &str = "The Shop Titans window closed.";
    const NOT_RUNNING: &str = "Shop Titans isn't running (no game window found).";

    #[cfg(windows)]
    mod imp {
        use super::{Frame, GAME_CLOSED, Guard, NOT_RUNNING, Settle};
        use crate::types::PlayMode;
        use std::cell::Cell;
        use std::sync::atomic::{AtomicU64, Ordering};
        use std::sync::{Arc, Condvar, Mutex, mpsc};
        use std::time::{Duration, Instant};
        use windows::Foundation::TypedEventHandler;
        use windows::Graphics::Capture::{
            Direct3D11CaptureFrame, Direct3D11CaptureFramePool, GraphicsCaptureItem,
            GraphicsCaptureSession,
        };
        use windows::Graphics::DirectX::Direct3D11::IDirect3DDevice;
        use windows::Graphics::DirectX::DirectXPixelFormat;
        use windows::Graphics::SizeInt32;
        use windows::Win32::Foundation::{
            CloseHandle, HINSTANCE, HMODULE, HWND, LPARAM, LRESULT, POINT, RECT, WPARAM,
        };
        use windows::Win32::Graphics::Direct3D::D3D_DRIVER_TYPE_HARDWARE;
        use windows::Win32::Graphics::Direct3D11::{
            D3D11_BOX, D3D11_CPU_ACCESS_READ, D3D11_CREATE_DEVICE_BGRA_SUPPORT, D3D11_MAP_READ,
            D3D11_MAPPED_SUBRESOURCE, D3D11_SDK_VERSION, D3D11_TEXTURE2D_DESC, D3D11_USAGE_STAGING,
            D3D11CreateDevice, ID3D11Device, ID3D11DeviceContext, ID3D11Texture2D,
        };
        use windows::Win32::Graphics::Dwm::{DWMWA_EXTENDED_FRAME_BOUNDS, DwmGetWindowAttribute};
        use windows::Win32::Graphics::Dxgi::Common::{
            DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_SAMPLE_DESC,
        };
        use windows::Win32::Graphics::Dxgi::IDXGIDevice;
        use windows::Win32::Graphics::Gdi::{
            ClientToScreen, MONITOR_DEFAULTTONULL, MonitorFromPoint,
        };
        use windows::Win32::System::LibraryLoader::GetModuleHandleW;
        use windows::Win32::System::SystemInformation::GetTickCount;
        use windows::Win32::System::Threading::{
            AttachThreadInput, GetCurrentThreadId, OpenProcess, PROCESS_NAME_WIN32,
            PROCESS_QUERY_LIMITED_INFORMATION, QueryFullProcessImageNameW,
        };
        use windows::Win32::System::WinRT::Direct3D11::{
            CreateDirect3D11DeviceFromDXGIDevice, IDirect3DDxgiInterfaceAccess,
        };
        use windows::Win32::System::WinRT::Graphics::Capture::IGraphicsCaptureItemInterop;
        use windows::Win32::UI::HiDpi::{
            DPI_AWARENESS_CONTEXT, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2,
            SetThreadDpiAwarenessContext,
        };
        use windows::Win32::UI::Input::KeyboardAndMouse::{
            GetAsyncKeyState, GetLastInputInfo, INPUT, INPUT_0, INPUT_KEYBOARD, INPUT_MOUSE,
            KEYBD_EVENT_FLAGS, KEYBDINPUT, KEYEVENTF_EXTENDEDKEY, KEYEVENTF_KEYUP,
            KEYEVENTF_UNICODE, LASTINPUTINFO, MOUSEEVENTF_HWHEEL, MOUSEEVENTF_LEFTDOWN,
            MOUSEEVENTF_LEFTUP, MOUSEEVENTF_MIDDLEDOWN, MOUSEEVENTF_MIDDLEUP,
            MOUSEEVENTF_RIGHTDOWN, MOUSEEVENTF_RIGHTUP, MOUSEEVENTF_WHEEL, MOUSEEVENTF_XDOWN,
            MOUSEEVENTF_XUP, MOUSEINPUT, SendInput, VIRTUAL_KEY, VK_CONTROL, VK_LBUTTON, VK_LWIN,
            VK_MBUTTON, VK_MENU, VK_PACKET, VK_RBUTTON, VK_RWIN, VK_SHIFT, VK_XBUTTON1,
            VK_XBUTTON2,
        };
        use windows::Win32::UI::Shell::{
            QUNS_APP, QUNS_BUSY, QUNS_PRESENTATION_MODE, QUNS_RUNNING_D3D_FULL_SCREEN,
            SHQueryUserNotificationState,
        };
        use windows::Win32::UI::WindowsAndMessaging::{
            BringWindowToTop, CallNextHookEx, EnumWindows, GA_ROOT, GW_OWNER, GetAncestor,
            GetClassNameW, GetClientRect, GetClipCursor, GetCursorPos, GetForegroundWindow,
            GetMessageW, GetSystemMetrics, GetWindow, GetWindowThreadProcessId, HC_ACTION,
            HWND_BOTTOM, IsIconic, IsWindow, IsWindowVisible, KBDLLHOOKSTRUCT, LLKHF_EXTENDED,
            LLKHF_UP, MSG, MSLLHOOKSTRUCT, PM_NOREMOVE, PeekMessageW, PostThreadMessageW,
            SM_CXVIRTUALSCREEN, SM_CYVIRTUALSCREEN, SM_REMOTESESSION, SM_XVIRTUALSCREEN,
            SM_YVIRTUALSCREEN, SMTO_ABORTIFHUNG, SW_RESTORE, SW_SHOWMINNOACTIVE, SW_SHOWNOACTIVATE,
            SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE, SendMessageTimeoutW, SendNotifyMessageW,
            SetCursorPos, SetForegroundWindow, SetWindowPos, SetWindowsHookExW, ShowWindow,
            UnhookWindowsHookEx, WA_ACTIVE, WA_INACTIVE, WH_KEYBOARD_LL, WH_MOUSE_LL, WM_ACTIVATE,
            WM_APP, WM_LBUTTONDOWN, WM_LBUTTONUP, WM_MBUTTONDOWN, WM_MBUTTONUP, WM_MOUSEHWHEEL,
            WM_MOUSEMOVE, WM_MOUSEWHEEL, WM_NULL, WM_RBUTTONDOWN, WM_RBUTTONUP, WM_XBUTTONDOWN,
            WM_XBUTTONUP, WindowFromPoint,
        };
        use windows::core::{BOOL, Interface, PWSTR, factory};

        /// `wParam` flag for "left button is down" in mouse messages.
        const MK_LBUTTON: usize = 0x0001;

        pub fn background_supported() -> Result<(), String> {
            match GraphicsCaptureSession::IsSupported() {
                Ok(true) => Ok(()),
                _ => Err(
                    "Background mode needs Windows 10 version 1903 or newer (Windows Graphics \
                 Capture). Update Windows or use Idle mode."
                        .into(),
                ),
            }
        }

        pub fn background_style() -> super::BackgroundStyle {
            super::BackgroundStyle::Seamless
        }

        /// Makes this thread per-monitor DPI aware until dropped, so window rects, captured
        /// pixels and message coordinates are all physical pixels.
        struct DpiScope(DPI_AWARENESS_CONTEXT);

        impl DpiScope {
            fn new() -> Self {
                // SAFETY: changes only this thread's DPI context; restored in Drop.
                Self(unsafe {
                    SetThreadDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2)
                })
            }
        }

        impl Drop for DpiScope {
            fn drop(&mut self) {
                if !self.0.0.is_null() {
                    // SAFETY: restores the context returned by SetThreadDpiAwarenessContext.
                    unsafe { SetThreadDpiAwarenessContext(self.0) };
                }
            }
        }

        /// Least time between starting capture sessions (each one a new graphics device).
        const CAPTURE_RESTART_EVERY: Duration = Duration::from_secs(1);

        pub struct Window {
            /// `HWND` as an integer so `Window` is `Send`.
            hwnd: isize,
            capture: Option<Capture>,
            /// When a capture session was last started (see [`CAPTURE_RESTART_EVERY`]).
            capture_started: Option<Instant>,
            last_frame: Option<Frame>,
            /// Tick right after our own last real click (Idle mode), and where we left the cursor.
            bot_input_tick: Option<(u32, (i32, i32))>,
            /// Last tick we saw that was the user's, not ours.
            user_input_tick: Cell<u32>,
            /// How long the game's frame took at the last click (measured between its press and
            /// its release), so the next click needn't measure it again.
            click_frame: Option<Duration>,
        }

        // SAFETY: `HWND` is stored as an integer; the D3D11 device is free-threaded, the
        // immediate context is only used through `&mut self`, and the WinRT capture objects
        // (free-threaded frame pool) are agile.
        unsafe impl Send for Window {}

        impl Window {
            pub fn attach(_mode: PlayMode) -> Result<Self, String> {
                let _dpi = DpiScope::new();
                let hwnd = find_game_window().ok_or(NOT_RUNNING)?;
                Ok(Self {
                    hwnd: hwnd.0 as isize,
                    capture: None,
                    capture_started: None,
                    last_frame: None,
                    bot_input_tick: None,
                    user_input_tick: Cell::new(last_input_tick()),
                    click_frame: None,
                })
            }

            fn hwnd(&self) -> HWND {
                HWND(self.hwnd as *mut _)
            }

            pub fn is_open(&self) -> bool {
                // SAFETY: IsWindow accepts any handle value.
                unsafe { IsWindow(Some(self.hwnd())).as_bool() }
            }

            pub fn client_size(&self) -> Result<(u32, u32), String> {
                let _dpi = DpiScope::new();
                let r = self.client_rect()?;
                Ok((r.right.max(0) as u32, r.bottom.max(0) as u32))
            }

            fn client_rect(&self) -> Result<RECT, String> {
                if !self.is_open() {
                    return Err(GAME_CLOSED.into());
                }
                let mut r = RECT::default();
                // SAFETY: valid window and out-pointer.
                unsafe { GetClientRect(self.hwnd(), &mut r) }.map_err(|e| e.to_string())?;
                Ok(r)
            }

            pub fn capture(&mut self) -> Result<Frame, String> {
                let _dpi = DpiScope::new();
                if !self.is_open() {
                    return Err(GAME_CLOSED.into());
                }
                let hwnd = self.hwnd();
                // SAFETY: valid window handle.
                if unsafe { IsIconic(hwnd) }.as_bool() {
                    restore_quietly(hwnd);
                }
                if self.capture.is_none() {
                    // A session is a new graphics device and driver threads: after a failure,
                    // start one at most about once a second.
                    if self
                        .capture_started
                        .is_some_and(|t| t.elapsed() < CAPTURE_RESTART_EVERY)
                    {
                        return Err("Capturing the Shop Titans window failed; trying again \
                                    shortly."
                            .into());
                    }
                    self.capture_started = Some(Instant::now());
                    self.capture = Some(Capture::new(hwnd).map_err(|e| {
                        format!("Couldn't start capturing the Shop Titans window: {e}")
                    })?);
                }
                let crop = self.client_in_capture()?;
                let cap = self.capture.as_mut().expect("capture was just created");
                // Wait for a first picture only when we have none at all (just attached).
                let wait = if self.last_frame.is_some() {
                    Duration::ZERO
                } else {
                    Duration::from_millis(1500)
                };
                match cap.grab(crop, wait) {
                    Ok(Some(frame)) => {
                        let copy = Frame {
                            width: frame.width,
                            height: frame.height,
                            rgba: frame.rgba.clone(),
                        };
                        self.last_frame = Some(frame);
                        Ok(copy)
                    }
                    // Capture only delivers frames when the picture changes; a still game is fine.
                    Ok(None) => match &self.last_frame {
                        Some(f) => Ok(Frame {
                            width: f.width,
                            height: f.height,
                            rgba: f.rgba.clone(),
                        }),
                        None => Err("No picture from the Shop Titans window yet (is it \
                                 minimized?)."
                            .into()),
                    },
                    Err(e) => {
                        // Drop the session so a later call starts a fresh one, which must then
                        // show a picture of its own (an old one would hide a lasting failure).
                        self.capture = None;
                        self.last_frame = None;
                        Err(format!("Capturing the Shop Titans window failed: {e}"))
                    }
                }
            }

            /// Client area as a rectangle inside the captured window image. Window capture
            /// covers the DWM frame bounds (title bar and borders included).
            fn client_in_capture(&self) -> Result<RECT, String> {
                let hwnd = self.hwnd();
                let client = self.client_rect()?;
                let mut origin = POINT::default();
                let mut frame = RECT::default();
                // SAFETY: valid window and correctly sized out-pointers.
                unsafe {
                    let _ = ClientToScreen(hwnd, &mut origin);
                    DwmGetWindowAttribute(
                        hwnd,
                        DWMWA_EXTENDED_FRAME_BOUNDS,
                        (&mut frame as *mut RECT).cast(),
                        size_of::<RECT>() as u32,
                    )
                }
                .map_err(|e| e.to_string())?;
                let left = origin.x - frame.left;
                let top = origin.y - frame.top;
                Ok(RECT {
                    left,
                    top,
                    right: left + client.right,
                    bottom: top + client.bottom,
                })
            }

            /// Background click. Shop Titans (Unity) ignores mouse messages unless it believes it
            /// is the active app, and takes the press position from the real cursor, not from the
            /// message. So, once the user's mouse is still: tell the game it's active and line up
            /// with its message pump, lend it the cursor (moved onto the target) just before its
            /// next frame, press, let one frame read it, release, let the next frame read that,
            /// put the cursor back and tell the game it's inactive again. Measured live: the
            /// cursor is away about 30 ms (under two frames at 60 fps). Focus never changes;
            /// every message goes to the game window only; a [`CursorLoan`] holds back and
            /// replays the user's own mouse and keyboard input meanwhile.
            pub fn background_click(
                &mut self,
                x: u32,
                y: u32,
                guard: &mut Guard,
            ) -> Result<(), String> {
                let _dpi = DpiScope::new();
                let hwnd = self.hwnd();
                if !self.is_open() {
                    return Err(GAME_CLOSED.into());
                }
                // SAFETY: valid window handle.
                if unsafe { IsIconic(hwnd) }.as_bool() {
                    restore_quietly(hwnd);
                }
                let size = self.client_rect()?;
                let game = Game(hwnd);
                // Told it's active, so to be told it's inactive again.
                let activated = Cell::new(false);
                // (Not if the user has brought it to the front meanwhile: it is active then, and no
                // other message would say so again.)
                let deactivate = || {
                    // SAFETY: trivial call.
                    if activated.replace(false) && unsafe { GetForegroundWindow() } != hwnd {
                        let _ = game.notify(WM_ACTIVATE, WA_INACTIVE as usize, 0);
                    }
                };
                // Measured live (see `background_click_recipes` in tests/tests.rs): WM_ACTIVATE
                // wakes the game's input (a frame later: a press in the same frame can be
                // dropped); press and release must be handled in different frames; and the
                // game reads the cursor in the frame update that follows each message pump.
                //
                // As the user's mouse comes to rest (see `settle`), tell the game it's active
                // and take the last look before pressing (the wait can be long) while it
                // handles that; then line up with its message pump (once per frame): right
                // after the sync the game has just started a frame, so the next pump is a full
                // frame away, and the activation was handled by then (it was queued before the
                // sync). The cursor is lent shortly before that next pump, which keeps the loan
                // short. The frame's length comes from the last click; the first click measures
                // it with a second sync.
                //
                // `one` is held from the look to the end, after the stand-in is down (declared
                // first, dropped last): the stand-in, its target and the hooks are one set for
                // all windows, and another click ending would take ours down with the cursor
                // away. Taken before the look, so a wait for it never makes the look old, and
                // let go when the user moves, so no other click waits for them on our account.
                let deadline = Instant::now() + super::BACKGROUND_STILL_WAIT;
                let mut looked: Option<(Instant, std::sync::MutexGuard<'static, ()>)> = None;
                let (target, one) = loop {
                    // (Aimed again each time: the user may move the game's window meanwhile, or
                    // minimize it, which leaves nowhere to aim.)
                    // SAFETY: valid window handle.
                    if unsafe { IsIconic(hwnd) }.as_bool() {
                        restore_quietly(hwnd);
                        // (The game went on meanwhile: what was looked at may be gone.)
                        looked = None;
                    }
                    let target = match guard.cancelled().and_then(|()| aim(hwnd, x, y)) {
                        Ok(target) => target,
                        Err(e) => {
                            deactivate();
                            return Err(e);
                        }
                    };
                    let ago = looked.as_ref().map(|(since, _)| since.elapsed());
                    let next = super::settle(mouse_still_for(target), ago);
                    if next != Settle::Press && Instant::now() >= deadline {
                        deactivate();
                        return Err(super::USER_BUSY_ERR.into());
                    }
                    match next {
                        Settle::Press => {
                            if let Some((_, one)) = looked.take() {
                                break (target, one);
                            }
                        }
                        Settle::Look => {
                            let one = lock(&ONE_CLICK);
                            looked = Some((Instant::now(), one));
                            // A game that really is the foreground window is told it's active
                            // all the same (measured live: its input can be asleep even then,
                            // and the message wakes it), but not told it's inactive afterwards.
                            // SAFETY: trivial call.
                            let fake_focus = unsafe { GetForegroundWindow() } != hwnd;
                            game.notify(WM_ACTIVATE, WA_ACTIVE as usize, 0)?;
                            activated.set(fake_focus);
                            if let Err(e) = guard.confirm(|| self.capture()) {
                                deactivate();
                                return Err(e);
                            }
                        }
                        Settle::Moved => {
                            deactivate();
                            looked = None;
                        }
                        Settle::Wait(nap) => guard.pause(nap, || self.capture()),
                    }
                };
                // Out of the user's sight: a stand-in shows their cursor where it rests while
                // the real one is lent (dropped after the loan, so the cursor is back first).
                // Putting it up waits for the screen: asked for now, it goes up while the click
                // lines up.
                let veil = Veil::start(target);
                let lined_up = game
                    .next_frame(SLOW_FRAME)
                    .and_then(|()| match self.click_frame {
                        Some(f) => Ok(f),
                        None => {
                            let start = Instant::now();
                            game.next_frame(SLOW_FRAME).map(|()| start.elapsed())
                        }
                    });
                let mut pumped = Instant::now();
                let frame = match lined_up {
                    Ok(f) => f.clamp(CLICK_FRAME_MIN, CLICK_FRAME_MAX),
                    Err(e) => {
                        drop(veil);
                        deactivate();
                        // (Called off as the game stalled: nothing was sent, so it says so.)
                        return Err(guard.cancelled().err().unwrap_or(e));
                    }
                };
                let _veil = veil.and_then(PendingVeil::finish);
                let wait = frame.saturating_sub(Duration::from_millis(5));
                // The stand-in took past the next pump: line up again.
                if pumped.elapsed() >= wait {
                    if let Err(e) = game.next_frame(SLOW_FRAME) {
                        deactivate();
                        return Err(guard.cancelled().err().unwrap_or(e));
                    }
                    pumped = Instant::now();
                }
                // A picture for the live view now (taken out of the wait before the loan: the
                // loan and what comes after it are too short for one).
                guard.show(|| self.capture());
                guard.pause(wait.saturating_sub(pumped.elapsed()), || self.capture());
                if let Err(e) = guard.cancelled() {
                    deactivate();
                    return Err(e);
                }
                let lp = (y as isize) << 16 | x as isize;
                // Still still, and the game's window as it was? (Dropping a loan the user moved
                // during undoes it.)
                let aimed = |at: POINT, r: RECT| super::Aim {
                    at: (at.x, at.y),
                    size: (r.right - r.left, r.bottom - r.top),
                };
                let now = aim(hwnd, x, y).and_then(|at| Ok(aimed(at, self.client_rect()?)));
                let still = super::in_place(aimed(target, size), now.ok()) && mouse_still(target);
                let loan = match still.then(|| CursorLoan::start(target, &one)) {
                    Some(Ok(loan)) if !loan.user_moved() => loan,
                    Some(Err(e)) => {
                        deactivate();
                        return Err(e);
                    }
                    _ => {
                        deactivate();
                        return Err(super::USER_BUSY_ERR.into());
                    }
                };
                // Starting the loan takes a moment: last chance to call the click off (dropping
                // the loan puts the cursor back).
                if let Err(e) = guard.cancelled() {
                    drop(loan);
                    deactivate();
                    return Err(e);
                }
                // `next_frame` can return while that pump is still draining messages, so after
                // each one wait half a frame: the pump is over (the next message waits for the
                // next frame) and the update has read the cursor.
                // The user's mouse is held while the cursor is lent: if the game stalls, give
                // up on this click rather than make them wait.
                // (Not under 100 ms: the frame is the last click's, and the game can have slowed
                // down since; a press given up on too soon would go in with its release.)
                let in_loan =
                    (frame * 3).clamp(Duration::from_millis(100), Duration::from_millis(150));
                let pressed = game
                    .notify(WM_MOUSEMOVE, 0, lp)
                    .and_then(|()| game.notify(WM_LBUTTONDOWN, MK_LBUTTON, lp))
                    .and_then(|()| game.next_frame(in_loan))
                    .inspect(|()| guard.pause(frame / 2, || self.capture()));
                let press_pumped = Instant::now();
                // Always release, even if something failed after the press was queued.
                let released = game
                    .notify(WM_LBUTTONUP, 0, lp)
                    .and_then(|()| {
                        game.next_frame(in_loan).or_else(|e| {
                            // The game stalled with the release still queued, and it reads the
                            // cursor once it gets to it: keep the cursor on the target a little
                            // longer, and queue the deactivation right behind the release so a
                            // game that wakes up later handles both in one go.
                            deactivate();
                            game.next_frame(STALL_GRACE).map_err(|_| e)
                        })
                    })
                    .inspect(|()| guard.pause(frame / 2, || self.capture()));
                // Press pump to release pump is one frame (both paused the same half frame
                // after): kept for the next click. A stall forgets it, to be measured afresh.
                self.click_frame = match (&pressed, &released) {
                    (Ok(()), Ok(())) => Some(press_pumped.elapsed())
                        .filter(|f| (CLICK_FRAME_MIN..=CLICK_FRAME_MAX).contains(f)),
                    _ => None,
                };
                drop(loan); // cursor back where the user had it, their input replayed
                deactivate();
                pressed.and(released)
            }

            pub fn real_click(&mut self, x: u32, y: u32, guard: &mut Guard) -> Result<(), String> {
                let _dpi = DpiScope::new();
                let hwnd = self.hwnd();
                if !self.is_open() {
                    return Err(GAME_CLOSED.into());
                }
                guard.confirm(|| self.capture())?;
                // What to put back if the click is called off at the last moment.
                let mut home = POINT::default();
                // SAFETY: plain queries with a valid out-pointer and window handle.
                let (home, prev, was_iconic) = unsafe {
                    (
                        GetCursorPos(&mut home).is_ok().then_some(home),
                        GetForegroundWindow(),
                        IsIconic(hwnd).as_bool(),
                    )
                };
                bring_to_front(hwnd);
                let mut pt = POINT {
                    x: x as i32,
                    y: y as i32,
                };
                // SAFETY: valid window handle and point.
                unsafe {
                    let _ = ClientToScreen(hwnd, &mut pt);
                    // Never click another app: the game must be what's under the point.
                    if GetAncestor(WindowFromPoint(pt), GA_ROOT) != hwnd {
                        return Err("Another window is covering Shop Titans.".into());
                    }
                    SetCursorPos(pt.x, pt.y).map_err(|e| e.to_string())?;
                }
                std::thread::sleep(Duration::from_millis(30));
                // Bringing the game forward took a while: last chance to call the click off.
                // Then put back what this click changed (focus, a minimized game, the cursor).
                // Best effort: a window of an elevated app (Deskflow's while the pointer is on
                // another PC, say) can't be activated from here, and the game then keeps focus
                // as after any Idle click.
                if let Err(e) = guard.cancelled() {
                    // SAFETY: plain calls on window handles checked to be valid.
                    unsafe {
                        if prev != hwnd && IsWindow(Some(prev)).as_bool() {
                            activate(prev);
                            if was_iconic {
                                let _ = ShowWindow(hwnd, SW_SHOWMINNOACTIVE);
                            }
                        }
                        if let Some(home) = home {
                            let _ = SetCursorPos(home.x, home.y);
                        }
                    }
                    return Err(e);
                }
                // SAFETY: input structs are fully initialised.
                unsafe {
                    send_mouse(MOUSEEVENTF_LEFTDOWN.0);
                    std::thread::sleep(Duration::from_millis(60));
                    send_mouse(MOUSEEVENTF_LEFTUP.0);
                }
                // SAFETY: trivial call.
                self.bot_input_tick = Some((unsafe { GetTickCount() }, (pt.x, pt.y)));
                Ok(())
            }

            pub fn user_idle_for(&self) -> Duration {
                let last = last_input_tick();
                // Input stamped up to shortly after our click is ours (Windows may stamp injected
                // input a little after SendInput returns), unless the cursor has since moved away
                // from where we left it: then the user is back.
                let _dpi = DpiScope::new(); // same physical-pixel space as `real_click`
                let mut cursor = POINT::default();
                // SAFETY: plain query with a valid out-pointer.
                let cursor = unsafe { GetCursorPos(&mut cursor) }
                    .is_ok()
                    .then_some((cursor.x, cursor.y));
                let ours = self.bot_input_tick.is_some_and(|(tick, at)| {
                    last.wrapping_sub(tick.wrapping_sub(250)) <= 500
                        && cursor.is_none_or(|c| c == at)
                });
                if !ours {
                    self.user_input_tick.set(last);
                }
                // SAFETY: trivial call.
                let now = unsafe { GetTickCount() };
                Duration::from_millis(now.wrapping_sub(self.user_input_tick.get()) as u64)
            }
        }

        /// Where the client pixel (`x`, `y`) of `hwnd` is on screen now.
        fn aim(hwnd: HWND, x: u32, y: u32) -> Result<POINT, String> {
            let mut p = POINT {
                x: x as i32,
                y: y as i32,
            };
            // SAFETY: valid window handle and point.
            let on_screen = unsafe {
                let _ = ClientToScreen(hwnd, &mut p);
                !MonitorFromPoint(p, MONITOR_DEFAULTTONULL).is_invalid()
            };
            on_screen.then_some(p).ok_or_else(|| {
                "That part of the Shop Titans window is off-screen; move the window fully onto a \
                 monitor (it can stay behind other windows)."
                    .into()
            })
        }

        /// Un-minimize without activating, then send to the back so it doesn't cover the user's
        /// windows. Shop Titans in fullscreen minimizes itself whenever it loses focus.
        fn restore_quietly(hwnd: HWND) {
            // SAFETY: valid window handle; flags keep focus and position untouched.
            unsafe {
                let _ = ShowWindow(hwnd, SW_SHOWNOACTIVATE);
                let _ = SetWindowPos(
                    hwnd,
                    Some(HWND_BOTTOM),
                    0,
                    0,
                    0,
                    0,
                    SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE,
                );
            }
            // Give the game a moment to render again.
            std::thread::sleep(Duration::from_millis(300));
        }

        /// Messages to the game window. All go through its sent-message queue, which the game
        /// drains in order once per frame when it pumps messages.
        struct Game(HWND);

        impl Game {
            /// Queue a message for the game without waiting for it.
            fn notify(&self, msg: u32, wp: usize, lp: isize) -> Result<(), String> {
                // SAFETY: a plain message with by-value parameters.
                unsafe { SendNotifyMessageW(self.0, msg, WPARAM(wp), LPARAM(lp)) }
                    .map_err(|e| format!("Couldn't send a click to Shop Titans: {e}"))
            }

            /// Wait until the game has handled everything queued so far, i.e. until its next
            /// message pump (once per frame).
            fn next_frame(&self, timeout: Duration) -> Result<(), String> {
                let mut result = 0;
                // SAFETY: WM_NULL does nothing; valid out-pointer.
                let sent = unsafe {
                    SendMessageTimeoutW(
                        self.0,
                        WM_NULL,
                        WPARAM(0),
                        LPARAM(0),
                        SMTO_ABORTIFHUNG,
                        timeout.as_millis() as u32,
                        Some(&mut result),
                    )
                };
                if sent.0 == 0 {
                    return Err(
                        "Shop Titans is busy or not responding; the click was skipped.".into(),
                    );
                }
                Ok(())
            }
        }

        /// How long to wait for one game frame outside a cursor loan.
        const SLOW_FRAME: Duration = Duration::from_millis(500);

        /// The range a click takes the game's frame to be in.
        const CLICK_FRAME_MIN: Duration = Duration::from_millis(8);
        const CLICK_FRAME_MAX: Duration = Duration::from_millis(50);

        /// How much longer a loan waits for a game that stalled with the release still queued.
        const STALL_GRACE: Duration = Duration::from_millis(250);

        /// How long a loan keeps replaying input the user goes on making while it replays,
        /// before it stops holding and replays the rest in one go.
        const REPLAY_FOR: Duration = Duration::from_millis(250);

        /// Fine to lend the cursor to the game for a moment: no mouse or keyboard input for
        /// [`super::BACKGROUND_STILL_FOR`], no mouse button held (a drag) and no modifier key
        /// held (it would change what a click means), the cursor isn't confined away from
        /// `target` (e.g. by a game the user is playing), and nothing fullscreen (a game, video
        /// or presentation) is in front.
        fn mouse_still(target: POINT) -> bool {
            mouse_still_for(target).is_some_and(|d| d >= super::BACKGROUND_STILL_FOR)
        }

        /// How long mouse and keyboard have been left alone, or `None` if something else that
        /// [`mouse_still`] asks for is in the way (only looked for once they've been left alone
        /// long enough for the last look, see [`super::settle`]).
        fn mouse_still_for(target: POINT) -> Option<Duration> {
            // SAFETY: trivial call.
            let idle = unsafe { GetTickCount() }.wrapping_sub(last_input_tick());
            let idle = Duration::from_millis(idle.into());
            if idle < super::BACKGROUND_STILL_FOR - super::BACKGROUND_LOOK_AHEAD {
                return Some(idle);
            }
            let held_down = [
                VK_LBUTTON,
                VK_RBUTTON,
                VK_MBUTTON,
                VK_XBUTTON1,
                VK_XBUTTON2,
                VK_SHIFT,
                VK_CONTROL,
                VK_MENU,
                VK_LWIN,
                VK_RWIN,
            ];
            // SAFETY: plain state queries with valid out-pointers.
            unsafe {
                if held_down.iter().any(|k| GetAsyncKeyState(k.0.into()) < 0) {
                    return None;
                }
                let mut clip = RECT::default();
                if GetClipCursor(&mut clip).is_ok() {
                    let inside = (clip.left..clip.right).contains(&target.x)
                        && (clip.top..clip.bottom).contains(&target.y);
                    if !inside {
                        return None;
                    }
                }
                // Unknown counts as fine: the other checks still apply.
                let fullscreen = matches!(
                    SHQueryUserNotificationState(),
                    Ok(QUNS_BUSY
                        | QUNS_RUNNING_D3D_FULL_SCREEN
                        | QUNS_PRESENTATION_MODE
                        | QUNS_APP)
                );
                (!fullscreen).then_some(idle)
            }
        }

        /// `dwExtraInfo` of the input a loan replays, so its own hooks let it pass.
        const OURS: usize = 0x636b_6870;

        /// `dwExtraInfo` of mouse input made from pen or touch input (`MI_WP_SIGNATURE`, under
        /// the mask `0xFFFFFF00`). Its moves are absolute positions.
        const PEN_OR_TOUCH: usize = 0xFF51_5700;

        /// One of the user's input events that a loan swallowed, in the order it came.
        #[derive(Clone, Copy, Debug)]
        enum HeldInput {
            /// The user's pointer moved here.
            Move(POINT),
            /// A mouse button or wheel message with its `mouseData`, and where the user's
            /// pointer was at the time.
            Mouse { msg: u32, data: u32, at: POINT },
            /// A key: virtual-key code, scan code and `KBDLLHOOKSTRUCT` flags.
            Key { vk: u32, scan: u32, flags: u32 },
        }

        /// One process-wide record of the user's input while the cursor is on loan, shared with
        /// the low-level hooks.
        struct Held {
            active: bool,
            /// Where the real cursor is while held; a relative move is relative to it.
            at: POINT,
            /// Where the user's pointer is meant to be: where they left it, plus their moves.
            user: POINT,
            /// The virtual screen; the user's pointer stays on it.
            screen: RECT,
            /// A remote desktop session, where every move is an absolute position.
            remote: bool,
            /// The user touched mouse or keyboard at all.
            touched: bool,
            events: Vec<HeldInput>,
            /// How many of the loan's own replayed events the hooks have passed on.
            ours_seen: u64,
        }

        static HELD: Mutex<Held> = Mutex::new(Held {
            active: false,
            at: POINT { x: 0, y: 0 },
            user: POINT { x: 0, y: 0 },
            screen: RECT {
                left: 0,
                top: 0,
                right: 0,
                bottom: 0,
            },
            remote: false,
            touched: false,
            events: Vec::new(),
            ours_seen: 0,
        });

        /// Only one click borrows the cursor (and puts up a [`Veil`]) at a time, even with
        /// several [`Window`]s.
        static ONE_CLICK: Mutex<()> = Mutex::new(());

        /// The user's cursor, lent to the game for one click. While it lasts, low-level mouse
        /// and keyboard hooks swallow all of the user's input (so nothing they do lands at the
        /// lent position or in the wrong window, and a click and the keys around it, like
        /// Ctrl-click or a click then Alt+Tab, keep their order) and remember it. Dropping the
        /// loan replays it all in order, each mouse event where the user's pointer was at the
        /// time, then puts the cursor where their pointer is now.
        struct CursorLoan<'a> {
            target: POINT,
            _hook: HookThread,
            /// The click's hold on [`ONE_CLICK`].
            _one: &'a std::sync::MutexGuard<'static, ()>,
        }

        impl<'a> CursorLoan<'a> {
            fn start(
                target: POINT,
                one: &'a std::sync::MutexGuard<'static, ()>,
            ) -> Result<Self, String> {
                let mut home = POINT::default();
                // SAFETY: valid out-pointer; plain metric queries.
                let (screen, remote) = unsafe {
                    GetCursorPos(&mut home)
                        .map_err(|e| format!("Couldn't read the mouse position: {e}"))?;
                    let (x, y) = (
                        GetSystemMetrics(SM_XVIRTUALSCREEN),
                        GetSystemMetrics(SM_YVIRTUALSCREEN),
                    );
                    let screen = RECT {
                        left: x,
                        top: y,
                        right: x + GetSystemMetrics(SM_CXVIRTUALSCREEN),
                        bottom: y + GetSystemMetrics(SM_CYVIRTUALSCREEN),
                    };
                    (screen, GetSystemMetrics(SM_REMOTESESSION) != 0)
                };
                *lock(&HELD) = Held {
                    active: true,
                    at: home,
                    user: home,
                    screen,
                    remote,
                    touched: false,
                    events: Vec::new(),
                    ours_seen: 0,
                };
                let hook = HookThread::start().inspect_err(|_| lock(&HELD).active = false)?;
                let loan = Self {
                    target,
                    _hook: hook,
                    _one: one,
                };
                // Input from before the hooks were in place wasn't held: a button pressed then
                // is still down, a key may be. Check again now that they are (on failure the
                // loan's Drop replays anything held meanwhile; the cursor hasn't moved).
                if !mouse_still(target) {
                    return Err(super::USER_BUSY_ERR.into());
                }
                let mut held = lock(&HELD);
                // SAFETY: plain call; on failure the loan's Drop puts things back.
                unsafe { SetCursorPos(target.x, target.y) }
                    .map_err(|e| format!("Couldn't move the mouse for a background click: {e}"))?;
                held.at = target;
                Ok(loan)
            }

            /// The user touched mouse or keyboard, or something else moved the cursor, since
            /// the loan began.
            fn user_moved(&self) -> bool {
                let mut now = POINT::default();
                // SAFETY: valid out-pointer.
                let moved = unsafe { GetCursorPos(&mut now) }.is_err()
                    || (now.x, now.y) != (self.target.x, self.target.y);
                moved || lock(&HELD).touched
            }
        }

        impl Drop for CursorLoan<'_> {
            fn drop(&mut self) {
                // Replay while still holding, so whatever the user does meanwhile is held too
                // and replayed next, in order. Once nothing is left, put the cursor where their
                // pointer is and stop holding, in one step so no move slips in between.
                let until = Instant::now() + REPLAY_FOR;
                loop {
                    let (events, done, user) = {
                        let mut held = lock(&HELD);
                        let done = held.events.is_empty() || Instant::now() >= until;
                        let user = held.user;
                        if done {
                            // SAFETY: plain call.
                            unsafe {
                                let _ = SetCursorPos(user.x, user.y);
                            }
                            held.at = user;
                            held.active = false;
                        }
                        (std::mem::take(&mut held.events), done, user)
                    };
                    for &ev in &events {
                        replay(ev);
                    }
                    if done {
                        if !events.is_empty() {
                            // Leftovers replayed after the hold (the user never paused): end
                            // where their pointer was.
                            // SAFETY: plain call.
                            unsafe {
                                let _ = SetCursorPos(user.x, user.y);
                            }
                        }
                        break;
                    }
                }
            }
        }

        /// The hooks' common part. `ours` (input a loan replays) is counted and passed on;
        /// while a loan is active anything else is noted by `record` and swallowed (true).
        fn swallow(ours: bool, record: impl FnOnce(&mut Held)) -> bool {
            let mut held = lock(&HELD);
            if ours {
                held.ours_seen += 1;
                return false;
            }
            if !held.active {
                return false;
            }
            held.touched = true;
            record(&mut held);
            true
        }

        /// Where a move the mouse hook swallowed puts the user's pointer. A relative device
        /// (a mouse) reports the cursor's position plus its motion, so with the cursor held at
        /// `held.at` the motion is `pt - at`. An absolute one (remote desktop, pen and touch,
        /// tablets, virtual machines, Deskflow) reports where its pointer is. Remote sessions
        /// and pen or touch say so; otherwise the nearer reading wins: an absolute device moves
        /// on from where the user's pointer is, a relative one from where the cursor is held,
        /// and where both are near each other the two readings differ by less than the move.
        fn user_move(held: &Held, pt: POINT, absolute: bool) -> POINT {
            let dist =
                |a: POINT, b: POINT| i64::from(a.x - b.x).pow(2) + i64::from(a.y - b.y).pow(2);
            let p = if absolute || dist(pt, held.user) < dist(pt, held.at) {
                pt
            } else {
                POINT {
                    x: held.user.x + (pt.x - held.at.x),
                    y: held.user.y + (pt.y - held.at.y),
                }
            };
            let s = held.screen;
            POINT {
                x: p.x.min(s.right - 1).max(s.left),
                y: p.y.min(s.bottom - 1).max(s.top),
            }
        }

        /// The low-level mouse hook. Only does anything while a [`CursorLoan`] is active; then
        /// it swallows every mouse event (the user's, or another tool's like Deskflow) and
        /// records it for [`replay`].
        unsafe extern "system" fn hold_user_mouse(code: i32, wp: WPARAM, lp: LPARAM) -> LRESULT {
            if code == HC_ACTION as i32 {
                // SAFETY: for HC_ACTION a WH_MOUSE_LL hook's lParam is an MSLLHOOKSTRUCT.
                let info = unsafe { &*(lp.0 as *const MSLLHOOKSTRUCT) };
                let msg = wp.0 as u32;
                let ours = info.dwExtraInfo == OURS;
                let swallowed = swallow(ours, |held| {
                    if msg == WM_MOUSEMOVE {
                        let absolute =
                            held.remote || info.dwExtraInfo & 0xFFFF_FF00 == PEN_OR_TOUCH;
                        held.user = user_move(held, info.pt, absolute);
                        match held.events.last_mut() {
                            Some(HeldInput::Move(p)) => *p = held.user,
                            _ => held.events.push(HeldInput::Move(held.user)),
                        }
                    } else {
                        held.events.push(HeldInput::Mouse {
                            msg,
                            data: info.mouseData,
                            at: held.user,
                        });
                    }
                });
                if swallowed {
                    return LRESULT(1);
                }
            }
            // SAFETY: passes the event on unchanged.
            unsafe { CallNextHookEx(None, code, wp, lp) }
        }

        /// The low-level keyboard hook: like [`hold_user_mouse`], for keys.
        unsafe extern "system" fn hold_user_keys(code: i32, wp: WPARAM, lp: LPARAM) -> LRESULT {
            if code == HC_ACTION as i32 {
                // SAFETY: for HC_ACTION a WH_KEYBOARD_LL hook's lParam is a KBDLLHOOKSTRUCT.
                let info = unsafe { &*(lp.0 as *const KBDLLHOOKSTRUCT) };
                let swallowed = swallow(info.dwExtraInfo == OURS, |held| {
                    held.events.push(HeldInput::Key {
                        vk: info.vkCode,
                        scan: info.scanCode,
                        flags: info.flags.0,
                    })
                });
                if swallowed {
                    return LRESULT(1);
                }
            }
            // SAFETY: passes the event on unchanged.
            unsafe { CallNextHookEx(None, code, wp, lp) }
        }

        /// Move the real cursor to `p`, and note it so the hook reads relative moves from there.
        fn put_cursor(p: POINT) {
            let mut held = lock(&HELD);
            // SAFETY: plain call.
            unsafe {
                let _ = SetCursorPos(p.x, p.y);
            }
            held.at = p;
        }

        /// Replay one held event as the user made it: a mouse event with the cursor where their
        /// pointer was then, marked [`OURS`] so the hooks let it pass. Waits (briefly) until
        /// the hooks have passed it, so the next cursor move can't overtake it.
        fn replay(ev: HeldInput) {
            let input = match ev {
                HeldInput::Move(p) => {
                    put_cursor(p);
                    return;
                }
                HeldInput::Mouse { msg, data, at } => {
                    put_cursor(at);
                    let high = (data >> 16) as u16;
                    let (flags, data) = match msg {
                        WM_LBUTTONDOWN => (MOUSEEVENTF_LEFTDOWN, 0),
                        WM_LBUTTONUP => (MOUSEEVENTF_LEFTUP, 0),
                        WM_RBUTTONDOWN => (MOUSEEVENTF_RIGHTDOWN, 0),
                        WM_RBUTTONUP => (MOUSEEVENTF_RIGHTUP, 0),
                        WM_MBUTTONDOWN => (MOUSEEVENTF_MIDDLEDOWN, 0),
                        WM_MBUTTONUP => (MOUSEEVENTF_MIDDLEUP, 0),
                        WM_XBUTTONDOWN => (MOUSEEVENTF_XDOWN, i32::from(high)),
                        WM_XBUTTONUP => (MOUSEEVENTF_XUP, i32::from(high)),
                        WM_MOUSEWHEEL => (MOUSEEVENTF_WHEEL, i32::from(high as i16)),
                        WM_MOUSEHWHEEL => (MOUSEEVENTF_HWHEEL, i32::from(high as i16)),
                        _ => return,
                    };
                    INPUT {
                        r#type: INPUT_MOUSE,
                        Anonymous: INPUT_0 {
                            mi: MOUSEINPUT {
                                mouseData: data as u32,
                                dwFlags: flags,
                                dwExtraInfo: OURS,
                                ..Default::default()
                            },
                        },
                    }
                }
                HeldInput::Key { vk, scan, flags } => {
                    let mut f = KEYBD_EVENT_FLAGS(0);
                    if flags & LLKHF_EXTENDED.0 != 0 {
                        f |= KEYEVENTF_EXTENDEDKEY;
                    }
                    if flags & LLKHF_UP.0 != 0 {
                        f |= KEYEVENTF_KEYUP;
                    }
                    // A character typed by an input method or another tool (VK_PACKET).
                    let packet = vk == u32::from(VK_PACKET.0);
                    if packet {
                        f |= KEYEVENTF_UNICODE;
                    }
                    INPUT {
                        r#type: INPUT_KEYBOARD,
                        Anonymous: INPUT_0 {
                            ki: KEYBDINPUT {
                                wVk: VIRTUAL_KEY(if packet { 0 } else { vk as u16 }),
                                wScan: scan as u16,
                                dwFlags: f,
                                dwExtraInfo: OURS,
                                ..Default::default()
                            },
                        },
                    }
                }
            };
            let seen = lock(&HELD).ours_seen;
            // SAFETY: one fully initialised INPUT with its correct size.
            let sent = unsafe { SendInput(&[input], size_of::<INPUT>() as i32) };
            let until = Instant::now() + Duration::from_millis(50);
            while sent == 1 && lock(&HELD).ours_seen == seen && Instant::now() < until {
                std::thread::sleep(Duration::from_millis(1));
            }
        }

        /// Ask the hook thread to put the hooks in (`WM_HOOKS_IN`) or take them out.
        const WM_HOOKS_IN: u32 = WM_APP + 1;
        const WM_HOOKS_OUT: u32 = WM_APP + 2;

        /// The number of the last request the hook thread handled (see [`HOOKS_ASKED`]), and
        /// whether both hooks are in now.
        static HOOKS_DONE: (Mutex<(u64, bool)>, Condvar) = (Mutex::new((0, false)), Condvar::new());
        /// Numbers each request to the hook thread, so a late answer to an earlier one (that
        /// timed out) is never taken for the answer to a later one.
        static HOOKS_ASKED: AtomicU64 = AtomicU64::new(0);

        /// The thread that owns the [`hold_user_mouse`] and [`hold_user_keys`] hooks and pumps
        /// messages for them (a low-level hook runs on the installing thread, which must not
        /// block): started once and kept, its id here. Not a thread per click: some graphics
        /// drivers keep memory for every thread the app ever starts (see `vision::pool`).
        static HOOK_THREAD: Mutex<Option<u32>> = Mutex::new(None);

        fn hook_thread() -> Result<u32, String> {
            let mut id = lock(&HOOK_THREAD);
            if let Some(id) = *id {
                return Ok(id);
            }
            let (tx, rx) = mpsc::channel();
            std::thread::Builder::new()
                .name("coinkeeper-hooks".into())
                // SAFETY: plain message-loop calls; a hook is only removed by the thread that
                // put it in.
                .spawn(move || unsafe {
                    let mut msg = MSG::default();
                    // Make sure the thread has a message queue before anyone posts to it.
                    let _ = PeekMessageW(&mut msg, None, 0, 0, PM_NOREMOVE);
                    if tx.send(GetCurrentThreadId()).is_err() {
                        // Started too late: nobody knows this thread, so nobody would end it.
                        return;
                    }
                    let module = GetModuleHandleW(None).ok().map(HINSTANCE::from);
                    // The stand-in cursor's windows are placed in physical pixels, like the
                    // cursor.
                    let _ =
                        SetThreadDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
                    let mut hooks = Vec::new();
                    while GetMessageW(&mut msg, None, 0, 0).0 > 0 {
                        if !msg.hwnd.is_invalid() {
                            // For the stand-in cursor's windows.
                            windows::Win32::UI::WindowsAndMessaging::DispatchMessageW(&msg);
                            continue;
                        }
                        match msg.message {
                            WM_VEIL_ON => veil_on(),
                            WM_VEIL_OFF => veil_off(),
                            WM_HOOKS_IN if hooks.is_empty() => {
                                let mouse = SetWindowsHookExW(
                                    WH_MOUSE_LL,
                                    Some(hold_user_mouse),
                                    module,
                                    0,
                                );
                                let keys = SetWindowsHookExW(
                                    WH_KEYBOARD_LL,
                                    Some(hold_user_keys),
                                    module,
                                    0,
                                );
                                hooks = [mouse, keys].into_iter().flatten().collect();
                            }
                            WM_HOOKS_IN => {}
                            WM_HOOKS_OUT => {
                                for hook in hooks.drain(..) {
                                    let _ = UnhookWindowsHookEx(hook);
                                }
                            }
                            _ => continue,
                        }
                        let (m, cv) = &HOOKS_DONE;
                        let mut done = lock(m);
                        *done = (msg.wParam.0 as u64, hooks.len() == 2);
                        cv.notify_all();
                    }
                })
                .map_err(|e| format!("Couldn't start watching the mouse and keyboard: {e}"))?;
            let started = rx
                .recv_timeout(Duration::from_secs(2))
                .map_err(|_| "Couldn't start watching the mouse and keyboard.".to_string())?;
            *id = Some(started);
            Ok(started)
        }

        /// Send `msg` to the hook thread and wait (up to 2 s) until it's handled. True if both
        /// hooks are in afterwards.
        fn ask_hooks(msg: u32) -> Result<bool, String> {
            await_hooks(post_hooks(msg)?)
        }

        /// Send `msg` to the hook thread without waiting: the request's number, for
        /// [`await_hooks`].
        fn post_hooks(msg: u32) -> Result<u64, String> {
            let id = hook_thread()?;
            // Numbered and posted in one step (one asker at a time): the thread handles requests
            // in the order posted, and `await_hooks` takes any later number for an answer too.
            let one = lock(&HOOKS_DONE.0);
            let want = HOOKS_ASKED.fetch_add(1, Ordering::SeqCst) + 1;
            // SAFETY: posting to our own thread, which has a message queue.
            if let Err(e) = unsafe { PostThreadMessageW(id, msg, WPARAM(want as usize), LPARAM(0)) }
            {
                // The thread is gone: start a new one next time.
                drop(one);
                let mut known = lock(&HOOK_THREAD);
                if *known == Some(id) {
                    *known = None;
                }
                return Err(format!("Couldn't reach the input watcher: {e}"));
            }
            Ok(want)
        }

        /// Wait (up to 2 s) until request `want` (see [`post_hooks`]) is handled. True if both
        /// hooks are in afterwards.
        fn await_hooks(want: u64) -> Result<bool, String> {
            let (m, cv) = &HOOKS_DONE;
            let done = lock(m);
            let (done, _) = cv
                .wait_timeout_while(done, Duration::from_secs(2), |d| d.0 < want)
                .unwrap_or_else(|e| e.into_inner());
            if done.0 < want {
                return Err("The input watcher didn't answer in time.".into());
            }
            Ok(done.1)
        }

        /// The hooks, in for one click (a [`CursorLoan`]); taken out again when dropped.
        struct HookThread;

        impl HookThread {
            fn start() -> Result<Self, String> {
                match ask_hooks(WM_HOOKS_IN) {
                    Ok(true) => Ok(Self),
                    _ => {
                        // Whatever got in (now or once the thread gets to it) comes out again.
                        let _ = ask_hooks(WM_HOOKS_OUT);
                        Err(
                            "Couldn't watch the mouse and keyboard during a background click."
                                .into(),
                        )
                    }
                }
            }
        }

        impl Drop for HookThread {
            fn drop(&mut self) {
                let _ = ask_hooks(WM_HOOKS_OUT);
            }
        }

        /// How long putting the stand-in up waits for the real cursor to go blank over it. Past
        /// it the click goes ahead in sight, so it's generous: as long as v0.5.1 waited. Free
        /// as a rule (live, 0.5.2 dev: not one of 4,996 clicks took even 30 ms).
        const VEIL_WAIT: Duration = Duration::from_millis(60);

        /// Ask the hook thread to put up the stand-in cursor (`WM_VEIL_ON`) or take it down.
        const WM_VEIL_ON: u32 = WM_APP + 3;
        const WM_VEIL_OFF: u32 = WM_APP + 4;

        /// Keeps a background click out of sight: the user never sees the cursor jump to the
        /// game and back. Their cursor is drawn by a small see-through window of ours where it
        /// rests (the stand-in), which also blanks the real cursor while it's over it; a second
        /// one at the target keeps the lent cursor blank there. Nothing global changes: once
        /// these windows are down (or the app is gone) the cursor is drawn as ever. Best effort:
        /// a click goes ahead without it.
        struct Veil;

        impl Veil {
            /// Have the stand-in put up where the cursor is now, and the blank spot at
            /// `target`, without waiting for it (see [`PendingVeil::finish`]).
            fn start(target: POINT) -> Option<PendingVeil> {
                lock(&VEIL).target = target;
                post_hooks(WM_VEIL_ON)
                    .ok()
                    .map(|asked| PendingVeil { asked, done: false })
            }
        }

        /// A stand-in asked for (see [`Veil::start`]); taken down again if dropped unfinished.
        struct PendingVeil {
            asked: u64,
            done: bool,
        }

        impl PendingVeil {
            /// Wait until the stand-in is on screen and the real cursor is blank.
            fn finish(mut self) -> Option<Veil> {
                let up = await_hooks(self.asked).is_ok() && lock(&VEIL).blank_seen;
                self.done = up;
                // (Not `then_some`: a `Veil` made and dropped here would ask for it down twice.)
                up.then(|| Veil)
            }
        }

        impl Drop for PendingVeil {
            fn drop(&mut self) {
                if !self.done {
                    let _ = ask_hooks(WM_VEIL_OFF);
                }
            }
        }

        impl Drop for Veil {
            fn drop(&mut self) {
                let _ = ask_hooks(WM_VEIL_OFF);
            }
        }

        /// What the stand-in windows show and do, shared with their window procedure (on the
        /// hook thread).
        struct VeilState {
            /// Where the lent cursor goes.
            target: POINT,
            /// Blank the cursor over our windows (else show the user's own there).
            blank: bool,
            /// The cursor over our windows has been blanked since the veil went up.
            blank_seen: bool,
            /// The user's cursor (an `HCURSOR`), shown again over the stand-in before it goes.
            user: isize,
            /// The stand-in (where the user's cursor is drawn) and the blank spot at the target.
            stand_in: isize,
            spot: isize,
            /// Where the stand-in is on screen.
            stand_in_at: RECT,
        }

        static VEIL: Mutex<VeilState> = Mutex::new(VeilState {
            target: POINT { x: 0, y: 0 },
            blank: false,
            blank_seen: false,
            user: 0,
            stand_in: 0,
            spot: 0,
            stand_in_at: RECT {
                left: 0,
                top: 0,
                right: 0,
                bottom: 0,
            },
        });

        /// The window procedure of the stand-in and the blank spot: set the cursor shape
        /// while it's over them, and never take focus.
        unsafe extern "system" fn veil_proc(
            hwnd: HWND,
            msg: u32,
            wp: WPARAM,
            lp: LPARAM,
        ) -> LRESULT {
            use windows::Win32::UI::WindowsAndMessaging::{
                DefWindowProcW, HCURSOR, MA_NOACTIVATE, SetCursor, WM_MOUSEACTIVATE, WM_SETCURSOR,
            };
            match msg {
                WM_SETCURSOR => {
                    let mut veil = lock(&VEIL);
                    let shape = if veil.blank {
                        veil.blank_seen = true;
                        None
                    } else {
                        Some(HCURSOR(veil.user as *mut _))
                    };
                    // SAFETY: plain call; the user's cursor is a shared system object.
                    unsafe { SetCursor(shape.filter(|c| !c.is_invalid())) };
                    LRESULT(1)
                }
                WM_MOUSEACTIVATE => LRESULT(MA_NOACTIVATE as isize),
                // SAFETY: the default handling for everything else.
                _ => unsafe { DefWindowProcW(hwnd, msg, wp, lp) },
            }
        }

        /// On the hook thread: the stand-in and the blank spot, made on first use and kept
        /// (hidden) for the next click.
        fn veil_windows() -> Option<(HWND, HWND)> {
            use windows::Win32::UI::WindowsAndMessaging::{
                CreateWindowExW, RegisterClassW, WNDCLASSW, WS_EX_LAYERED, WS_EX_NOACTIVATE,
                WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_POPUP,
            };
            use windows::core::w;
            let mut veil = lock(&VEIL);
            if veil.stand_in == 0 {
                // SAFETY: plain calls with a static class name and window procedure.
                unsafe {
                    let module = GetModuleHandleW(None).ok().map(HINSTANCE::from);
                    let class = WNDCLASSW {
                        lpfnWndProc: Some(veil_proc),
                        hInstance: module.unwrap_or_default(),
                        lpszClassName: w!("coinKeeperCursor"),
                        ..Default::default()
                    };
                    RegisterClassW(&class);
                    let make = || {
                        CreateWindowExW(
                            WS_EX_LAYERED | WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE,
                            w!("coinKeeperCursor"),
                            w!(""),
                            WS_POPUP,
                            0,
                            0,
                            1,
                            1,
                            None,
                            None,
                            module,
                            None,
                        )
                        .ok()
                    };
                    let (Some(a), Some(b)) = (make(), make()) else {
                        return None;
                    };
                    veil.stand_in = a.0 as isize;
                    veil.spot = b.0 as isize;
                }
            }
            Some((HWND(veil.stand_in as *mut _), HWND(veil.spot as *mut _)))
        }

        /// The user's cursor as premultiplied BGRA pixels (`w` × `h`) and its hotspot. Drawn
        /// once on black and once on white: the difference gives each pixel's coverage, which
        /// handles colour, monochrome and inverting cursors alike.
        fn cursor_pixels(
            cursor: windows::Win32::UI::WindowsAndMessaging::HCURSOR,
        ) -> Option<(Vec<u32>, i32, i32, POINT)> {
            use windows::Win32::Graphics::Gdi::{
                BI_RGB, BITMAP, BITMAPINFO, BITMAPINFOHEADER, CreateCompatibleDC, CreateDIBSection,
                DIB_RGB_COLORS, DeleteDC, DeleteObject, GetObjectW, SelectObject,
            };
            use windows::Win32::UI::WindowsAndMessaging::{
                DI_NORMAL, DrawIconEx, GetIconInfo, HICON, ICONINFO,
            };
            let icon = HICON(cursor.0);
            let mut info = ICONINFO::default();
            // SAFETY: valid icon handle and out-struct; the bitmaps it returns are ours to
            // delete.
            unsafe { GetIconInfo(icon, &mut info) }.ok()?;
            let mut bm = BITMAP::default();
            let has_color = !info.hbmColor.is_invalid();
            let sized = if has_color {
                info.hbmColor
            } else {
                info.hbmMask
            };
            // SAFETY: a bitmap handle and a correctly sized out-struct.
            let got = unsafe {
                GetObjectW(
                    sized.into(),
                    size_of::<BITMAP>() as i32,
                    Some((&mut bm as *mut BITMAP).cast()),
                )
            };
            // SAFETY: deleting the copies GetIconInfo made.
            unsafe {
                let _ = DeleteObject(info.hbmMask.into());
                if has_color {
                    let _ = DeleteObject(info.hbmColor.into());
                }
            }
            let (w, h) = (
                bm.bmWidth,
                if has_color {
                    bm.bmHeight
                } else {
                    bm.bmHeight / 2
                },
            );
            if got == 0 || !(1..=256).contains(&w) || !(1..=256).contains(&h) {
                return None;
            }
            let draw_on = |background: u32| -> Option<Vec<u32>> {
                let bmi = BITMAPINFO {
                    bmiHeader: BITMAPINFOHEADER {
                        biSize: size_of::<BITMAPINFOHEADER>() as u32,
                        biWidth: w,
                        biHeight: -h,
                        biPlanes: 1,
                        biBitCount: 32,
                        biCompression: BI_RGB.0,
                        ..Default::default()
                    },
                    ..Default::default()
                };
                let mut bits = std::ptr::null_mut();
                // SAFETY: a memory DC and a top-down 32-bit DIB of `w` × `h` pixels, freed
                // before returning; `bits` points at its pixels while it lives.
                unsafe {
                    let dc = CreateCompatibleDC(None);
                    let dib = CreateDIBSection(Some(dc), &bmi, DIB_RGB_COLORS, &mut bits, None, 0)
                        .ok()
                        .filter(|_| !bits.is_null());
                    let pixels = dib.and_then(|dib| {
                        let old = SelectObject(dc, dib.into());
                        let px =
                            std::slice::from_raw_parts_mut(bits.cast::<u32>(), (w * h) as usize);
                        px.fill(background);
                        let drawn = DrawIconEx(dc, 0, 0, icon, w, h, 0, None, DI_NORMAL).is_ok();
                        let out = drawn.then(|| px.to_vec());
                        SelectObject(dc, old);
                        let _ = DeleteObject(dib.into());
                        out
                    });
                    let _ = DeleteDC(dc);
                    pixels
                }
            };
            let (black, white) = (draw_on(0)?, draw_on(0x00FF_FFFF)?);
            let pixels = black
                .iter()
                .zip(&white)
                .map(|(&b, &wh)| {
                    let channel = |p: u32, s: u32| (p >> s) & 0xFF;
                    // Coverage: how much of the white background still shows through.
                    let through = (0..3)
                        .map(|i| channel(wh, i * 8).saturating_sub(channel(b, i * 8)))
                        .max()
                        .unwrap_or(0);
                    let alpha = 255 - through.min(255);
                    // On black, a pixel shows its colour times its coverage: premultiplied.
                    let rgb = |s: u32| channel(b, s).min(alpha);
                    // Every pixel at least faintly there, so the whole window is hit-tested
                    // (and the cursor over it blanked).
                    let alpha = alpha.max(1);
                    alpha << 24 | rgb(16) << 16 | rgb(8) << 8 | rgb(0)
                })
                .collect();
            Some((
                pixels,
                w,
                h,
                POINT {
                    x: info.xHotspot as i32,
                    y: info.yHotspot as i32,
                },
            ))
        }

        /// Show `hwnd` (a layered window) on top of everything, without activating it, as
        /// `pixels` (premultiplied BGRA, `w` × `h`) with its top left corner at `at`.
        fn show_layered(hwnd: HWND, pixels: &[u32], w: i32, h: i32, at: POINT) -> bool {
            use windows::Win32::Foundation::{COLORREF, SIZE};
            use windows::Win32::Graphics::Gdi::{
                AC_SRC_ALPHA, AC_SRC_OVER, BI_RGB, BITMAPINFO, BITMAPINFOHEADER, BLENDFUNCTION,
                CreateCompatibleDC, CreateDIBSection, DIB_RGB_COLORS, DeleteDC, DeleteObject,
                GetDC, ReleaseDC, SelectObject,
            };
            use windows::Win32::UI::WindowsAndMessaging::{
                HWND_TOPMOST, SWP_SHOWWINDOW, ULW_ALPHA, UpdateLayeredWindow,
            };
            let bmi = BITMAPINFO {
                bmiHeader: BITMAPINFOHEADER {
                    biSize: size_of::<BITMAPINFOHEADER>() as u32,
                    biWidth: w,
                    biHeight: -h,
                    biPlanes: 1,
                    biBitCount: 32,
                    biCompression: BI_RGB.0,
                    ..Default::default()
                },
                ..Default::default()
            };
            let mut bits = std::ptr::null_mut();
            // SAFETY: GDI objects made here are freed here; `bits` points at the DIB's
            // `w` × `h` pixels while it lives.
            unsafe {
                let screen = GetDC(None);
                let dc = CreateCompatibleDC(Some(screen));
                let mut shown = false;
                if let Ok(dib) =
                    CreateDIBSection(Some(dc), &bmi, DIB_RGB_COLORS, &mut bits, None, 0)
                    && !bits.is_null()
                {
                    std::slice::from_raw_parts_mut(bits.cast::<u32>(), pixels.len())
                        .copy_from_slice(pixels);
                    let old = SelectObject(dc, dib.into());
                    let blend = BLENDFUNCTION {
                        BlendOp: AC_SRC_OVER as u8,
                        BlendFlags: 0,
                        SourceConstantAlpha: 255,
                        AlphaFormat: AC_SRC_ALPHA as u8,
                    };
                    shown = UpdateLayeredWindow(
                        hwnd,
                        Some(screen),
                        Some(&at),
                        Some(&SIZE { cx: w, cy: h }),
                        Some(dc),
                        Some(&POINT::default()),
                        COLORREF(0),
                        Some(&blend),
                        ULW_ALPHA,
                    )
                    .is_ok()
                        && SetWindowPos(
                            hwnd,
                            Some(HWND_TOPMOST),
                            0,
                            0,
                            0,
                            0,
                            SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE | SWP_SHOWWINDOW,
                        )
                        .is_ok();
                    SelectObject(dc, old);
                    let _ = DeleteObject(dib.into());
                }
                let _ = DeleteDC(dc);
                ReleaseDC(None, screen);
                shown
            }
        }

        /// On the hook thread: put the veil up (see [`Veil`]). Shows the stand-in, waits until
        /// it's on screen, then has the real cursor blanked over it and waits (briefly) for
        /// that.
        fn veil_on() {
            use windows::Win32::Graphics::Dwm::DwmFlush;
            use windows::Win32::UI::WindowsAndMessaging::{
                CURSOR_SHOWING, CURSORINFO, DispatchMessageW, GetCursorInfo, PM_REMOVE,
            };
            let Some((stand_in, spot)) = veil_windows() else {
                return;
            };
            let mut info = CURSORINFO {
                cbSize: size_of::<CURSORINFO>() as u32,
                ..Default::default()
            };
            // SAFETY: correctly sized out-struct.
            if unsafe { GetCursorInfo(&mut info) }.is_err() {
                return;
            }
            let home = info.ptScreenPos;
            let showing = info.flags.0 & CURSOR_SHOWING.0 != 0;
            // An invisible cursor (hidden by the app under it) gets a blank stand-in.
            let (pixels, w, h, hot) = showing
                .then(|| cursor_pixels(info.hCursor))
                .flatten()
                .unwrap_or_else(|| (vec![1 << 24; 32 * 32], 32, 32, POINT { x: 16, y: 16 }));
            let at = POINT {
                x: home.x - hot.x,
                y: home.y - hot.y,
            };
            let target = {
                let mut veil = lock(&VEIL);
                veil.blank = true;
                veil.blank_seen = false;
                veil.user = if showing { info.hCursor.0 as isize } else { 0 };
                veil.stand_in_at = RECT {
                    left: at.x,
                    top: at.y,
                    right: at.x + w,
                    bottom: at.y + h,
                };
                veil.target
            };
            const SPOT: i32 = 16;
            let spot_at = POINT {
                x: target.x - SPOT / 2,
                y: target.y - SPOT / 2,
            };
            if !show_layered(stand_in, &pixels, w, h, at)
                || !show_layered(
                    spot,
                    &[1 << 24; (SPOT * SPOT) as usize],
                    SPOT,
                    SPOT,
                    spot_at,
                )
            {
                return;
            }
            // SAFETY: plain calls; messages for our own windows only (requests to the hook
            // thread itself stay queued).
            unsafe {
                // The stand-in on screen before the real cursor goes blank: no blink.
                let _ = DwmFlush();
                // Have the system look again at what's under the cursor: our stand-in, which
                // blanks it (see `veil_proc`).
                let _ = SetCursorPos(home.x, home.y);
                // (The answer comes within a few ms; none comes at all while a window of the
                // system's own, above every app's, is under the cursor: live, v0.5.1, a picker
                // dimming the screen. Then the click goes ahead without the stand-in.)
                let until = Instant::now() + VEIL_WAIT;
                let mut msg = MSG::default();
                while !lock(&VEIL).blank_seen && Instant::now() < until {
                    for hwnd in [stand_in, spot] {
                        while PeekMessageW(&mut msg, Some(hwnd), 0, 0, PM_REMOVE).as_bool() {
                            DispatchMessageW(&msg);
                        }
                    }
                    std::thread::sleep(Duration::from_millis(1));
                }
            }
        }

        /// On the hook thread: take the veil down. A cursor back on the stand-in gets the
        /// user's shape first, so it shows before the stand-in goes.
        fn veil_off() {
            use windows::Win32::UI::WindowsAndMessaging::{HCURSOR, SW_HIDE, SetCursor};
            let (stand_in, spot, user, at) = {
                let mut veil = lock(&VEIL);
                veil.blank = false;
                if veil.stand_in == 0 {
                    return;
                }
                (veil.stand_in, veil.spot, veil.user, veil.stand_in_at)
            };
            let mut now = POINT::default();
            // SAFETY: plain calls on our own windows.
            unsafe {
                let on_stand_in = GetCursorPos(&mut now).is_ok()
                    && (at.left..at.right).contains(&now.x)
                    && (at.top..at.bottom).contains(&now.y);
                if on_stand_in && user != 0 {
                    SetCursor(Some(HCURSOR(user as *mut _)));
                }
                let _ = ShowWindow(HWND(spot as *mut _), SW_HIDE);
                let _ = ShowWindow(HWND(stand_in as *mut _), SW_HIDE);
            }
        }

        /// Idle mode: restore and focus the game, and give it a moment to come forward.
        fn bring_to_front(hwnd: HWND) {
            // SAFETY: valid window handle.
            unsafe {
                if IsIconic(hwnd).as_bool() {
                    let _ = ShowWindow(hwnd, SW_RESTORE);
                }
                if GetForegroundWindow() == hwnd {
                    return;
                }
            }
            activate(hwnd);
            std::thread::sleep(Duration::from_millis(150));
        }

        /// Raise and focus `hwnd`. Windows only lets the foreground thread change focus, so
        /// briefly share its input state.
        fn activate(hwnd: HWND) {
            // SAFETY: valid handles; thread input is detached again before returning.
            unsafe {
                let fg = GetForegroundWindow();
                if fg == hwnd {
                    return;
                }
                let me = GetCurrentThreadId();
                let fg_thread = GetWindowThreadProcessId(fg, None);
                let attached = fg_thread != 0
                    && fg_thread != me
                    && AttachThreadInput(me, fg_thread, true).as_bool();
                let _ = BringWindowToTop(hwnd);
                let _ = SetForegroundWindow(hwnd);
                if attached {
                    let _ = AttachThreadInput(me, fg_thread, false);
                }
            }
        }

        unsafe fn send_mouse(flags: u32) {
            let input = INPUT {
                r#type: INPUT_MOUSE,
                Anonymous: INPUT_0 {
                    mi: MOUSEINPUT {
                        dwFlags: windows::Win32::UI::Input::KeyboardAndMouse::MOUSE_EVENT_FLAGS(
                            flags,
                        ),
                        ..Default::default()
                    },
                },
            };
            // SAFETY: one fully initialised INPUT with its correct size.
            unsafe { SendInput(&[input], size_of::<INPUT>() as i32) };
        }

        fn last_input_tick() -> u32 {
            let mut info = LASTINPUTINFO {
                cbSize: size_of::<LASTINPUTINFO>() as u32,
                dwTime: 0,
            };
            // SAFETY: correctly sized out-struct.
            unsafe {
                let _ = GetLastInputInfo(&mut info);
            }
            info.dwTime
        }

        /// The game's main window: a visible, unowned top-level `UnityWndClass` window of
        /// ShopTitan.exe.
        pub fn find_game_window() -> Option<HWND> {
            unsafe extern "system" fn each(hwnd: HWND, found: LPARAM) -> BOOL {
                // SAFETY: `found` is the `&mut Vec<HWND>` passed to EnumWindows below.
                let found = unsafe { &mut *(found.0 as *mut Vec<HWND>) };
                if is_game_window(hwnd) {
                    found.push(hwnd);
                }
                true.into()
            }
            let mut found: Vec<HWND> = Vec::new();
            // SAFETY: the callback only runs during this call, while `found` is alive.
            unsafe {
                let _ = EnumWindows(Some(each), LPARAM(&mut found as *mut Vec<HWND> as isize));
            }
            found.into_iter().next()
        }

        fn is_game_window(hwnd: HWND) -> bool {
            // SAFETY: read-only queries on a window handle from EnumWindows.
            unsafe {
                if !IsWindowVisible(hwnd).as_bool()
                    || GetWindow(hwnd, GW_OWNER).is_ok_and(|o| !o.is_invalid())
                {
                    return false;
                }
                let mut class = [0u16; 64];
                let n = GetClassNameW(hwnd, &mut class) as usize;
                if String::from_utf16_lossy(&class[..n]) != "UnityWndClass" {
                    return false;
                }
                let mut pid = 0;
                GetWindowThreadProcessId(hwnd, Some(&mut pid));
                process_name(pid).is_some_and(|n| n.eq_ignore_ascii_case("ShopTitan.exe"))
            }
        }

        fn process_name(pid: u32) -> Option<String> {
            // SAFETY: handle is closed before returning; buffer length is passed in/out.
            unsafe {
                let h = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid).ok()?;
                let mut buf = [0u16; 1024];
                let mut len = buf.len() as u32;
                let ok = QueryFullProcessImageNameW(
                    h,
                    PROCESS_NAME_WIN32,
                    PWSTR(buf.as_mut_ptr()),
                    &mut len,
                );
                let _ = CloseHandle(h);
                ok.ok()?;
                let path = String::from_utf16_lossy(&buf[..len as usize]);
                path.rsplit(['\\', '/']).next().map(str::to_string)
            }
        }

        /// The newest frame Windows delivered that we haven't read yet.
        type Latest = Arc<(Mutex<Option<Direct3D11CaptureFrame>>, Condvar)>;

        /// A persistent Windows Graphics Capture session on the game window. A `FrameArrived`
        /// handler (on a system thread pool thread) keeps only the newest frame and hands the
        /// older one straight back to the pool, so the pool never fills up with stale frames
        /// and [`Capture::grab`] never has to wait for a fresh one.
        struct Capture {
            device: ID3D11Device,
            context: ID3D11DeviceContext,
            d3d: IDirect3DDevice,
            pool: Direct3D11CaptureFramePool,
            session: GraphicsCaptureSession,
            arrived_token: i64,
            latest: Latest,
            size: SizeInt32,
            staging: Option<(ID3D11Texture2D, u32, u32)>,
        }

        impl Drop for Capture {
            fn drop(&mut self) {
                let _ = self.pool.RemoveFrameArrived(self.arrived_token);
                let _ = self.session.Close();
                if let Some(f) = lock(&self.latest.0).take() {
                    let _ = f.Close();
                }
                let _ = self.pool.Close();
            }
        }

        /// Lock a mutex, carrying on if another thread panicked while holding it.
        fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
            m.lock().unwrap_or_else(|e| e.into_inner())
        }

        /// BGRA (what Windows captures) to RGBA with full alpha, four pixels per 128-bit word
        /// (fast even in unoptimised builds; optimised ones vectorise it further).
        fn bgra_to_rgba(src: &[u8], dst: &mut [u8]) {
            const G: u128 = 0x0000_ff00_0000_ff00_0000_ff00_0000_ff00;
            const LOW: u128 = 0x0000_00ff_0000_00ff_0000_00ff_0000_00ff;
            const ALPHA: u128 = 0xff00_0000_ff00_0000_ff00_0000_ff00_0000;
            let (dst4, dst_rest) = dst.as_chunks_mut::<16>();
            let (src4, src_rest) = src.as_chunks::<16>();
            for (d, s) in dst4.iter_mut().zip(src4) {
                let v = u128::from_le_bytes(*s);
                *d = ((v & G) | ((v >> 16) & LOW) | ((v & LOW) << 16) | ALPHA).to_le_bytes();
            }
            let (dst1, _) = dst_rest.as_chunks_mut::<4>();
            for (d, s) in dst1.iter_mut().zip(src_rest.as_chunks::<4>().0) {
                *d = [s[2], s[1], s[0], 255];
            }
        }

        impl Capture {
            fn new(hwnd: HWND) -> windows::core::Result<Self> {
                let mut device = None;
                let mut context = None;
                // SAFETY: standard D3D11 device creation with valid out-pointers.
                unsafe {
                    D3D11CreateDevice(
                        None,
                        D3D_DRIVER_TYPE_HARDWARE,
                        HMODULE::default(),
                        D3D11_CREATE_DEVICE_BGRA_SUPPORT,
                        None,
                        D3D11_SDK_VERSION,
                        Some(&mut device),
                        None,
                        Some(&mut context),
                    )?;
                }
                let device: ID3D11Device = device.expect("D3D11CreateDevice returned a device");
                let context = context.expect("D3D11CreateDevice returned a context");
                let dxgi: IDXGIDevice = device.cast()?;
                // SAFETY: valid DXGI device.
                let d3d: IDirect3DDevice =
                    unsafe { CreateDirect3D11DeviceFromDXGIDevice(&dxgi)? }.cast()?;
                let interop = factory::<GraphicsCaptureItem, IGraphicsCaptureItemInterop>()?;
                // SAFETY: valid top-level window handle.
                let item: GraphicsCaptureItem = unsafe { interop.CreateForWindow(hwnd)? };
                let size = item.Size()?;
                let pool = Direct3D11CaptureFramePool::CreateFreeThreaded(
                    &d3d,
                    DirectXPixelFormat::B8G8R8A8UIntNormalized,
                    2,
                    size,
                )?;
                let latest: Latest = Arc::default();
                let slot = latest.clone();
                let arrived_token = pool.FrameArrived(&TypedEventHandler::new(
                    move |pool: windows::core::Ref<Direct3D11CaptureFramePool>, _| {
                        if let Some(pool) = pool.as_ref() {
                            while let Ok(f) = pool.TryGetNextFrame() {
                                if let Some(old) = lock(&slot.0).replace(f) {
                                    let _ = old.Close();
                                }
                                slot.1.notify_all();
                            }
                        }
                        Ok(())
                    },
                ))?;
                let session = pool.CreateCaptureSession(&item)?;
                // Optional niceties (newer Windows builds): no cursor, no yellow border.
                let _ = session.SetIsCursorCaptureEnabled(false);
                let _ = session.SetIsBorderRequired(false);
                session.StartCapture()?;
                Ok(Self {
                    device,
                    context,
                    d3d,
                    pool,
                    session,
                    arrived_token,
                    latest,
                    size,
                    staging: None,
                })
            }

            /// Newest frame, or `None` if the window hasn't changed since the last one. Waits up
            /// to `wait` for one if none is ready.
            fn grab(&mut self, crop: RECT, wait: Duration) -> windows::core::Result<Option<Frame>> {
                let frame = {
                    let (slot, arrived) = &*self.latest;
                    let mut slot = lock(slot);
                    if slot.is_none() && !wait.is_zero() {
                        slot = arrived
                            .wait_timeout_while(slot, wait, |f| f.is_none())
                            .unwrap_or_else(|e| e.into_inner())
                            .0;
                    }
                    slot.take()
                };
                let Some(frame) = frame else {
                    return Ok(None);
                };
                let result = self.read(&frame, crop);
                let content = frame.ContentSize()?;
                let _ = frame.Close();
                if content != self.size {
                    // The window was resized: resize the pool so later frames fit.
                    self.size = content;
                    self.pool.Recreate(
                        &self.d3d,
                        DirectXPixelFormat::B8G8R8A8UIntNormalized,
                        2,
                        content,
                    )?;
                }
                result.map(Some)
            }

            fn read(
                &mut self,
                frame: &Direct3D11CaptureFrame,
                crop: RECT,
            ) -> windows::core::Result<Frame> {
                let access: IDirect3DDxgiInterfaceAccess = frame.Surface()?.cast()?;
                // SAFETY: the surface of a D3D11 capture frame is an ID3D11Texture2D.
                let texture: ID3D11Texture2D = unsafe { access.GetInterface()? };
                let mut desc = D3D11_TEXTURE2D_DESC::default();
                // SAFETY: valid texture and out-struct.
                unsafe { texture.GetDesc(&mut desc) };
                let content = frame.ContentSize()?;
                let max_w = desc.Width.min(content.Width.max(0) as u32);
                let max_h = desc.Height.min(content.Height.max(0) as u32);
                let left = (crop.left.max(0) as u32).min(max_w);
                let top = (crop.top.max(0) as u32).min(max_h);
                let right = (crop.right.max(0) as u32).clamp(left, max_w);
                let bottom = (crop.bottom.max(0) as u32).clamp(top, max_h);
                let (w, h) = (right - left, bottom - top);
                if w == 0 || h == 0 {
                    return Err(windows::core::Error::new(
                        windows::Win32::Foundation::E_FAIL,
                        "the game window has no visible area",
                    ));
                }
                let staging = self.staging(w, h)?;
                let region = D3D11_BOX {
                    left,
                    top,
                    front: 0,
                    right,
                    bottom,
                    back: 1,
                };
                let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
                // SAFETY: the box lies inside the source texture and the staging texture is w x h;
                // the mapped memory is read only between Map and Unmap.
                unsafe {
                    self.context.CopySubresourceRegion(
                        &staging,
                        0,
                        0,
                        0,
                        0,
                        &texture,
                        0,
                        Some(&region),
                    );
                    self.context
                        .Map(&staging, 0, D3D11_MAP_READ, 0, Some(&mut mapped))?;
                }
                let mut rgba = vec![0u8; (w * h * 4) as usize];
                for row in 0..h as usize {
                    // SAFETY: each mapped row has at least w*4 bytes, rows are RowPitch apart.
                    let src = unsafe {
                        std::slice::from_raw_parts(
                            (mapped.pData as *const u8).add(row * mapped.RowPitch as usize),
                            w as usize * 4,
                        )
                    };
                    bgra_to_rgba(src, &mut rgba[row * w as usize * 4..][..w as usize * 4]);
                }
                // SAFETY: matches the Map above.
                unsafe { self.context.Unmap(&staging, 0) };
                Ok(Frame {
                    width: w,
                    height: h,
                    rgba,
                })
            }

            fn staging(&mut self, w: u32, h: u32) -> windows::core::Result<ID3D11Texture2D> {
                if let Some((t, sw, sh)) = &self.staging
                    && (*sw, *sh) == (w, h)
                {
                    return Ok(t.clone());
                }
                let desc = D3D11_TEXTURE2D_DESC {
                    Width: w,
                    Height: h,
                    MipLevels: 1,
                    ArraySize: 1,
                    Format: DXGI_FORMAT_B8G8R8A8_UNORM,
                    SampleDesc: DXGI_SAMPLE_DESC {
                        Count: 1,
                        Quality: 0,
                    },
                    Usage: D3D11_USAGE_STAGING,
                    BindFlags: 0,
                    CPUAccessFlags: D3D11_CPU_ACCESS_READ.0 as u32,
                    MiscFlags: 0,
                };
                let mut texture = None;
                // SAFETY: valid description and out-pointer.
                unsafe {
                    self.device
                        .CreateTexture2D(&desc, None, Some(&mut texture))?
                };
                let texture = texture.expect("CreateTexture2D returned a texture");
                self.staging = Some((texture.clone(), w, h));
                Ok(texture)
            }
        }
    }

    #[cfg(target_os = "linux")]
    mod imp {
        //! The game runs under Wine/Proton, and Shop Titans ignores clicks while it isn't the
        //! active window. Two ways to click it in Background mode:
        //!
        //! - **Seamless**, with the game on an X display of its own (gamescope's nested
        //!   Xwayland, Xephyr, Xvfb, ...). There it's the only window: it may be focused, and
        //!   real XTEST input on that display moves only that display's pointer, never the
        //!   user's, and can't land in the user's apps. Capture reads the window from there.
        //! - **Brief focus hop**, with the game on the user's display. A window message can't
        //!   fake activation here (Wine forwards any activation to the window manager as
        //!   `_NET_ACTIVE_WINDOW`, see winex11 `set_net_active_window`, which raises the game
        //!   anyway), so it really is activated for one click: [`Hop`] grabs the user's physical
        //!   mouse and keyboard with XInput2 (a grabbed slave device is detached from its master
        //!   until ungrabbed, so its input reaches only us and the master pointer follows only
        //!   XTEST), asks the window manager to activate the game, clicks it with XTEST once the
        //!   game is active and under the pointer, activates the user's window again, puts the
        //!   pointer back (plus what the user moved meanwhile), ungrabs and replays held keys
        //!   and buttons with XTEST. EWMH has no "activate without raising", so the game is
        //!   raised for that moment.

        use super::{
            BACKGROUND_STILL_FOR, BACKGROUND_STILL_WAIT, BackgroundStyle, CLICK_CANCELLED_ERR,
            CLICK_STALE_ERR, Frame, GAME_CLOSED, Guard, NOT_RUNNING, USER_BUSY_ERR,
        };
        use crate::types::PlayMode;
        use std::cell::Cell;
        use std::time::{Duration, Instant};
        use x11rb::connection::{Connection, RequestConnection as _};
        use x11rb::protocol::Event;
        use x11rb::protocol::composite::{self, ConnectionExt as _, Redirect};
        use x11rb::protocol::screensaver::ConnectionExt as _;
        use x11rb::protocol::xinput::{
            self, ConnectionExt as _, DeviceType, GrabOwner, KeyEventFlags, XIEventMask,
        };
        use x11rb::protocol::xproto::{
            AtomEnum, BUTTON_PRESS_EVENT, BUTTON_RELEASE_EVENT, ClientMessageEvent,
            ConnectionExt as _, EventMask, GrabMode, GrabStatus, ImageFormat, ImageOrder,
            InputFocus, KEY_PRESS_EVENT, KEY_RELEASE_EVENT, MOTION_NOTIFY_EVENT, MapState,
        };
        use x11rb::protocol::xtest::ConnectionExt as _;
        use x11rb::rust_connection::RustConnection;
        use x11rb::wrapper::ConnectionExt as _;
        use x11rb::{CURRENT_TIME, NONE};

        type XResult<T> = Result<T, Box<dyn std::error::Error>>;

        /// One frame of a 60 Hz game.
        const FRAME: Duration = Duration::from_millis(17);

        /// How long the window manager gets to activate a window before the hop gives up.
        const ACTIVATE_WAIT: Duration = Duration::from_millis(300);

        /// How long the end of a hop keeps forwarding the user's input while a key or button
        /// it replayed as pressed is still down, waiting for its release. Not a freeze: their
        /// input is passed on as it comes.
        const HOLD_DOWN_FOR: Duration = Duration::from_secs(2);

        pub fn background_supported() -> Result<(), String> {
            Ok(())
        }

        /// Seamless while the game is on a display of its own, else a focus hop.
        pub fn background_style() -> BackgroundStyle {
            if game_on_other_display().is_some() {
                BackgroundStyle::Seamless
            } else {
                BackgroundStyle::FocusHop
            }
        }

        /// The number of the user's X display (`:0` -> 0), if it's a local one.
        fn user_display() -> Option<u32> {
            let d = std::env::var("DISPLAY").ok()?;
            let (host, rest) = d.rsplit_once(':')?;
            if !(host.is_empty() || host == "unix") {
                return None;
            }
            rest.split('.').next()?.parse().ok()
        }

        /// Local X displays other than the user's, from their sockets in `/tmp/.X11-unix`.
        fn other_displays() -> Vec<u32> {
            let mine = user_display();
            let mut found: Vec<u32> = std::fs::read_dir("/tmp/.X11-unix")
                .map(|dir| {
                    dir.flatten()
                        .filter_map(|e| e.file_name().to_str()?.strip_prefix('X')?.parse().ok())
                        .filter(|&n| Some(n) != mine)
                        .collect()
                })
                .unwrap_or_default();
            found.sort_unstable();
            found
        }

        /// The game window on `display` (`None` = the user's display).
        fn game_on(display: Option<&str>) -> Option<(RustConnection, u32, u32)> {
            let (conn, screen) = x11rb::connect(display).ok()?;
            let root = conn.setup().roots[screen].root;
            let win = find_game_window(&conn, root)?;
            Some((conn, root, win))
        }

        fn game_on_other_display() -> Option<(RustConnection, u32, u32)> {
            other_displays()
                .into_iter()
                .find_map(|n| game_on(Some(&format!(":{n}"))))
        }

        pub struct Window {
            /// Connection to the display the game is on.
            conn: RustConnection,
            root: u32,
            win: u32,
            composited: bool,
            /// The game's display isn't the user's, plus a connection to the user's display
            /// (where idle time is measured). `None`: the game is on the user's display.
            private: Option<(RustConnection, u32)>,
            /// When the bot last clicked on the user's display, and where it left the pointer.
            bot_input_at: Option<(Instant, (i16, i16))>,
            user_input_at: Cell<Option<Instant>>,
        }

        impl Window {
            pub fn attach(mode: PlayMode) -> Result<Self, String> {
                let (found, private) = match mode {
                    // Prefer a display of its own (seamless), else the hop on the user's.
                    PlayMode::Background => match game_on_other_display() {
                        Some(g) => (g, true),
                        None => (game_on(None).ok_or(NOT_RUNNING)?, false),
                    },
                    PlayMode::Idle => match game_on(None) {
                        Some(g) => (g, false),
                        None => (game_on_other_display().ok_or(NOT_RUNNING)?, true),
                    },
                };
                let (conn, root, win) = found;
                let private = if private {
                    let (user, screen) = x11rb::connect(None)
                        .map_err(|e| format!("Couldn't connect to your X11 display ({e})."))?;
                    let user_root = user.setup().roots[screen].root;
                    Some((user, user_root))
                } else {
                    None
                };
                // Composite keeps an off-screen copy of the window so it can be read while
                // covered. Automatic redirection is invisible to the user. On a display of its
                // own nothing covers the game, so a plain read works too.
                let composited = conn
                    .extension_information(composite::X11_EXTENSION_NAME)
                    .ok()
                    .flatten()
                    .is_some()
                    && conn.composite_query_version(0, 4).is_ok()
                    && conn
                        .composite_redirect_window(win, Redirect::AUTOMATIC)
                        .is_ok();
                let _ = conn.flush();
                Ok(Self {
                    conn,
                    root,
                    win,
                    composited,
                    private,
                    bot_input_at: None,
                    user_input_at: Cell::new(None),
                })
            }

            pub fn is_open(&self) -> bool {
                self.conn
                    .get_window_attributes(self.win)
                    .ok()
                    .and_then(|c| c.reply().ok())
                    .is_some()
            }

            pub fn client_size(&self) -> Result<(u32, u32), String> {
                let g = self
                    .conn
                    .get_geometry(self.win)
                    .map_err(|e| e.to_string())?
                    .reply()
                    .map_err(|_| GAME_CLOSED.to_string())?;
                Ok((g.width as u32, g.height as u32))
            }

            pub fn capture(&mut self) -> Result<Frame, String> {
                self.try_capture()
                    .map_err(|e| format!("Capturing the Shop Titans window failed: {e}"))
            }

            fn try_capture(&mut self) -> XResult<Frame> {
                let attrs = self
                    .conn
                    .get_window_attributes(self.win)?
                    .reply()
                    .map_err(|_| GAME_CLOSED)?;
                if attrs.map_state != MapState::VIEWABLE {
                    return Err(
                        "the window is minimized; restore it (it can stay behind other windows)"
                            .into(),
                    );
                }
                let (w, h) = self.client_size()?;
                let drawable = if self.composited {
                    let pix = self.conn.generate_id()?;
                    self.conn
                        .composite_name_window_pixmap(self.win, pix)?
                        .check()?;
                    pix
                } else {
                    self.win
                };
                let image = self
                    .conn
                    .get_image(
                        ImageFormat::Z_PIXMAP,
                        drawable,
                        0,
                        0,
                        w as u16,
                        h as u16,
                        !0,
                    )?
                    .reply();
                if self.composited {
                    self.conn.free_pixmap(drawable)?;
                }
                let image = image?;
                let setup = self.conn.setup();
                let bpp = setup
                    .pixmap_formats
                    .iter()
                    .find(|f| f.depth == image.depth)
                    .map(|f| f.bits_per_pixel);
                if bpp != Some(32) || setup.image_byte_order != ImageOrder::LSB_FIRST {
                    return Err(
                        format!("unsupported X11 pixel format (depth {})", image.depth).into(),
                    );
                }
                let mut rgba = Vec::with_capacity((w * h * 4) as usize);
                for px in image.data.as_chunks::<4>().0.iter().take((w * h) as usize) {
                    rgba.extend_from_slice(&[px[2], px[1], px[0], 255]);
                }
                Ok(Frame {
                    width: w,
                    height: h,
                    rgba,
                })
            }

            fn to_root(&self, x: u32, y: u32) -> XResult<(i16, i16)> {
                let t = self
                    .conn
                    .translate_coordinates(self.win, self.root, x as i16, y as i16)?
                    .reply()?;
                Ok((t.dst_x, t.dst_y))
            }

            pub fn background_click(
                &mut self,
                x: u32,
                y: u32,
                guard: &mut Guard,
            ) -> Result<(), String> {
                if self.private.is_some() {
                    return self.private_click(x, y, guard);
                }
                self.hop_click(x, y, guard).map_err(|e| {
                    let e = e.to_string();
                    if [USER_BUSY_ERR, CLICK_CANCELLED_ERR, CLICK_STALE_ERR].contains(&e.as_str()) {
                        e
                    } else {
                        format!("Couldn't click Shop Titans: {e}")
                    }
                })
            }

            /// The user's mouse and keyboard are untouched (no buttons or keys down, no input)
            /// for [`BACKGROUND_STILL_FOR`].
            fn input_still(&self) -> XResult<bool> {
                let idle = self
                    .conn
                    .screensaver_query_info(self.root)?
                    .reply()?
                    .ms_since_user_input;
                if Duration::from_millis(idle.into()) < BACKGROUND_STILL_FOR {
                    return Ok(false);
                }
                // Button1Mask..Button5Mask.
                let buttons = u16::from(self.conn.query_pointer(self.root)?.reply()?.mask) & 0x1f00;
                let keys = self.conn.query_keymap()?.reply()?.keys;
                Ok(buttons == 0 && keys.iter().all(|&k| k == 0))
            }

            /// Brief focus hop on the user's display (see the module docs).
            fn hop_click(&mut self, x: u32, y: u32, guard: &mut Guard) -> XResult<()> {
                let deadline = Instant::now() + BACKGROUND_STILL_WAIT;
                loop {
                    guard.cancelled()?;
                    if self.input_still()? {
                        break;
                    }
                    if Instant::now() >= deadline {
                        return Err(USER_BUSY_ERR.into());
                    }
                    std::thread::sleep(Duration::from_millis(15));
                }
                // Window managers unmap windows on other desktops; activating one would switch
                // desktops.
                let attrs = self.conn.get_window_attributes(self.win)?.reply()?;
                if attrs.map_state != MapState::VIEWABLE {
                    return Err(
                        "Shop Titans isn't on your current desktop (or is minimized); \
                         keep it there, other windows may cover it"
                            .into(),
                    );
                }
                // The wait can be long: last look before the hop.
                guard.confirm(|| self.capture())?;
                let (tx, ty) = self.to_root(x, y)?;
                let frame = top_level(&self.conn, self.root, self.win)?;
                let mut hop = Hop::start(&self.conn, self.root)?;
                hop.pointer_to(tx, ty)?;
                if hop.prev != self.win {
                    hop.activate(self.win)?;
                }
                // XTEST input lands on whatever is on top, so click only once the game is the
                // active window and nothing covers it at the spot.
                let until = Instant::now() + ACTIVATE_WAIT;
                loop {
                    hop.drain();
                    let active = hop.active()? == self.win;
                    let under = self.conn.query_pointer(self.root)?.reply()?.child == frame;
                    if active && under {
                        break;
                    }
                    if Instant::now() >= until {
                        return Err(
                            "the game didn't come to the front in time, so the click was skipped"
                                .into(),
                        );
                    }
                    std::thread::sleep(Duration::from_millis(5));
                }
                // Let Wine turn the focus change into a Win32 activation before the press, and
                // keep press and release in different game frames.
                std::thread::sleep(2 * FRAME);
                guard.cancelled()?;
                hop.button(BUTTON_PRESS_EVENT)?;
                std::thread::sleep(2 * FRAME);
                hop.button(BUTTON_RELEASE_EVENT)?;
                std::thread::sleep(FRAME);
                let at = hop.restore();
                self.bot_input_at = Some((Instant::now(), at));
                Ok(())
            }

            /// Click on the game's own display: focus it there (the user's display is untouched)
            /// and press with XTEST, which moves only that display's pointer. Wine then sees a
            /// genuine click on its active window and takes the position from it.
            fn private_click(&mut self, x: u32, y: u32, guard: &mut Guard) -> Result<(), String> {
                guard.confirm(|| self.capture())?;
                let click = || -> XResult<bool> {
                    let prev = self.conn.get_input_focus()?.reply()?;
                    if prev.focus != self.win {
                        self.conn
                            .set_input_focus(InputFocus::PARENT, self.win, CURRENT_TIME)?;
                    }
                    let (rx, ry) = self.to_root(x, y)?;
                    let pressed = self.xtest_click(rx, ry, guard)?;
                    if !pressed && prev.focus != self.win {
                        // Called off: focus goes back to where it was on that display.
                        self.conn
                            .set_input_focus(prev.revert_to, prev.focus, CURRENT_TIME)?;
                        self.conn.sync()?;
                    }
                    Ok(pressed)
                };
                match click() {
                    Ok(true) => Ok(()),
                    Ok(false) => Err(CLICK_CANCELLED_ERR.into()),
                    Err(e) => Err(format!("Couldn't click Shop Titans: {e}")),
                }
            }

            /// Move the pointer of the game's display to root `(rx, ry)` and left-click there.
            /// `Ok(false)` if `guard` called the click off before the press: nothing was
            /// pressed and the pointer is back where it was.
            fn xtest_click(&self, rx: i16, ry: i16, guard: &Guard) -> XResult<bool> {
                let fake = |kind: u8, detail: u8, x: i16, y: i16| {
                    self.conn
                        .xtest_fake_input(kind, detail, CURRENT_TIME, self.root, x, y, 0)
                };
                let home = self.conn.query_pointer(self.root)?.reply()?;
                fake(MOTION_NOTIFY_EVENT, 0, rx, ry)?;
                self.conn.flush()?;
                std::thread::sleep(Duration::from_millis(30));
                // Last chance to call the click off.
                if guard.cancelled().is_err() {
                    if home.same_screen {
                        fake(MOTION_NOTIFY_EVENT, 0, home.root_x, home.root_y)?;
                    }
                    self.conn.sync()?;
                    return Ok(false);
                }
                fake(BUTTON_PRESS_EVENT, 1, 0, 0)?;
                self.conn.flush()?;
                // Press and release must reach the game in different frames.
                std::thread::sleep(Duration::from_millis(60));
                fake(BUTTON_RELEASE_EVENT, 1, 0, 0)?;
                self.conn.sync()?;
                Ok(true)
            }

            pub fn real_click(&mut self, x: u32, y: u32, guard: &mut Guard) -> Result<(), String> {
                if self.private.is_some() {
                    return self.private_click(x, y, guard);
                }
                guard.confirm(|| self.capture())?;
                match self.try_real_click(x, y, guard) {
                    Ok(true) => Ok(()),
                    Ok(false) => Err(CLICK_CANCELLED_ERR.into()),
                    Err(e) => Err(format!("Couldn't click Shop Titans: {e}")),
                }
            }

            /// `Ok(false)` if `guard` called the click off before the press: then the window
            /// that was active before is asked back and the pointer is back where it was.
            fn try_real_click(&mut self, x: u32, y: u32, guard: &Guard) -> XResult<bool> {
                let active = self
                    .conn
                    .intern_atom(false, b"_NET_ACTIVE_WINDOW")?
                    .reply()?
                    .atom;
                // Ask the window manager to raise and focus `win`.
                let ask_active = |win: u32| -> XResult<()> {
                    let msg =
                        ClientMessageEvent::new(32, win, active, [2u32, CURRENT_TIME, 0, 0, 0]);
                    self.conn.send_event(
                        false,
                        self.root,
                        EventMask::SUBSTRUCTURE_REDIRECT | EventMask::SUBSTRUCTURE_NOTIFY,
                        msg,
                    )?;
                    self.conn.flush()?;
                    Ok(())
                };
                let now_active = || -> XResult<Option<u32>> {
                    Ok(self
                        .conn
                        .get_property(false, self.root, active, AtomEnum::WINDOW, 0, 1)?
                        .reply()?
                        .value32()
                        .and_then(|mut v| v.next()))
                };
                let prev = now_active()?;
                ask_active(self.win)?;
                std::thread::sleep(Duration::from_millis(150));
                // XTEST clicks land on whatever is on top, so only click once the game really is
                // the active window.
                if now_active()? != Some(self.win) {
                    return Err(
                        "Shop Titans didn't come to the front, so the click was skipped".into(),
                    );
                }
                let (rx, ry) = self.to_root(x, y)?;
                if !self.xtest_click(rx, ry, guard)? {
                    if let Some(prev) = prev.filter(|&w| w != self.win && w != NONE) {
                        ask_active(prev)?;
                    }
                    // Moving the pointer back was the bot, not the user.
                    let p = self.conn.query_pointer(self.root)?.reply()?;
                    self.bot_input_at = Some((Instant::now(), (p.root_x, p.root_y)));
                    return Ok(false);
                }
                self.bot_input_at = Some((Instant::now(), (rx, ry)));
                Ok(true)
            }

            pub fn user_idle_for(&self) -> Duration {
                // Idle time is the user's, so it's measured on the user's display.
                let (conn, root) = match &self.private {
                    Some((user, root)) => (user, *root),
                    None => (&self.conn, self.root),
                };
                let Some(idle) = conn
                    .screensaver_query_info(root)
                    .ok()
                    .and_then(|c| c.reply().ok())
                    .map(|r| Duration::from_millis(r.ms_since_user_input as u64))
                else {
                    return Duration::MAX;
                };
                let now = Instant::now();
                let last_input = now.checked_sub(idle).unwrap_or(now);
                // Input up to shortly after our own click is ours, unless the pointer has since
                // moved away from where the bot left it (the user is back). Clicks on a private
                // display never show up here.
                let pointer = conn
                    .query_pointer(root)
                    .ok()
                    .and_then(|c| c.reply().ok())
                    .map(|p| (p.root_x, p.root_y));
                let ours = self.bot_input_at.is_some_and(|(t, at)| {
                    last_input <= t + Duration::from_millis(250) && pointer.is_none_or(|p| p == at)
                });
                if !ours {
                    self.user_input_at.set(Some(last_input));
                }
                self.user_input_at
                    .get()
                    .map_or(Duration::MAX, |t| now.saturating_duration_since(t))
            }
        }

        /// The direct child of `root` that contains `win` (its window-manager frame, if any).
        fn top_level(conn: &RustConnection, root: u32, mut win: u32) -> XResult<u32> {
            loop {
                let parent = conn.query_tree(win)?.reply()?.parent;
                if parent == root || parent == NONE {
                    return Ok(win);
                }
                win = parent;
            }
        }

        /// A root position in 16.16 fixed point, as XInput2 reports it.
        type Fixed = (i32, i32);

        /// One of the user's key or button events held during a hop, as core input for XTEST,
        /// with where their pointer was at the time.
        #[derive(Clone, Copy)]
        struct HeldEvent {
            /// `KEY_PRESS_EVENT`, `KEY_RELEASE_EVENT`, `BUTTON_PRESS_EVENT` or
            /// `BUTTON_RELEASE_EVENT`.
            kind: u8,
            /// Keycode or button.
            detail: u8,
            at: (i16, i16),
        }

        /// One focus hop on the user's display. While it lives, the user's physical mouse and
        /// keyboard are grabbed with XInput2, so their input comes only to us (the grabbed
        /// devices float, and the visible pointer follows only XTEST). [`Hop::restore`], or
        /// dropping it on any early return, activates the user's window again, replays their
        /// held keys and buttons in order (each button where their pointer was at the time),
        /// puts the pointer where they moved it and ungrabs.
        struct Hop<'a> {
            conn: &'a RustConnection,
            root: u32,
            active_atom: u32,
            /// The window that was active before the hop, `NONE` if none.
            prev: u32,
            home: (i16, i16),
            grabbed: Vec<u16>,
            /// Per grabbed pointer device: its position when grabbed and its latest one.
            motion: Vec<(u16, Fixed, Fixed)>,
            /// The user's held keys and buttons, in order.
            held: Vec<HeldEvent>,
            activated: bool,
            moved_pointer: bool,
            done: bool,
        }

        impl<'a> Hop<'a> {
            fn start(conn: &'a RustConnection, root: u32) -> XResult<Self> {
                let active_atom = conn
                    .intern_atom(false, b"_NET_ACTIVE_WINDOW")?
                    .reply()?
                    .atom;
                let p = conn.query_pointer(root)?.reply()?;
                let mut hop = Self {
                    conn,
                    root,
                    active_atom,
                    prev: NONE,
                    home: (p.root_x, p.root_y),
                    grabbed: Vec::new(),
                    motion: Vec::new(),
                    held: Vec::new(),
                    activated: false,
                    moved_pointer: false,
                    done: false,
                };
                hop.prev = hop.active()?;
                conn.xinput_xi_query_version(2, 0)?.reply()?;
                let devices = conn.xinput_xi_query_device(xinput::Device::ALL)?.reply()?;
                let mask = [u32::from(
                    XIEventMask::KEY_PRESS
                        | XIEventMask::KEY_RELEASE
                        | XIEventMask::BUTTON_PRESS
                        | XIEventMask::BUTTON_RELEASE
                        | XIEventMask::MOTION,
                )];
                let home = (i32::from(p.root_x) << 16, i32::from(p.root_y) << 16);
                for d in devices.infos.iter().filter(|d| {
                    d.enabled
                        && (d.type_ == DeviceType::SLAVE_POINTER
                            || d.type_ == DeviceType::SLAVE_KEYBOARD)
                        && !String::from_utf8_lossy(&d.name).contains("XTEST")
                }) {
                    let status = conn
                        .xinput_xi_grab_device(
                            root,
                            CURRENT_TIME,
                            NONE,
                            d.deviceid,
                            GrabMode::ASYNC,
                            GrabMode::ASYNC,
                            GrabOwner::NO_OWNER,
                            &mask,
                        )?
                        .reply()?
                        .status;
                    if status != GrabStatus::SUCCESS {
                        // Someone holds a grab (an open menu, a drag): the user is busy.
                        return Err(USER_BUSY_ERR.into());
                    }
                    hop.grabbed.push(d.deviceid);
                    if d.type_ == DeviceType::SLAVE_POINTER {
                        // A grabbed device floats with a position of its own, which needn't be
                        // the pointer's (another device, or XTEST, may have moved it last). Its
                        // moves count from there, so the first one isn't lost.
                        let at = conn
                            .xinput_xi_query_pointer(root, d.deviceid)
                            .ok()
                            .and_then(|c| c.reply().ok())
                            .map_or(home, |q| (q.root_x, q.root_y));
                        hop.motion.push((d.deviceid, at, at));
                    }
                }
                if hop.grabbed.is_empty() {
                    return Err("found no mouse or keyboard to hold back (XInput2)".into());
                }
                // Input from before the grabs wasn't held: a button or key pressed then is
                // still down. Check again now that they're in place.
                let buttons = u16::from(conn.query_pointer(root)?.reply()?.mask) & 0x1f00;
                if buttons != 0 || conn.query_keymap()?.reply()?.keys.iter().any(|&k| k != 0) {
                    return Err(USER_BUSY_ERR.into());
                }
                Ok(hop)
            }

            /// The active window per the window manager, `NONE` if none.
            fn active(&self) -> XResult<u32> {
                Ok(self
                    .conn
                    .get_property(false, self.root, self.active_atom, AtomEnum::WINDOW, 0, 1)?
                    .reply()?
                    .value32()
                    .and_then(|mut v| v.next())
                    .unwrap_or(NONE))
            }

            /// Ask the window manager to activate `win`, as a pager would (source 2), which
            /// focus-stealing prevention lets through.
            fn request_active(&self, win: u32) -> XResult<()> {
                let msg = ClientMessageEvent::new(
                    32,
                    win,
                    self.active_atom,
                    [2u32, CURRENT_TIME, 0, 0, 0],
                );
                self.conn.send_event(
                    false,
                    self.root,
                    EventMask::SUBSTRUCTURE_REDIRECT | EventMask::SUBSTRUCTURE_NOTIFY,
                    msg,
                )?;
                self.conn.flush()?;
                Ok(())
            }

            fn activate(&mut self, win: u32) -> XResult<()> {
                self.activated = true;
                self.request_active(win)
            }

            fn pointer_to(&mut self, x: i16, y: i16) -> XResult<()> {
                self.moved_pointer = true;
                self.conn.xtest_fake_input(
                    MOTION_NOTIFY_EVENT,
                    0,
                    CURRENT_TIME,
                    self.root,
                    x,
                    y,
                    0,
                )?;
                self.conn.flush()?;
                Ok(())
            }

            /// Press or release the left button where the pointer is.
            fn button(&self, kind: u8) -> XResult<()> {
                self.conn
                    .xtest_fake_input(kind, 1, CURRENT_TIME, self.root, 0, 0, 0)?;
                self.conn.flush()?;
                Ok(())
            }

            /// Note that grabbed pointer `device` is now at `at`.
            fn moved(&mut self, device: u16, at: Fixed) {
                match self.motion.iter_mut().find(|d| d.0 == device) {
                    Some(d) => d.2 = at,
                    None => {
                        let home = (i32::from(self.home.0) << 16, i32::from(self.home.1) << 16);
                        self.motion.push((device, home, at));
                    }
                }
            }

            /// Collect what the user did on the grabbed devices so far.
            fn drain(&mut self) {
                while let Ok(Some(event)) = self.conn.poll_for_event() {
                    let (kind, detail) = match event {
                        Event::XinputMotion(m) => {
                            self.moved(m.deviceid, (m.root_x, m.root_y));
                            continue;
                        }
                        Event::XinputButtonPress(b) => {
                            self.moved(b.deviceid, (b.root_x, b.root_y));
                            (BUTTON_PRESS_EVENT, b.detail as u8)
                        }
                        Event::XinputButtonRelease(b) => {
                            self.moved(b.deviceid, (b.root_x, b.root_y));
                            (BUTTON_RELEASE_EVENT, b.detail as u8)
                        }
                        // Autorepeat: replaying the press repeats on its own.
                        Event::XinputKeyPress(k)
                            if u32::from(k.flags) & u32::from(KeyEventFlags::KEY_REPEAT) == 0 =>
                        {
                            (KEY_PRESS_EVENT, k.detail as u8)
                        }
                        Event::XinputKeyRelease(k) => (KEY_RELEASE_EVENT, k.detail as u8),
                        _ => continue,
                    };
                    let at = self.users_pointer();
                    self.held.push(HeldEvent { kind, detail, at });
                }
            }

            /// Where the user's pointer would be now: where they left it plus what their grabbed
            /// pointers moved since.
            fn users_pointer(&self) -> (i16, i16) {
                let (dx, dy) = self.motion.iter().fold((0, 0), |acc, (_, first, last)| {
                    (acc.0 + (last.0 - first.0), acc.1 + (last.1 - first.1))
                });
                let add = |home: i16, d: i32| {
                    (i32::from(home) + (d >> 16)).clamp(0, i32::from(i16::MAX)) as i16
                };
                (add(self.home.0, dx), add(self.home.1, dy))
            }

            /// Replay one held key or button with XTEST (a button where the user's pointer was
            /// at the time), keeping `down` up to date: what XTEST now holds pressed.
            fn replay(&mut self, ev: HeldEvent, down: &mut Vec<(u8, u8)>) {
                let is_button = ev.kind == BUTTON_PRESS_EVENT || ev.kind == BUTTON_RELEASE_EVENT;
                if is_button {
                    let _ = self.pointer_to(ev.at.0, ev.at.1);
                }
                let _ = self.conn.xtest_fake_input(
                    ev.kind,
                    ev.detail,
                    CURRENT_TIME,
                    self.root,
                    0,
                    0,
                    0,
                );
                // A press's release is the next event type up.
                match ev.kind {
                    KEY_PRESS_EVENT | BUTTON_PRESS_EVENT => down.push((ev.kind, ev.detail)),
                    _ => down.retain(|&(k, d)| !(k + 1 == ev.kind && d == ev.detail)),
                }
            }

            /// End the hop (see [`Hop`]); returns where the pointer was put. Best effort: an
            /// X error here can't be acted on, and every step is still tried.
            fn restore(&mut self) -> (i16, i16) {
                if self.done {
                    return self.users_pointer();
                }
                self.done = true;
                let _ = self.conn.sync();
                self.drain();
                // Back to the user's window, still holding their input. Held keys and buttons
                // may only be replayed once it's active again (or if focus never changed):
                // replaying them into the game would type and click in it.
                let mut safe = !self.activated;
                if self.activated && self.prev != NONE {
                    let _ = self.request_active(self.prev);
                    let until = Instant::now() + ACTIVATE_WAIT;
                    loop {
                        if self.active().is_ok_and(|w| w == self.prev) {
                            safe = true;
                            break;
                        }
                        if Instant::now() >= until {
                            break;
                        }
                        std::thread::sleep(Duration::from_millis(5));
                        self.drain();
                    }
                }
                // Replay while still grabbing, so whatever the user does meanwhile is held too
                // and replayed next, in order; keep forwarding like that while a key or button
                // replayed as pressed is down, so its release goes through XTEST too and
                // nothing stays stuck. If focus didn't come back (no window to go back to, it
                // closed, or the window manager refused), keys and buttons are dropped and only
                // the pointer goes where the user moved it.
                let until = Instant::now() + HOLD_DOWN_FOR;
                let mut down = Vec::new();
                let mut at;
                loop {
                    let events = std::mem::take(&mut self.held);
                    if safe {
                        for &ev in &events {
                            self.replay(ev, &mut down);
                        }
                    }
                    at = self.users_pointer();
                    if self.moved_pointer || at != self.home {
                        let _ = self.pointer_to(at.0, at.1);
                    }
                    let _ = self.conn.sync();
                    if (events.is_empty() && down.is_empty()) || Instant::now() >= until {
                        break;
                    }
                    std::thread::sleep(Duration::from_millis(2));
                    self.drain();
                }
                // Out of time with something still down: let it go rather than leave it stuck.
                for &(kind, detail) in down.iter().rev() {
                    let _ = self.conn.xtest_fake_input(
                        kind + 1,
                        detail,
                        CURRENT_TIME,
                        self.root,
                        0,
                        0,
                        0,
                    );
                }
                for &id in &self.grabbed {
                    let _ = self.conn.xinput_xi_ungrab_device(CURRENT_TIME, id);
                }
                let _ = self.conn.sync();
                // Moves made in the last instant before the ungrab: apply them relative to
                // wherever the pointer is now (the user's devices drive it again). Keys and
                // buttons from then are dropped: a press replayed now could never be released.
                self.drain();
                self.held.clear();
                let last = self.users_pointer();
                if last != at {
                    let (dx, dy) = (last.0 - at.0, last.1 - at.1);
                    let _ = self.conn.xtest_fake_input(
                        MOTION_NOTIFY_EVENT,
                        1, // relative
                        CURRENT_TIME,
                        self.root,
                        dx,
                        dy,
                        0,
                    );
                    let _ = self.conn.sync();
                }
                last
            }
        }

        impl Drop for Hop<'_> {
            fn drop(&mut self) {
                self.restore();
            }
        }

        /// The game's top-level client window (Proton names it `steam_app_1258080`).
        fn find_game_window(conn: &RustConnection, root: u32) -> Option<u32> {
            let client_list = conn
                .intern_atom(false, b"_NET_CLIENT_LIST")
                .ok()?
                .reply()
                .ok()?
                .atom;
            let mut candidates: Vec<u32> = conn
                .get_property(false, root, client_list, AtomEnum::WINDOW, 0, u32::MAX)
                .ok()
                .and_then(|c| c.reply().ok())
                .and_then(|r| r.value32().map(|v| v.collect()))
                .unwrap_or_default();
            if candidates.is_empty() {
                candidates = conn.query_tree(root).ok()?.reply().ok()?.children;
            }
            candidates
                .into_iter()
                .find(|&w| w != NONE && is_game_window(conn, w))
        }

        fn is_game_window(conn: &RustConnection, w: u32) -> bool {
            let prop = |atom: u32, ty: u32| -> String {
                conn.get_property(false, w, atom, ty, 0, 1024)
                    .ok()
                    .and_then(|c| c.reply().ok())
                    .map(|r| String::from_utf8_lossy(&r.value).to_ascii_lowercase())
                    .unwrap_or_default()
            };
            let class = prop(AtomEnum::WM_CLASS.into(), AtomEnum::STRING.into());
            let name = prop(AtomEnum::WM_NAME.into(), AtomEnum::ANY.into());
            class.contains("steam_app_1258080")
                || class.contains("shoptitan")
                || name == "shop titans"
        }
    }

    #[cfg(target_os = "macos")]
    mod imp {
        use super::{
            BACKGROUND_STILL_FOR, BACKGROUND_STILL_WAIT, BackgroundStyle, Frame, GAME_CLOSED,
            Guard, NOT_RUNNING, USER_BUSY_ERR,
        };
        use crate::types::PlayMode;
        use core_foundation::base::{CFType, CFTypeRef, TCFType};
        use core_foundation::boolean::CFBoolean;
        use core_foundation::dictionary::CFDictionary;
        use core_foundation::mach_port::CFMachPortInvalidate;
        use core_foundation::number::CFNumber;
        use core_foundation::runloop::{CFRunLoop, kCFRunLoopCommonModes, kCFRunLoopDefaultMode};
        use core_foundation::string::{CFString, CFStringRef};
        use core_graphics::display::CGDisplay;
        use core_graphics::event::{
            CGEvent, CGEventFlags, CGEventTap, CGEventTapLocation, CGEventTapOptions,
            CGEventTapPlacement, CGEventType, CGMouseButton, EventField,
        };
        use core_graphics::event_source::{CGEventSource, CGEventSourceStateID};
        use core_graphics::geometry::{CGPoint, CGRect};
        use core_graphics::sys::{CGEventRef, CGEventSourceRef};
        use core_graphics::window::{
            create_description_from_array, create_image, create_window_list, kCGNullWindowID,
            kCGWindowAlpha, kCGWindowBounds, kCGWindowImageBoundsIgnoreFraming,
            kCGWindowImageNominalResolution, kCGWindowLayer, kCGWindowListExcludeDesktopElements,
            kCGWindowListOptionAll, kCGWindowListOptionIncludingWindow,
            kCGWindowListOptionOnScreenAboveWindow, kCGWindowListOptionOnScreenOnly,
            kCGWindowNumber, kCGWindowOwnerName, kCGWindowOwnerPID,
        };
        use foreign_types::ForeignType;
        use objc2::rc::Retained;
        use objc2_app_kit::{NSApplicationActivationOptions, NSRunningApplication, NSWorkspace};
        use std::cell::Cell;
        use std::sync::atomic::{AtomicBool, AtomicU8, Ordering};
        use std::sync::{Arc, Mutex, mpsc};
        use std::time::{Duration, Instant};

        /// Height of a standard macOS title bar in points; Unity windows have one unless
        /// fullscreen.
        const TITLE_BAR: f64 = 28.0;

        /// `kCGEventSourceStateHIDSystemState`.
        const HID_STATE: i32 = 1;

        /// Marks the events a hop posts, so its own input hold lets them through.
        const OURS: i64 = 0x636b_6870;

        /// One frame of a 60 Hz game.
        const FRAME: Duration = Duration::from_millis(17);

        /// How long one way of activating an app gets before the next is tried.
        const ACTIVATE_WAIT: Duration = Duration::from_millis(150);

        /// How long activating an app may take in all, every way included, while the user's
        /// input is held. Past that the click is skipped (or, on the way back, their held
        /// input is dropped rather than replayed into the game).
        const ACTIVATE_BUDGET: Duration = Duration::from_millis(700);

        /// Caps lock's key code: its key state is the lock, not a key being held.
        const CAPS_LOCK: u16 = 57;

        const NEEDS_ACCESSIBILITY: &str = "Couldn't hold back your mouse and keyboard for the \
             click. Allow coinKeeper under System Settings > Privacy & Security > Accessibility.";

        unsafe extern "C" {
            fn CGEventSourceSecondsSinceLastEventType(state: i32, event_type: u32) -> f64;
            fn CGEventSourceButtonState(state: i32, button: u32) -> bool;
            fn CGEventSourceFlagsState(state: i32) -> u64;
            fn CGEventSourceKeyState(state: i32, key: u16) -> bool;
            fn CGEventCreateCopy(event: CGEventRef) -> CGEventRef;
            fn CGEventSetLocation(event: CGEventRef, location: CGPoint);
            fn CGEventSourceSetLocalEventsSuppressionInterval(source: CGEventSourceRef, secs: f64);
        }

        #[link(name = "ApplicationServices", kind = "framework")]
        unsafe extern "C" {
            fn AXUIElementCreateSystemWide() -> CFTypeRef;
            fn AXUIElementCreateApplication(pid: i32) -> CFTypeRef;
            fn AXUIElementCopyAttributeValue(
                element: CFTypeRef,
                attribute: CFStringRef,
                value: *mut CFTypeRef,
            ) -> i32;
            fn AXUIElementSetAttributeValue(
                element: CFTypeRef,
                attribute: CFStringRef,
                value: CFTypeRef,
            ) -> i32;
            fn AXUIElementCopyElementAtPosition(
                element: CFTypeRef,
                x: f32,
                y: f32,
                found: *mut CFTypeRef,
            ) -> i32;
            fn AXUIElementGetPid(element: CFTypeRef, pid: *mut i32) -> i32;
            fn AXUIElementSetMessagingTimeout(element: CFTypeRef, secs: f32) -> i32;
        }

        /// Background mode on macOS is a brief focus hop (see the `screen` module docs). Shop
        /// Titans (Unity) only acts on clicks while it's the active app (seen live on Windows;
        /// Unity's input follows the app's focus everywhere), and only on clicks from the
        /// system's HID event stream, preceded by a mouse move (`CGEventPostToPid` isn't
        /// enough). On macOS the active app is whatever the window server says, and there's no
        /// public way to activate an app without raising it, so for each click the game is
        /// activated, clicked with HID events, and the user's app activated again, while an
        /// event tap holds the user's input back. Needs Accessibility permission (the event tap,
        /// posted events and the accessibility queries), like Idle mode's clicks.
        pub fn background_supported() -> Result<(), String> {
            Ok(())
        }

        pub fn background_style() -> BackgroundStyle {
            BackgroundStyle::FocusHop
        }

        /// The user isn't using mouse or keyboard: no input for [`BACKGROUND_STILL_FOR`], no
        /// mouse button down, and no key down (a held modifier would change what the click
        /// means, and its release would land in the game).
        fn input_still() -> bool {
            let modifiers = (CGEventFlags::CGEventFlagShift
                | CGEventFlags::CGEventFlagControl
                | CGEventFlags::CGEventFlagAlternate
                | CGEventFlags::CGEventFlagCommand)
                .bits();
            // SAFETY: plain queries; !0 = any input event; buttons 0-2 = left, right, center.
            unsafe {
                let secs = CGEventSourceSecondsSinceLastEventType(HID_STATE, !0);
                secs.is_finite()
                    && secs >= BACKGROUND_STILL_FOR.as_secs_f64()
                    && no_buttons_or_keys_down()
                    && CGEventSourceFlagsState(HID_STATE) & modifiers == 0
            }
        }

        /// No mouse button (left, right, center) and no key but caps lock is down.
        fn no_buttons_or_keys_down() -> bool {
            // SAFETY: plain state queries.
            unsafe {
                !(0..3).any(|b| CGEventSourceButtonState(HID_STATE, b))
                    && !(0..128)
                        .filter(|&k| k != CAPS_LOCK)
                        .any(|k| CGEventSourceKeyState(HID_STATE, k))
            }
        }

        /// The pid of the app that owns the frontmost normal window.
        fn front_window_pid() -> Option<i64> {
            windows(
                kCGWindowListOptionOnScreenOnly | kCGWindowListExcludeDesktopElements,
                kCGNullWindowID,
            )
            .into_iter()
            .find(|w| w.layer == 0)
            .map(|w| w.pid)
        }

        /// An accessibility element, released when dropped.
        struct Ax(CFType);

        impl Ax {
            fn wrap(r: CFTypeRef) -> Option<Self> {
                // SAFETY: a +1 reference (create or copy rule), owned from here.
                (!r.is_null()).then(|| Self(unsafe { CFType::wrap_under_create_rule(r) }))
            }

            /// The whole system: what's focused, what's where. Asks apps for at most 0.25 s, so
            /// a hung one can't stall a click.
            fn system() -> Option<Self> {
                // SAFETY: plain calls on a valid element.
                let ax = Self::wrap(unsafe { AXUIElementCreateSystemWide() })?;
                unsafe { AXUIElementSetMessagingTimeout(ax.0.as_CFTypeRef(), 0.25) };
                Some(ax)
            }

            fn app(pid: i32) -> Option<Self> {
                // SAFETY: plain calls on a valid element.
                let ax = Self::wrap(unsafe { AXUIElementCreateApplication(pid) })?;
                unsafe { AXUIElementSetMessagingTimeout(ax.0.as_CFTypeRef(), 0.25) };
                Some(ax)
            }

            fn pid(&self) -> Option<i32> {
                let mut pid = 0;
                // SAFETY: valid element and out-pointer.
                (unsafe { AXUIElementGetPid(self.0.as_CFTypeRef(), &mut pid) } == 0).then_some(pid)
            }

            fn attribute(&self, name: &'static str) -> Option<Self> {
                let name = CFString::from_static_string(name);
                let mut value: CFTypeRef = std::ptr::null();
                // SAFETY: valid element, attribute name and out-pointer; the value is +1.
                let err = unsafe {
                    AXUIElementCopyAttributeValue(
                        self.0.as_CFTypeRef(),
                        name.as_concrete_TypeRef(),
                        &mut value,
                    )
                };
                if err == 0 { Self::wrap(value) } else { None }
            }
        }

        /// The pid of the active app (the one that gets key events). Asked of the
        /// accessibility server, which answers synchronously; AppKit's view (the fallback)
        /// can lag on threads without a run loop.
        fn active_pid() -> Option<i32> {
            Ax::system()
                .and_then(|s| s.attribute("AXFocusedApplication"))
                .and_then(|app| app.pid())
                .or_else(|| {
                    NSWorkspace::sharedWorkspace()
                        .frontmostApplication()
                        .map(|a| a.processIdentifier())
                })
        }

        /// The pid of the app whose window would get a click at `pt` (global points): the
        /// window server's own hit test, so floating windows, the Dock, notification banners
        /// and menus count, and click-through overlays don't. `None` if it can't tell.
        fn pid_under(pt: CGPoint) -> Option<i32> {
            let system = Ax::system()?;
            let mut found: CFTypeRef = std::ptr::null();
            // SAFETY: valid element and out-pointer; the result is +1.
            let err = unsafe {
                AXUIElementCopyElementAtPosition(
                    system.0.as_CFTypeRef(),
                    pt.x as f32,
                    pt.y as f32,
                    &mut found,
                )
            };
            if err != 0 {
                return None;
            }
            Ax::wrap(found)?.pid()
        }

        /// Something of another app's covers `pt` above window `id`: per the hit test, or if
        /// that can't tell, any visible window above it there, whatever its layer.
        fn covered(id: u32, pid: i64, pt: CGPoint) -> bool {
            match pid_under(pt) {
                Some(p) => i64::from(p) != pid,
                None => windows(kCGWindowListOptionOnScreenAboveWindow, id)
                    .iter()
                    .any(|w| w.pid != pid && w.alpha > 0.0 && w.bounds.contains(&pt)),
            }
        }

        /// Make the app with `pid` frontmost through System Events (works where other ways
        /// are refused). Waits at most `wait`: the first run shows an Automation permission
        /// prompt, and waiting on that would also hang Stop / closing the app.
        fn set_frontmost(pid: i64, wait: Duration) {
            let Ok(mut child) = std::process::Command::new("osascript")
                .arg("-e")
                .arg(format!(
                    "tell application \"System Events\" to set frontmost of (first process \
                     whose unix id is {pid}) to true"
                ))
                .spawn()
            else {
                return;
            };
            let deadline = Instant::now() + wait;
            while matches!(child.try_wait(), Ok(None)) && Instant::now() < deadline {
                std::thread::sleep(Duration::from_millis(10));
            }
            if !matches!(child.try_wait(), Ok(Some(_))) {
                let _ = child.kill();
                let _ = child.wait();
            }
        }

        /// Poll `done` until `deadline`.
        fn wait_for(done: &impl Fn() -> bool, deadline: Instant) -> bool {
            loop {
                if done() {
                    return true;
                }
                if Instant::now() >= deadline {
                    return false;
                }
                std::thread::sleep(Duration::from_millis(4));
            }
        }

        /// The way of activating an app that worked last ([`activate`]); tried first next
        /// time, so a Mac that refuses one way doesn't wait it out on every click.
        static ACTIVATE_WITH: AtomicU8 = AtomicU8::new(0);

        /// Activate `app` until `done`, within [`ACTIVATE_BUDGET`]. Three ways, the last one
        /// that worked first: AppKit (refused for background apps under macOS 14's cooperative
        /// activation), the accessibility API (the app is asked to come to the front itself)
        /// and System Events (slowest: a process per call).
        fn activate(app: &NSRunningApplication, done: impl Fn() -> bool) -> bool {
            if done() {
                return true;
            }
            let pid = app.processIdentifier();
            let deadline = Instant::now() + ACTIVATE_BUDGET;
            let first = ACTIVATE_WITH.load(Ordering::Relaxed) % 3;
            for way in (first..3).chain(0..first) {
                let left = deadline.saturating_duration_since(Instant::now());
                if left.is_zero() {
                    break;
                }
                match way {
                    0 => {
                        // Deprecated in macOS 14 (where it's ignored, not harmful).
                        #[allow(deprecated)]
                        let options = NSApplicationActivationOptions::ActivateIgnoringOtherApps;
                        app.activateWithOptions(options);
                    }
                    1 => {
                        if let Some(ax) = Ax::app(pid) {
                            let name = CFString::from_static_string("AXFrontmost");
                            // SAFETY: valid element, attribute name and CFBoolean.
                            unsafe {
                                AXUIElementSetAttributeValue(
                                    ax.0.as_CFTypeRef(),
                                    name.as_concrete_TypeRef(),
                                    CFBoolean::true_value().as_CFTypeRef(),
                                )
                            };
                        }
                    }
                    _ => set_frontmost(pid.into(), left),
                }
                let until = deadline.min(Instant::now() + ACTIVATE_WAIT);
                if wait_for(&done, until) {
                    ACTIVATE_WITH.store(way, Ordering::Relaxed);
                    return true;
                }
            }
            false
        }

        fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
            m.lock().unwrap_or_else(|e| e.into_inner())
        }

        /// What the user did while their input was held.
        #[derive(Default)]
        struct Held {
            /// Sum of their mouse moves, in points.
            moved: (f64, f64),
            /// Copies of their events (moves, drags, buttons, keys, modifiers, scrolls), in
            /// order, each with how far they had moved the mouse by then.
            events: Vec<(HeldEvent, (f64, f64))>,
        }

        struct HeldEvent(CGEvent);

        // SAFETY: a CGEvent is a CoreFoundation object (thread-safe retain/release). Each copy is
        // only touched by one thread at a time: the tap thread makes it, the hop posts it after
        // the tap has stopped.
        unsafe impl Send for HeldEvent {}

        /// The input a hop holds back.
        const HELD_TYPES: [CGEventType; 14] = [
            CGEventType::MouseMoved,
            CGEventType::LeftMouseDown,
            CGEventType::LeftMouseUp,
            CGEventType::RightMouseDown,
            CGEventType::RightMouseUp,
            CGEventType::OtherMouseDown,
            CGEventType::OtherMouseUp,
            CGEventType::LeftMouseDragged,
            CGEventType::RightMouseDragged,
            CGEventType::OtherMouseDragged,
            CGEventType::KeyDown,
            CGEventType::KeyUp,
            CGEventType::FlagsChanged,
            CGEventType::ScrollWheel,
        ];

        /// The event tap's callback: drop the user's event before any app sees it (by turning
        /// it into a null event, which the system discards), keeping a copy and how far the
        /// user had moved by then. The hop's own events (marked [`OURS`]) pass.
        fn hold(held: &Mutex<Held>, disabled: &AtomicBool, ty: CGEventType, ev: &CGEvent) {
            if matches!(
                ty,
                CGEventType::TapDisabledByTimeout | CGEventType::TapDisabledByUserInput
            ) {
                disabled.store(true, Ordering::SeqCst);
                return;
            }
            if ev.get_integer_value_field(EventField::EVENT_SOURCE_USER_DATA) == OURS {
                return;
            }
            let mut held = lock(held);
            let is_move = matches!(ty, CGEventType::MouseMoved);
            if is_move
                || matches!(
                    ty,
                    CGEventType::LeftMouseDragged
                        | CGEventType::RightMouseDragged
                        | CGEventType::OtherMouseDragged
                )
            {
                held.moved.0 += ev.get_integer_value_field(EventField::MOUSE_EVENT_DELTA_X) as f64;
                held.moved.1 += ev.get_integer_value_field(EventField::MOUSE_EVENT_DELTA_Y) as f64;
            }
            let moved = held.moved;
            // A run of plain moves only needs its last one replayed.
            if is_move
                && let Some((last, at)) = held.events.last_mut()
                && matches!(last.0.get_type(), CGEventType::MouseMoved)
            {
                *at = moved;
            } else {
                // SAFETY: `ev` is a valid event; the copy is a new reference (create rule),
                // owned from here by the `CGEvent` wrapper.
                let copy = unsafe { CGEventCreateCopy(ev.as_ptr()) };
                if !copy.is_null() {
                    // SAFETY: as above, non-null and owned.
                    let copy = HeldEvent(unsafe { CGEvent::from_ptr(copy) });
                    held.events.push((copy, moved));
                }
            }
            ev.set_type(CGEventType::Null);
        }

        /// While alive, a HID-level event tap on its own thread holds the user's input back
        /// (see [`hold`]). Needs Accessibility permission.
        struct HoldInput {
            held: Arc<Mutex<Held>>,
            stop: Arc<AtomicBool>,
            run_loop: CFRunLoop,
            thread: Option<std::thread::JoinHandle<()>>,
        }

        impl HoldInput {
            fn start() -> Result<Self, String> {
                let held = Arc::new(Mutex::new(Held::default()));
                let stop = Arc::new(AtomicBool::new(false));
                let (tx, rx) = mpsc::channel();
                let (h, s) = (held.clone(), stop.clone());
                let thread = std::thread::spawn(move || {
                    let disabled = Arc::new(AtomicBool::new(false));
                    let d = disabled.clone();
                    let Ok(tap) = CGEventTap::new(
                        CGEventTapLocation::HID,
                        CGEventTapPlacement::HeadInsertEventTap,
                        CGEventTapOptions::Default,
                        HELD_TYPES.to_vec(),
                        move |_, ty, ev| {
                            hold(&h, &d, ty, ev);
                            None
                        },
                    ) else {
                        let _ = tx.send(None);
                        return;
                    };
                    let Ok(source) = tap.mach_port.create_runloop_source(0) else {
                        let _ = tx.send(None);
                        return;
                    };
                    let run_loop = CFRunLoop::get_current();
                    // SAFETY: the run loop mode constants are static CFStrings.
                    run_loop.add_source(&source, unsafe { kCFRunLoopCommonModes });
                    tap.enable();
                    let _ = tx.send(Some(run_loop.clone()));
                    while !s.load(Ordering::SeqCst) {
                        // The system switches a slow tap off; switch it back on.
                        if disabled.swap(false, Ordering::SeqCst) {
                            tap.enable();
                        }
                        // SAFETY: as above.
                        let mode = unsafe { kCFRunLoopDefaultMode };
                        CFRunLoop::run_in_mode(mode, Duration::from_millis(20), false);
                    }
                    // Remove the tap for good before this thread stops servicing it, so input
                    // never waits on a tap nobody runs.
                    // SAFETY: a valid mach port owned by `tap`.
                    unsafe { CFMachPortInvalidate(tap.mach_port.as_concrete_TypeRef()) };
                });
                match rx.recv_timeout(Duration::from_secs(1)) {
                    Ok(Some(run_loop)) => Ok(Self {
                        held,
                        stop,
                        run_loop,
                        thread: Some(thread),
                    }),
                    _ => {
                        stop.store(true, Ordering::SeqCst);
                        Err(NEEDS_ACCESSIBILITY.into())
                    }
                }
            }

            fn moved(&self) -> (f64, f64) {
                lock(&self.held).moved
            }

            /// Stop holding; what the user did meanwhile.
            fn finish(mut self) -> Held {
                self.stop_tap();
                std::mem::take(&mut *lock(&self.held))
            }

            fn stop_tap(&mut self) {
                self.stop.store(true, Ordering::SeqCst);
                self.run_loop.stop();
                if let Some(t) = self.thread.take() {
                    let _ = t.join();
                }
            }
        }

        impl Drop for HoldInput {
            fn drop(&mut self) {
                self.stop_tap();
            }
        }

        /// Post a HID event marked as the hop's own, at `at`.
        fn post_marked(ev: &CGEvent, at: Option<CGPoint>) {
            if let Some(at) = at {
                // SAFETY: a valid event.
                unsafe { CGEventSetLocation(ev.as_ptr(), at) };
            }
            ev.set_integer_value_field(EventField::EVENT_SOURCE_USER_DATA, OURS);
            ev.post(CGEventTapLocation::HID);
        }

        /// Post a marked left-button mouse event of type `ty` at `at`.
        fn post_mouse(ty: CGEventType, at: CGPoint) -> Result<(), String> {
            let src = CGEventSource::new(CGEventSourceStateID::HIDSystemState)
                .map_err(|_| "Couldn't create a mouse event source.")?;
            // Don't mute the user's own mouse and keyboard after our event (by default macOS
            // suppresses local input for 0.25 s after a posted event).
            // SAFETY: a valid event source.
            unsafe { CGEventSourceSetLocalEventsSuppressionInterval(src.as_ptr(), 0.0) };
            let ev = CGEvent::new_mouse_event(src, ty, at, CGMouseButton::Left)
                .map_err(|_| NEEDS_ACCESSIBILITY)?;
            post_marked(&ev, None);
            Ok(())
        }

        /// The cursor position.
        fn cursor() -> Option<CGPoint> {
            CGEventSource::new(CGEventSourceStateID::HIDSystemState)
                .ok()
                .and_then(|src| CGEvent::new(src).ok())
                .map(|e| e.location())
        }

        fn running(pid: i64) -> Option<Retained<NSRunningApplication>> {
            NSRunningApplication::runningApplicationWithProcessIdentifier(pid.try_into().ok()?)
        }

        /// One focus hop. While it lives, the user's input is held; [`Hop::restore`], or
        /// dropping it on any early return, reactivates the app that was active, replays the
        /// user's held events in order (each where their pointer was at the time), puts the
        /// cursor where they moved it and stops holding.
        struct Hop {
            hold: Option<HoldInput>,
            game_pid: i32,
            /// The active app before the hop.
            prev: Option<Retained<NSRunningApplication>>,
            /// The app whose window was in front before the hop, if not `prev` or the game
            /// (`prev` then has no window in front, e.g. Finder showing only the desktop).
            prev_front: Option<Retained<NSRunningApplication>>,
            home: CGPoint,
            activated: bool,
            moved_cursor: bool,
        }

        impl Hop {
            fn start(game_pid: i32) -> Result<Self, String> {
                let home = cursor().ok_or("Couldn't read the mouse position.")?;
                let hold = HoldInput::start()?;
                let prev = active_pid().and_then(|p| running(p.into()));
                let prev_pid = prev.as_ref().map(|a| i64::from(a.processIdentifier()));
                let prev_front = front_window_pid()
                    .filter(|&p| Some(p) != prev_pid && p != i64::from(game_pid))
                    .and_then(running);
                let hop = Self {
                    hold: Some(hold),
                    game_pid,
                    prev,
                    prev_front,
                    home,
                    activated: false,
                    moved_cursor: false,
                };
                // Input from before the tap was in place wasn't held: a button or key pressed
                // then is still down. Check again now that it is (dropping the hop replays
                // anything held meanwhile; nothing has changed yet).
                if !no_buttons_or_keys_down() {
                    return Err(USER_BUSY_ERR.into());
                }
                Ok(hop)
            }

            fn prev_pid(&self) -> Option<i32> {
                self.prev.as_ref().map(|a| a.processIdentifier())
            }

            fn activate(&mut self, game: &NSRunningApplication, done: impl Fn() -> bool) -> bool {
                self.activated = true;
                activate(game, done)
            }

            fn post(&mut self, ty: CGEventType, at: CGPoint) -> Result<(), String> {
                self.moved_cursor = true;
                post_mouse(ty, at)
            }

            /// End the hop (see [`Hop`]); returns where the cursor was put.
            fn restore(&mut self) -> CGPoint {
                let Some(hold) = self.hold.take() else {
                    return self.home;
                };
                // Back to the user's apps, still holding their input. Their held events may
                // only be replayed once the game isn't the active app any more (or if it was
                // never activated): replaying them into the game would type and click in it.
                let mut safe = !self.activated;
                if self.activated {
                    let game = self.game_pid;
                    let usable = |a: &&Retained<NSRunningApplication>| {
                        !a.isTerminated() && a.processIdentifier() != game
                    };
                    // First the app whose window was in front, so the game's window doesn't
                    // stay on top of the user's when their active app has none in front.
                    if let Some(front) = self.prev_front.as_ref().filter(usable) {
                        let p = front.processIdentifier();
                        activate(front, || active_pid() == Some(p));
                    }
                    if let Some(prev) = self.prev.as_ref().filter(usable) {
                        let p = prev.processIdentifier();
                        activate(prev, || active_pid() == Some(p));
                    }
                    // Nothing to go back to (nothing was active, the app quit, activation was
                    // refused): the game stays active, so nothing is replayed into it.
                    safe = active_pid().is_some_and(|p| p != game);
                }
                let at = |(dx, dy): (f64, f64)| CGPoint::new(self.home.x + dx, self.home.y + dy);
                // The cursor goes where the user moved it before the hold ends, so their next
                // moves carry on from there.
                let moved = hold.moved();
                if self.moved_cursor || moved != (0.0, 0.0) {
                    let _ = post_mouse(CGEventType::MouseMoved, at(moved));
                }
                let held = hold.finish();
                if safe {
                    for (HeldEvent(ev), by) in &held.events {
                        post_marked(ev, Some(at(*by)));
                    }
                }
                let end = at(held.moved);
                if (safe && !held.events.is_empty()) || held.moved != moved {
                    let _ = post_mouse(CGEventType::MouseMoved, end);
                }
                end
            }
        }

        impl Drop for Hop {
            fn drop(&mut self) {
                self.restore();
            }
        }

        struct Info {
            id: u32,
            pid: i64,
            owner: String,
            layer: i64,
            alpha: f64,
            bounds: CGRect,
        }

        fn windows(option: u32, relative_to: u32) -> Vec<Info> {
            let Some(ids) = create_window_list(option, relative_to) else {
                return Vec::new();
            };
            let Some(descs) = create_description_from_array(ids) else {
                return Vec::new();
            };
            descs
                .iter()
                .filter_map(|d| {
                    // SAFETY: the kCGWindow* keys are valid static CFStrings.
                    let get =
                        |key: CFStringRef| d.find(unsafe { CFString::wrap_under_get_rule(key) });
                    let num = |key| get(key).and_then(|v| v.downcast::<CFNumber>());
                    // SAFETY: as above.
                    unsafe {
                        Some(Info {
                            id: num(kCGWindowNumber)?.to_i64()? as u32,
                            pid: num(kCGWindowOwnerPID).and_then(|n| n.to_i64()).unwrap_or(0),
                            owner: get(kCGWindowOwnerName)
                                .and_then(|v| v.downcast::<CFString>())
                                .map(|s| s.to_string())
                                .unwrap_or_default(),
                            layer: num(kCGWindowLayer).and_then(|n| n.to_i64()).unwrap_or(0),
                            alpha: num(kCGWindowAlpha).and_then(|n| n.to_f64()).unwrap_or(1.0),
                            bounds: get(kCGWindowBounds)
                                .and_then(|v| v.downcast::<CFDictionary>())
                                .and_then(|b| CGRect::from_dict_representation(&b))?,
                        })
                    }
                })
                .collect()
        }

        fn is_game(owner: &str) -> bool {
            let o = owner.to_ascii_lowercase().replace(' ', "");
            o == "shoptitans" || o == "shoptitan"
        }

        /// `b` covers a whole display exactly: a fullscreen window, which has no title bar.
        fn fills_a_display(b: &CGRect) -> bool {
            let near = |a: f64, b: f64| (a - b).abs() < 1.0;
            CGDisplay::active_displays()
                .unwrap_or_default()
                .into_iter()
                .map(|id| CGDisplay::new(id).bounds())
                .any(|d| {
                    near(d.origin.x, b.origin.x)
                        && near(d.origin.y, b.origin.y)
                        && near(d.size.width, b.size.width)
                        && near(d.size.height, b.size.height)
                })
        }

        pub struct Window {
            id: u32,
            /// When the bot last clicked, and where it left the pointer.
            bot_input_at: Option<(Instant, CGPoint)>,
            user_input_at: Cell<Option<Instant>>,
        }

        impl Window {
            pub fn attach(_mode: PlayMode) -> Result<Self, String> {
                let game = windows(
                    kCGWindowListOptionAll | kCGWindowListExcludeDesktopElements,
                    kCGNullWindowID,
                )
                .into_iter()
                .filter(|w| w.layer == 0 && is_game(&w.owner))
                .max_by(|a, b| {
                    let area = |w: &Info| w.bounds.size.width * w.bounds.size.height;
                    area(a).total_cmp(&area(b))
                })
                .ok_or(NOT_RUNNING)?;
                Ok(Self {
                    id: game.id,
                    bot_input_at: None,
                    user_input_at: Cell::new(None),
                })
            }

            fn info(&self) -> Result<Info, String> {
                windows(kCGWindowListOptionIncludingWindow, self.id)
                    .into_iter()
                    .find(|w| w.id == self.id)
                    .ok_or_else(|| GAME_CLOSED.to_string())
            }

            /// Client area in global points: the window minus its title bar, unless it fills a
            /// display (fullscreen). Global y can be negative (a display above the main one),
            /// so where the window starts says nothing by itself.
            fn client_bounds(&self) -> Result<CGRect, String> {
                let mut b = self.info()?.bounds;
                if !fills_a_display(&b) {
                    b.origin.y += TITLE_BAR;
                    b.size.height = (b.size.height - TITLE_BAR).max(0.0);
                }
                Ok(b)
            }

            pub fn is_open(&self) -> bool {
                self.info().is_ok()
            }

            pub fn client_size(&self) -> Result<(u32, u32), String> {
                let b = self.client_bounds()?;
                Ok((b.size.width as u32, b.size.height as u32))
            }

            pub fn capture(&mut self) -> Result<Frame, String> {
                let bounds = self.client_bounds()?;
                let image = create_image(
                    bounds,
                    kCGWindowListOptionIncludingWindow,
                    self.id,
                    kCGWindowImageBoundsIgnoreFraming | kCGWindowImageNominalResolution,
                )
                .ok_or(
                    "Couldn't capture Shop Titans. Allow coinKeeper under System Settings > \
                    Privacy & Security > Screen Recording.",
                )?;
                if image.bits_per_pixel() != 32 {
                    return Err("Unsupported screen pixel format.".into());
                }
                let (w, h, stride) = (image.width(), image.height(), image.bytes_per_row());
                let data = image.data();
                let bytes = data.bytes();
                let mut rgba = Vec::with_capacity(w * h * 4);
                for row in 0..h {
                    for px in bytes[row * stride..][..w * 4].as_chunks::<4>().0 {
                        rgba.extend_from_slice(&[px[2], px[1], px[0], 255]);
                    }
                }
                Ok(Frame {
                    width: w as u32,
                    height: h as u32,
                    rgba,
                })
            }

            /// Brief focus hop (see [`background_supported`] and [`Hop`]).
            pub fn background_click(
                &mut self,
                x: u32,
                y: u32,
                guard: &mut Guard,
            ) -> Result<(), String> {
                let deadline = Instant::now() + BACKGROUND_STILL_WAIT;
                loop {
                    guard.cancelled()?;
                    if input_still() {
                        break;
                    }
                    if Instant::now() >= deadline {
                        return Err(USER_BUSY_ERR.into());
                    }
                    std::thread::sleep(Duration::from_millis(15));
                }
                // Activating a game on another Space (or minimized) would switch Spaces.
                let on_screen = windows(kCGWindowListOptionOnScreenOnly, kCGNullWindowID)
                    .iter()
                    .any(|w| w.id == self.id);
                if !on_screen {
                    return Err(
                        "Shop Titans isn't on your current desktop. Keep its window on \
                         this Space (other windows may cover it) or use Idle mode."
                            .into(),
                    );
                }
                // The wait can be long: last look before the hop.
                guard.confirm(|| self.capture())?;
                let b = self.client_bounds()?;
                let pt = CGPoint::new(b.origin.x + x as f64, b.origin.y + y as f64);
                let pid = self.info()?.pid as i32;
                let game = NSRunningApplication::runningApplicationWithProcessIdentifier(pid)
                    .ok_or(GAME_CLOSED)?;
                // HID clicks land on whatever is on top: click only once the game is the
                // active app and it's what's under the point.
                let id = self.id;
                let on_top = || active_pid() == Some(pid) && !covered(id, pid.into(), pt);
                let mut hop = Hop::start(pid)?;
                let already = hop.prev_pid() == Some(pid) && on_top();
                if !already && !hop.activate(&game, on_top) {
                    return Err(
                        "Shop Titans didn't come to the front in time, so the click was skipped."
                            .into(),
                    );
                }
                // Unity acts on a click only after a move, and wants the activation a frame
                // before the press; press and release go in different frames.
                hop.post(CGEventType::MouseMoved, pt)?;
                std::thread::sleep(FRAME);
                guard.cancelled()?;
                hop.post(CGEventType::LeftMouseDown, pt)?;
                std::thread::sleep(2 * FRAME);
                hop.post(CGEventType::LeftMouseUp, pt)?;
                std::thread::sleep(FRAME);
                let at = hop.restore();
                self.bot_input_at = Some((Instant::now(), at));
                Ok(())
            }

            pub fn real_click(&mut self, x: u32, y: u32, guard: &mut Guard) -> Result<(), String> {
                guard.confirm(|| self.capture())?;
                let b = self.client_bounds()?;
                let pt = CGPoint::new(b.origin.x + x as f64, b.origin.y + y as f64);
                let pid = self.info()?.pid;
                // What to put back if the click is called off at the last moment.
                let home = cursor();
                let mut prev = None;
                // If something covers the spot, bring the game to the front first.
                if covered(self.id, pid, pt) {
                    prev = active_pid()
                        .filter(|&p| i64::from(p) != pid)
                        .and_then(|p| running(p.into()));
                    set_frontmost(pid, Duration::from_secs(2));
                    std::thread::sleep(Duration::from_millis(300));
                    if covered(self.id, pid, pt) {
                        return Err("Another window is covering Shop Titans.".into());
                    }
                }
                let post = |ty: CGEventType, at: CGPoint| -> Result<(), String> {
                    let src = CGEventSource::new(CGEventSourceStateID::HIDSystemState)
                        .map_err(|_| "Couldn't create a mouse event source.")?;
                    let ev = CGEvent::new_mouse_event(src, ty, at, CGMouseButton::Left).map_err(
                        |_| {
                            "Couldn't create a mouse event. Allow coinKeeper under \
                                  System Settings > Privacy & Security > Accessibility."
                        },
                    )?;
                    ev.post(CGEventTapLocation::HID);
                    Ok(())
                };
                post(CGEventType::MouseMoved, pt)?;
                std::thread::sleep(Duration::from_millis(30));
                // Bringing the game forward can take a while: last chance to call the click
                // off. Then the app that was active comes back and so does the cursor.
                if let Err(e) = guard.cancelled() {
                    if let Some(prev) = prev.filter(|a| !a.isTerminated()) {
                        let p = prev.processIdentifier();
                        activate(&prev, || active_pid() == Some(p));
                    }
                    if let Some(home) = home {
                        post(CGEventType::MouseMoved, home)?;
                        // That move was the bot, not the user.
                        self.bot_input_at = Some((Instant::now(), home));
                    }
                    return Err(e);
                }
                post(CGEventType::LeftMouseDown, pt)?;
                std::thread::sleep(Duration::from_millis(60));
                post(CGEventType::LeftMouseUp, pt)?;
                self.bot_input_at = Some((Instant::now(), pt));
                Ok(())
            }

            pub fn user_idle_for(&self) -> Duration {
                // SAFETY: plain query; 1 = HID system state, !0 = any input event.
                let secs = unsafe { CGEventSourceSecondsSinceLastEventType(1, !0) };
                if !secs.is_finite() || secs < 0.0 {
                    return Duration::MAX;
                }
                let now = Instant::now();
                let last_input = now
                    .checked_sub(Duration::from_secs_f64(secs))
                    .unwrap_or(now);
                // Input up to shortly after our own click is ours, unless the pointer has since
                // moved away from where the bot left it (the user is back).
                let pointer = CGEventSource::new(CGEventSourceStateID::HIDSystemState)
                    .ok()
                    .and_then(|src| CGEvent::new(src).ok())
                    .map(|e| e.location());
                let ours = self.bot_input_at.is_some_and(|(t, at)| {
                    last_input <= t + Duration::from_millis(250)
                        && pointer
                            .is_none_or(|p| (p.x - at.x).abs() < 2.0 && (p.y - at.y).abs() < 2.0)
                });
                if !ours {
                    self.user_input_at.set(Some(last_input));
                }
                self.user_input_at
                    .get()
                    .map_or(Duration::MAX, |t| now.saturating_duration_since(t))
            }
        }
    }

    #[cfg(not(any(windows, target_os = "linux", target_os = "macos")))]
    mod imp {
        use super::{Frame, Guard};
        use crate::types::PlayMode;
        use std::time::Duration;

        const UNSUPPORTED: &str = "coinKeeper can't control games on this operating system.";

        pub fn background_supported() -> Result<(), String> {
            Err(UNSUPPORTED.into())
        }

        pub fn background_style() -> super::BackgroundStyle {
            super::BackgroundStyle::Seamless
        }

        pub struct Window;

        impl Window {
            pub fn attach(_mode: PlayMode) -> Result<Self, String> {
                Err(UNSUPPORTED.into())
            }
            pub fn is_open(&self) -> bool {
                false
            }
            pub fn client_size(&self) -> Result<(u32, u32), String> {
                Err(UNSUPPORTED.into())
            }
            pub fn capture(&mut self) -> Result<Frame, String> {
                Err(UNSUPPORTED.into())
            }
            pub fn background_click(
                &mut self,
                _x: u32,
                _y: u32,
                _guard: &mut Guard,
            ) -> Result<(), String> {
                Err(UNSUPPORTED.into())
            }
            pub fn real_click(
                &mut self,
                _x: u32,
                _y: u32,
                _guard: &mut Guard,
            ) -> Result<(), String> {
                Err(UNSUPPORTED.into())
            }
            pub fn user_idle_for(&self) -> Duration {
                Duration::MAX
            }
        }
    }
}
