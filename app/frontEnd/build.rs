//! Build script for the window (Tauri 2). It draws the app icon (the gold coin) into the build
//! folder, so the repository keeps no icon files, points Tauri's config at it, and lets
//! `tauri-build` embed the page and the icon.

use std::path::PathBuf;

/// The coin, `n` pixels square: gold, a darker rim and a light centre, with a soft edge.
fn coin(n: u32) -> image::RgbaImage {
    let c = (n as f32 - 1.0) / 2.0;
    image::RgbaImage::from_fn(n, n, |x, y| {
        let d = ((x as f32 - c).powi(2) + (y as f32 - c).powi(2)).sqrt() / c;
        let [r, g, b] = if d < 0.3 {
            [0xff, 0xd8, 0x80]
        } else if (d - 0.72).abs() < 0.07 {
            [0xc9, 0x8a, 0x1c]
        } else {
            [0xf2, 0xb3, 0x3d]
        };
        let a = ((1.0 - d) * c).clamp(0.0, 1.0);
        image::Rgba([r, g, b, (a * 255.0) as u8])
    })
}

fn main() {
    let out = PathBuf::from(std::env::var_os("OUT_DIR").expect("OUT_DIR"));
    let png = out.join("icon.png");
    let ico = out.join("icon.ico");
    coin(256).save(&png).expect("write icon.png");
    coin(256).save(&ico).expect("write icon.ico");

    // Tauri reads its config from app/frontEnd/tauri.conf.json, merged with TAURI_CONFIG: the
    // icon paths go in that way, for this build script and for `generate_context!` alike.
    let config = serde_json::json!({ "bundle": { "icon": [png, ico] } }).to_string();
    // SAFETY: the build script is single-threaded here; nothing else reads the environment.
    unsafe { std::env::set_var("TAURI_CONFIG", &config) };
    println!("cargo:rustc-env=TAURI_CONFIG={config}");
    println!("cargo:rerun-if-changed=app/frontEnd/build.rs");
    println!("cargo:rerun-if-changed=app/frontEnd/ui");

    let windows = tauri_build::WindowsAttributes::new().window_icon_path(&ico);
    tauri_build::try_build(
        tauri_build::Attributes::new()
            .config_path("app/frontEnd/tauri.conf.json")
            .windows_attributes(windows),
    )
    .expect("tauri-build");
}
