//! Live tests against a running Shop Titans. Ignored by default; run on a machine with the
//! game installed:
//!
//! ```sh
//! cargo test --test screen -- --ignored --test-threads=1 --nocapture
//! ```
//!
//! Captures are written to `target/tmp/screen/*.png` for a human to look at.

use coinkeeper::game;
use coinkeeper::screen::{self, Frame, Screen};
use coinkeeper::types::{PlayMode, Settings};
use std::path::PathBuf;
use std::time::{Duration, Instant};

fn out_dir() -> PathBuf {
    let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join("screen");
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

fn save_png(frame: &Frame, name: &str) -> PathBuf {
    let path = out_dir().join(name);
    let file = std::io::BufWriter::new(std::fs::File::create(&path).unwrap());
    let mut enc = png::Encoder::new(file, frame.width, frame.height);
    enc.set_color(png::ColorType::Rgba);
    enc.set_depth(png::BitDepth::Eight);
    enc.write_header()
        .unwrap()
        .write_image_data(&frame.rgba)
        .unwrap();
    println!("saved {}", path.display());
    path
}

/// Launch the game if needed and attach, waiting up to 3 minutes for its window.
fn attach(mode: PlayMode) -> Screen {
    if let Ok(s) = Screen::attach(mode) {
        return s;
    }
    let install = game::find(&Settings::default()).expect("Shop Titans must be installed");
    game::launch(&install).expect("launch");
    let deadline = Instant::now() + Duration::from_secs(180);
    loop {
        match Screen::attach(mode) {
            Ok(s) => return s,
            Err(e) if Instant::now() > deadline => panic!("game window never appeared: {e}"),
            Err(_) => std::thread::sleep(Duration::from_secs(2)),
        }
    }
}

/// Fraction of pixels in `rect` (x, y, w, h) that differ noticeably between two frames.
fn changed_fraction(a: &Frame, b: &Frame, (x0, y0, w, h): (u32, u32, u32, u32)) -> f64 {
    if (a.width, a.height) != (b.width, b.height) {
        return 1.0; // window was resized in between
    }
    let mut changed = 0u64;
    let mut total = 0u64;
    for y in y0..(y0 + h).min(a.height) {
        for x in x0..(x0 + w).min(a.width) {
            let (p, q) = (a.pixel(x, y).unwrap(), b.pixel(x, y).unwrap());
            let d: i32 = (0..3).map(|i| (p[i] as i32 - q[i] as i32).abs()).sum();
            changed += u64::from(d > 60);
            total += 1;
        }
    }
    changed as f64 / total.max(1) as f64
}

/// Click target and the region that should change, for the click tests. Defaults suit a
/// "tap to continue" story dialog (bottom of the window), which the tutorial shows a lot and
/// which is harmless to advance. Override with `COINKEEPER_TEST_CLICK=x,y` and
/// `COINKEEPER_TEST_REGION=x,y,w,h` (client pixels). Never point these at a purchase.
fn click_target(w: u32, h: u32) -> ((u32, u32), (u32, u32, u32, u32)) {
    let nums = |var: &str| -> Option<Vec<u32>> {
        let v = std::env::var(var).ok()?;
        v.split(',').map(|n| n.trim().parse().ok()).collect()
    };
    let point = match nums("COINKEEPER_TEST_CLICK").as_deref() {
        Some([x, y]) => (*x, *y),
        _ => (w / 2, h * 9 / 10),
    };
    let region = match nums("COINKEEPER_TEST_REGION").as_deref() {
        Some([x, y, rw, rh]) => (*x, *y, *rw, *rh),
        _ => (w / 10, h * 85 / 100, w * 8 / 10, h / 10),
    };
    (point, region)
}

/// How much `region` changes over `wait` with `act` run in between (`act` may do nothing).
fn change_over(
    s: &mut Screen,
    region: (u32, u32, u32, u32),
    wait: Duration,
    act: impl FnOnce(&mut Screen),
) -> (f64, Frame, Frame) {
    let before = s.capture().unwrap();
    act(s);
    std::thread::sleep(wait);
    let after = s.capture().unwrap();
    (changed_fraction(&before, &after, region), before, after)
}

#[cfg(windows)]
mod desktop {
    use windows::Win32::Foundation::{HWND, POINT};
    use windows::Win32::UI::Input::KeyboardAndMouse::{GetLastInputInfo, LASTINPUTINFO};
    use windows::Win32::UI::WindowsAndMessaging::{GetCursorPos, GetForegroundWindow};

    /// The user's pointer, the focused window, and the last-input tick.
    #[derive(Debug, Clone, Copy, PartialEq)]
    pub struct State {
        cursor: POINT,
        focus: HWND,
        input_tick: u32,
    }

    pub fn state() -> State {
        let mut cursor = POINT::default();
        let mut info = LASTINPUTINFO {
            cbSize: size_of::<LASTINPUTINFO>() as u32,
            dwTime: 0,
        };
        // SAFETY: plain queries with valid out-pointers.
        unsafe {
            let _ = GetCursorPos(&mut cursor);
            let _ = GetLastInputInfo(&mut info);
            State {
                cursor,
                focus: GetForegroundWindow(),
                input_tick: info.dwTime,
            }
        }
    }

    /// Panics if the game took focus or the pointer was put on the game without user input.
    /// Other changes are allowed: a live user (or a tool like Deskflow/Synergy, which grabs
    /// focus and warps the pointer when it crosses to another PC) may act during the test.
    pub fn assert_untouched(before: State, after: State) {
        use windows::Win32::UI::WindowsAndMessaging::{
            FindWindowW, GA_ROOT, GetAncestor, WindowFromPoint,
        };
        use windows::core::w;
        // SAFETY: plain window queries.
        let (game, under_pointer) = unsafe {
            (
                FindWindowW(w!("UnityWndClass"), w!("Shop Titans")).unwrap_or_default(),
                GetAncestor(WindowFromPoint(after.cursor), GA_ROOT),
            )
        };
        if before.focus != game {
            assert_ne!(after.focus, game, "the game must not take focus");
        }
        if before.cursor != after.cursor && under_pointer == game {
            assert_ne!(
                before.input_tick, after.input_tick,
                "the pointer was moved onto the game without user input"
            );
        }
    }
}

#[cfg(not(windows))]
mod desktop {
    #[derive(Debug, Clone, Copy)]
    pub struct State;

    pub fn state() -> State {
        State
    }

    pub fn assert_untouched(_before: State, _after: State) {}
}

#[test]
#[ignore = "needs Shop Titans installed; launches it"]
fn background_capture_sees_the_game() {
    screen::background_supported().expect("background supported");
    let mut s = attach(PlayMode::Background);
    let before = desktop::state();
    let frame = s.capture().expect("capture");
    let after = desktop::state();
    let (w, h) = s.client_size().unwrap();
    println!("client {w}x{h}, frame {}x{}", frame.width, frame.height);
    save_png(&frame, "background_capture.png");
    assert_eq!(
        (frame.width, frame.height),
        (w, h),
        "frame is the client area"
    );
    assert!(frame.width >= 200 && frame.height >= 200);
    // Not a blank (all black / one colour) image.
    let first = frame.pixel(0, 0).unwrap();
    let distinct = frame
        .rgba
        .chunks(4)
        .filter(|p| p[..3] != first[..3])
        .count();
    assert!(
        distinct > frame.rgba.len() / 4 / 10,
        "frame is mostly one colour"
    );
    desktop::assert_untouched(before, after);
    // Repeated captures reuse the session and are fast enough for a bot loop.
    let t = Instant::now();
    for _ in 0..5 {
        let before = desktop::state();
        s.capture().expect("repeat capture");
        desktop::assert_untouched(before, desktop::state());
    }
    println!("5 captures in {:?}", t.elapsed());
}

/// Proves whether a Background-mode click registers in the game. Show a story dialog first
/// (see `click_target`). Compares against a no-click control over the same time.
///
/// Result on Windows 11 / Shop Titans build 26902291 (Unity Input System): FAILS. The
/// posted click is delivered (no error, mouse and focus untouched) but the game ignores it.
#[test]
#[ignore = "needs Shop Titans showing a story dialog; clicks in the game"]
fn background_click_registers() {
    let mut s = attach(PlayMode::Background);
    let (w, h) = s.client_size().unwrap();
    let ((x, y), region) = click_target(w, h);
    let wait = Duration::from_millis(1500);
    let (control, _, _) = change_over(&mut s, region, wait, |_| {});
    let (clicked, before, after) = change_over(&mut s, region, wait, |s| {
        let state = desktop::state();
        s.click(x, y).expect("click");
        desktop::assert_untouched(state, desktop::state());
    });
    save_png(&before, "click_before.png");
    save_png(&after, "click_after.png");
    println!(
        "clicked ({x}, {y}) in {w}x{h}: region changed {:.1}% (no-click control {:.1}%)",
        clicked * 100.0,
        control * 100.0
    );
    assert!(
        clicked > control + 0.03,
        "the background click did not register in the game"
    );
}

/// Idle mode: waits until the user has left mouse and keyboard alone for a minute, then
/// clicks with the real mouse. Shows the click target is clickable, as a control for
/// `background_click_registers`.
#[test]
#[ignore = "needs Shop Titans showing a story dialog; moves the real mouse once you're idle"]
fn idle_click_registers() {
    let mut s = attach(PlayMode::Idle);
    let deadline = Instant::now() + Duration::from_secs(600);
    while s.user_idle_for() < Duration::from_secs(60) {
        assert!(Instant::now() < deadline, "user never went idle for 60 s");
        assert!(s.user_active() || s.user_idle_for() >= screen::USER_IDLE_AFTER);
        std::thread::sleep(Duration::from_secs(1));
    }
    assert!(!s.user_active());
    let (w, h) = s.client_size().unwrap();
    let ((x, y), region) = click_target(w, h);
    let wait = Duration::from_millis(1500);
    let (control, _, _) = change_over(&mut s, region, wait, |_| {});
    let (clicked, _, after) = change_over(&mut s, region, wait, |s| s.click(x, y).unwrap());
    save_png(&after, "idle_click_after.png");
    println!(
        "idle click ({x}, {y}): region changed {:.1}% (control {:.1}%)",
        clicked * 100.0,
        control * 100.0
    );
    // Our own click must not count as the user being back.
    assert!(
        !s.user_active(),
        "bot's own input was taken for user activity"
    );
    assert!(clicked > control + 0.03, "the real click did not register");
}

/// Windows: the other message recipes tried for background clicks, for the record. Run with
/// a story dialog showing and your pointer *off* the game window; prints which recipe (if
/// any) advanced the dialog. Recipes with fake activation make the game press the button at
/// the real pointer position, so the test refuses to run while the pointer is on the game.
#[cfg(windows)]
#[test]
#[ignore = "needs Shop Titans showing a story dialog; clicks in the game"]
fn background_click_recipes() {
    use windows::Win32::Foundation::{HWND, LPARAM, POINT, WPARAM};
    use windows::Win32::UI::WindowsAndMessaging::*;
    use windows::core::w;

    // SAFETY: plain window lookup.
    let hwnd: HWND = unsafe { FindWindowW(w!("UnityWndClass"), w!("Shop Titans")) }.unwrap();
    let mut s = attach(PlayMode::Background);
    let (w, h) = s.client_size().unwrap();
    let ((x, y), region) = click_target(w, h);
    let lp = LPARAM(((y as isize) << 16) | x as isize);
    let wait = Duration::from_millis(1500);
    for (name, send, activate, setcursor) in [
        ("post", false, false, false),
        ("post+activate", false, true, false),
        ("post+activate+setcursor", false, true, true),
        ("send", true, false, false),
        ("send+activate", true, true, false),
        ("send+activate+setcursor", true, true, true),
    ] {
        let mut cursor = POINT::default();
        // SAFETY: plain queries.
        let on_game = unsafe {
            let _ = GetCursorPos(&mut cursor);
            GetAncestor(WindowFromPoint(cursor), GA_ROOT) == hwnd
        };
        if on_game {
            println!("{name}: skipped, pointer is on the game window");
            continue;
        }
        let (control, _, _) = change_over(&mut s, region, wait, |_| {});
        let (clicked, _, _) = change_over(&mut s, region, wait, |_| {
            let msg = |m: u32, wp: usize, l: LPARAM| {
                // SAFETY: plain window messages with by-value parameters.
                unsafe {
                    if send {
                        SendMessageW(hwnd, m, Some(WPARAM(wp)), Some(l));
                    } else {
                        let _ = PostMessageW(Some(hwnd), m, WPARAM(wp), l);
                    }
                }
            };
            if activate {
                msg(WM_ACTIVATEAPP, 1, LPARAM(0));
                msg(WM_NCACTIVATE, 1, LPARAM(0));
                msg(WM_ACTIVATE, 1, LPARAM(0));
                msg(WM_SETFOCUS, 0, LPARAM(0));
            }
            if setcursor {
                msg(
                    WM_SETCURSOR,
                    hwnd.0 as usize,
                    LPARAM(((WM_MOUSEMOVE as isize) << 16) | 1),
                );
            }
            msg(WM_MOUSEMOVE, 0, lp);
            std::thread::sleep(Duration::from_millis(50));
            msg(WM_LBUTTONDOWN, 1, lp);
            std::thread::sleep(Duration::from_millis(80));
            msg(WM_LBUTTONUP, 0, lp);
        });
        println!(
            "{name}: region changed {:.1}% (control {:.1}%) -> {}",
            clicked * 100.0,
            control * 100.0,
            if clicked > control + 0.03 {
                "REGISTERED"
            } else {
                "ignored"
            }
        );
    }
}
