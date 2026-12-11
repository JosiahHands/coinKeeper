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

pub mod screen {
    //! See the game window and click on it, in Background or Idle mode.
    //!
    //! - **Background** never moves the user's mouse or changes which window has focus.
    //!   Windows: Windows Graphics Capture + window messages posted to the game.
    //!   Linux X11: XComposite + `XSendEvent`. macOS and Wayland: not possible, see
    //!   [`background_supported`].
    //! - **Idle** uses the real mouse (brings the game to the front, moves the cursor, clicks) on
    //!   every OS, and reports [`Screen::user_active`] so the bot can pause while the user is
    //!   at the PC.
    //!
    //! All coordinates are pixels relative to the game window's client area (no title bar or
    //! borders), the same space as [`Frame`].

    use crate::types::PlayMode;
    use std::time::Duration;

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
        imp::background_supported()?;
        // Tested live on Windows: capture works, but Shop Titans' Unity Input System ignores
        // clicks posted to it while it isn't the focused app (see tests/tests.rs). Re-enable
        // this mode once a click method that doesn't steal focus is proven.
        Err(BACKGROUND_CLICKS_IGNORED.into())
    }

    /// Why Background mode is greyed out even where the OS could support it.
    pub const BACKGROUND_CLICKS_IGNORED: &str = "Not available yet: Shop Titans ignores clicks \
     sent to it while it's in the background. Use Idle mode, which plays while you're away.";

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

        /// Left-click at client coordinates. Background: posted to the game, the real mouse and
        /// focus are untouched; refuses with [`POINTER_ON_GAME`] while the user's pointer is on the
        /// game. Idle: real mouse; refuses with [`USER_ACTIVE_ERR`] while [`Self::user_active`]
        /// so the bot never fights the user for the mouse.
        ///
        /// Known limit (Windows, Shop Titans build 26902291): the game's Unity Input System
        /// ignores posted clicks while it isn't the focused app, so Background clicks are
        /// delivered but have no effect. See `background_click_registers` in `tests/tests.rs`.
        pub fn click(&mut self, x: u32, y: u32) -> Result<(), String> {
            let (w, h) = self.win.client_size()?;
            if x >= w || y >= h {
                return Err(format!(
                    "click ({x}, {y}) is outside the {w}x{h} game window"
                ));
            }
            match self.mode {
                PlayMode::Background => self.win.post_click(x, y),
                PlayMode::Idle => {
                    if self.user_active() {
                        return Err(USER_ACTIVE_ERR.into());
                    }
                    self.win.real_click(x, y)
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

    /// Background click refused because the user's pointer is over the game window.
    pub const POINTER_ON_GAME: &str = "Waiting: move your mouse off the Shop Titans window so background clicks can't land under it.";

    #[cfg(windows)]
    mod imp {
        use super::{Frame, GAME_CLOSED, NOT_RUNNING, POINTER_ON_GAME};
        use crate::types::PlayMode;
        use std::cell::Cell;
        use std::time::{Duration, Instant};
        use windows::Graphics::Capture::{
            Direct3D11CaptureFrame, Direct3D11CaptureFramePool, GraphicsCaptureItem,
            GraphicsCaptureSession,
        };
        use windows::Graphics::DirectX::Direct3D11::IDirect3DDevice;
        use windows::Graphics::DirectX::DirectXPixelFormat;
        use windows::Graphics::SizeInt32;
        use windows::Win32::Foundation::{CloseHandle, HMODULE, HWND, LPARAM, POINT, RECT, WPARAM};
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
        use windows::Win32::Graphics::Gdi::{ClientToScreen, MapWindowPoints};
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
            GetLastInputInfo, INPUT, INPUT_0, INPUT_MOUSE, LASTINPUTINFO, MOUSEEVENTF_LEFTDOWN,
            MOUSEEVENTF_LEFTUP, MOUSEINPUT, SendInput,
        };
        use windows::Win32::UI::WindowsAndMessaging::{
            BringWindowToTop, CWP_SKIPDISABLED, CWP_SKIPINVISIBLE, CWP_SKIPTRANSPARENT,
            ChildWindowFromPointEx, EnumWindows, GA_ROOT, GW_OWNER, GetAncestor, GetClassNameW,
            GetClientRect, GetCursorPos, GetForegroundWindow, GetWindow, GetWindowThreadProcessId,
            HWND_BOTTOM, IsIconic, IsWindow, IsWindowVisible, PostMessageW, SW_RESTORE,
            SW_SHOWNOACTIVATE, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE, SetCursorPos,
            SetForegroundWindow, SetWindowPos, ShowWindow, WM_LBUTTONDOWN, WM_LBUTTONUP,
            WM_MOUSEMOVE, WindowFromPoint,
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

        pub struct Window {
            /// `HWND` as an integer so `Window` is `Send`.
            hwnd: isize,
            capture: Option<Capture>,
            last_frame: Option<Frame>,
            /// Tick right after our own last real click (Idle mode), and where we left the cursor.
            bot_input_tick: Option<(u32, (i32, i32))>,
            /// Last tick we saw that was the user's, not ours.
            user_input_tick: Cell<u32>,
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
                    last_frame: None,
                    bot_input_tick: None,
                    user_input_tick: Cell::new(last_input_tick()),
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
                    self.capture = Some(Capture::new(hwnd).map_err(|e| {
                        format!("Couldn't start capturing the Shop Titans window: {e}")
                    })?);
                }
                let crop = self.client_in_capture()?;
                let cap = self.capture.as_mut().expect("capture was just created");
                match cap.grab(crop) {
                    Ok(Some(frame)) => {
                        self.last_frame = Some(Frame {
                            width: frame.width,
                            height: frame.height,
                            rgba: frame.rgba.clone(),
                        });
                        Ok(frame)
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
                        // Drop the session so the next call starts a fresh one.
                        self.capture = None;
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

            pub fn post_click(&mut self, x: u32, y: u32) -> Result<(), String> {
                let _dpi = DpiScope::new();
                let hwnd = self.hwnd();
                // Shop Titans (Unity Input System) was seen applying a window-message button press
                // at the *real* pointer position when the pointer is over the game. Never risk
                // clicking whatever the user is hovering.
                let mut cursor = POINT::default();
                // SAFETY: plain queries with a valid out-pointer.
                let hovering = unsafe {
                    GetCursorPos(&mut cursor).is_ok()
                        && GetAncestor(WindowFromPoint(cursor), GA_ROOT) == hwnd
                };
                if hovering {
                    return Err(POINTER_ON_GAME.into());
                }
                // SAFETY: valid window handle.
                if unsafe { IsIconic(hwnd) }.as_bool() {
                    restore_quietly(hwnd);
                }
                // Post to whichever child window is under the point (Unity uses the top level).
                let mut pt = POINT {
                    x: x as i32,
                    y: y as i32,
                };
                // SAFETY: valid window; MapWindowPoints converts one point in place.
                let target = unsafe {
                    let child = ChildWindowFromPointEx(
                        hwnd,
                        pt,
                        CWP_SKIPINVISIBLE | CWP_SKIPDISABLED | CWP_SKIPTRANSPARENT,
                    );
                    if !child.is_invalid() && child != hwnd {
                        MapWindowPoints(Some(hwnd), Some(child), std::slice::from_mut(&mut pt));
                        child
                    } else {
                        hwnd
                    }
                };
                let lp = LPARAM((((pt.y as u32 & 0xffff) << 16) | (pt.x as u32 & 0xffff)) as isize);
                let post = |msg, wp: usize| {
                    // SAFETY: posting plain mouse messages with by-value parameters.
                    unsafe { PostMessageW(Some(target), msg, WPARAM(wp), lp) }
                        .map_err(|e| format!("Couldn't send a click to Shop Titans: {e}"))
                };
                post(WM_MOUSEMOVE, 0)?;
                std::thread::sleep(Duration::from_millis(30));
                post(WM_LBUTTONDOWN, MK_LBUTTON)?;
                std::thread::sleep(Duration::from_millis(60));
                post(WM_LBUTTONUP, 0)?;
                Ok(())
            }

            pub fn real_click(&mut self, x: u32, y: u32) -> Result<(), String> {
                let _dpi = DpiScope::new();
                let hwnd = self.hwnd();
                if !self.is_open() {
                    return Err(GAME_CLOSED.into());
                }
                bring_to_front(hwnd);
                let mut pt = POINT {
                    x: x as i32,
                    y: y as i32,
                };
                // SAFETY: valid window handle and point; input structs are fully initialised.
                unsafe {
                    let _ = ClientToScreen(hwnd, &mut pt);
                    // Never click another app: the game must be what's under the point.
                    if GetAncestor(WindowFromPoint(pt), GA_ROOT) != hwnd {
                        return Err("Another window is covering Shop Titans.".into());
                    }
                    SetCursorPos(pt.x, pt.y).map_err(|e| e.to_string())?;
                    std::thread::sleep(Duration::from_millis(30));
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

        /// Idle mode: restore and focus the game. Windows only lets the foreground thread change
        /// focus, so briefly share its input state.
        fn bring_to_front(hwnd: HWND) {
            // SAFETY: valid handles; thread input is detached again before returning.
            unsafe {
                if IsIconic(hwnd).as_bool() {
                    let _ = ShowWindow(hwnd, SW_RESTORE);
                }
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
            std::thread::sleep(Duration::from_millis(150));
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

        /// A Windows Graphics Capture session on the game window.
        struct Capture {
            device: ID3D11Device,
            context: ID3D11DeviceContext,
            d3d: IDirect3DDevice,
            pool: Direct3D11CaptureFramePool,
            session: GraphicsCaptureSession,
            size: SizeInt32,
            staging: Option<(ID3D11Texture2D, u32, u32)>,
        }

        impl Drop for Capture {
            fn drop(&mut self) {
                let _ = self.session.Close();
                let _ = self.pool.Close();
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
                    size,
                    staging: None,
                })
            }

            /// Newest frame, or `None` if the window hasn't changed since the last one.
            fn grab(&mut self, crop: RECT) -> windows::core::Result<Option<Frame>> {
                // Drain the queue and keep the newest frame...
                let mut latest = None;
                while let Ok(f) = self.pool.TryGetNextFrame() {
                    if let Some(old) = latest.replace(f) {
                        let _ = Direct3D11CaptureFrame::Close(&old);
                    }
                }
                // ...then give a fresh one a moment to arrive (the queue may have been full and
                // stale). Wait longer if we have nothing at all, e.g. right after starting.
                let wait = if latest.is_some() { 60 } else { 1500 };
                let deadline = Instant::now() + Duration::from_millis(wait);
                while Instant::now() < deadline {
                    if let Ok(f) = self.pool.TryGetNextFrame() {
                        if let Some(old) = latest.replace(f) {
                            let _ = old.Close();
                        }
                        break;
                    }
                    std::thread::sleep(Duration::from_millis(4));
                }
                let Some(frame) = latest else {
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
                    let dst = &mut rgba[row * w as usize * 4..][..w as usize * 4];
                    for (d, s) in dst
                        .as_chunks_mut::<4>()
                        .0
                        .iter_mut()
                        .zip(src.as_chunks::<4>().0)
                    {
                        d.copy_from_slice(&[s[2], s[1], s[0], 255]);
                    }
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
        use super::{Frame, GAME_CLOSED, NOT_RUNNING};
        use crate::types::PlayMode;
        use std::cell::Cell;
        use std::time::{Duration, Instant};
        use x11rb::connection::{Connection, RequestConnection as _};
        use x11rb::protocol::composite::{self, ConnectionExt as _, Redirect};
        use x11rb::protocol::screensaver::ConnectionExt as _;
        use x11rb::protocol::xproto::{
            AtomEnum, BUTTON_PRESS_EVENT, BUTTON_RELEASE_EVENT, ButtonPressEvent,
            ClientMessageEvent, ConnectionExt as _, EventMask, ImageFormat, ImageOrder, KeyButMask,
            MOTION_NOTIFY_EVENT, MapState, Motion, MotionNotifyEvent,
        };
        use x11rb::protocol::xtest::ConnectionExt as _;
        use x11rb::rust_connection::RustConnection;
        use x11rb::wrapper::ConnectionExt as _;
        use x11rb::{CURRENT_TIME, NONE};

        type XResult<T> = Result<T, Box<dyn std::error::Error>>;

        fn is_wayland() -> bool {
            std::env::var_os("WAYLAND_DISPLAY").is_some_and(|v| !v.is_empty())
                || std::env::var("XDG_SESSION_TYPE")
                    .is_ok_and(|v| v.eq_ignore_ascii_case("wayland"))
        }

        pub fn background_supported() -> Result<(), String> {
            if is_wayland() {
                return Err(
                    "Background mode needs an X11 session: Wayland doesn't let one app \
                        see or click another app's window. Log in with an X11 (Xorg) session, \
                        or use Idle mode."
                        .into(),
                );
            }
            let (conn, _) = x11rb::connect(None)
                .map_err(|e| format!("Background mode needs an X11 display ({e})."))?;
            match conn.extension_information(composite::X11_EXTENSION_NAME) {
                Ok(Some(_)) => Ok(()),
                _ => Err(
                    "Background mode needs the X Composite extension, which this X server \
                      doesn't have. Use Idle mode."
                        .into(),
                ),
            }
        }

        pub struct Window {
            conn: RustConnection,
            root: u32,
            win: u32,
            composited: bool,
            /// When the bot last clicked, and where it left the pointer (root coordinates).
            bot_input_at: Option<(Instant, (i16, i16))>,
            user_input_at: Cell<Option<Instant>>,
        }

        impl Window {
            pub fn attach(mode: PlayMode) -> Result<Self, String> {
                let (conn, screen) = x11rb::connect(None).map_err(|e| {
                format!(
                    "Couldn't connect to the X11 display ({e}). coinKeeper needs X11 or XWayland."
                )
            })?;
                let root = conn.setup().roots[screen].root;
                let win = find_game_window(&conn, root).ok_or(NOT_RUNNING)?;
                // Composite keeps an off-screen copy of the window so it can be read while
                // covered. Automatic redirection is invisible to the user.
                let composited = conn
                    .extension_information(composite::X11_EXTENSION_NAME)
                    .ok()
                    .flatten()
                    .is_some()
                    && conn.composite_query_version(0, 4).is_ok()
                    && conn
                        .composite_redirect_window(win, Redirect::AUTOMATIC)
                        .is_ok();
                if mode == PlayMode::Background && !composited {
                    return Err("Couldn't set up background capture (X Composite).".into());
                }
                let _ = conn.flush();
                Ok(Self {
                    conn,
                    root,
                    win,
                    composited,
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

            pub fn post_click(&mut self, x: u32, y: u32) -> Result<(), String> {
                self.try_post_click(x, y)
                    .map_err(|e| format!("Couldn't send a click to Shop Titans: {e}"))
            }

            fn try_post_click(&mut self, x: u32, y: u32) -> XResult<()> {
                let (root_x, root_y) = self.to_root(x, y)?;
                let (event_x, event_y) = (x as i16, y as i16);
                let motion = MotionNotifyEvent {
                    response_type: MOTION_NOTIFY_EVENT,
                    detail: Motion::NORMAL,
                    sequence: 0,
                    time: CURRENT_TIME,
                    root: self.root,
                    event: self.win,
                    child: NONE,
                    root_x,
                    root_y,
                    event_x,
                    event_y,
                    state: KeyButMask::default(),
                    same_screen: true,
                };
                self.conn
                    .send_event(true, self.win, EventMask::POINTER_MOTION, motion)?;
                let mut button = ButtonPressEvent {
                    response_type: BUTTON_PRESS_EVENT,
                    detail: 1,
                    sequence: 0,
                    time: CURRENT_TIME,
                    root: self.root,
                    event: self.win,
                    child: NONE,
                    root_x,
                    root_y,
                    event_x,
                    event_y,
                    state: KeyButMask::default(),
                    same_screen: true,
                };
                self.conn
                    .send_event(true, self.win, EventMask::BUTTON_PRESS, button)?;
                self.conn.flush()?;
                std::thread::sleep(Duration::from_millis(60));
                button.response_type = BUTTON_RELEASE_EVENT;
                button.state = KeyButMask::BUTTON1;
                self.conn
                    .send_event(true, self.win, EventMask::BUTTON_RELEASE, button)?;
                self.conn.flush()?;
                Ok(())
            }

            pub fn real_click(&mut self, x: u32, y: u32) -> Result<(), String> {
                self.try_real_click(x, y)
                    .map_err(|e| format!("Couldn't click Shop Titans: {e}"))
            }

            fn try_real_click(&mut self, x: u32, y: u32) -> XResult<()> {
                // Ask the window manager to raise and focus the game.
                let active = self
                    .conn
                    .intern_atom(false, b"_NET_ACTIVE_WINDOW")?
                    .reply()?
                    .atom;
                let msg =
                    ClientMessageEvent::new(32, self.win, active, [2u32, CURRENT_TIME, 0, 0, 0]);
                self.conn.send_event(
                    false,
                    self.root,
                    EventMask::SUBSTRUCTURE_REDIRECT | EventMask::SUBSTRUCTURE_NOTIFY,
                    msg,
                )?;
                self.conn.flush()?;
                std::thread::sleep(Duration::from_millis(150));
                // XTEST clicks land on whatever is on top, so only click once the game really is
                // the active window.
                let now_active = self
                    .conn
                    .get_property(false, self.root, active, AtomEnum::WINDOW, 0, 1)?
                    .reply()?
                    .value32()
                    .and_then(|mut v| v.next());
                if now_active != Some(self.win) {
                    return Err(
                        "Shop Titans didn't come to the front, so the click was skipped".into(),
                    );
                }
                let (rx, ry) = self.to_root(x, y)?;
                self.conn.xtest_fake_input(
                    MOTION_NOTIFY_EVENT,
                    0,
                    CURRENT_TIME,
                    self.root,
                    rx,
                    ry,
                    0,
                )?;
                self.conn.flush()?;
                std::thread::sleep(Duration::from_millis(30));
                self.conn.xtest_fake_input(
                    BUTTON_PRESS_EVENT,
                    1,
                    CURRENT_TIME,
                    self.root,
                    0,
                    0,
                    0,
                )?;
                self.conn.flush()?;
                std::thread::sleep(Duration::from_millis(60));
                self.conn.xtest_fake_input(
                    BUTTON_RELEASE_EVENT,
                    1,
                    CURRENT_TIME,
                    self.root,
                    0,
                    0,
                    0,
                )?;
                self.conn.sync()?;
                self.bot_input_at = Some((Instant::now(), (rx, ry)));
                Ok(())
            }

            pub fn user_idle_for(&self) -> Duration {
                let Some(idle) = self
                    .conn
                    .screensaver_query_info(self.root)
                    .ok()
                    .and_then(|c| c.reply().ok())
                    .map(|r| Duration::from_millis(r.ms_since_user_input as u64))
                else {
                    return Duration::MAX;
                };
                let now = Instant::now();
                let last_input = now.checked_sub(idle).unwrap_or(now);
                // Input up to shortly after our own click is ours, unless the pointer has since
                // moved away from where the bot left it (the user is back).
                let pointer = self
                    .conn
                    .query_pointer(self.root)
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
            candidates.into_iter().find(|&w| is_game_window(conn, w))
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
        use super::{Frame, GAME_CLOSED, NOT_RUNNING};
        use crate::types::PlayMode;
        use core_foundation::base::{CFType, TCFType};
        use core_foundation::dictionary::CFDictionary;
        use core_foundation::number::CFNumber;
        use core_foundation::string::{CFString, CFStringRef};
        use core_graphics::event::{CGEvent, CGEventTapLocation, CGEventType, CGMouseButton};
        use core_graphics::event_source::{CGEventSource, CGEventSourceStateID};
        use core_graphics::geometry::{CGPoint, CGRect};
        use core_graphics::window::{
            create_description_from_array, create_image, create_window_list, kCGNullWindowID,
            kCGWindowBounds, kCGWindowImageBoundsIgnoreFraming, kCGWindowImageNominalResolution,
            kCGWindowLayer, kCGWindowListExcludeDesktopElements, kCGWindowListOptionAll,
            kCGWindowListOptionIncludingWindow, kCGWindowListOptionOnScreenAboveWindow,
            kCGWindowNumber, kCGWindowOwnerName, kCGWindowOwnerPID,
        };
        use std::cell::Cell;
        use std::time::{Duration, Instant};

        /// Height of a standard macOS title bar in points; Unity windows have one unless
        /// fullscreen.
        const TITLE_BAR: f64 = 28.0;

        unsafe extern "C" {
            fn CGEventSourceSecondsSinceLastEventType(state: i32, event_type: u32) -> f64;
        }

        pub fn background_supported() -> Result<(), String> {
            Err(
                "Background mode isn't available on macOS: macOS can't click a window without \
             moving your mouse. Use Idle mode, which plays while you're away."
                    .into(),
            )
        }

        struct Info {
            id: u32,
            pid: i64,
            owner: String,
            layer: i64,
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
                    let num = |key| {
                        get(key)
                            .and_then(|v| v.downcast::<CFNumber>())
                            .and_then(|n| n.to_i64())
                    };
                    // SAFETY: as above.
                    unsafe {
                        Some(Info {
                            id: num(kCGWindowNumber)? as u32,
                            pid: num(kCGWindowOwnerPID).unwrap_or(0),
                            owner: get(kCGWindowOwnerName)
                                .and_then(|v| v.downcast::<CFString>())
                                .map(|s| s.to_string())
                                .unwrap_or_default(),
                            layer: num(kCGWindowLayer).unwrap_or(0),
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

            /// Client area in global points: the window minus its title bar (heuristic: a window
            /// that starts at the top of a display is treated as fullscreen).
            fn client_bounds(&self) -> Result<CGRect, String> {
                let mut b = self.info()?.bounds;
                if b.origin.y > 0.0 {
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

            pub fn post_click(&mut self, _x: u32, _y: u32) -> Result<(), String> {
                background_supported()
            }

            pub fn real_click(&mut self, x: u32, y: u32) -> Result<(), String> {
                let b = self.client_bounds()?;
                let pt = CGPoint::new(b.origin.x + x as f64, b.origin.y + y as f64);
                // If another window covers the spot, bring the game to the front first.
                let covered = windows(kCGWindowListOptionOnScreenAboveWindow, self.id)
                    .iter()
                    .any(|w| w.layer == 0 && w.bounds.contains(&pt));
                if covered {
                    let pid = self.info()?.pid;
                    // Don't block on it: the first run shows an Automation permission prompt, and
                    // waiting on that would also hang Stop / closing the app.
                    if let Ok(mut child) = std::process::Command::new("osascript")
                        .arg("-e")
                        .arg(format!(
                            "tell application \"System Events\" to set frontmost of (first process \
                         whose unix id is {pid}) to true"
                        ))
                        .spawn()
                    {
                        let deadline = Instant::now() + Duration::from_secs(2);
                        while matches!(child.try_wait(), Ok(None)) && Instant::now() < deadline {
                            std::thread::sleep(Duration::from_millis(50));
                        }
                        if !matches!(child.try_wait(), Ok(Some(_))) {
                            let _ = child.kill();
                            let _ = child.wait();
                        }
                    }
                    std::thread::sleep(Duration::from_millis(300));
                    if windows(kCGWindowListOptionOnScreenAboveWindow, self.id)
                        .iter()
                        .any(|w| w.layer == 0 && w.bounds.contains(&pt))
                    {
                        return Err("Another window is covering Shop Titans.".into());
                    }
                }
                let post = |ty: CGEventType| -> Result<(), String> {
                    let src = CGEventSource::new(CGEventSourceStateID::HIDSystemState)
                        .map_err(|_| "Couldn't create a mouse event source.")?;
                    let ev = CGEvent::new_mouse_event(src, ty, pt, CGMouseButton::Left).map_err(
                        |_| {
                            "Couldn't create a mouse event. Allow coinKeeper under \
                                  System Settings > Privacy & Security > Accessibility."
                        },
                    )?;
                    ev.post(CGEventTapLocation::HID);
                    Ok(())
                };
                post(CGEventType::MouseMoved)?;
                std::thread::sleep(Duration::from_millis(30));
                post(CGEventType::LeftMouseDown)?;
                std::thread::sleep(Duration::from_millis(60));
                post(CGEventType::LeftMouseUp)?;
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

        // Silence "unused" for CFType on some SDK combinations.
        #[allow(dead_code)]
        type _Unused = CFType;
    }

    #[cfg(not(any(windows, target_os = "linux", target_os = "macos")))]
    mod imp {
        use super::Frame;
        use crate::types::PlayMode;
        use std::time::Duration;

        const UNSUPPORTED: &str = "coinKeeper can't control games on this operating system.";

        pub fn background_supported() -> Result<(), String> {
            Err(UNSUPPORTED.into())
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
            pub fn post_click(&mut self, _x: u32, _y: u32) -> Result<(), String> {
                Err(UNSUPPORTED.into())
            }
            pub fn real_click(&mut self, _x: u32, _y: u32) -> Result<(), String> {
                Err(UNSUPPORTED.into())
            }
            pub fn user_idle_for(&self) -> Duration {
                Duration::MAX
            }
        }
    }
}
