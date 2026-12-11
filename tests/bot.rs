//! The bot's eyes and brain against real Shop Titans screenshots (tests/fixtures/).
//!
//! Fixtures are captures of the real game window:
//! - tutorial_1280x720: a 1920x1080 tutorial step (King's "!" bubble, green arrow,
//!   customers), scaled down to check resolution independence.
//! - shop_958x1000: a level-30 shop, camera zoomed out, energy 93/290.
//! - city_958x1000: the city view (no shop, no energy counter).
//! - dialog_1280x673: an NPC event dialog waiting for a tap, scaled down from 1920x1009.

use coinkeeper::bot::{Action, Brain, DISCOUNT_BELOW_PCT, Rng, to_window};
use coinkeeper::screen::Frame;
use coinkeeper::types::Settings;
use coinkeeper::vision::{
    self, Bubble, BubbleKind, Button, Canvas, Dir, Image, Library, Reading, work_size,
};
use std::collections::HashMap;
use std::path::Path;
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

fn fixture(name: &str) -> Image {
    let path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures")
        .join(name);
    Image::load_png(&path).unwrap()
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
    assert!(r.buttons.is_empty(), "{:?}", r.buttons);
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

/// What vision can recognize today.
const TODAY: &[Button] = &[Button::City, Button::Craft];
/// Everything (sell dialog, crafting and market templates added).
const ALL: &[Button] = &[
    Button::Sell,
    Button::Surcharge,
    Button::Discount,
    Button::Refuse,
    Button::Close,
    Button::CollectCraft,
    Button::CraftAgain,
    Button::City,
    Button::Craft,
    Button::Market,
    Button::CollectMarket,
];

fn clicked(a: Action) -> ((u32, u32), String) {
    match a {
        Action::Click { at, why } => (at, why),
        other => panic!("expected a click, got {other:?}"),
    }
}

#[test]
fn follows_the_tutorial_arrow_to_the_kings_bubble() {
    let r = read("tutorial_1280x720.png");
    let mut brain = brain_with(Settings::default(), TODAY);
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
    let mut brain = brain_with(Settings::default(), TODAY);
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
    let mut brain = brain_with(Settings::default(), TODAY);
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
fn waits_on_the_city_screen() {
    let r = read("city_958x1000.png");
    let mut brain = brain_with(Settings::default(), TODAY);
    assert!(matches!(brain.decide(&r, Instant::now()), Action::Wait(_)));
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
    let low = DISCOUNT_BELOW_PCT - 1;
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
    let mut b = brain_with(Settings::default(), TODAY);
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
    let market = &[Button::City, Button::Market, Button::Close];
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
