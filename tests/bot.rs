//! The bot's eyes and brain against real Shop Titans screenshots (tests/fixtures/).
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
    // Not captured yet: the game shows no "craft again" button, and market collecting
    // needs a sold listing. Restarting crafts stays off until CraftAgain is known.
    assert!(!lib.knows(Button::CraftAgain));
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
        Action::Click { at, why } => (at, why),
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
fn sells_in_a_real_sell_dialog() {
    // Energy 32%: neither surcharge (80%) nor discount (<25%), so a plain sale.
    let mut b = real_brain(Settings::default());
    let (at, why) = clicked(b.decide(&read("sell_1280x673.png"), Instant::now()));
    assert!(near(at, (605, 319), 6), "{at:?}");
    assert!(why.contains("Selling"), "{why}");
    // Energy is low enough to discount when the threshold is above it.
    let r = Reading {
        energy_pct: Some(DISCOUNT_BELOW_PCT - 1),
        ..read("sell_1280x673.png")
    };
    let (at, _) = clicked(real_brain(Settings::default()).decide(&r, Instant::now()));
    assert!(near(at, (610, 209), 6), "discount at {at:?}");
    // Once discounted (Discount greyed out), it finishes the sale instead of re-clicking it.
    let r = Reading {
        energy_pct: Some(DISCOUNT_BELOW_PCT - 1),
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
