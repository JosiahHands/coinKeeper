//! All tests. Each module covers one part of the app; `#[ignore]`d ones need the real game.

mod settings {
    use coinkeeper::types::{PlayMode, STOP_HOTKEYS, Settings};

    #[test]
    fn defaults_round_trip_through_toml() {
        let s = Settings::default();
        let text = toml::to_string(&s).unwrap();
        assert_eq!(toml::from_str::<Settings>(&text).unwrap(), s);
    }

    #[test]
    fn missing_fields_fall_back_to_defaults() {
        let s: Settings = toml::from_str("mode = \"Idle\"").unwrap();
        assert_eq!(s.mode, PlayMode::Idle);
        assert!(!s.auto_update);
    }

    #[test]
    fn old_settings_files_get_advanced_defaults() {
        let s: Settings = toml::from_str("use_market = false\nmarket_level = 3").unwrap();
        let d = Settings::default();
        assert!(!s.use_market);
        assert_eq!(s.market_level, 3);
        assert_eq!(s.tick_ms, d.tick_ms);
        assert_eq!(s.pixel_tolerance, d.pixel_tolerance);
    }

    #[test]
    fn reset_advanced_keeps_basic_settings() {
        let mut s = Settings {
            mode: PlayMode::Idle,
            market_level: 25,
            tick_ms: 9_999,
            pixel_tolerance: 1,
            stuck_restart_secs: 0,
            ..Settings::default()
        };
        s.reset_advanced();
        let d = Settings::default();
        assert_eq!(s.mode, PlayMode::Idle);
        assert_eq!(s.market_level, 25);
        assert_eq!(
            (s.tick_ms, s.pixel_tolerance),
            (d.tick_ms, d.pixel_tolerance)
        );
        assert_eq!(s.stuck_restart_secs, d.stuck_restart_secs);
    }

    #[test]
    fn reset_advanced_keeps_basic_tab_and_gui_fields() {
        let mut s = Settings {
            idle_after_secs: 600,
            stop_hotkey: "Pause".into(),
            setup_done: true,
            game_path: Some("D:/Games/ShopTitan.exe".into()),
            click_delay_ms: 1,
            ..Settings::default()
        };
        s.reset_advanced();
        assert_eq!(s.idle_after_secs, 600);
        assert_eq!(s.stop_hotkey, "Pause");
        assert!(s.setup_done);
        assert!(s.game_path.is_some());
        assert_eq!(s.click_delay_ms, Settings::default().click_delay_ms);
    }

    #[test]
    fn old_settings_files_show_getting_started_and_get_a_stop_hotkey() {
        let s: Settings = toml::from_str("use_market = false").unwrap();
        assert!(!s.setup_done);
        assert_eq!(s.stop_hotkey, STOP_HOTKEYS[0]);
    }

    #[test]
    fn stop_hotkey_choices_are_valid_hotkeys() {
        use global_hotkey::hotkey::HotKey;
        assert_eq!(Settings::default().stop_hotkey, STOP_HOTKEYS[0]);
        for (i, key) in STOP_HOTKEYS.iter().enumerate() {
            assert!(key.parse::<HotKey>().is_ok(), "{key} doesn't parse");
            assert!(!STOP_HOTKEYS[..i].contains(key), "{key} listed twice");
        }
    }
}

mod game {
    use coinkeeper::game::{self, GameInstall};
    use coinkeeper::types::Settings;
    use std::path::PathBuf;

    #[test]
    fn reads_steam_library_folders() {
        let vdf = r#"
"libraryfolders"
{
	"0"
	{
		"path"		"C:\\Program Files (x86)\\Steam"
		"apps"
		{
			"1258080"		"0"
		}
	}
	"1"
	{
		"path"		"D:\\SteamLibrary"
	}
}
"#;
        assert_eq!(
            game::library_folders(vdf),
            vec![
                PathBuf::from(r"C:\Program Files (x86)\Steam"),
                PathBuf::from(r"D:\SteamLibrary"),
            ]
        );
    }

    #[test]
    fn reads_old_style_library_folders() {
        let vdf = "\"LibraryFolders\"\n{\n\t\"TimeNextStatsReport\"\t\t\"1234\"\n\t\"1\"\t\t\"/home/me/games/steam\"\n}\n";
        assert_eq!(
            game::library_folders(vdf),
            vec![PathBuf::from("/home/me/games/steam")]
        );
    }

    #[test]
    fn game_path_setting_wins() {
        let dir = std::env::temp_dir().join(format!("coinkeeper-game-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let exe = dir.join("ShopTitan.exe");
        std::fs::write(&exe, b"").unwrap();

        let by_file = Settings {
            game_path: Some(exe.clone()),
            ..Settings::default()
        };
        assert_eq!(game::find(&by_file), Ok(GameInstall::Local(exe.clone())));
        // A folder containing the game works too.
        let by_dir = Settings {
            game_path: Some(dir.clone()),
            ..Settings::default()
        };
        assert_eq!(game::find(&by_dir), Ok(GameInstall::Local(exe)));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn bad_game_path_is_explained_when_nothing_else_works() {
        let settings = Settings {
            game_path: Some(PathBuf::from("/definitely/not/here/ShopTitan.exe")),
            ..Settings::default()
        };
        match game::find(&settings) {
            // Steam has the game on this machine: we fall back to it.
            Ok(install) => assert_eq!(install, GameInstall::Steam),
            Err(msg) => {
                assert!(msg.contains("Shop Titans isn't installed"), "{msg}");
                assert!(msg.contains("doesn't exist"), "{msg}");
            }
        }
    }

    #[test]
    #[ignore = "needs Shop Titans installed through Steam"]
    fn finds_the_steam_install() {
        let dir = game::steam_game_dir().expect("Steam has Shop Titans");
        assert!(dir.join("ShopTitan.exe").is_file() || cfg!(not(windows)));
        assert_eq!(game::find(&Settings::default()), Ok(GameInstall::Steam));
        println!("{} (running: {})", dir.display(), game::is_running());
    }
}

mod update {

    use coinkeeper::types::BotStatus;
    use coinkeeper::update::{self, asset_name, is_newer, parse_release};

    #[test]
    fn version_comparison() {
        assert!(is_newer("v0.2.0", "0.1.0"));
        assert!(is_newer("1.0.0", "0.9.9"));
        assert!(is_newer("v0.1.10", "0.1.9"));
        assert!(is_newer("v0.2", "0.1.5"));
        assert!(!is_newer("v0.1.0", "0.1.0"));
        assert!(!is_newer("v0.0.9", "0.1.0"));
        assert!(!is_newer("v1.0.0-beta.1", "1.0.0"));
        assert!(!is_newer("nightly", "0.1.0"));
        assert!(!is_newer("1.2.3.4", "0.1.0"));
    }

    #[test]
    fn release_json_picks_this_platforms_binary() {
        let json = format!(
            r#"{{
            "tag_name": "v9.8.7",
            "html_url": "https://github.com/JosiahHands/coinKeeper/releases/tag/v9.8.7",
            "body": null,
            "assets": [
                {{ "name": "install.sh", "browser_download_url": "https://x/install.sh" }},
                {{ "name": "{0}", "browser_download_url": "https://x/{0}" }}
            ]
        }}"#,
            asset_name()
        );
        let r = parse_release(&json).unwrap();
        assert_eq!(r.version, "9.8.7");
        assert_eq!(r.notes, "");
        assert_eq!(r.download_url, Some(format!("https://x/{}", asset_name())));
    }

    #[test]
    fn release_without_our_asset_has_no_download() {
        let json = r#"{"tag_name":"v1.0.0","html_url":"u","body":"notes","assets":[]}"#;
        let r = parse_release(json).unwrap();
        assert_eq!(r.download_url, None);
        assert_eq!(r.notes, "notes");
        assert!(parse_release("not json").is_err());
    }

    #[test]
    fn checksums_are_read_from_sha256sum_output() {
        let hash = update::sha256_hex(b"abc");
        assert_eq!(
            hash,
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
        let sums = format!(
            "{hash}  install.sh\n{}  {}\n",
            "AB".repeat(32),
            asset_name()
        );
        assert_eq!(
            update::expected_sha256(&sums, asset_name()),
            Some("ab".repeat(32))
        );
        assert_eq!(update::expected_sha256(&sums, "install.sh"), Some(hash));
        assert_eq!(update::expected_sha256(&sums, "missing"), None);
    }

    #[test]
    fn game_not_found_message_is_shown_verbatim() {
        let msg = "Shop Titans isn't installed. Install it from Steam.";
        assert_eq!(BotStatus::GameNotFound(msg.into()).describe(), msg);
        assert_eq!(BotStatus::Stopped.describe(), "Stopped");
    }

    /// Talks to the real GitHub API: `cargo test -- --ignored`.
    #[test]
    #[ignore]
    fn live_check_against_github() {
        let result = update::check();
        println!("{result:?}");
        assert!(result.is_ok());
    }
}

mod bot {
    //! The bot's eyes and brain against real Shop Titans screenshots (tests/screens.png).
    //!
    //! Fixtures are captures of the real game window:
    //! - tutorial_1280x720: a 1920x1080 tutorial step (King's "!" bubble, green arrow,
    //!   customers), scaled down to check resolution independence.
    //! - shop_958x1000: a level-30 shop, camera zoomed out, energy 93/290.
    //! - city_958x1000: the city view (no shop, no energy counter).
    //! - dialog_1280x673: an NPC event dialog waiting for a tap, scaled down from 1920x1009.
    //!
    //! Also scaled down from 1920x1009 (level-30 shop, at night):
    //! - sell_1280x673: a customer's sell dialog, every button usable, energy 93/290.
    //! - sell_discounted_1280x673: the same after Discount; Discount and Surcharge are greyed
    //!   out, energy 113/290.
    //! - sell_out_of_stock_1280x673: a customer wanting something out of stock (Restock where
    //!   Sell would be), energy 118/290.
    //! - craft_ready_1280x673: the shop with a finished craft ("Ready") next to Craft.
    //! - craft_ready_pulse_1280x673: the same with the pulsing "Ready" label at its largest.
    //! - craft_running_1280x673: the shop with a craft still running (44 s left under the slot).
    //! - craft_menu_1280x673: the crafting menu (red X top right; resource counter "345").
    //! - pass_popup_1280x673: an event pass offer (red X, and a gem "Unlock" never to click).
    //! - city_market_1280x673: the city view with Market in its bottom bar.
    //! - market_1280x673: the market's listings (red X).
    //!
    //! Captured at the game's own 1600x900:
    //! - inventory_1600x900: the inventory (item cards laid out like the crafting menu's, red X;
    //!   gold 29.86M, gems 347).
    //! - refuse_warning_1600x900: "Warning! You will not earn any coins... Are you sure?" with
    //!   No and Yes, over the out-of-stock dialog after Refuse (energy 118/290).
    //!
    //! Captured at 1600x900 and stored at the 960x540 the bot reads them at:
    //! - gift_960x540: a customer bringing a free gift (Refuse, Accept, Wait).
    //! - furniture_960x540: a piece of furniture selected by a stray tap (Back and Edit
    //!   bottom right).
    //! - story_960x540: a letterboxed story dialog between its blinking "more" markers.
    //! - reward_960x540: "Champion Coins Received!" with Continue at the bottom.
    //! - item_received_960x540: "ITEM RECEIVED!" (a gift's content) with OK at the bottom.
    //! - crafts_ready_960x540: the shop with all four crafting slots "Ready" (green slots;
    //!   the Craft badge shows "+", buying a slot with gems, which is never tapped).

    use coinkeeper::bot::vision::{
        self, Bubble, BubbleKind, Button, Canvas, Dir, Image, Library, Reading, Rect, parse_amount,
        parse_energy, work_size,
    };
    use coinkeeper::bot::{Action, Brain, Intent, Rng, Thumb, to_window};
    use coinkeeper::game::screen::Frame;
    use coinkeeper::types::Settings;
    use std::collections::HashMap;
    use std::path::Path;
    use std::sync::{Mutex, OnceLock};
    use std::time::{Duration, Instant};

    /// Real game screenshots, stacked top to bottom in `tests/screens.png`: name, y, width, height.
    const SCREENS: &[(&str, u32, u32, u32)] = &[
        ("city_958x1000", 0, 958, 1000),
        ("city_market_1280x673", 1000, 1280, 673),
        ("craft_menu_1280x673", 1673, 1280, 673),
        ("craft_ready_1280x673", 2346, 1280, 673),
        ("craft_ready_pulse_1280x673", 3019, 1280, 673),
        ("craft_running_1280x673", 3692, 1280, 673),
        ("crafts_ready_960x540", 14623, 960, 540),
        ("dialog_1280x673", 4365, 1280, 673),
        ("furniture_960x540", 12463, 960, 540),
        ("gift_960x540", 11923, 960, 540),
        ("inventory_1600x900", 10123, 1600, 900),
        ("item_received_960x540", 14083, 960, 540),
        ("market_1280x673", 5038, 1280, 673),
        ("pass_popup_1280x673", 5711, 1280, 673),
        ("refuse_warning_1600x900", 11023, 1600, 900),
        ("reward_960x540", 13543, 960, 540),
        ("story_960x540", 13003, 960, 540),
        ("sell_1280x673", 6384, 1280, 673),
        ("sell_discounted_1280x673", 7057, 1280, 673),
        ("sell_out_of_stock_1280x673", 7730, 1280, 673),
        ("shop_958x1000", 8403, 958, 1000),
        ("tutorial_1280x720", 9403, 1280, 720),
    ];

    fn fixture(name: &str) -> Image {
        static SHEET: OnceLock<Image> = OnceLock::new();
        let sheet = SHEET.get_or_init(|| {
            Image::load_png(&Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/screens.png"))
                .unwrap()
        });
        let stem = name.trim_end_matches(".png");
        let &(_, y, w, h) = SCREENS
            .iter()
            .find(|s| s.0 == stem)
            .unwrap_or_else(|| panic!("no screenshot named {stem}"));
        sheet.crop(Rect { x: 0, y, w, h })
    }

    /// Reading a frame is slowish in debug builds, so each fixture is read once.
    fn read(name: &str) -> Reading {
        static CACHE: OnceLock<Mutex<HashMap<String, Reading>>> = OnceLock::new();
        let cache = CACHE.get_or_init(Default::default);
        if let Some(r) = cache.lock().unwrap().get(name) {
            return r.clone();
        }
        let r = Library::get().read(&Canvas::new(fixture(name)));
        cache.lock().unwrap().insert(name.into(), r.clone());
        r
    }

    fn near(a: (u32, u32), b: (u32, u32), tol: u32) -> bool {
        a.0.abs_diff(b.0) <= tol && a.1.abs_diff(b.1) <= tol
    }

    fn bubble_at(r: &Reading, at: (u32, u32)) -> &Bubble {
        r.bubbles
            .iter()
            .find(|b| near(b.center, at, 6))
            .unwrap_or_else(|| panic!("no bubble near {at:?} in {:#?}", r.bubbles))
    }

    // ---- vision on real screenshots --------------------------------------------------------

    #[test]
    fn work_space_keeps_the_games_ui_scale() {
        assert_eq!(work_size(1920, 1080), (960, 540));
        assert_eq!(work_size(1600, 900), (960, 540));
        assert_eq!(work_size(1280, 720), (960, 540));
        // Off 16:9 the shape is kept; a 958x1000 window draws its UI at ~0.53x of 1920.
        let (w, h) = work_size(958, 1000);
        assert!(
            (895..=910).contains(&w) && (935..=950).contains(&h),
            "{w}x{h}"
        );
    }

    #[test]
    fn tutorial_screen() {
        let r = read("tutorial_1280x720.png");
        assert_eq!(r.size, (960, 540));
        assert!(r.shop, "bottom bar (City, Craft) should be found");
        assert!(r.tutorial_text, "the King's text box is open");
        assert!(r.more.is_none());

        let arrow = r.arrow.expect("green tutorial arrow");
        assert_eq!(arrow.dir, Dir::Left);
        assert!(near(arrow.tip, (567, 311), 12), "{arrow:?}");

        assert_eq!(r.bubbles.len(), 3, "{:#?}", r.bubbles);
        let king = bubble_at(&r, (482, 310));
        assert_eq!(king.kind, BubbleKind::Talk);
        let knife = bubble_at(&r, (872, 245));
        assert_eq!((knife.kind, knife.yellow), (BubbleKind::Item, false));
        let cloth = bubble_at(&r, (731, 190));
        assert_eq!((cloth.kind, cloth.yellow), (BubbleKind::Item, true));

        // The HUD is hidden during the tutorial.
        assert_eq!((r.energy_pct, r.shop_level), (None, None));
    }

    #[test]
    fn shop_screen_reads_hud_and_customers() {
        let r = read("shop_958x1000.png");
        assert!(r.shop);
        assert!(r.button(Button::City).is_some() && r.button(Button::Craft).is_some());
        assert_eq!(r.energy_pct, Some(32), "energy counter shows 93/290");
        assert_eq!(r.shop_level, Some(30));
        assert!(!r.tutorial_text && r.arrow.is_none() && r.more.is_none());

        // Zoomed-out camera: bubbles are about a third of their full size.
        for (at, yellow) in [
            ((640, 485), false), // medal
            ((619, 566), false), // knife
            ((770, 565), false), // sword x2
            ((575, 510), true),  // cloth
            ((669, 631), true),  // gift
        ] {
            let b = bubble_at(&r, at);
            assert_eq!(b.kind, BubbleKind::Item, "{b:?}");
            assert_eq!(b.yellow, yellow, "{b:?}");
            assert!(b.scale < 0.4, "{b:?}");
        }
        assert!(r.bubbles.len() <= 7, "too many bubbles: {:#?}", r.bubbles);
        assert!(r.bubbles.iter().all(|b| b.kind != BubbleKind::Talk));
    }

    #[test]
    fn city_screen_is_not_the_shop() {
        let r = read("city_958x1000.png");
        assert!(!r.shop);
        // Only the city's own bottom bar: Shop and Market, mid-bar in this narrow window.
        assert_eq!(r.buttons.len(), 2, "{:?}", r.buttons);
        assert!(near(r.button(Button::Market).unwrap(), (453, 904), 8));
        assert!(near(r.button(Button::Shop).unwrap(), (332, 907), 8));
        // The city's top bar shows another resource where energy would be.
        assert_eq!(r.energy_pct, None);
        assert_eq!(r.shop_level, Some(30));
        assert!(r.arrow.is_none() && r.more.is_none());
    }

    #[test]
    fn npc_dialog_waits_for_a_tap() {
        let r = read("dialog_1280x673.png");
        let more = r.more.expect("the dialog's 'more' marker");
        assert!(near(more, (926, 481), 8), "{more:?}");
        assert!(!r.shop);
        // The shop dimmed behind the dialog isn't chased.
        assert!(r.bubbles.is_empty(), "{:#?}", r.bubbles);
    }

    #[test]
    fn ocr_reads_hud_counters() {
        let c = Canvas::new(fixture("shop_958x1000.png"));
        let lib = Library::get();
        let (w, _) = c.size();
        // Energy and gems counters, found relative to the top-right corner.
        let energy = vision::Rect::new(w - 246, 6, 38, 20);
        let gems = vision::Rect::new(w - 93, 6, 25, 20);
        assert_eq!(lib.text(&c, energy), "93/290");
        assert_eq!(lib.text(&c, gems), "347");
    }

    #[test]
    fn ocr_reads_ones_and_fives() {
        let lib = Library::get();
        for (name, energy) in [
            ("sell_discounted_1280x673.png", "113/290"),
            ("sell_out_of_stock_1280x673.png", "118/290"),
        ] {
            let c = Canvas::new(fixture(name));
            let (w, _) = c.size();
            assert_eq!(lib.text(&c, vision::Rect::new(w - 253, 8, 44, 18)), energy);
        }
        let c = Canvas::new(fixture("craft_menu_1280x673.png"));
        let (w, _) = c.size();
        assert_eq!(lib.text(&c, vision::Rect::new(w - 247, 8, 30, 18)), "345");
    }

    #[test]
    fn sell_dialog_buttons() {
        let r = read("sell_1280x673.png");
        assert!(r.selling() && !r.shop);
        for (b, at) in [
            (Button::Sell, (605, 319)),
            (Button::Discount, (610, 209)),
            (Button::Surcharge, (639, 263)),
            (Button::Refuse, (318, 319)),
        ] {
            let got = r
                .button(b)
                .unwrap_or_else(|| panic!("{b:?} in {:?}", r.buttons));
            assert!(near(got, at, 6), "{b:?} at {got:?}");
        }
        assert_eq!(r.energy_pct, Some(32), "93/290");
    }

    #[test]
    fn greyed_out_sell_options_are_not_offered() {
        // After a discount the game greys Discount and Surcharge out (same text, no colour).
        let r = read("sell_discounted_1280x673.png");
        assert!(r.button(Button::Sell).is_some());
        assert!(r.button(Button::Refuse).is_some());
        assert_eq!(r.button(Button::Discount), None, "{:?}", r.buttons);
        assert_eq!(r.button(Button::Surcharge), None, "{:?}", r.buttons);
        assert_eq!(r.energy_pct, Some(38), "113/290");
    }

    #[test]
    fn out_of_stock_customer_dialog() {
        let r = read("sell_out_of_stock_1280x673.png");
        assert!(r.selling(), "a customer dialog is open");
        assert_eq!(r.button(Button::Sell), None, "Restock isn't Sell");
        assert!(near(r.button(Button::Refuse).unwrap(), (318, 319), 6));
        assert_eq!(r.energy_pct, Some(40), "118/290");
    }

    #[test]
    fn finished_craft_is_found() {
        let r = read("craft_ready_1280x673.png");
        assert!(r.shop);
        let at = r.button(Button::CollectCraft).expect("the Ready slot");
        assert!(near(at, (846, 477), 6), "{at:?}");
        assert_eq!(r.energy_pct, Some(40));
        assert_eq!(r.shop_level, Some(30));
        // The "Ready" label pulses; it is found at its large size too.
        let pulse = read("craft_ready_pulse_1280x673.png");
        let at = pulse
            .button(Button::CollectCraft)
            .expect("the Ready slot, label enlarged");
        assert!(near(at, (846, 477), 6), "{at:?}");
        // Nothing ready while the craft is still running (a timer under the slot), or in the
        // ordinary shop screenshots.
        for name in ["craft_running_1280x673.png", "shop_958x1000.png"] {
            let r = read(name);
            assert!(r.shop, "{name}");
            assert_eq!(r.button(Button::CollectCraft), None, "{name}");
        }
    }

    #[test]
    fn close_buttons_on_menus_and_dialogs() {
        for (name, at) in [
            ("craft_menu_1280x673.png", (941, 61)),
            ("market_1280x673.png", (614, 151)),
            ("pass_popup_1280x673.png", (670, 145)),
        ] {
            let r = read(name);
            let got = r.button(Button::Close).unwrap_or_else(|| panic!("{name}"));
            assert!(near(got, at, 6), "{name}: {got:?}");
            assert!(!r.selling() && !r.shop, "{name}: {:?}", r.buttons);
        }
        // No X on the sell dialog (its Refuse X isn't a close button) or the shop.
        for name in [
            "sell_1280x673.png",
            "craft_ready_1280x673.png",
            "tutorial_1280x720.png",
        ] {
            assert_eq!(read(name).button(Button::Close), None, "{name}");
        }
    }

    #[test]
    fn market_button_in_the_city() {
        let r = read("city_market_1280x673.png");
        assert!(!r.shop);
        assert!(near(r.button(Button::Market).unwrap(), (142, 475), 6));
        for name in ["shop_958x1000.png", "market_1280x673.png"] {
            assert_eq!(read(name).button(Button::Market), None, "{name}");
        }
    }

    #[test]
    fn library_knows_the_new_buttons() {
        let lib = Library::get();
        for b in [
            Button::Sell,
            Button::Surcharge,
            Button::Discount,
            Button::Refuse,
            Button::Close,
            Button::CollectCraft,
            Button::City,
            Button::Craft,
            Button::Market,
            Button::Shop,
        ] {
            assert!(lib.knows(b), "{b:?}");
        }
        // Craftable cards in the crafting menu are found by the menu's layout.
        assert!(lib.knows(Button::CraftAgain));
        // Not captured yet: market collecting needs a sold listing.
        assert!(!lib.knows(Button::CollectMarket));
    }

    #[test]
    fn read_accepts_a_raw_frame() {
        let img = fixture("tutorial_1280x720.png");
        let rgba: Vec<u8> = img
            .px
            .iter()
            .flat_map(|p| [p[0], p[1], p[2], 255])
            .collect();
        let frame = Frame {
            width: img.w,
            height: img.h,
            rgba,
        };
        let r = vision::read(&frame);
        assert!(r.shop && r.arrow.is_some());
    }

    // ---- decisions on real screenshots -----------------------------------------------------

    fn brain_with(settings: Settings, known: &'static [Button]) -> Brain {
        Brain::new(settings, move |b| known.contains(&b))
    }

    /// Vision with only the shop's bottom bar (no sell-dialog, crafting or market templates).
    const BASIC: &[Button] = &[Button::City, Button::Craft];
    /// Everything (sell dialog, crafting and market templates added).
    const ALL: &[Button] = &[
        Button::Sell,
        Button::Surcharge,
        Button::Discount,
        Button::Refuse,
        Button::ConfirmRefuse,
        Button::Accept,
        Button::Back,
        Button::Continue,
        Button::Close,
        Button::CollectCraft,
        Button::CraftAgain,
        Button::City,
        Button::Craft,
        Button::Market,
        Button::Shop,
        Button::CollectMarket,
    ];

    fn clicked(a: Action) -> ((u32, u32), String) {
        match a {
            Action::Click { at, why, .. } => (at, why),
            other => panic!("expected a click, got {other:?}"),
        }
    }

    #[test]
    fn follows_the_tutorial_arrow_to_the_kings_bubble() {
        let r = read("tutorial_1280x720.png");
        let mut brain = brain_with(Settings::default(), BASIC);
        let (at, why) = clicked(brain.decide(&r, Instant::now()));
        assert!(
            near(at, (482, 310), 6),
            "should click the King's bubble, got {at:?}"
        );
        assert!(why.contains("tutorial"));
    }

    #[test]
    fn taps_through_npc_dialogs() {
        let r = read("dialog_1280x673.png");
        let mut brain = brain_with(Settings::default(), BASIC);
        let now = Instant::now();
        let (at, _) = clicked(brain.decide(&r, now));
        assert!(near(at, (926, 481), 8));
        // Not again straight away: give the game time to show the next line.
        brain.clicked(at, now);
        assert!(matches!(
            brain.decide(&r, now + Duration::from_secs(1)),
            Action::Wait(_)
        ));
        assert!(matches!(
            brain.decide(&r, now + Duration::from_secs(10)),
            Action::Click { .. }
        ));
    }

    #[test]
    fn does_not_open_customers_it_cannot_serve() {
        // Without sell-dialog templates, clicking a customer would strand the bot in a dialog.
        let r = read("shop_958x1000.png");
        let mut brain = brain_with(Settings::default(), BASIC);
        match brain.decide(&r, Instant::now()) {
            Action::Wait(why) => assert!(why.contains("customer"), "{why}"),
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn serves_customers_once_it_can() {
        let r = read("shop_958x1000.png");
        let mut brain = brain_with(Settings::default(), ALL);
        let now = Instant::now();
        let (first, why) = clicked(brain.decide(&r, now));
        assert!(why.contains("customer"));
        assert!(r.bubbles.iter().any(|b| b.center == first));
        // The same customer isn't clicked twice in a row while the game reacts.
        brain.clicked(first, now);
        let (second, _) = clicked(brain.decide(&r, now + Duration::from_millis(500)));
        assert_ne!(first, second);
    }

    #[test]
    fn goes_back_to_the_shop_from_the_city() {
        let r = read("city_958x1000.png");
        let mut brain = brain_with(Settings::default(), BASIC);
        let (at, why) = clicked(brain.decide(&r, Instant::now()));
        assert!(near(at, (332, 907), 8), "{at:?}");
        assert!(why.contains("shop"), "{why}");
    }

    /// A brain that knows exactly what the shipped templates can see.
    fn real_brain(settings: Settings) -> Brain {
        Brain::new(settings, |b| Library::get().knows(b))
    }

    #[test]
    fn serves_customers_with_the_shipped_templates() {
        // The shop screenshot full of customers: they are served, not waited on.
        let r = read("shop_958x1000.png");
        let (at, why) = clicked(real_brain(Settings::default()).decide(&r, Instant::now()));
        assert!(why.contains("customer"), "{why}");
        assert!(r.bubbles.iter().any(|b| b.center == at));
    }

    #[test]
    fn skips_bubbles_that_open_something_else() {
        // A bubble that opens a popup instead of a customer's dialog (the shopkeeper's
        // achievement medal opens Achievements) is passed over once the popup is closed.
        let shop = read("shop_958x1000.png");
        let popup = read("pass_popup_1280x673.png");
        let t0 = Instant::now();
        let mut b = real_brain(Settings::default());
        let (first, _) = clicked(b.decide(&shop, t0));
        let (_, why) = clicked(b.decide(&popup, t0 + Duration::from_secs(1)));
        assert!(why.contains("Closing"), "{why}");
        b.reacted(first);
        let (next, _) = clicked(b.decide(&shop, t0 + Duration::from_secs(10)));
        assert!(!near(next, first, 30), "tapped {first:?} again");
        // A bubble that opened a real customer's dialog stays a customer.
        let mut b = real_brain(Settings::default());
        let (first, _) = clicked(b.decide(&shop, t0));
        b.decide(&read("sell_1280x673.png"), t0 + Duration::from_secs(1));
        b.decide(&popup, t0 + Duration::from_secs(2));
        b.reacted(first);
        let (next, _) = clicked(b.decide(&shop, t0 + Duration::from_secs(10)));
        assert_eq!(next, first);
    }

    #[test]
    fn sells_in_a_real_sell_dialog() {
        // Energy 32%: neither surcharge (80%) nor discount (<25%), so a plain sale.
        let mut b = real_brain(Settings::default());
        let (at, why) = clicked(b.decide(&read("sell_1280x673.png"), Instant::now()));
        assert!(near(at, (605, 319), 6), "{at:?}");
        assert!(why.contains("Selling"), "{why}");
        // Energy is low enough to discount when the threshold is above it.
        let r = Reading {
            energy_pct: Some(Settings::default().discount_below_energy_pct - 1),
            ..read("sell_1280x673.png")
        };
        let (at, _) = clicked(real_brain(Settings::default()).decide(&r, Instant::now()));
        assert!(near(at, (610, 209), 6), "discount at {at:?}");
        // Once discounted (Discount greyed out), it finishes the sale instead of re-clicking it.
        let r = Reading {
            energy_pct: Some(Settings::default().discount_below_energy_pct - 1),
            ..read("sell_discounted_1280x673.png")
        };
        let (at, _) = clicked(real_brain(Settings::default()).decide(&r, Instant::now()));
        assert!(near(at, (605, 319), 6), "sell at {at:?}");
    }

    #[test]
    fn turns_away_customers_wanting_out_of_stock_items() {
        let r = read("sell_out_of_stock_1280x673.png");
        let mut b = real_brain(Settings::default());
        let t0 = Instant::now();
        // Not while the dialog may still be sliding in...
        assert!(matches!(b.decide(&r, t0), Action::Wait(_)));
        // ...then Refuse (never Restock, which crafts and can cost gems).
        let (at, why) = clicked(b.decide(&r, t0 + Duration::from_secs(3)));
        assert!(near(at, (318, 319), 6), "{at:?}");
        assert!(why.contains("out of stock"), "{why}");
    }

    #[test]
    fn collects_a_real_finished_craft() {
        let r = read("craft_ready_1280x673.png");
        let (at, why) = clicked(real_brain(Settings::default()).decide(&r, Instant::now()));
        assert!(near(at, (846, 477), 6), "{at:?}");
        assert!(why.contains("craft"), "{why}");
        // At the game's own 1600x900, over the green slots of a newer game version.
        let r = read("crafts_ready_960x540.png");
        assert!(!r.craft_slot_free, "the + badge is not a free slot");
        let (at, why) = clicked(real_brain(Settings::default()).decide(&r, Instant::now()));
        assert!(near(at, (840, 511), 6), "{at:?}");
        assert!(why.contains("craft"), "{why}");
    }

    #[test]
    fn closes_menus_and_offers_it_does_not_handle() {
        for (name, at) in [
            ("craft_menu_1280x673.png", (941, 61)),
            // An event pass offer: the X, never the gem "Unlock" button.
            ("pass_popup_1280x673.png", (670, 145)),
        ] {
            let (got, why) =
                clicked(real_brain(Settings::default()).decide(&read(name), Instant::now()));
            assert!(near(got, at, 6), "{name}: {got:?} ({why})");
        }
    }

    #[test]
    fn visits_the_market_through_real_screens() {
        let t0 = Instant::now();
        let mut b = real_brain(Settings::default());
        // Shop with nobody waiting, level 30: off to the city...
        let shop = Reading {
            size: (967, 508),
            shop: true,
            shop_level: Some(30),
            buttons: vec![(Button::City, (29, 475)), (Button::Craft, (909, 476))],
            ..Reading::default()
        };
        let (at, why) = clicked(b.decide(&shop, t0));
        assert_eq!(at, (29, 475), "{why}");
        assert!(why.contains("market"), "{why}");
        // ...into the market...
        let (at, _) = clicked(b.decide(
            &read("city_market_1280x673.png"),
            t0 + Duration::from_secs(3),
        ));
        assert!(near(at, (142, 475), 6), "{at:?}");
        // ...and, with nothing to collect, closed again.
        let (at, _) = clicked(b.decide(&read("market_1280x673.png"), t0 + Duration::from_secs(6)));
        assert!(near(at, (614, 151), 6), "{at:?}");
        // ...then back to the shop.
        let (at, why) = clicked(b.decide(
            &read("city_market_1280x673.png"),
            t0 + Duration::from_secs(9),
        ));
        assert!(near(at, (29, 475), 6), "{at:?} ({why})");
    }

    // ---- decisions on synthetic readings ---------------------------------------------------

    fn sell_dialog(energy: Option<u8>) -> Reading {
        Reading {
            size: (960, 540),
            buttons: vec![
                (Button::Sell, (480, 450)),
                (Button::Surcharge, (600, 450)),
                (Button::Discount, (360, 450)),
            ],
            energy_pct: energy,
            ..Reading::default()
        }
    }

    fn settings(surcharge_at: u8) -> Settings {
        Settings {
            surcharge_at_energy_pct: surcharge_at,
            ..Settings::default()
        }
    }

    #[test]
    fn surcharges_when_energy_is_high() {
        let mut b = brain_with(settings(80), ALL);
        let (at, why) = clicked(b.decide(&sell_dialog(Some(85)), Instant::now()));
        assert_eq!(at, (600, 450));
        assert!(why.contains("Surcharg"));
        let (at, _) = clicked(b.decide(&sell_dialog(Some(80)), Instant::now()));
        assert_eq!(at, (600, 450), "threshold is inclusive");
    }

    #[test]
    fn sells_normally_in_between() {
        let mut b = brain_with(settings(80), ALL);
        let (at, _) = clicked(b.decide(&sell_dialog(Some(50)), Instant::now()));
        assert_eq!(at, (480, 450));
    }

    #[test]
    fn discounts_when_energy_is_low() {
        let mut b = brain_with(settings(80), ALL);
        let low = Settings::default().discount_below_energy_pct - 1;
        let (at, why) = clicked(b.decide(&sell_dialog(Some(low)), Instant::now()));
        assert_eq!(at, (360, 450));
        assert!(why.contains("Discount"));
    }

    #[test]
    fn never_surcharges_when_disabled_or_energy_unknown() {
        let mut b = brain_with(settings(0), ALL);
        let (at, _) = clicked(b.decide(&sell_dialog(Some(100)), Instant::now()));
        assert_eq!(at, (480, 450));
        let mut b = brain_with(settings(80), ALL);
        let (at, _) = clicked(b.decide(&sell_dialog(None), Instant::now()));
        assert_eq!(at, (480, 450));
    }

    #[test]
    fn collects_finished_crafts_then_restarts_crafting() {
        let mut b = brain_with(Settings::default(), ALL);
        let t0 = Instant::now();
        let done = Reading {
            size: (960, 540),
            shop: true,
            craft_slot_free: true,
            buttons: vec![
                (Button::City, (29, 507)),
                (Button::Craft, (902, 508)),
                (Button::CollectCraft, (900, 300)),
            ],
            ..Reading::default()
        };
        let (at, why) = clicked(b.decide(&done, t0));
        assert_eq!(at, (900, 300));
        assert!(why.contains("craft"));
        // Back in the shop with nobody waiting: open the crafting menu...
        let mut shop = done.clone();
        shop.buttons.pop();
        let (at, why) = clicked(b.decide(&shop, t0 + Duration::from_secs(2)));
        assert_eq!(at, (902, 508));
        assert!(why.contains("crafting"));
        // ...and craft again once that menu shows its button.
        let menu = Reading {
            size: (960, 540),
            buttons: vec![(Button::CraftAgain, (500, 300))],
            ..Reading::default()
        };
        let (at, _) = clicked(b.decide(&menu, t0 + Duration::from_secs(3)));
        assert_eq!(at, (500, 300));
    }

    #[test]
    fn crafting_errand_needs_templates_for_every_screen() {
        let mut b = brain_with(Settings::default(), BASIC);
        let shop = Reading {
            size: (960, 540),
            shop: true,
            buttons: vec![(Button::City, (29, 507)), (Button::Craft, (902, 508))],
            ..Reading::default()
        };
        assert!(matches!(b.decide(&shop, Instant::now()), Action::Wait(_)));
    }

    #[test]
    fn errand_gives_up_when_the_next_screen_never_comes() {
        let mut b = brain_with(Settings::default(), ALL);
        let t0 = Instant::now();
        let shop = Reading {
            size: (960, 540),
            shop: true,
            craft_slot_free: true,
            buttons: vec![(Button::City, (29, 507)), (Button::Craft, (902, 508))],
            ..Reading::default()
        };
        assert!(matches!(b.decide(&shop, t0), Action::Click { .. })); // opens Craft
        let unknown = Reading {
            size: (960, 540),
            ..Reading::default()
        };
        assert!(matches!(
            b.decide(&unknown, t0 + Duration::from_secs(1)),
            Action::Wait(_)
        ));
        // After the timeout the errand is dropped and the bot is free again.
        let a = b.decide(&unknown, t0 + Duration::from_secs(30));
        assert!(
            matches!(&a, Action::Wait(w) if w.contains("recognize")),
            "{a:?}"
        );
    }

    #[test]
    fn market_only_at_the_configured_level() {
        let shop = |level| Reading {
            size: (960, 540),
            shop: true,
            shop_level: level,
            buttons: vec![(Button::City, (29, 507)), (Button::Craft, (902, 508))],
            ..Reading::default()
        };
        let market = &[Button::City, Button::Market, Button::Close, Button::Shop];
        let s = Settings {
            market_level: 10,
            ..Settings::default()
        };
        let t0 = Instant::now();

        let mut b = brain_with(s.clone(), market);
        let (at, why) = clicked(b.decide(&shop(Some(30)), t0));
        assert_eq!(at, (29, 507), "goes to the city");
        assert!(why.contains("market"));

        let mut b = brain_with(s.clone(), market);
        assert!(matches!(b.decide(&shop(Some(9)), t0), Action::Wait(_)));
        let mut b = brain_with(s.clone(), market);
        assert!(matches!(b.decide(&shop(None), t0), Action::Wait(_)));
        let off = Settings {
            use_market: false,
            ..s
        };
        let mut b = brain_with(off, market);
        assert!(matches!(b.decide(&shop(Some(30)), t0), Action::Wait(_)));
    }

    #[test]
    fn refuses_to_act_in_a_portrait_window() {
        let mut r = sell_dialog(Some(90));
        r.size = (540, 1100);
        let mut b = brain_with(Settings::default(), ALL);
        assert!(matches!(b.decide(&r, Instant::now()), Action::Wait(_)));
    }

    #[test]
    fn clicks_map_back_to_window_pixels() {
        let frame = Frame {
            width: 1600,
            height: 900,
            rgba: Vec::new(),
        };
        let mut rng = Rng::new(7);
        for _ in 0..20 {
            let (x, y) = to_window((480, 270), (960, 540), &frame, &mut rng);
            assert!(x.abs_diff(800) <= 2 && y.abs_diff(450) <= 2, "{x},{y}");
            let (x, y) = to_window((959, 539), (960, 540), &frame, &mut rng);
            assert!(x < 1600 && y < 900);
        }
    }

    // ---- HUD amounts, reaction detection, recovery -----------------------------------------

    #[test]
    fn hud_amounts_parse_like_the_game_prints_them() {
        assert_eq!(parse_amount("347"), Some(347));
        assert_eq!(parse_amount("5,697"), Some(5697));
        assert_eq!(parse_amount("29.86M"), Some(29_860_000));
        // At some window sizes the decimal point reads as a comma.
        assert_eq!(parse_amount("29,86M"), Some(29_860_000));
        assert_eq!(parse_amount("1.2K"), Some(1200));
        assert_eq!(parse_amount("3B"), Some(3_000_000_000));
        assert_eq!(parse_amount("2?5"), None);
        assert_eq!(parse_amount(""), None);
    }

    #[test]
    fn reads_gold_and_gems() {
        for name in [
            "sell_1280x673.png",
            "craft_ready_1280x673.png",
            "market_1280x673.png",
        ] {
            let r = read(name);
            assert_eq!((r.gold, r.gems), (Some(29_860_000), Some(347)), "{name}");
        }
    }

    fn solid(w: u32, h: u32, rgb: [u8; 3]) -> Frame {
        Frame {
            width: w,
            height: h,
            rgba: (0..w * h)
                .flat_map(|_| [rgb[0], rgb[1], rgb[2], 255])
                .collect(),
        }
    }

    fn paint(f: &mut Frame, x0: u32, y0: u32, w: u32, h: u32, rgb: [u8; 3]) {
        for y in y0..y0 + h {
            for x in x0..x0 + w {
                let i = ((y * f.width + x) * 4) as usize;
                f.rgba[i..i + 3].copy_from_slice(&rgb);
            }
        }
    }

    #[test]
    fn notices_when_the_game_reacts_to_a_click() {
        let before = solid(1600, 900, [90, 60, 40]);
        let t0 = Thumb::new(&before);
        assert_eq!(Thumb::new(&before), t0, "same picture, same thumbnail");
        // Nothing changed: no reaction.
        assert!(!t0.reacted(&t0, (0.5, 0.5)));
        // A customer walking by far from the click is not a reaction.
        let mut walk = solid(1600, 900, [90, 60, 40]);
        paint(&mut walk, 100, 100, 60, 120, [200, 200, 200]);
        assert!(!Thumb::new(&walk).reacted(&t0, (0.6, 0.5)));
        // A button greying out under the click is.
        let mut grey = solid(1600, 900, [90, 60, 40]);
        paint(&mut grey, 900, 420, 170, 50, [200, 200, 200]);
        assert!(Thumb::new(&grey).reacted(&t0, (985.0 / 1600.0, 445.0 / 900.0)));
        // So is a dialog closing (most of the picture changes).
        let gone = solid(1600, 900, [20, 120, 30]);
        assert!(Thumb::new(&gone).reacted(&t0, (0.1, 0.1)));
    }

    #[test]
    fn a_reaction_allows_clicking_the_same_spot_again() {
        // The next line of a dialog is tapped as soon as the game showed the previous one.
        let r = read("dialog_1280x673.png");
        let mut brain = brain_with(Settings::default(), BASIC);
        let now = Instant::now();
        let (at, _) = clicked(brain.decide(&r, now));
        brain.clicked(at, now);
        let soon = now + Duration::from_millis(300);
        assert!(matches!(brain.decide(&r, soon), Action::Wait(_)));
        brain.reacted(at);
        assert!(matches!(brain.decide(&r, soon), Action::Click { .. }));
    }

    #[test]
    fn reads_the_refusal_warning() {
        let r = read("refuse_warning_1600x900.png");
        let yes = r.button(Button::ConfirmRefuse).expect("Yes on the warning");
        assert!(near(yes, (544, 338), 6), "{yes:?}");
        // The sell dialog's buttons behind the warning don't count.
        assert!(!r.selling(), "{:?}", r.buttons);
        assert_eq!(r.energy_pct, Some(40));
        // A green Yes anywhere else (e.g. spending gems) is never reported.
        for &(name, ..) in SCREENS {
            if name != "refuse_warning_1600x900" {
                let r = read(name);
                assert!(r.button(Button::ConfirmRefuse).is_none(), "{name}");
            }
        }
    }

    #[test]
    fn confirms_only_its_own_refusal() {
        let warning = read("refuse_warning_1600x900.png");
        let oos = read("sell_out_of_stock_1280x673.png");
        let t0 = Instant::now();
        let click = |a: Action| match a {
            Action::Click { at, intent, .. } => (at, intent),
            other => panic!("expected a click, got {other:?}"),
        };
        // A warning the bot didn't cause gets No (left of Yes), which never costs anything.
        let mut b = real_brain(Settings::default());
        let (at, intent) = click(b.decide(&warning, t0));
        assert!(near(at, (416, 338), 8), "{at:?}");
        assert_eq!(intent, Intent::Close);
        // After its own Refuse: Yes, and that is when the refusal counts.
        let mut b = real_brain(Settings::default());
        b.decide(&oos, t0);
        let t1 = t0 + Duration::from_secs(3);
        assert_eq!(click(b.decide(&oos, t1)).1, Intent::Refuse);
        let (at, intent) = click(b.decide(&warning, t1 + Duration::from_secs(1)));
        assert!(near(at, (544, 338), 6), "{at:?}");
        assert_eq!(intent, Intent::ConfirmRefuse);
        // Long after it, the same warning is no longer taken as ours.
        let late = t1 + Duration::from_secs(30);
        assert_eq!(click(b.decide(&warning, late)).1, Intent::Close);
    }

    /// What the shipped templates make of `name`: where it clicks and what for.
    fn real_click(name: &str) -> ((u32, u32), Intent) {
        match real_brain(Settings::default()).decide(&read(name), Instant::now()) {
            Action::Click { at, intent, .. } => (at, intent),
            other => panic!("{name}: expected a click, got {other:?}"),
        }
    }

    #[test]
    fn accepts_free_gifts() {
        let r = read("gift_960x540.png");
        assert!(r.selling());
        let (at, intent) = real_click("gift_960x540.png");
        assert!(near(at, (611, 347), 6), "{at:?}");
        assert_eq!(intent, Intent::Gift);
        for &(name, ..) in SCREENS {
            if name != "gift_960x540" {
                assert!(read(name).button(Button::Accept).is_none(), "{name}");
            }
        }
    }

    #[test]
    fn backs_out_of_selected_furniture() {
        let (at, intent) = real_click("furniture_960x540.png");
        assert!(near(at, (864, 507), 6), "{at:?}");
        assert_eq!(intent, Intent::Close);
        for &(name, ..) in SCREENS {
            if name != "furniture_960x540" {
                assert!(read(name).button(Button::Back).is_none(), "{name}");
            }
        }
    }

    #[test]
    fn collects_rewards() {
        let (at, intent) = real_click("reward_960x540.png");
        assert!(near(at, (480, 506), 6), "{at:?}");
        assert_eq!(intent, Intent::Close);
        let (at, intent) = real_click("item_received_960x540.png");
        assert!(near(at, (480, 510), 6), "{at:?}");
        assert_eq!(intent, Intent::Close);
        for &(name, ..) in SCREENS {
            if !["reward_960x540", "item_received_960x540"].contains(&name) {
                assert!(read(name).button(Button::Continue).is_none(), "{name}");
            }
        }
    }

    #[test]
    fn reads_on_through_story_dialogs_without_their_marker() {
        let r = read("story_960x540.png");
        let at = r.more.expect("story dialog");
        // Inside the text box along the bottom.
        assert!(at.1 > 540 * 85 / 100 && at.1 < 540 * 97 / 100, "{at:?}");
        assert_eq!(real_click("story_960x540.png").1, Intent::Read);
        // Nothing else letterboxed with a cream box at the bottom passes for one.
        for name in [
            "shop_958x1000",
            "sell_1280x673",
            "tutorial_1280x720",
            "gift_960x540",
        ] {
            assert!(read(name).more.is_none(), "{name}");
        }
    }

    #[test]
    fn energy_ignores_marks_around_the_counter() {
        assert_eq!(parse_energy("118/290"), Some(40));
        // The counter frame's edge, read past the number at 1600x900.
        assert_eq!(parse_energy("118/290/,"), Some(40));
        assert_eq!(parse_energy(",93/290."), Some(32));
        assert_eq!(parse_energy("290/290"), Some(100));
        assert_eq!(parse_energy("1?8/290"), None);
        assert_eq!(parse_energy("118"), None);
    }

    #[test]
    fn clicks_say_what_they_are_for() {
        let intent = |a: Action| match a {
            Action::Click { intent, .. } => intent,
            other => panic!("expected a click, got {other:?}"),
        };
        let t0 = Instant::now();
        let mut b = brain_with(settings(80), ALL);
        assert_eq!(
            intent(b.decide(&sell_dialog(Some(90)), t0)),
            Intent::Surcharge
        );
        assert_eq!(intent(b.decide(&sell_dialog(Some(50)), t0)), Intent::Sell);
        assert_eq!(
            intent(b.decide(&sell_dialog(Some(5)), t0)),
            Intent::Discount
        );
        let mut b = real_brain(Settings::default());
        let oos = read("sell_out_of_stock_1280x673.png");
        b.decide(&oos, t0);
        assert_eq!(
            intent(b.decide(&oos, t0 + Duration::from_secs(3))),
            Intent::Refuse
        );
        let mut b = real_brain(Settings::default());
        let ready = read("craft_ready_1280x673.png");
        assert_eq!(intent(b.decide(&ready, t0)), Intent::CollectCraft);
        let mut b = real_brain(Settings::default());
        assert_eq!(
            intent(b.decide(&read("shop_958x1000.png"), t0)),
            Intent::Customer
        );
        let mut b = real_brain(Settings::default());
        assert_eq!(
            intent(b.decide(&read("market_1280x673.png"), t0)),
            Intent::Close
        );
    }

    #[test]
    fn discount_threshold_is_a_setting() {
        let s = Settings {
            discount_below_energy_pct: 0,
            ..settings(80)
        };
        let (at, _) = clicked(brain_with(s, ALL).decide(&sell_dialog(Some(5)), Instant::now()));
        assert_eq!(at, (480, 450), "0 = never discount");
        let s = Settings {
            discount_below_energy_pct: 60,
            ..settings(80)
        };
        let (at, _) = clicked(brain_with(s, ALL).decide(&sell_dialog(Some(50)), Instant::now()));
        assert_eq!(at, (360, 450));
    }

    #[test]
    fn recovers_from_screens_it_does_not_know() {
        let unknown = Reading {
            size: (960, 540),
            ..Reading::default()
        };
        let mut b = real_brain(Settings::default());
        let t0 = Instant::now();
        assert!(matches!(b.decide(&unknown, t0), Action::Wait(_)));
        // After a while it taps a harmless spot (top middle, away from the HUD's buttons)...
        let (at, why) = clicked(b.decide(&unknown, t0 + Duration::from_secs(9)));
        assert!(at.1 < 30 && at.0.abs_diff(480) < 50, "{at:?} ({why})");
        assert!(!b.wants_restart(t0 + Duration::from_secs(60)));
        // ...and if nothing is ever recognized, asks for the game to be restarted.
        assert!(b.wants_restart(t0 + Duration::from_secs(5 * 60)));
        // A known screen resets that.
        b.decide(
            &read("city_market_1280x673.png"),
            t0 + Duration::from_secs(301),
        );
        assert!(!b.wants_restart(t0 + Duration::from_secs(302)));
    }

    #[test]
    fn ui_holding_still_is_safe_to_click() {
        let a = read("sell_1280x673.png");
        assert!(a.same_ui(&a.clone()));
        let mut moved = a.clone();
        moved.buttons[0].1.1 += 6;
        assert!(!a.same_ui(&moved), "a dialog still sliding in");
        let mut fewer = a.clone();
        fewer.buttons.pop();
        assert!(!a.same_ui(&fewer));
        // Customers walking about (bubbles moving) don't count.
        let mut walking = read("shop_958x1000.png");
        let still = walking.clone();
        walking.bubbles.iter_mut().for_each(|b| b.center.0 += 9);
        assert!(still.same_ui(&walking));
    }

    #[test]
    fn labels_what_it_sees_for_the_live_view() {
        let r = read("sell_1280x673.png");
        for label in ["Sell", "Refuse", "Discount", "Surcharge"] {
            assert!(
                r.seen.iter().any(|(l, _)| l == label),
                "{label}: {:?}",
                r.seen
            );
        }
        let r = read("shop_958x1000.png");
        assert!(r.seen.iter().filter(|(l, _)| l == "Customer").count() >= 5);
    }

    #[test]
    fn crafting_menu_cards() {
        let c = Canvas::new(fixture("craft_menu_1280x673.png"));
        let r = Library::get().read(&c);
        assert!(r.craft_menu && !r.shop);
        let cards = vision::craft_cards(&c, &r);
        // Gladius, Sweet Grass, Studded Armor, (two locked elements left out), Doublet,
        // Stealth Knife, Balisong (red "3/4": not enough), Black Robe.
        let xs: Vec<(u32, bool)> = cards.iter().map(|k| (k.at.0, k.craftable)).collect();
        assert_eq!(xs.len(), 7, "{xs:?}");
        assert_eq!(
            xs.iter().map(|k| k.1).collect::<Vec<_>>(),
            [true, true, true, true, true, false, true],
            "{xs:?}"
        );
        assert!(
            xs[5].0.abs_diff(774) <= 4,
            "Balisong is the 6th card shown: {xs:?}"
        );
        // The first craftable card is what gets tapped.
        assert!(near(r.button(Button::CraftAgain).unwrap(), (52, 364), 6));
        // No cards anywhere else.
        for name in [
            "market_1280x673.png",
            "pass_popup_1280x673.png",
            "sell_1280x673.png",
        ] {
            let c = Canvas::new(fixture(name));
            let r = Library::get().read(&c);
            assert!(
                vision::craft_cards(&c, &r).is_empty() && !r.craft_menu,
                "{name}"
            );
        }
    }

    #[test]
    fn inventory_at_the_games_own_size() {
        let r = read("inventory_1600x900.png");
        assert_eq!(r.size, (960, 540));
        // Its cards look like the crafting menu's, but it isn't: nothing to craft here.
        assert!(!r.craft_menu && r.button(Button::CraftAgain).is_none());
        assert!(!r.shop && !r.selling());
        assert!(near(r.button(Button::Close).unwrap(), (934, 61), 6));
        assert_eq!(
            (r.gold, r.gems, r.shop_level),
            (Some(29_860_000), Some(347), Some(30))
        );
        let (at, _) = clicked(real_brain(Settings::default()).decide(&r, Instant::now()));
        assert!(near(at, (934, 61), 6), "closes it: {at:?}");
    }

    #[test]
    fn sees_free_crafting_slots() {
        // The yellow count badge on Craft ("3" with one slot busy, "4" with none).
        for name in [
            "craft_ready_1280x673.png",
            "craft_running_1280x673.png",
            "shop_958x1000.png",
            "tutorial_1280x720.png",
        ] {
            assert!(read(name).craft_slot_free, "{name}");
        }
        for name in ["craft_menu_1280x673.png", "city_market_1280x673.png"] {
            assert!(!read(name).craft_slot_free, "{name}");
        }
    }

    #[test]
    fn crafts_only_with_a_free_slot() {
        let t0 = Instant::now();
        let shop = |free| Reading {
            size: (960, 540),
            shop: true,
            craft_slot_free: free,
            buttons: vec![(Button::City, (29, 507)), (Button::Craft, (902, 508))],
            ..Reading::default()
        };
        let mut b = real_brain(Settings {
            use_market: false,
            ..Settings::default()
        });
        assert!(matches!(b.decide(&shop(false), t0), Action::Wait(_)));
        let (at, why) = clicked(b.decide(&shop(true), t0));
        assert_eq!(at, (902, 508), "{why}");
        // The real menu: the first card that can be made, then the menu is closed.
        let menu = read("craft_menu_1280x673.png");
        let (at, why) = clicked(b.decide(&menu, t0 + Duration::from_secs(1)));
        assert!(near(at, (52, 364), 6), "{at:?} ({why})");
        let (at, _) = clicked(b.decide(&menu, t0 + Duration::from_secs(2)));
        assert!(near(at, (941, 61), 6), "closes the menu: {at:?}");
    }

    #[test]
    fn retries_an_errand_step_whose_click_was_not_sent() {
        let t0 = Instant::now();
        let shop = Reading {
            size: (960, 540),
            shop: true,
            craft_slot_free: true,
            buttons: vec![(Button::City, (29, 507)), (Button::Craft, (902, 508))],
            ..Reading::default()
        };
        let mut b = real_brain(Settings {
            use_market: false,
            ..Settings::default()
        });
        b.decide(&shop, t0);
        let menu = read("craft_menu_1280x673.png");
        let (card, _) = clicked(b.decide(&menu, t0 + Duration::from_secs(1)));
        // The user was busy with the mouse: the card tap never happened. Tap it again rather
        // than closing the menu as if it had.
        b.click_failed();
        let (again, _) = clicked(b.decide(&menu, t0 + Duration::from_secs(2)));
        assert_eq!(again, card);
    }

    #[test]
    fn leaves_the_crafting_menu_when_nothing_can_be_made() {
        let t0 = Instant::now();
        let mut b = real_brain(Settings::default());
        let shop = Reading {
            size: (960, 540),
            shop: true,
            craft_slot_free: true,
            buttons: vec![(Button::City, (29, 507)), (Button::Craft, (902, 508))],
            ..Reading::default()
        };
        b.decide(&shop, t0);
        // The menu with every card short of something.
        let mut menu = read("craft_menu_1280x673.png");
        menu.buttons.retain(|(k, _)| *k != Button::CraftAgain);
        let (at, why) = clicked(b.decide(&menu, t0 + Duration::from_secs(1)));
        assert!(near(at, (941, 61), 6), "closes it at once: {at:?} ({why})");
        // ...and doesn't reopen it straight away.
        let a = b.decide(&shop, t0 + Duration::from_secs(30));
        assert!(
            !matches!(&a, Action::Click { at, .. } if *at == (902, 508)),
            "{a:?}"
        );
    }

    /// Reads the running game (never clicks) and checks capture -> decision stays fast:
    /// `cargo test --release --test tests -- --ignored reads_the_running_game --nocapture`.
    #[test]
    #[ignore = "needs Shop Titans running; read-only"]
    fn reads_the_running_game() {
        use coinkeeper::game::screen::Screen;
        use coinkeeper::types::PlayMode;
        let mut screen = Screen::attach(PlayMode::Idle).expect("Shop Titans must be running");
        let lib = Library::get();
        let mut brain = real_brain(Settings::default());
        let mut worst = Duration::ZERO;
        for i in 0..20 {
            let frame = screen.capture().expect("capture");
            let t = Instant::now();
            let r = lib.read(&Canvas::from_frame(&frame));
            let action = brain.decide(&r, Instant::now());
            let took = t.elapsed();
            if i > 0 {
                worst = worst.max(took);
            }
            println!("{took:?}: {action:?}");
        }
        assert!(
            worst < Duration::from_millis(50),
            "slowest frame took {worst:?}"
        );
    }

    /// Frame -> decision speed at the game's own window size. Needs an optimized build:
    /// `cargo test --release --test tests -- --ignored read_is_fast`.
    #[test]
    #[ignore = "timing; run with --release"]
    fn read_is_fast_at_1600x900() {
        let lib = Library::get();
        let mut worst = Duration::ZERO;
        for &(name, ..) in SCREENS {
            let img = fixture(name).resize(1600, 900);
            let frame = Frame {
                width: img.w,
                height: img.h,
                rgba: img
                    .px
                    .iter()
                    .flat_map(|p| [p[0], p[1], p[2], 255])
                    .collect(),
            };
            let mut brain = real_brain(Settings::default());
            let mut best = Duration::MAX;
            for _ in 0..10 {
                let t = Instant::now();
                let r = lib.read(&Canvas::from_frame(&frame));
                brain.decide(&r, Instant::now());
                best = best.min(t.elapsed());
            }
            println!("{name}: {best:?}");
            worst = worst.max(best);
        }
        assert!(
            worst < Duration::from_millis(50),
            "slowest frame took {worst:?}"
        );
    }
}

mod screen {
    //! Live tests against a running Shop Titans. Ignored by default; run on a machine with the
    //! game installed:
    //!
    //! ```sh
    //! cargo test --test tests screen:: -- --ignored --test-threads=1 --nocapture
    //! ```
    //!
    //! Captures are written to `target/tmp/screen/*.png` for a human to look at.

    use coinkeeper::game;
    use coinkeeper::game::screen::{self, Frame, Screen};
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

        /// Panics if the pointer isn't back where it was at `before`, unless the user touched
        /// mouse or keyboard since (a Background click lends the cursor to the game briefly).
        pub fn assert_pointer_home(before: State) {
            let now = state();
            if now.input_tick == before.input_tick {
                assert_eq!(now.cursor, before.cursor, "the pointer wasn't put back");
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

        pub fn assert_pointer_home(_before: State) {}
    }

    /// Runs everywhere (CI): Background mode is either available or says why and points to Idle
    /// mode (Windows needs Graphics Capture; Linux and macOS always offer it), and it says how
    /// it clicks: seamless on Windows, a brief focus hop on macOS, and on Linux whichever fits
    /// where the game runs (no game in CI: the hop).
    #[test]
    fn background_mode_is_available_or_says_why() {
        match screen::background_supported() {
            Ok(()) => {}
            Err(why) => {
                if !cfg!(windows) {
                    panic!("Background mode must be offered on Linux and macOS: {why}");
                }
                assert!(why.contains("Idle mode"), "unhelpful reason: {why}");
            }
        }
        let style = screen::background_style();
        if cfg!(windows) {
            assert_eq!(style, screen::BackgroundStyle::Seamless);
        }
        if cfg!(target_os = "macos") {
            assert_eq!(style, screen::BackgroundStyle::FocusHop);
        }
        assert_eq!(screen::BackgroundStyle::FocusHop.label(), "brief focus hop");
        for s in [screen::BackgroundStyle::Seamless, style] {
            assert!(!s.describe().is_empty());
        }
        assert!(screen::BACKGROUND_STILL_FOR < screen::BACKGROUND_STILL_WAIT);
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
        let mut times = Vec::new();
        for _ in 0..60 {
            let before = desktop::state();
            let t = Instant::now();
            s.capture().expect("repeat capture");
            times.push(t.elapsed());
            desktop::assert_untouched(before, desktop::state());
            std::thread::sleep(Duration::from_millis(5));
        }
        times.sort();
        let (median, p95) = (times[times.len() / 2], times[times.len() * 95 / 100]);
        println!(
            "capture: median {median:?}, p95 {p95:?}, max {:?}",
            times.last().unwrap()
        );
        assert!(median < Duration::from_millis(15), "capture is too slow");
    }

    /// Proves a Background-mode click registers in the game while it stays in the background:
    /// focus stays where it was and the user's pointer ends up where it was. Show a story dialog
    /// first (see `click_target`), keep another window focused and leave the mouse alone for a
    /// moment. Compares against a no-click control and prints click -> reaction latency.
    ///
    /// Result on Windows 11 / Shop Titans (Steam, December 2026), game window unfocused on a
    /// second monitor, Inventory button as target: PASSES. From a harness opening and closing
    /// the Inventory through `Screen::click` 12 times, 45 s apart: 12/12 registered, focus
    /// untouched, pointer back home every time, cursor lent 31-33 ms, the game visibly reacting
    /// 97-177 ms after the call began. (A build without the one-frame activation lead missed the
    /// first click after a pause: 19/20.) Mouse moves injected mid-click were held back and
    /// applied once the pointer was home. See `background_click_recipes` for what the recipe
    /// needs.
    #[test]
    #[ignore = "needs Shop Titans showing a story dialog; clicks in the game"]
    fn background_click_registers() {
        let mut s = attach(PlayMode::Background);
        let (w, h) = s.client_size().unwrap();
        let ((x, y), region) = click_target(w, h);
        let wait = Duration::from_millis(1500);
        let (control, _, _) = change_over(&mut s, region, wait, |_| {});
        let before = s.capture().unwrap();
        let state = desktop::state();
        let t = Instant::now();
        s.click(x, y).expect("click");
        let call = t.elapsed();
        desktop::assert_untouched(state, desktop::state());
        desktop::assert_pointer_home(state);
        let mut reaction = None;
        let mut after = s.capture().unwrap();
        while t.elapsed() < wait {
            after = s.capture().unwrap();
            if reaction.is_none() && changed_fraction(&before, &after, region) > control + 0.03 {
                reaction = Some(t.elapsed());
            }
            std::thread::sleep(Duration::from_millis(2));
        }
        let clicked = changed_fraction(&before, &after, region);
        save_png(&before, "click_before.png");
        save_png(&after, "click_after.png");
        println!(
            "clicked ({x}, {y}) in {w}x{h}: region changed {:.1}% (no-click control {:.1}%); \
             click took {call:?}, game reacted after {reaction:?}",
            clicked * 100.0,
            control * 100.0
        );
        assert!(
            reaction.is_some(),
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

    /// Windows: which parts of the Background click recipe matter, for the record. Each variant
    /// sends its messages through the game's sent-message queue (`SendNotifyMessage`) and counts
    /// game frames with `SendMessageTimeout(WM_NULL)`, which returns at the game's next message
    /// pump. Run with a story dialog showing, the game *not* focused, and leave the mouse alone
    /// (the test waits until you've been idle 30 s, since variants move your cursor).
    ///
    /// Earlier, message-only recipes (posted or sent, with and without fake activation,
    /// `WM_SETCURSOR`) were all ignored: without activation the game ignores mouse messages,
    /// and with it the press lands at the *real* cursor. Found on Windows 11 / Shop Titans
    /// (Steam, December 2026), game unfocused on a second monitor, with an Inventory
    /// open/close target:
    /// - the cursor must be on the target: with no warp the click is ignored;
    /// - `WM_ACTIVATE` registers (`WM_ACTIVATEAPP` isn't needed);
    /// - press and release in the same frame are ignored;
    /// - putting the cursor back as soon as the release is handled is flaky: the game samples
    ///   the cursor in the frame update right after its message pump, and a sync message can
    ///   return while that pump is still draining. The shipped recipe waits half a frame after
    ///   each sync (press, then release) before the next step.
    #[cfg(windows)]
    #[test]
    #[ignore = "needs Shop Titans showing a story dialog; clicks in the game and moves your cursor"]
    fn background_click_recipes() {
        use windows::Win32::Foundation::{HWND, LPARAM, POINT, WPARAM};
        use windows::Win32::Graphics::Gdi::ClientToScreen;
        use windows::Win32::System::SystemInformation::GetTickCount;
        use windows::Win32::UI::HiDpi::{
            DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, SetThreadDpiAwarenessContext,
        };
        use windows::Win32::UI::Input::KeyboardAndMouse::{GetLastInputInfo, LASTINPUTINFO};
        use windows::Win32::UI::WindowsAndMessaging::*;
        use windows::core::w;

        let idle_ms = || {
            let mut info = LASTINPUTINFO {
                cbSize: size_of::<LASTINPUTINFO>() as u32,
                dwTime: 0,
            };
            // SAFETY: correctly sized out-struct.
            unsafe {
                let _ = GetLastInputInfo(&mut info);
                GetTickCount().wrapping_sub(info.dwTime)
            }
        };
        // SAFETY: plain window lookup; changes only this thread's DPI context.
        let hwnd: HWND = unsafe {
            SetThreadDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
            FindWindowW(w!("UnityWndClass"), w!("Shop Titans"))
        }
        .unwrap();
        let mut s = attach(PlayMode::Background);
        let (w, h) = s.client_size().unwrap();
        let ((x, y), region) = click_target(w, h);
        let lp = ((y as isize) << 16) | x as isize;
        let mut target = POINT {
            x: x as i32,
            y: y as i32,
        };
        // SAFETY: valid window and point.
        unsafe { ClientToScreen(hwnd, &mut target) }.unwrap();
        let notify = |m: u32, wp: usize, l: isize| {
            // SAFETY: a plain message with by-value parameters.
            unsafe { SendNotifyMessageW(hwnd, m, WPARAM(wp), LPARAM(l)) }.unwrap();
        };
        // Wait for the game's next message pump, then half a frame for its update to run.
        let frame = || {
            // SAFETY: WM_NULL does nothing.
            unsafe {
                SendMessageTimeoutW(
                    hwnd,
                    WM_NULL,
                    WPARAM(0),
                    LPARAM(0),
                    SMTO_ABORTIFHUNG,
                    500,
                    None,
                )
            };
        };
        let settle = || std::thread::sleep(Duration::from_millis(8));
        let wait = Duration::from_millis(1500);
        // (name, move the cursor onto the target, WM_ACTIVATEAPP, WM_ACTIVATE, a frame between
        // press and release, let the frame after the release update before the cursor goes back)
        for (name, warp, app, activate, hold, settle_release) in [
            ("no warp", false, false, true, true, true),
            ("warp, no activation", true, false, false, true, true),
            ("warp + WM_ACTIVATEAPP", true, true, false, true, true),
            (
                "warp + WM_ACTIVATE (shipped)",
                true,
                false,
                true,
                true,
                true,
            ),
            (
                "warp + WM_ACTIVATE, press+release in one frame",
                true,
                false,
                true,
                false,
                true,
            ),
            (
                "warp + WM_ACTIVATE, cursor back once the release is handled",
                true,
                false,
                true,
                true,
                false,
            ),
        ] {
            let deadline = Instant::now() + Duration::from_secs(1800);
            // SAFETY: trivial call.
            while idle_ms() < 30_000 || unsafe { GetForegroundWindow() } == hwnd {
                assert!(
                    Instant::now() < deadline,
                    "never idle with the game unfocused"
                );
                std::thread::sleep(Duration::from_millis(500));
            }
            let (control, _, _) = change_over(&mut s, region, wait, |_| {});
            let (clicked, _, _) = change_over(&mut s, region, wait, |_| {
                let mut home = POINT::default();
                // SAFETY: plain cursor calls.
                unsafe {
                    let _ = GetCursorPos(&mut home);
                    if warp {
                        let _ = SetCursorPos(target.x, target.y);
                    }
                }
                if app {
                    notify(WM_ACTIVATEAPP, 1, 0);
                }
                if activate {
                    notify(WM_ACTIVATE, WA_ACTIVE as usize, 0);
                }
                notify(WM_MOUSEMOVE, 0, lp);
                notify(WM_LBUTTONDOWN, 1, lp);
                if hold {
                    frame();
                    settle();
                }
                notify(WM_LBUTTONUP, 0, lp);
                frame();
                if settle_release {
                    settle();
                }
                // SAFETY: plain cursor call.
                unsafe {
                    let _ = SetCursorPos(home.x, home.y);
                }
                if activate {
                    notify(WM_ACTIVATE, WA_INACTIVE as usize, 0);
                }
                if app {
                    notify(WM_ACTIVATEAPP, 0, 0);
                }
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
}
