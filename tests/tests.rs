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
    fn fills_market_requests_only_when_they_pay_and_stock_is_kept() {
        let s = Settings::default();
        assert_eq!((s.request_min_pct, s.market_keep), (150, 1));
        assert_eq!(s.request_worth(5_000, 500, 23), Ok(()));
        // At least 150% of the value: 750 for a 500 item.
        assert_eq!(s.request_worth(750, 500, 2), Ok(()));
        assert!(s.request_worth(749, 500, 23).unwrap_err().contains("150%"));
        assert!(s.request_worth(92, 270, 5).is_err());
        assert!(s.request_worth(5_000, 0, 23).is_err());
        // One is kept by default; none in stock is never filled.
        assert!(
            s.request_worth(1_499, 500, 1)
                .unwrap_err()
                .contains("stock")
        );
        assert!(s.request_worth(5_000, 500, 0).is_err());
        let keep = Settings {
            market_keep: 23,
            ..Settings::default()
        };
        assert!(keep.request_worth(1_000, 500, 23).is_err());
        assert_eq!(keep.request_worth(1_000, 500, 24), Ok(()));
    }

    #[test]
    fn a_generous_request_may_take_the_last_one() {
        // On by default: 3x the value (1,500 for a 500 item) takes the last one, below what's
        // kept; still never one the shop doesn't have.
        let s = Settings::default();
        assert!(s.request_sell_last);
        assert_eq!(s.request_worth(1_500, 500, 1), Ok(()));
        assert_eq!(s.request_worth(5_000, 500, 1), Ok(()));
        assert!(s.request_worth(1_499, 500, 1).is_err());
        assert!(s.request_worth(5_000, 500, 0).is_err());
        let keep = Settings {
            market_keep: 23,
            ..Settings::default()
        };
        assert_eq!(keep.request_worth(1_500, 500, 3), Ok(()));
        // Off: the stock kept is kept, whatever the request pays.
        let off = Settings {
            request_sell_last: false,
            ..Settings::default()
        };
        assert!(
            off.request_worth(5_000, 500, 1)
                .unwrap_err()
                .contains("stock")
        );
        assert_eq!(off.request_worth(5_000, 500, 2), Ok(()));
    }

    #[test]
    fn market_offers_must_bring_the_minimum_listing_value() {
        // 5,000 gold after tax for the whole offer by default; 0 lists anything.
        let s = Settings::default();
        assert_eq!(s.market_min_listing, 5_000);
        assert!(s.listing_pays(5_000) && !s.listing_pays(4_999));
        // Live: 6 at 560 gold after tax held a trade slot for 12 hours.
        assert!(!s.listing_pays(6 * 560));
        let any = Settings {
            market_min_listing: 0,
            ..Settings::default()
        };
        assert!(any.listing_pays(0));
        // Older settings files get the defaults.
        let old: Settings = toml::from_str("market_keep = 2").unwrap();
        assert_eq!(
            (old.market_min_listing, old.request_sell_last),
            (5_000, true)
        );
    }

    #[test]
    fn old_settings_files_get_advanced_defaults() {
        let s: Settings = toml::from_str("use_market = false\nmarket_level = 3").unwrap();
        let d = Settings::default();
        assert!(!s.use_market);
        assert_eq!(s.market_level, 3);
        assert_eq!(s.tick_ms, d.tick_ms);
        assert_eq!(s.pixel_tolerance, d.pixel_tolerance);
        assert_eq!(s.upgrade_every_hours, 6);
        assert_eq!(
            s.upgrade_every(),
            std::time::Duration::from_secs(6 * 60 * 60)
        );
    }

    #[test]
    fn market_offers_are_marked_up_within_bounds_and_slots_bought_within_limits() {
        use coinkeeper::types::{BuildMode, BuildTask, MARKUP_MAX_PCT};
        let with = |markup: u16| Settings {
            market_markup_pct: markup,
            ..Settings::default()
        };
        assert_eq!(Settings::default().offer_price(3150), 4095);
        // Never under the base value, never over 3x it (well under the 10x of a misread).
        assert_eq!(with(50).offer_price(3150), 3150);
        assert_eq!(with(1000).offer_price(3150), 9450);
        const { assert!(MARKUP_MAX_PCT < 1000) };
        // A trade slot: up to its price limit, within building's limits, never with building
        // off or the market unused.
        let s = Settings::default();
        let gold = 30_360_000;
        assert!(s.build_wants(BuildTask::TradeSlot, 250_000, gold));
        assert!(!s.build_wants(BuildTask::TradeSlot, 1_500_000, gold));
        assert!(!s.build_wants(BuildTask::TradeSlot, 250_000, 2_000_000));
        for off in [
            Settings {
                build_mode: BuildMode::Off,
                ..Settings::default()
            },
            Settings {
                use_market: false,
                ..Settings::default()
            },
            Settings {
                market_slot_max_price: 0,
                ..Settings::default()
            },
        ] {
            assert!(!off.slot_may());
            assert!(!off.build_wants(BuildTask::TradeSlot, 250_000, gold));
        }
        // Not something the build modes pick themselves.
        assert!(!BuildTask::all().any(|t| t == BuildTask::TradeSlot));
        let list = Settings {
            build_mode: BuildMode::List,
            ..Settings::default()
        };
        assert!(list.build_wants(BuildTask::TradeSlot, 250_000, gold));
    }

    #[test]
    fn building_follows_its_mode_within_the_limits() {
        use coinkeeper::types::{BuildMode, BuildTask, Furniture};
        let rack = BuildTask::Upgrade(Furniture::Rack);
        let bin = BuildTask::Upgrade(Furniture::Bin);
        let gold = 1_000_000;
        let s = Settings::default();
        // Follow settings: anything, up to 10% of the gold.
        assert!(s.build_wants(rack, 100_000, gold));
        assert!(!s.build_wants(rack, 100_001, gold));
        assert!(!s.build_wants(rack, 0, gold));
        assert!(s.build_wants(BuildTask::Expand, 50_000, gold));
        // Preferred kinds only; a reserve kept.
        let s = Settings {
            build_prefer: vec![Furniture::Bin],
            build_keep_gold: 950_000,
            ..Settings::default()
        };
        assert!(!s.build_wants(rack, 500, gold));
        assert!(s.build_wants(bin, 50_000, gold));
        assert!(!s.build_wants(bin, 50_001, gold));
        // My list: only what's on it.
        let s = Settings {
            build_mode: BuildMode::List,
            build_list: vec![bin],
            ..Settings::default()
        };
        assert!(s.build_wants(bin, 500, gold) && !s.build_wants(rack, 500, gold));
        assert!(!s.build_may(BuildTask::Expand) && s.build_may_upgrade());
        // Auto: a score, cheaper and more valued first.
        let s = Settings {
            build_mode: BuildMode::Auto,
            ..Settings::default()
        };
        assert!(s.build_score(rack, 500, gold) > s.build_score(rack, 50_000, gold));
        assert!(s.build_score(rack, 500, gold) > s.build_score(bin, 500, gold));
        assert!(s.build_wants(rack, 500, gold) && !s.build_wants(rack, 90_000, gold));
        // Off: nothing.
        let s = Settings {
            build_mode: BuildMode::Off,
            ..Settings::default()
        };
        assert!(!s.build_may_upgrade() && !s.build_wants(rack, 1, gold));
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

    #[test]
    fn reset_to_default_keeps_the_game_and_auto_choices() {
        use coinkeeper::types::{AutoScope, Tuning};
        let scope = AutoScope {
            timing: false,
            ..AutoScope::FULL
        };
        let mut s = Settings {
            mode: PlayMode::Idle,
            game_path: Some("D:/Games/ShopTitan.exe".into()),
            setup_done: true,
            auto_update: true,
            surcharge_at_energy_pct: 95,
            discount_below_energy_pct: 60,
            use_market: false,
            click_delay_ms: 999,
            idle_after_secs: 900,
            tuning: Tuning::Auto,
            auto_every_mins: 240,
            auto_scope: scope,
            ..Settings::default()
        };
        s.reset_to_default();
        let d = Settings::default();
        assert_eq!(
            (s.surcharge_at_energy_pct, s.discount_below_energy_pct),
            (d.surcharge_at_energy_pct, d.discount_below_energy_pct)
        );
        assert_eq!(
            (s.use_market, s.click_delay_ms),
            (d.use_market, d.click_delay_ms)
        );
        assert_eq!(s.idle_after_secs, d.idle_after_secs);
        assert_eq!(s.mode, PlayMode::Idle);
        assert!(s.game_path.is_some() && s.setup_done && s.auto_update);
        assert_eq!(
            (s.tuning, s.auto_every_mins, s.auto_scope),
            (Tuning::Auto, 240, scope)
        );
    }

    #[test]
    fn defaults_start_manual_with_full_access_for_auto() {
        use coinkeeper::types::{AUTO_EVERY_MINS, Tuning};
        let d = Settings::default();
        assert_eq!(d.tuning, Tuning::Manual);
        assert!(d.auto_scope.is_full());
        assert!(AUTO_EVERY_MINS.contains(&d.auto_every_mins));
        // Surcharging spends energy before a full bar wastes what comes in; discounts only as
        // a floor, well under it.
        assert!(d.discount_below_energy_pct < d.surcharge_at_energy_pct);
        let old: Settings = toml::from_str("surcharge_at_energy_pct = 70").unwrap();
        assert_eq!(old.tuning, Tuning::Manual);
        assert!(old.auto_scope.is_full());
    }
}

mod stats {
    use coinkeeper::stats::{self, History, Knob, Metric, Outcome, SAMPLE_SECS};
    use coinkeeper::types::{AutoScope, BotStats, Settings, Tuning};

    #[test]
    fn student_t_tail_matches_tables() {
        // Cauchy (1 degree of freedom): P(T > 1) = 1/4 exactly.
        assert!((stats::t_above(1.0, 1.0) - 0.25).abs() < 1e-9);
        // Tables: t = 1.812 and 2.228 with 10 degrees of freedom are the 5% and 2.5% points.
        assert!((stats::t_above(1.812, 10.0) - 0.05).abs() < 5e-4);
        assert!((stats::t_above(2.228, 10.0) - 0.025).abs() < 5e-4);
        assert!((stats::t_above(0.0, 7.0) - 0.5).abs() < 1e-12);
        assert!((stats::t_above(-2.228, 10.0) - 0.975).abs() < 5e-4);
    }

    #[test]
    fn welch_tells_a_real_gain_from_noise() {
        let a = [100.0, 104.0, 98.0, 101.0];
        let better = [110.0, 113.0, 108.0, 112.0];
        let same = [99.0, 103.0, 100.0, 102.0];
        let (_, _, p) = stats::welch(&a, &better).unwrap();
        assert!(p < 0.001, "{p}");
        let (_, _, p) = stats::welch(&a, &same).unwrap();
        assert!(p > 0.2, "{p}");
        let (_, _, p) = stats::welch(&better, &a).unwrap();
        assert!(p > 0.99, "{p}");
        assert!(stats::welch(&[1.0], &better).is_none());
    }

    #[test]
    fn gold_earned_counts_rises_not_spending_or_misreads() {
        let mut s = BotStats::default();
        for g in [
            30_240_000, 30_250_000, 30_250_000, 30_270_000, // +30k
            3_027_000,  // a dropped digit: not trusted
            30_280_000, // +10k
            30_080_000, // 200k spent: not earned
            30_090_000, // +10k
        ] {
            s.see_gold(Some(g));
        }
        s.see_gold(None);
        assert_eq!(s.gold_earned, 50_000);
        assert_eq!(s.gold, Some(30_090_000));
        // A real big change shows twice in a row and is then believed, and counted once.
        s.see_gold(Some(40_000_000));
        s.see_gold(Some(40_000_000));
        s.see_gold(Some(40_010_000));
        assert_eq!(s.gold_earned, 50_000 + 9_910_000 + 10_000);
        let mut s = BotStats::default();
        for g in [10_000, 12_000, 12_000, 12_000] {
            s.see_gold(Some(g));
        }
        assert_eq!(s.gold_earned, 2_000);
    }

    /// A stand-in shop: `gold_per_hour` by the settings, give or take 15% every 10 s.
    struct Shop {
        stats: BotStats,
        now: u64,
        seed: u64,
    }

    impl Shop {
        fn new() -> Self {
            Self {
                stats: BotStats::default(),
                now: 1_800_000_000,
                seed: 7,
            }
        }

        fn noise(&mut self) -> f64 {
            self.seed = self
                .seed
                .wrapping_mul(6_364_136_223_846_793_005)
                .wrapping_add(1_442_695_040_888_963_407);
            (self.seed >> 11) as f64 / (1u64 << 53) as f64 * 2.0 - 1.0
        }

        fn play(
            &mut self,
            h: &mut History,
            s: &mut Settings,
            secs: u64,
            gold_per_hour: impl Fn(&Settings) -> f64,
        ) {
            for _ in 0..secs / 10 {
                self.now += 10;
                self.stats.session_secs += 10;
                let rate = gold_per_hour(s) * (1.0 + 0.15 * self.noise());
                self.stats.gold_earned += (rate * 10.0 / 3600.0) as u64;
                self.stats.customers_served += 1;
                h.tick(self.now, &self.stats, true, s);
            }
        }

        /// The session goes on without playing (Idle mode waiting for the user).
        fn pause(&mut self, h: &mut History, s: &mut Settings, secs: u64) {
            for _ in 0..secs / 10 {
                self.now += 10;
                self.stats.session_secs += 10;
                h.tick(self.now, &self.stats, false, s);
            }
        }
    }

    /// Gold doesn't depend on any setting.
    fn flat(_: &Settings) -> f64 {
        1_000_000.0
    }

    /// Best at surcharging from 20% energy; nothing else matters.
    fn by_surcharge(s: &Settings) -> f64 {
        let off = (f64::from(s.surcharge_at_energy_pct) - 20.0) / 100.0;
        1_000_000.0 * (1.0 - 5.0 * off * off)
    }

    fn auto() -> Settings {
        Settings {
            tuning: Tuning::Auto,
            ..Settings::default()
        }
    }

    #[test]
    fn manual_records_stats_and_never_changes_a_setting() {
        let mut h = History::default();
        let mut s = Settings::default();
        let mut shop = Shop::new();
        shop.play(&mut h, &mut s, 3 * 3600, by_surcharge);
        assert_eq!(s, Settings::default());
        assert!(h.changes.is_empty() && h.test.is_none());
        // One sample per 5 minutes of play (the first look starts the first one).
        assert_eq!(h.samples.len() as u64, 3 * 3600 / SAMPLE_SECS - 1);
        assert!(h.samples.iter().all(|x| x.secs == SAMPLE_SECS && !x.auto));
        let gph = h.rate(Metric::Gold, 0, shop.now).unwrap();
        let want = by_surcharge(&s);
        assert!((gph - want).abs() < want * 0.05, "{gph} vs {want}");
        let cph = h.rate(Metric::Customers, 0, shop.now).unwrap();
        assert!((cph - 360.0).abs() < 1.0, "{cph}");
    }

    #[test]
    fn auto_finds_the_better_setting_and_keeps_only_real_gains() {
        let mut h = History::default();
        let mut s = Settings {
            auto_scope: AutoScope {
                market: false,
                timing: false,
                ..AutoScope::FULL
            },
            ..auto()
        };
        let mut shop = Shop::new();
        shop.play(&mut h, &mut s, 16 * 3600, by_surcharge);
        assert_eq!(s.surcharge_at_energy_pct, 20, "{:#?}", h.changes);
        let kept: Vec<_> = h
            .changes
            .iter()
            .filter(|c| c.outcome == Outcome::Kept)
            .collect();
        assert!(
            kept.iter()
                .any(|c| c.knob == Knob::Surcharge && (c.from, c.to) == (40, 30)),
            "{:#?}",
            h.changes
        );
        for c in &kept {
            assert!(
                c.gain.unwrap() > 0.0 && c.p.unwrap() < stats::SIGNIFICANCE,
                "{c:?}"
            );
        }
        // Discounts make no difference here: changes to them aren't kept (at the 5% level,
        // allow one fluke).
        let discount_kept = kept.iter().filter(|c| c.knob == Knob::Discount).count();
        assert!(discount_kept <= 1, "{:#?}", h.changes);
        // Only what Auto may change changed.
        let d = Settings::default();
        assert_eq!(
            (s.click_delay_ms, s.use_market),
            (d.click_delay_ms, d.use_market)
        );
        assert_eq!(
            (s.tick_ms, s.click_jitter_ms),
            (d.tick_ms, d.click_jitter_ms)
        );
    }

    #[test]
    fn auto_stays_inside_its_scope() {
        let mut h = History::default();
        let mut s = Settings {
            auto_scope: AutoScope {
                selling: false,
                market: false,
                building: false,
                timing: true,
            },
            ..auto()
        };
        let mut shop = Shop::new();
        shop.stats.shop_level = Some(30);
        shop.play(&mut h, &mut s, 6 * 3600, |s| {
            1_000_000.0 - s.click_delay_ms as f64 * 2_000.0
        });
        assert!(!h.changes.is_empty());
        assert!(h.changes.iter().all(|c| c.knob == Knob::ClickDelay));
        let d = Settings::default();
        assert_eq!(
            (
                s.surcharge_at_energy_pct,
                s.discount_below_energy_pct,
                s.use_market
            ),
            (
                d.surcharge_at_energy_pct,
                d.discount_below_energy_pct,
                d.use_market
            )
        );
        assert!(s.click_delay_ms < d.click_delay_ms, "{}", s.click_delay_ms);
        assert!(s.click_delay_ms >= 80);
    }

    #[test]
    fn auto_tunes_the_offer_markup_under_the_market_scope_and_its_cap() {
        let market_only = AutoScope {
            selling: false,
            market: true,
            building: false,
            timing: false,
        };
        assert!(Knob::Markup.allowed(&market_only));
        assert!(!Knob::Markup.allowed(&only(true, true)));
        // Gold per hour that keeps rising with the markup: Auto raises it, never past 2x
        // (its own range; the setting itself is capped at 3x).
        let mut h = History::default();
        let mut s = Settings {
            auto_scope: market_only,
            use_market: true,
            ..auto()
        };
        let mut shop = Shop::new();
        shop.stats.shop_level = Some(30);
        shop.play(&mut h, &mut s, 24 * 3600, |s| {
            1_000_000.0 + s.market_markup_pct as f64 * 5_000.0
        });
        assert!(
            h.changes.iter().any(|c| c.knob == Knob::Markup),
            "{:?}",
            h.changes
        );
        let d = Settings::default();
        assert!(
            s.market_markup_pct > d.market_markup_pct,
            "{}",
            s.market_markup_pct
        );
        assert!(s.market_markup_pct <= 200, "{}", s.market_markup_pct);
    }

    #[test]
    fn auto_tunes_the_building_budget_only_when_building_is_left_to_it() {
        use coinkeeper::types::BuildMode;
        let only_building = AutoScope {
            selling: false,
            market: false,
            timing: false,
            building: true,
        };
        // Building left to Auto, with weights that let builds up to ~40% of the gold score
        // enough: a bigger budget that earns more is kept.
        let mut h = History::default();
        let mut s = Settings {
            auto_scope: only_building,
            build_mode: BuildMode::Auto,
            ..auto()
        };
        s.build_weights.min_score = 1.0;
        assert!(stats::budget_limit_pct(&s) > 40.0);
        let mut shop = Shop::new();
        shop.play(&mut h, &mut s, 6 * 3600, |s| {
            1_000_000.0 + s.build_max_pct as f64 * 20_000.0
        });
        assert!(!h.changes.is_empty());
        assert!(h.changes.iter().all(|c| c.knob == Knob::BuildBudget));
        assert!(s.build_max_pct > 10, "{}", s.build_max_pct);
        assert!(s.build_max_pct <= 30);
        // Building as the user set it: left alone.
        let mut h = History::default();
        let mut s = Settings {
            auto_scope: only_building,
            ..auto()
        };
        shop.play(&mut h, &mut s, 6 * 3600, |s| {
            1_000_000.0 + s.build_max_pct as f64 * 20_000.0
        });
        assert!(h.changes.is_empty());
        assert_eq!(s.build_max_pct, Settings::default().build_max_pct);
    }

    #[test]
    fn a_change_that_earns_much_less_is_put_back_early() {
        let mut h = History::default();
        let mut s = auto();
        let mut shop = Shop::new();
        // Surcharging from 30% instead of 40% would halve the gold.
        let rate = |s: &Settings| {
            if s.surcharge_at_energy_pct < 40 {
                300_000.0
            } else {
                1_000_000.0
            }
        };
        shop.play(&mut h, &mut s, 3600, rate);
        let first = &h.changes[0];
        assert_eq!(
            (first.knob, first.from, first.to),
            (Knob::Surcharge, 40, 30)
        );
        assert_eq!(first.outcome, Outcome::Reverted, "{first:?}");
        assert!(first.note.contains("early"), "{first:?}");
        assert_eq!(s.surcharge_at_energy_pct, 40);
    }

    #[test]
    fn a_setting_changed_by_hand_ends_its_test_and_stands() {
        let mut h = History::default();
        let mut s = auto();
        let mut shop = Shop::new();
        shop.play(&mut h, &mut s, 400, by_surcharge);
        let t = h.test.clone().expect("a test running");
        assert_eq!(t.knob, Knob::Surcharge);
        s.surcharge_at_energy_pct = 77;
        shop.play(&mut h, &mut s, 10, by_surcharge);
        assert_eq!(s.surcharge_at_energy_pct, 77);
        let c = &h.changes[0];
        assert_eq!(c.outcome, Outcome::Stopped);
        assert!(c.note.contains("by hand"), "{c:?}");
    }

    #[test]
    fn turning_auto_off_or_stopping_puts_the_setting_back() {
        let mut h = History::default();
        let mut s = auto();
        let mut shop = Shop::new();
        // The first block of a test plays the current value; the second the change.
        shop.play(&mut h, &mut s, 120 + 450 + 100, by_surcharge);
        assert_eq!(s.surcharge_at_energy_pct, 30);
        // Stopping the bot: back to 40 until it plays again, and the last minutes are kept.
        let samples = h.samples.len();
        assert!(h.end_session(shop.now, &shop.stats, &mut s));
        assert_eq!(s.surcharge_at_energy_pct, 40);
        assert_eq!(h.samples.len(), samples + 1);
        assert!(h.test.is_some());
        // A new session picks the test up again; turning Auto off ends it at 40.
        shop.stats = BotStats::default();
        shop.play(&mut h, &mut s, 200, by_surcharge);
        s.tuning = Tuning::Manual;
        shop.play(&mut h, &mut s, 10, by_surcharge);
        assert_eq!(s.surcharge_at_energy_pct, 40);
        assert!(h.test.is_none());
        assert_eq!(h.changes[0].outcome, Outcome::Stopped);
    }

    #[test]
    fn history_survives_a_restart_and_puts_an_unfinished_test_back() {
        let path = std::path::Path::new(env!("CARGO_TARGET_TMPDIR")).join("history-test.json");
        let _ = std::fs::remove_file(&path);
        let mut h = History::load_from(path.clone());
        let mut s = auto();
        let mut shop = Shop::new();
        shop.play(&mut h, &mut s, 120 + 450 + 600, by_surcharge);
        assert_eq!(s.surcharge_at_energy_pct, 30);
        // The app closes in the middle of the test (settings saved as they were).
        let mut again = History::load_from(path.clone());
        assert_eq!(again.samples, h.samples);
        assert_eq!(again.changes, h.changes);
        assert!(again.recover(&mut s));
        assert_eq!(s.surcharge_at_energy_pct, 40);
        assert_eq!(again.test.as_ref().map(|t| t.blocks.len()), Some(2));
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn charts_bucket_play_by_time() {
        let mut h = History::default();
        let mut s = Settings::default();
        let mut shop = Shop::new();
        let start = shop.now;
        shop.play(&mut h, &mut s, 2 * 3600, |_| 600_000.0);
        let series = h.series(Metric::Gold, start, shop.now, 3600);
        assert_eq!(series.len(), 2, "{series:?}");
        assert_eq!(series[0].0, start);
        assert_eq!(series[1].0, start + 3600);
        for (_, v) in &series {
            assert!((v - 600_000.0).abs() < 600_000.0 * 0.05, "{v}");
        }
        assert!(
            h.series(Metric::Gold, shop.now, shop.now + 10, 60)
                .is_empty()
        );
        assert_eq!(h.played_secs(start, shop.now), 2 * 3600 - SAMPLE_SECS);
    }

    #[test]
    fn market_gold_is_charted_on_its_own() {
        let mut h = History::default();
        let mut s = Settings::default();
        let mut shop = Shop::new();
        let start = shop.now;
        for _ in 0..3600 / 10 {
            shop.now += 10;
            shop.stats.session_secs += 10;
            shop.stats.gold_earned += 300;
            shop.stats.market_gold += 100;
            shop.stats.requests_filled += 1;
            h.tick(shop.now, &shop.stats, true, &mut s);
        }
        let market = h.rate(Metric::MarketGold, start, shop.now).unwrap();
        assert!((market - 36_000.0).abs() < 1.0, "{market}");
        let gold = h.rate(Metric::Gold, start, shop.now).unwrap();
        assert!((gold - 108_000.0).abs() < 1.0, "{gold}");
        assert!(
            h.samples
                .iter()
                .all(|x| x.requests as u64 == SAMPLE_SECS / 10)
        );
    }

    #[test]
    fn auto_may_tune_how_well_a_request_must_pay() {
        let mut s = Settings::default();
        assert_eq!(Knob::RequestPay.get(&s), 150);
        Knob::RequestPay.set(&mut s, 200);
        assert_eq!(s.request_min_pct, 200);
        assert_eq!(Knob::RequestPay.show(200), "200% of value");
        assert!(Knob::RequestPay.allowed(&AutoScope::FULL));
        let no_market = AutoScope {
            market: false,
            ..AutoScope::FULL
        };
        assert!(!Knob::RequestPay.allowed(&no_market));
        // Only while the bot visits the market: with it off, Auto leaves the setting alone.
        let mut h = History::default();
        let mut s = Settings {
            use_market: false,
            auto_scope: AutoScope {
                selling: false,
                market: true,
                timing: false,
                building: false,
            },
            ..auto()
        };
        let mut shop = Shop::new();
        shop.stats.shop_level = Some(30);
        shop.play(&mut h, &mut s, 6 * 3600, flat);
        assert!(
            h.changes.iter().all(|c| c.knob != Knob::RequestPay),
            "{:?}",
            h.changes
        );
    }

    fn only(timing: bool, building: bool) -> AutoScope {
        AutoScope {
            selling: !timing && !building,
            market: false,
            timing,
            building,
        }
    }

    #[test]
    fn a_change_is_kept_only_after_two_won_rounds_measured_after_each_blocks_start() {
        let mut h = History::default();
        let mut s = auto();
        let mut shop = Shop::new();
        // Warm-up, then two blocks of 450 s: each measures its last 300 s.
        shop.play(&mut h, &mut s, 120 + 2 * 450 + 10, by_surcharge);
        let t = h.test.clone().expect("a test running");
        assert_eq!(t.blocks.len(), 2);
        assert!(t.blocks.iter().all(|b| b.secs == 300), "{:?}", t.blocks);
        // 40 → 30 earns 19% more: it wins the first round, and is tested once more.
        shop.play(&mut h, &mut s, 6 * 450, by_surcharge);
        let t = h.test.clone().expect("still testing");
        assert_eq!((t.knob, t.wins), (Knob::Surcharge, 1));
        assert_eq!(h.changes[0].outcome, Outcome::Testing);
        assert!(
            h.changes[0].note.contains("won round 1"),
            "{:?}",
            h.changes[0]
        );
        shop.play(&mut h, &mut s, 8 * 450, by_surcharge);
        assert_eq!(h.changes[0].outcome, Outcome::Kept, "{:?}", h.changes[0]);
        assert_eq!(s.surcharge_at_energy_pct, 30);
    }

    #[test]
    fn settings_that_make_no_difference_dont_drift() {
        use coinkeeper::types::BuildMode;
        let mut h = History::default();
        let mut s = Settings {
            build_mode: BuildMode::Auto,
            ..auto()
        };
        let mut shop = Shop::new();
        shop.stats.shop_level = Some(30);
        shop.play(&mut h, &mut s, 10 * 24 * 3600, flat);
        // Every step each way, turned down, and tried again after a week.
        assert!(h.changes.len() >= 14, "{}", h.changes.len());
        let kept: Vec<_> = h
            .changes
            .iter()
            .filter(|c| c.outcome == Outcome::Kept)
            .collect();
        assert!(kept.len() <= 2, "{kept:#?}");
        // With the default weights nothing above ~8% of the gold scores enough to be built,
        // so a bigger budget is never even tested.
        let limit = stats::budget_limit_pct(&s);
        assert!(limit < 10.0, "{limit}");
        assert!(
            h.changes
                .iter()
                .all(|c| c.knob != Knob::BuildBudget || c.from.min(c.to) < limit as i64 + 1),
            "{:#?}",
            h.changes
        );
        assert!(s.build_max_pct <= Settings::default().build_max_pct);
    }

    #[test]
    fn a_kept_change_is_tested_again_after_a_few_days() {
        let mut shop = Shop::new();
        let kept = |days: u64| stats::Change {
            t: 1_800_000_000 - days * 86_400,
            knob: Knob::Surcharge,
            from: 40,
            to: 30,
            outcome: Outcome::Kept,
            gain: Some(0.1),
            p: Some(0.01),
            note: String::new(),
        };
        let mut s = Settings {
            surcharge_at_energy_pct: 30,
            auto_scope: only(false, false),
            ..auto()
        };
        let mut h = History::default();
        h.changes.push(kept(4));
        shop.play(&mut h, &mut s, 400, flat);
        let t = h.test.clone().expect("a test running");
        assert_eq!((t.knob, t.base, t.trial), (Knob::Surcharge, 30, 40));
        // Kept yesterday: not yet.
        let mut h = History::default();
        h.changes.push(kept(1));
        shop.play(&mut h, &mut s, 400, flat);
        let t = h.test.clone().expect("a test running");
        assert_ne!((t.knob, t.base, t.trial), (Knob::Surcharge, 30, 40));
    }

    #[test]
    fn a_value_set_by_hand_outside_autos_range_stays_exact() {
        let mut h = History::default();
        let mut s = Settings {
            click_delay_ms: 1000,
            auto_scope: only(true, false),
            ..auto()
        };
        let mut shop = Shop::new();
        shop.play(&mut h, &mut s, 400, flat);
        // One step toward Auto's range, not a jump to its edge; the A blocks play 1000 itself.
        let t = h.test.clone().expect("a test running");
        assert_eq!(
            (t.knob, t.base, t.trial, t.set_to),
            (Knob::ClickDelay, 1000, 960, 1000)
        );
        assert_eq!(s.click_delay_ms, 1000);
        // Through B and back to A: still the same test, not mistaken for a change by hand.
        shop.play(&mut h, &mut s, 1100, flat);
        assert_eq!(s.click_delay_ms, 1000);
        assert_eq!(h.changes.len(), 1);
        assert_eq!(h.changes[0].outcome, Outcome::Testing, "{:?}", h.changes);
        s.tuning = Tuning::Manual;
        shop.play(&mut h, &mut s, 10, flat);
        assert_eq!(s.click_delay_ms, 1000);
    }

    #[test]
    fn only_time_played_counts() {
        let mut h = History::default();
        let mut s = auto();
        let mut shop = Shop::new();
        // Played 390 s (the first look starts the clock): the first block (A) is running.
        shop.play(&mut h, &mut s, 400, by_surcharge);
        // Idle mode waits an hour for the user, then the bot plays on: the block carries on
        // where it was.
        shop.pause(&mut h, &mut s, 3600);
        shop.play(&mut h, &mut s, 200, by_surcharge);
        assert_eq!(h.test.as_ref().map(|t| t.blocks.len()), Some(1));
        shop.pause(&mut h, &mut s, 3600);
        shop.play(&mut h, &mut s, 600, by_surcharge);
        // 1170 s played, two hours paused: three samples of 300 s played.
        assert_eq!(h.samples.len(), 3, "{:?}", h.samples);
        assert!(h.samples.iter().all(|x| x.secs == SAMPLE_SECS));
        assert_eq!(h.played_secs(0, shop.now), 900);
    }

    #[test]
    fn a_trial_set_when_a_block_starts_is_saved_at_once() {
        let path = std::path::Path::new(env!("CARGO_TARGET_TMPDIR")).join("history-switch.json");
        let _ = std::fs::remove_file(&path);
        let mut h = History::load_from(path.clone());
        let mut s = auto();
        let mut shop = Shop::new();
        // The A block is done and B (30) plays when the bot stops: back to 40.
        shop.play(&mut h, &mut s, 120 + 450 + 100, by_surcharge);
        assert_eq!(s.surcharge_at_energy_pct, 30);
        h.end_session(shop.now, &shop.stats, &mut s);
        assert_eq!(s.surcharge_at_energy_pct, 40);
        // The next session's first block is B again: 30...
        shop.stats = BotStats::default();
        shop.play(&mut h, &mut s, 200, by_surcharge);
        assert_eq!(s.surcharge_at_energy_pct, 30);
        // ...and the app crashes: on the next start the trial is put back.
        let mut again = History::load_from(path.clone());
        assert!(again.recover(&mut s));
        assert_eq!(s.surcharge_at_energy_pct, 40);
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn a_building_budget_test_stops_when_building_leaves_auto() {
        use coinkeeper::types::BuildMode;
        let mut h = History::default();
        let mut s = Settings {
            auto_scope: only(false, true),
            build_mode: BuildMode::Auto,
            ..auto()
        };
        s.build_weights.min_score = 1.0;
        let mut shop = Shop::new();
        shop.play(&mut h, &mut s, 120 + 450 + 100, flat);
        assert_eq!(h.test.as_ref().map(|t| t.knob), Some(Knob::BuildBudget));
        assert_ne!(s.build_max_pct, 10);
        s.build_mode = BuildMode::Settings;
        shop.play(&mut h, &mut s, 10, flat);
        assert!(h.test.is_none());
        assert_eq!(s.build_max_pct, 10);
        assert_eq!(h.changes[0].outcome, Outcome::Stopped);
        assert!(h.changes[0].note.contains("no longer left to Auto"));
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

    #[test]
    fn tells_its_memory_and_threads() {
        if cfg!(any(windows, target_os = "linux", target_os = "macos")) {
            assert!(game::memory_mb().is_some_and(|mb| mb > 0));
            assert!(game::thread_count().is_some_and(|n| n >= 1));
        }
    }

    /// Lines written at once from many threads (the bot's and a panicking one) come out whole,
    /// one per line.
    #[test]
    fn activity_lines_never_interleave() {
        let dir = std::env::temp_dir().join(format!("coinkeeper-log-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::thread::scope(|s| {
            for t in 0..8 {
                let dir = &dir;
                s.spawn(move || {
                    for i in 0..200 {
                        coinkeeper::bot::append_activity(dir, &format!("thread {t} line {i} end"));
                    }
                });
            }
        });
        let log = std::fs::read_to_string(dir.join("activity.log")).unwrap();
        let lines: Vec<&str> = log.lines().collect();
        assert_eq!(lines.len(), 8 * 200);
        assert!(
            lines
                .iter()
                .all(|l| l.ends_with(" end") && l.matches("thread").count() == 1),
            "{log}"
        );
        std::fs::remove_dir_all(&dir).unwrap();
    }
}

mod update {

    use coinkeeper::types::BotStatus;
    use coinkeeper::update::{self, Note, asset_name, is_newer, parse_release};

    #[test]
    fn release_notes_show_what_changed_in_plain_words() {
        // The body CI publishes (v0.2.2's), install instructions first.
        let body = "**Install:** download the file for your system and open it -\n\
            `coinKeeper-windows-x86_64-setup.exe` (Windows) - or run one line:\n\n\
            ```sh\ncurl -fsSL https://example.com/install.sh | sh\n```\n\n\
            Already installed? coinKeeper updates itself from inside the app.\n\n\n\
            ## What's Changed\n\
            * v0.2.2: stop getting **stuck** on a large HUD by @someone in https://github.com/x/y/pull/5\n\
            - See [the guide](https://example.com/guide) for `more`\n\n\n\
            **Full Changelog**: https://github.com/x/y/compare/v0.2.1...v0.2.2";
        assert_eq!(
            update::release_notes(body),
            vec![
                Note::Heading("What's Changed".into()),
                Note::Bullet("v0.2.2: stop getting stuck on a large HUD".into()),
                Note::Bullet("See the guide for more".into()),
            ]
        );
        // Notes without that heading are shown whole.
        assert_eq!(
            update::release_notes("# Big one\nFaster [reads](u).\n"),
            vec![
                Note::Heading("Big one".into()),
                Note::Text("Faster reads.".into())
            ]
        );
        assert!(update::release_notes("").is_empty());
    }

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
    //! - shop_big_hud_960x540: the shop with the game's HUD Size turned up (its HUD drawn 1.6
    //!   times the usual size; bubbles keep theirs): level 30, energy 214/290, gold 30.24M, gems
    //!   347, three customers waiting and one talking.
    //! - offer_warning_big_hud_960x540: the same HUD size, "Warning! Katarina will return to the
    //!   city. Are you sure?" (No, Yes) after Refuse on a customer's "special offer" to sell to the
    //!   shop.
    //! - offer_big_hud_960x540: that customer's offer itself ("Katarina has a special offer!",
    //!   8 Alloy Loops for 3,600 gold) with Refuse, Buy (never pressed) and Wait.
    //! - guild_gift_big_hud_960x540: the same HUD size, "Choose a guildmate to receive your gift!"
    //!   (three guildmates, the first picked) with Confirm, after tapping a gift bubble.
    //! - guild_gift_finish_big_hud_960x540: the same dialog after Confirm, with Finish.
    //! - masterpiece_big_hud_960x540: the same HUD size, "MASTERPIECE! You've crafted an
    //!   outstanding item!" (a Superior Black Robe) with Collect and "Upgrade to FLAWLESS" for 22
    //!   gems (never pressed).
    //!
    //! Building, at the same HUD size (level-30 shop at night, gold about 30M):
    //! - upgrade_rack_big_hud_960x540: a Table's upgrade dialog ("Rack"; gold Upgrade 100,000,
    //!   gem "Instant upgrade" 100 never pressed; the ‹ › arrows to the other racks).
    //! - upgrade_bin_big_hud_960x540: an Iron Bin's ("Bin", 500 gold).
    //! - expand_shop_big_hud_960x540: "Expand Shop" from an Edit Shop plot (Expand 1,000,000
    //!   gold, "Expand instantly" for gems never pressed).
    //! - upgrade_busy_big_hud_960x540: "Furniture Upgrade - Mannequin is already being upgraded.
    //!   Spend gems to finish instantly?" after a second Upgrade (Cancel, gem button, red X).
    //! - upgrade_running_big_hud_960x540: Upgrade on the piece being upgraded: its timer and
    //!   "Finish now" for gems.
    //! - upgrade_finished_big_hud_960x540: "UPGRADE FINISHED!" with OK.
    //! - upgrade_complete_shop_big_hud_960x540: the shop with a finished upgrade's green
    //!   "COMPLETE" over the piece.
    //! - design_big_hud_960x540: design mode (Pets, Customize, Furniture, Done, Edit Shop).
    //! - edit_shop_big_hud_960x540: Edit Shop, green "+" plots and Go back.
    //! - furniture_bar_big_hud_960x540: a piece's bar (Back, Skins, Upgrade, Content, Edit).
    //! - game_menu_big_hud_960x540: the game's side MENU (Store, Mailbox...) over the shop.
    //! - quest_explore_big_hud_960x540: a quest area (Aurora Caves) with Explore Area.
    //! - sell_arrows_big_hud_960x540: an out-of-stock sell dialog, whose ‹ › item arrows look
    //!   like the upgrade dialog's.
    //! - pet_view_big_hud_960x540: the shop's pet (Back, Customize, Pedigree, Feed), with a
    //!   building's green upgrade arrow in the scenery. Overnight in December 2026 nothing on
    //!   it was recognized and the bot restarted the game every two minutes for hours.
    //! - hero_level_up_big_hud_960x540: a hero's "LEVEL UP!" (stats, Continue low on the
    //!   screen), letterboxed like a story scene; tapped in the middle for five minutes.
    //! - steam_error_960x540: the loading screen's "Error - Failed identification. Make sure
    //!   your Steam application is open." with Retry and a red X (Steam signed in elsewhere).
    //!
    //! Live in v0.4.0 at the large HUD (level-31 shop, gold about 30.4M, December 2026):
    //! - camera_off_counter_big_hud_960x540: the shop with the camera left on a finished
    //!   expansion (its green "COMPLETE" tag, smaller than a furniture upgrade's), the counter
    //!   and every customer out of view; 45 minutes of sales were lost like this.
    //! - camera_on_counter_big_hud_960x540: the shop as Design, Done leaves it: the counter in
    //!   view, a customer waiting and one talking.
    //! - upgrade_trunk_big_hud_960x540: a Trunk's upgrade dialog ("Storage", gold Upgrade
    //!   12,500 after a coin whose glint reads as ",,", gem "Instant upgrade" 50 never
    //!   pressed). Its arrow pages through identical trunks without the screen changing.
    //!
    //! Kept in pieces (see `PIECES`), captured at 1600x900 in Background mode:
    //! - sell_hero_960x540: a hero's sell dialog (Refuse, Sell, Wait) for a Warrior Helmet the
    //!   game won't sell.
    //! - missing_requirements_960x540: what Sell there brings up: "Missing requirements - 1/1"
    //!   with Market and Craft (never pressed) and a red X, over that dialog.
    //!
    //! The market at the Large HUD size, in pieces (the dialog and the level-31 badge):
    //! - market_collect_big_hud_960x540: Your Listings with a free slot's "+" (buys a slot) and
    //!   two finished offers, "x378" and "x18k" gold, COLLECT!.
    //! - market_requests_big_hud_960x540: the Requests tab; Precious Gem (5,000 gold, 23 owned)
    //!   and a wood (1,000, 4 owned) highlighted among six.
    //! - market_requests_again_big_hud_960x540: the same tab later, reordered.
    //! - fulfill_request_big_hud_960x540: "Fulfill From Inventory" for the Precious Gem: base
    //!   value 500, 23 in inventory, Gold Gain 5,000, Gems Gain "-" (never pressed).
    //! - fulfill_lowball_big_hud_960x540: the same for a Mintyleaf Herb: value 270, none in
    //!   inventory, Gold Gain 92.
    //! - buy_offer_gems_big_hud_960x540: "Buy From Market" (an offer): Gold Price 1,200 and
    //!   Gems Price 2 (pressed only by a trade that opened it).
    //!
    //! Trading (v0.5.0, level-33 shop, 37.28M gold, 580 gems), in the same pieces:
    //! - market_offers_big_hud_960x540: the Offers tab, six item cards.
    //! - buy_cheap_big_hud_960x540: "Buy From Market" for a Squire Sword: base value 90, none
    //!   in inventory, 25 gold or 2 gems.
    //! - buy_dear_big_hud_960x540: the same for a Glow Shroom: value 120, 1,020 gold or 2 gems.
    //! - buy_full_big_hud_960x540: a Tailwind (820, for 955 gold) after Gold Price, "Your
    //!   inventory is full." over its title.
    //! - market_expired_big_hud_960x540: Your Listings with three offers "Expired" and the "+".
    //! - offer_expired_big_hud_960x540: an expired offer's dialog: Cancel, Relist Item.
    //! - offer_relisted_big_hud_960x540: the same after Relist Item ("Expiring In 11h 59m").
    //!
    //! The market at the large HUD size, kept in pieces the same way (level-31 shop, gold
    //! 30.36M, December 2026):
    //! - market_listings_big_hud_960x540: Your Listings: the "+" card that buys a trade slot,
    //!   a free slot ("Ready") and a finished offer ("x18k COLLECT!").
    //! - slot_purchase_big_hud_960x540: what "+" opens: "Trade Slot Purchase", Buy With Gold
    //!   250,000 beside Buy With Gems 250 (never pressed).
    //! - create_listing_big_hud_960x540: what "Ready" opens: Create Offer, Create Request,
    //!   Create Guild Request.
    //! - offer_picker_big_hud_960x540: Create Offer's item picker on equipment, by quantity:
    //!   Black Robe x22 (value 420), Studded Armor x21 (3,150), Black Robe x8 (530),
    //!   Darkwood Branch x5 (2,000), Balisong x4 (5,700), and a sixth card cut off.
    //! - offer_quantity_big_hud_960x540: Studded Armor's quantity step (In Inventory 21, In
    //!   Market 99, quantity 1); offer_quantity_max_big_hud_960x540 the same after "⏭" (6, the
    //!   most one offer takes).
    //! - offer_price_big_hud_960x540: its price step: Base Value 3,150, Trade Min. Value 10,650,
    //!   the price box (gold coin) at 3,150; offer_price_up_big_hud_960x540 after one "▶"
    //!   (3,300).
    //! - offer_duration_big_hud_960x540: its duration step at 4,800 gold: 12 Hours, Tax 10%,
    //!   You Receive 4,320; offer_duration_48h_big_hud_960x540 at 48 Hours (Tax 15%, 4,080).
    //! - offer_summary_big_hud_960x540: its summary, as captured live: Quantity 6, After Tax
    //!   (Each) 3,780 with the gold coin, Duration 12 Hours, Back and Confirm.
    //! - quest_complete_big_hud_960x540: "QUEST COMPLETE!" (Aurora Caves Easy) with the free
    //!   purple Collect and the crowned gold "Collect All" (a paid perk, never pressed), in one
    //!   piece. Unrecognized in v0.4.0 betas, so the game was restarted.
    //! - page_unlocked_big_hud_960x540: the Collection Book's "PAGE UNLOCKED" (a Studded Armor
    //!   page) with "Open Collection Book" (never pressed) and the green OK, in two pieces: the
    //!   title and the buttons. Unrecognized in v0.4.0.
    //!
    //! Live in v0.4.1 at the large HUD (captured at 1600x900, stored at 960x540):
    //! - upgrade_in_progress_big_hud_960x540: the shop with a furniture upgrade still going: its
    //!   green arrow and a "2h 59m" timer in the tag over the piece, no "COMPLETE".
    //!
    //! Live in v0.4.1 at the large HUD, kept in pieces (level-31 shop, gold 30.72M, December
    //! 2026). Overnight the shop showed four free crafting slots for five hours while the bot
    //! only looked at the crafting menu's Recent tab, whose recipes all lacked a quest component:
    //! - craft_slots_free_big_hud_960x540: the shop's bottom bar, its Craft badge "4" (four free
    //!   slots).
    //! - craft_recent_big_hud_960x540: the crafting menu (title, red X, the cards and tab bars) on
    //!   ★ Recent: Studded Armor 4, Black Robe 2, Gladius 3, Balisong 4, Stealth Knife 3, Sweet
    //!   Grass 2, each short of a component ("0/2" in red).
    //! - craft_swords_big_hud_960x540: weapons, swords (seven kinds, swords selected): Espada 5
    //!   (locked), Cutlass 4 and Gladius 3 (short), Arboreal Blade (locked), Arming Sword 2 (9
    //!   iron) and Squire Sword 1, craftable.
    //! - craft_heavy_armor_big_hud_960x540: armor, heavy armor (ten kinds): Hauberk (locked),
    //!   Scale Armor 3 (short), Iron Mail 2 (12 iron) and Breastplate 1 (5 iron), craftable.
    //! - craft_medicine_big_hud_960x540: other, herbs (six kinds, the amulet's a thin outline):
    //!   Moon Powder (locked), Sweet Grass 2 (short), Mintyleaf Herb 1 (9 herbs), craftable. Left
    //!   on this tab the bot took the menu for something else and reopened it every 13 s.
    //! - craft_locked_big_hud_960x540: armor, shoes: Flip-Flops 2 (a blueprint to research, 428/1
    //!   scrolls, no red count on it), Trailblazers 1 and Leather Boots 1, craftable. Tapped, the
    //!   locked one opened its Blueprint Research: the game said no every 2 min one morning.
    //!
    //! Live in v0.4.3 at the large HUD (level-31 shop, inventory full, four crafts "Ready",
    //! December 2026; captured at 1600x900, stored at 960x540). No sale in 40 minutes: after
    //! Design, Done the counter sits low, the queue half under the crafting slots.
    //! - shop_customers_under_bar_big_hud_960x540: three bubbles: a yellow one with a red gift
    //!   (a customer's gift) at 840,665 of 1600x900, the front customer's armor bubble at 920,725
    //!   with its lower half and tail under the Ready slots, and the shopkeeper's own bubble (a
    //!   purple gift, behind the counter) at 975,605, which never reacts to a tap.
    //! - shop_counter_low_big_hud_960x540: the same view: a yellow lightning bubble (a helper's
    //!   free energy) at 840,665 and a story NPC's "!" at 922,712, half under the slots.
    //! - shop_zoomed_in_big_hud_960x540: the camera nearer, a purple-gift bubble at 1130,725 all
    //!   but its top under the third Ready slot.
    //! - after_sale_big_hud_960x540: the same shop just after selling to the front customer.
    //! - gift_offer_big_hud_960x540: what the yellow gift bubble opens: "Geo has a gift for
    //!   you!" (Gift FREE!) with Refuse, Accept and Wait.
    //! - gift_open_big_hud_960x540: after Accept, letterboxed: "Click to open the gift!".
    //! - helper_offer_big_hud_960x540: the lightning bubble's "Aliv wants to help with
    //!   cleaning!" (+420 energy, FREE!) with Refuse, Accept and Wait.
    //! - story_big_hud_960x540: the "!" NPC's story line (Donovan), letterboxed, with its ▼.
    //! - sell_gambeson_big_hud_960x540: the armor bubble's "Ninja Lv. 16 wants to buy"
    //!   (Gambeson, 290) at energy 273/293, with Small talk, Discount, Surcharge, Sell.
    //! - refuse_warning_big_hud_960x540: "Warning! ... Donovan will return later" (No, Yes) after
    //!   turning a customer away, at this HUD.
    //!
    //! Live in v0.4.3 at the large HUD (level-31 shop, gold 31.21M, December 2026), the
    //! inventory full and a Trunk's finished upgrade with no room to go in:
    //! - finish_first_big_hud_960x540: "Furniture Upgrade - Trunk is ready to upgrade. Finish it
    //!   before starting a new one." (No, Yes) over a Leather Bin's upgrade dialog, its gem
    //!   "Instant upgrade" 40 behind (never pressed). Unrecognized, and tapped past.
    //! - crafts_ready_big_hud_960x540: the shop's bottom bar with all four slots "Ready" (kept
    //!   in one piece), each tap on them answered "Your inventory is full.".

    use coinkeeper::bot::vision::{
        self, Bubble, BubbleKind, Button, Canvas, Dir, Image, Library, OfferForm, OfferStep,
        Reading, Rect, parse_amount, parse_energy, work_size,
    };
    use coinkeeper::bot::{Action, Brain, Intent, Repriced, Rng, Thumb, to_window};
    use coinkeeper::game::screen::Frame;
    use coinkeeper::types::{Furniture, Settings};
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
        ("shop_big_hud_960x540", 20233, 960, 540),
        ("offer_warning_big_hud_960x540", 20773, 960, 540),
        ("offer_big_hud_960x540", 21313, 960, 540),
        ("guild_gift_big_hud_960x540", 21853, 960, 540),
        ("guild_gift_finish_big_hud_960x540", 22393, 960, 540),
        ("masterpiece_big_hud_960x540", 22933, 960, 540),
        ("upgrade_rack_big_hud_960x540", 23473, 960, 540),
        ("upgrade_bin_big_hud_960x540", 24013, 960, 540),
        ("expand_shop_big_hud_960x540", 24553, 960, 540),
        ("upgrade_busy_big_hud_960x540", 25093, 960, 540),
        ("upgrade_running_big_hud_960x540", 25633, 960, 540),
        ("upgrade_finished_big_hud_960x540", 26173, 960, 540),
        ("upgrade_complete_shop_big_hud_960x540", 26713, 960, 540),
        ("design_big_hud_960x540", 27253, 960, 540),
        ("edit_shop_big_hud_960x540", 27793, 960, 540),
        ("furniture_bar_big_hud_960x540", 28333, 960, 540),
        ("game_menu_big_hud_960x540", 28873, 960, 540),
        ("quest_explore_big_hud_960x540", 29413, 960, 540),
        ("sell_arrows_big_hud_960x540", 29953, 960, 540),
        ("pet_view_big_hud_960x540", 30493, 960, 540),
        ("hero_level_up_big_hud_960x540", 31033, 960, 540),
        ("steam_error_960x540", 31573, 960, 540),
        ("camera_off_counter_big_hud_960x540", 41965, 960, 540),
        ("camera_on_counter_big_hud_960x540", 42505, 960, 540),
        ("upgrade_trunk_big_hud_960x540", 43045, 960, 540),
        ("upgrade_in_progress_big_hud_960x540", 43585, 960, 540),
        ("worker_level_up_big_hud_960x540", 46915, 960, 540),
        ("shop_customers_under_bar_big_hud_960x540", 47455, 960, 540),
        ("shop_counter_low_big_hud_960x540", 47995, 960, 540),
        ("shop_zoomed_in_big_hud_960x540", 48535, 960, 540),
        ("gift_offer_big_hud_960x540", 49075, 960, 540),
        ("gift_open_big_hud_960x540", 49615, 960, 540),
        ("helper_offer_big_hud_960x540", 50155, 960, 540),
        ("story_big_hud_960x540", 50695, 960, 540),
        ("sell_gambeson_big_hud_960x540", 51235, 960, 540),
        ("refuse_warning_big_hud_960x540", 51775, 960, 540),
        ("after_sale_big_hud_960x540", 52315, 960, 540),
        // Live, v0.4.4 in testing: a Steam purchase window (real money) over the game.
        ("steam_purchase_960x540", 53535, 960, 540),
        // The in-game store: real-money offers on big green buttons ("Subscribe Now! $9.99").
        ("store_offers_big_hud_960x540", 54075, 960, 540),
        // Live, v0.4.4 in testing: a quest's battle in an ice cave, dark slate-blue all over
        // (taken for a Steam window by its colour alone), and the city dimming before it.
        ("quest_battle_ice_cave_960x540", 54615, 960, 540),
        ("city_dimming_960x540", 55155, 960, 540),
        // A dungeon reaching a new level after a quest: its Continue has no worker's badge above.
        ("dungeon_level_up_960x540", 55695, 960, 540),
        // Live, v0.4.4 in testing: the King's customer, whose crown-token bubble opens "THE KING'S
        // VAULTS" (real-money packs, the $29.99 one right where the bubble was), that store, and a
        // worker's level up as captured live at 1600x900 (its Continue matched no button picture).
        ("shop_kings_vault_bubble_big_hud_960x540", 56235, 960, 540),
        ("kings_vaults_big_hud_960x540", 56775, 960, 540),
        ("worker_level_up_live_big_hud_1600x900", 57315, 1600, 900),
        // Live, v0.4.5 in testing: a customer asking for black boots shaded blue with orange
        // cuffs, taken for the King's crown token and left waiting.
        ("shop_boots_bubble_big_hud_960x540", 58335, 960, 540),
        // ...and the King's crown token over the counter, with four crafts Ready, that night.
        ("shop_kings_token_counter_big_hud_960x540", 58875, 960, 540),
        // ...and the shop's own "LEVEL UP!" (gold, Continue off to the right) that night.
        ("shop_level_up_big_hud_960x540", 59415, 960, 540),
        ("finish_first_big_hud_960x540", 52855, 960, 540),
        ("tutorial_1280x720", 9403, 1280, 720),
    ];

    /// Screenshots kept only in pieces (to keep `tests/screens.png` small): captured at 1600x900
    /// and stored at 960x540, of which only the parts the test is about (a dialog, the bottom
    /// bar) are stored. A fixture is its pieces pasted onto a black 960x540 frame. Name, y in
    /// the sheet, where the piece goes (x, y), width, height.
    const PIECES: &[(&str, u32, u32, u32, u32, u32)] = &[
        ("achievements_960x540", 15163, 318, 140, 330, 285),
        ("building_invest_960x540", 15448, 466, 140, 300, 285),
        ("building_levelup_960x540", 15733, 440, 130, 300, 300),
        ("city_quest_ready_960x540", 16033, 0, 470, 280, 70),
        ("city_quest_ready_960x540", 16103, 690, 440, 270, 100),
        ("city_quests_ready_big_hud_960x540", 58215, 0, 420, 960, 120),
        ("goals_claim_960x540", 16203, 340, 140, 290, 290),
        ("market_create_960x540", 16493, 330, 150, 300, 260),
        ("offer_confirm_960x540", 16753, 330, 135, 300, 275),
        ("offer_items_960x540", 17028, 0, 365, 960, 175),
        ("offer_items_960x540", 17203, 900, 30, 60, 60),
        ("offer_quantity_960x540", 17263, 330, 135, 300, 275),
        ("quest_areas_960x540", 17538, 0, 360, 960, 140),
        ("quest_areas_960x540", 17678, 900, 30, 60, 60),
        ("quest_battle_960x540", 17738, 840, 495, 120, 45),
        ("quest_loot_960x540", 17783, 330, 120, 300, 320),
        ("quest_team_960x540", 18103, 515, 105, 270, 330),
        ("title_acquired_960x540", 18433, 340, 120, 300, 315),
        ("trade_slot_purchase_960x540", 18748, 338, 145, 290, 270),
        ("big_hud_960x540", 19018, 0, 430, 220, 110),
        ("worker_levelup_960x540", 19128, 240, 120, 440, 310),
        ("market_trade_done_960x540", 19438, 340, 150, 285, 265),
        ("sell_hero_960x540", 19703, 250, 170, 460, 265),
        ("missing_requirements_960x540", 19968, 250, 170, 460, 265),
        // The market's requests, Large HUD: the dialog, and the level badge top left.
        ("market_requests_big_hud_960x540", 32113, 250, 75, 465, 430),
        ("market_requests_big_hud_960x540", 34693, 0, 0, 110, 65),
        (
            "market_requests_again_big_hud_960x540",
            32543,
            250,
            75,
            465,
            430,
        ),
        (
            "market_requests_again_big_hud_960x540",
            34758,
            0,
            0,
            110,
            65,
        ),
        ("fulfill_request_big_hud_960x540", 32973, 250, 75, 465, 430),
        ("fulfill_request_big_hud_960x540", 34823, 0, 0, 110, 65),
        ("fulfill_lowball_big_hud_960x540", 33403, 250, 75, 465, 430),
        ("fulfill_lowball_big_hud_960x540", 34888, 0, 0, 110, 65),
        ("buy_offer_gems_big_hud_960x540", 33833, 250, 75, 465, 430),
        ("buy_offer_gems_big_hud_960x540", 34953, 0, 0, 110, 65),
        ("market_collect_big_hud_960x540", 34263, 250, 75, 465, 430),
        ("market_collect_big_hud_960x540", 35018, 0, 0, 110, 65),
        // The market with the HUD set large (see the list above): the level badge, the
        // counters, and the market's dialog (or the offer picker's cards and its X).
        ("market_listings_big_hud_960x540", 35083, 0, 0, 110, 62),
        ("market_listings_big_hud_960x540", 35145, 520, 0, 440, 62),
        ("market_listings_big_hud_960x540", 35207, 243, 54, 477, 450),
        ("slot_purchase_big_hud_960x540", 35657, 0, 0, 110, 62),
        ("slot_purchase_big_hud_960x540", 35719, 520, 0, 440, 62),
        ("slot_purchase_big_hud_960x540", 35781, 243, 54, 477, 450),
        ("create_listing_big_hud_960x540", 36231, 0, 0, 110, 62),
        ("create_listing_big_hud_960x540", 36293, 520, 0, 440, 62),
        ("create_listing_big_hud_960x540", 36355, 243, 54, 477, 450),
        ("offer_picker_big_hud_960x540", 36805, 0, 0, 110, 62),
        ("offer_picker_big_hud_960x540", 36867, 520, 0, 440, 62),
        ("offer_picker_big_hud_960x540", 36929, 860, 62, 100, 80),
        ("offer_picker_big_hud_960x540", 37009, 0, 262, 960, 278),
        ("offer_quantity_big_hud_960x540", 37287, 0, 0, 110, 62),
        ("offer_quantity_big_hud_960x540", 37349, 520, 0, 440, 62),
        ("offer_quantity_big_hud_960x540", 37411, 243, 54, 477, 450),
        ("offer_quantity_max_big_hud_960x540", 37861, 0, 0, 110, 62),
        ("offer_quantity_max_big_hud_960x540", 37923, 520, 0, 440, 62),
        (
            "offer_quantity_max_big_hud_960x540",
            37985,
            243,
            54,
            477,
            450,
        ),
        ("offer_price_big_hud_960x540", 38435, 0, 0, 110, 62),
        ("offer_price_big_hud_960x540", 38497, 520, 0, 440, 62),
        ("offer_price_big_hud_960x540", 38559, 243, 54, 477, 450),
        ("offer_price_up_big_hud_960x540", 39009, 0, 0, 110, 62),
        ("offer_price_up_big_hud_960x540", 39071, 520, 0, 440, 62),
        ("offer_price_up_big_hud_960x540", 39133, 243, 54, 477, 450),
        ("offer_duration_big_hud_960x540", 39583, 0, 0, 110, 62),
        ("offer_duration_big_hud_960x540", 39645, 520, 0, 440, 62),
        ("offer_duration_big_hud_960x540", 39707, 243, 54, 477, 450),
        ("offer_duration_48h_big_hud_960x540", 40157, 0, 0, 110, 62),
        ("offer_duration_48h_big_hud_960x540", 40219, 520, 0, 440, 62),
        (
            "offer_duration_48h_big_hud_960x540",
            40281,
            243,
            54,
            477,
            450,
        ),
        ("offer_summary_big_hud_960x540", 40731, 0, 0, 110, 62),
        ("offer_summary_big_hud_960x540", 40793, 520, 0, 440, 62),
        ("offer_summary_big_hud_960x540", 40855, 243, 54, 477, 450),
        // A finished quest's loot at the large HUD: title, rewards and both Collect buttons.
        ("quest_complete_big_hud_960x540", 41305, 240, 40, 480, 495),
        // The Collection Book's "PAGE UNLOCKED" at the large HUD: its title, and its buttons.
        ("page_unlocked_big_hud_960x540", 41800, 320, 30, 320, 80),
        ("page_unlocked_big_hud_960x540", 41880, 270, 450, 420, 85),
        // Crafting at the large HUD: the shop's bottom bar; the menu's title, X and bottom half.
        ("craft_slots_free_big_hud_960x540", 44125, 0, 400, 960, 140),
        ("craft_recent_big_hud_960x540", 44265, 380, 70, 210, 90),
        ("craft_recent_big_hud_960x540", 44355, 870, 40, 90, 100),
        ("craft_recent_big_hud_960x540", 44455, 0, 260, 960, 280),
        ("craft_swords_big_hud_960x540", 44735, 380, 70, 210, 90),
        ("craft_swords_big_hud_960x540", 44825, 870, 40, 90, 100),
        ("craft_swords_big_hud_960x540", 44925, 0, 260, 960, 280),
        ("craft_heavy_armor_big_hud_960x540", 45205, 380, 70, 210, 90),
        ("craft_heavy_armor_big_hud_960x540", 45295, 870, 40, 90, 100),
        ("craft_heavy_armor_big_hud_960x540", 45395, 0, 260, 960, 280),
        ("craft_medicine_big_hud_960x540", 45675, 380, 70, 210, 90),
        ("craft_medicine_big_hud_960x540", 45765, 870, 40, 90, 100),
        ("craft_medicine_big_hud_960x540", 45865, 0, 260, 960, 280),
        ("craft_locked_big_hud_960x540", 46825, 380, 70, 210, 90),
        ("craft_locked_big_hud_960x540", 46445, 870, 40, 90, 100),
        ("craft_locked_big_hud_960x540", 46545, 0, 260, 960, 280),
        ("craft_notice_big_hud_960x540", 46145, 760, 360, 200, 180),
        ("craft_notice_big_hud_960x540", 46325, 0, 420, 100, 120),
        // Live in v0.4.3: the shop's bottom bar with four finished crafts.
        ("crafts_ready_big_hud_960x540", 53395, 0, 400, 960, 140),
        // Trading (v0.5.0), live at the large HUD: see the list at the top.
        ("market_offers_big_hud_960x540", 59955, 0, 0, 110, 62),
        ("market_offers_big_hud_960x540", 60017, 520, 0, 440, 62),
        ("market_offers_big_hud_960x540", 60079, 243, 54, 477, 450),
        ("buy_cheap_big_hud_960x540", 60529, 0, 0, 110, 62),
        ("buy_cheap_big_hud_960x540", 60591, 520, 0, 440, 62),
        ("buy_cheap_big_hud_960x540", 60653, 243, 54, 477, 450),
        ("buy_dear_big_hud_960x540", 61103, 0, 0, 110, 62),
        ("buy_dear_big_hud_960x540", 61165, 520, 0, 440, 62),
        ("buy_dear_big_hud_960x540", 61227, 243, 54, 477, 450),
        ("market_expired_big_hud_960x540", 61677, 0, 0, 110, 62),
        ("market_expired_big_hud_960x540", 61739, 520, 0, 440, 62),
        ("market_expired_big_hud_960x540", 61801, 243, 54, 477, 450),
        ("offer_expired_big_hud_960x540", 62251, 0, 0, 110, 62),
        ("offer_expired_big_hud_960x540", 62313, 520, 0, 440, 62),
        ("offer_expired_big_hud_960x540", 62375, 243, 54, 477, 450),
        ("offer_relisted_big_hud_960x540", 62825, 0, 0, 110, 62),
        ("offer_relisted_big_hud_960x540", 62887, 520, 0, 440, 62),
        ("offer_relisted_big_hud_960x540", 62949, 243, 54, 477, 450),
        ("buy_full_big_hud_960x540", 63399, 0, 0, 110, 62),
        ("buy_full_big_hud_960x540", 63461, 520, 0, 440, 62),
        ("buy_full_big_hud_960x540", 63523, 243, 54, 477, 450),
        // The crafting menu (armor, gloves) right after a craft began: "You have begun crafting
        // Bracers." across its title (live, v0.5.1).
        ("craft_begun_big_hud_960x540", 63973, 300, 60, 660, 80),
        ("craft_begun_big_hud_960x540", 64053, 0, 260, 960, 280),
        // An NPC's dialog at the start of a session (live, v0.5.1 dev): its first line with the
        // "more" marker, then its next line.
        ("dialog_line_one_big_hud_960x540", 64333, 0, 330, 960, 210),
        ("dialog_line_two_big_hud_960x540", 64543, 0, 330, 960, 210),
    ];

    pub(super) fn fixture(name: &str) -> Image {
        static SHEET: OnceLock<Image> = OnceLock::new();
        let sheet = SHEET.get_or_init(|| {
            Image::load_png(&Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/screens.png"))
                .unwrap()
        });
        let stem = name.trim_end_matches(".png");
        if let Some(&(_, y, w, h)) = SCREENS.iter().find(|s| s.0 == stem) {
            return sheet.crop(Rect { x: 0, y, w, h });
        }
        let mut img = Image {
            w: 960,
            h: 540,
            px: vec![[0; 3]; 960 * 540],
        };
        let pieces: Vec<_> = PIECES.iter().filter(|p| p.0 == stem).collect();
        assert!(!pieces.is_empty(), "no screenshot named {stem}");
        for &&(_, sy, x0, y0, w, h) in &pieces {
            let piece = sheet.crop(Rect { x: 0, y: sy, w, h });
            for y in 0..h {
                for x in 0..w {
                    img.px[((y0 + y) * 960 + x0 + x) as usize] = piece.get(x, y);
                }
            }
        }
        img
    }

    /// Runs `check` on every screenshot at every HUD size, side by side on every core.
    fn each_screen(check: impl Fn(&'static str, f32) + Sync) {
        let jobs: Vec<(&str, f32)> = SCREENS
            .iter()
            .map(|s| s.0)
            .chain(PIECES.iter().map(|p| p.0))
            .flat_map(|n| vision::HUD_SIZES.map(|h| (n, h)))
            .collect();
        let next = std::sync::atomic::AtomicUsize::new(0);
        let threads = std::thread::available_parallelism().map_or(4, |n| n.get());
        std::thread::scope(|sc| {
            for _ in 0..threads {
                sc.spawn(|| {
                    while let Some(&(name, hud)) =
                        jobs.get(next.fetch_add(1, std::sync::atomic::Ordering::Relaxed))
                    {
                        check(name, hud);
                    }
                });
            }
        });
    }

    /// Every screenshot as read at each HUD size. Most of the time the tests take goes into
    /// reading screenshots, and a dozen of them look through all of them: each is read once,
    /// all of them at the first ask, side by side on every core.
    pub(super) fn read_hud(name: &str, hud: f32) -> &'static Reading {
        static ALL: OnceLock<HashMap<(String, u32), Reading>> = OnceLock::new();
        let all = ALL.get_or_init(|| {
            let mut names: Vec<&str> = SCREENS
                .iter()
                .map(|s| s.0)
                .chain(PIECES.iter().map(|p| p.0))
                .collect();
            names.sort_unstable();
            names.dedup();
            let jobs: Vec<(&str, f32)> = names
                .iter()
                .flat_map(|&n| vision::HUD_SIZES.map(|h| (n, h)))
                .collect();
            let next = std::sync::atomic::AtomicUsize::new(0);
            let done = Mutex::new(HashMap::new());
            let threads = std::thread::available_parallelism().map_or(4, |n| n.get());
            std::thread::scope(|sc| {
                for _ in 0..threads {
                    sc.spawn(|| {
                        loop {
                            let i = next.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                            let Some(&(n, h)) = jobs.get(i) else { break };
                            let r = Library::get().read(&Canvas::with_hud(fixture(n), h));
                            done.lock().unwrap().insert((n.to_string(), h.to_bits()), r);
                        }
                    });
                }
            });
            done.into_inner().unwrap()
        });
        let stem = name.trim_end_matches(".png");
        all.get(&(stem.to_string(), hud.to_bits()))
            .unwrap_or_else(|| panic!("no screenshot {stem} at HUD {hud}"))
    }

    /// A screenshot as read at the usual HUD size.
    fn read(name: &str) -> Reading {
        read_hud(name, 1.0).clone()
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

    /// AVX2, SSE2 and no vectors at all read a screen the same: these two take in the coarse
    /// searches, and the bubbles' at another size. (Checked once on every screenshot, AVX2
    /// against none: too slow for each run. See also
    /// `search::every_way_to_search_scores_the_same`.)
    #[test]
    fn every_way_to_search_reads_a_screen_the_same() {
        for (name, hud) in [("shop_big_hud_960x540", 1.6), ("sell_1280x673", 1.0)] {
            let want = read_hud(name, hud);
            for (way, c) in Canvas::each_way(&fixture(name), hud) {
                assert_eq!(Library::get().read(&c), *want, "{name} by {way}");
            }
        }
    }

    /// A template point outside its own picture would have the matching read outside the frame.
    #[test]
    fn a_template_whose_size_doesnt_match_its_pixels_is_refused() {
        let img = |h: u32, rows: u32| Image {
            w: 8,
            h,
            px: vec![[200; 3]; 8 * rows as usize],
        };
        let refused = |img: Image, mask: Option<Image>| {
            std::panic::catch_unwind(|| {
                vision::Template::new("test", &img, mask.as_ref(), false);
            })
            .is_err()
        };
        assert!(!refused(img(8, 8), None));
        assert!(!refused(img(8, 8), Some(img(8, 8))));
        assert!(refused(img(8, 9), None), "more pixels than its size");
        assert!(refused(img(8, 7), None), "fewer pixels than its size");
        assert!(
            refused(img(8, 8), Some(img(9, 9))),
            "a mask of another size"
        );
        assert!(refused(img(8, 8), Some(img(8, 9))), "a mask of more pixels");
    }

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
        assert_eq!(bubble_at(&r, (640, 485)).kind, BubbleKind::Medal);
        for (at, yellow) in [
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

    /// The screenshots showing the shopkeeper's medal, and where (work space, usual HUD).
    const MEDALS: [(&str, (u32, u32)); 6] = [
        ("shop_958x1000", (640, 485)),
        ("crafts_ready_960x540", (436, 156)),
        ("furniture_960x540", (401, 138)),
        ("craft_ready_1280x673", (670, 269)),
        ("craft_ready_pulse_1280x673", (670, 269)),
        ("craft_running_1280x673", (670, 269)),
    ];

    #[test]
    fn only_the_shopkeepers_medal_reads_as_one() {
        // Read at every size the game may be shown in, the medal is told from every customer's
        // bubble in the screenshots, whatever it shows (a gold gift, a sword with a blue grip).
        for (name, _, w, h) in SCREENS {
            for &hud in &vision::HUD_SIZES {
                let r = read_hud(name, hud);
                let medals: Vec<_> = (r.bubbles.iter())
                    .filter(|b| b.kind == BubbleKind::Medal)
                    .map(|b| {
                        let of = |v: u32| (v as f32 * hud).round() as u32;
                        (of(b.center.0), of(b.center.1))
                    })
                    .collect();
                let want = MEDALS.iter().find(|m| m.0 == *name).map(|m| m.1);
                // (Where bubbles are read at all: not on every screen at the other HUD size.)
                assert!(
                    medals.len() <= 1
                        && medals.iter().all(|&m| want.is_some_and(|w| near(m, w, 6))),
                    "{name} ({w}x{h}) at {hud}: {medals:?}, not {want:?}"
                );
                assert!(
                    hud != 1.0 || medals.len() == want.iter().len(),
                    "{name}: none"
                );
            }
        }
        for (name, at) in MEDALS {
            let img = fixture(name);
            for percent in [85, 125, 150, 200] {
                let c = Canvas::new(img.resize(img.w * percent / 100, img.h * percent / 100));
                let r = Library::get().read(&c);
                let kind = bubble_at(&r, at).kind;
                assert_eq!(kind, BubbleKind::Medal, "{name} at {percent}%");
            }
        }
    }

    #[test]
    fn the_shopkeepers_medal_reads_as_one_with_its_tail_under_the_bar() {
        // The camera low: the medal that much further down, its tail behind the bottom bar.
        // (Further still, the bar hides its ribbons too, and nothing tells it from an item.)
        let img = fixture("crafts_ready_960x540");
        for down in [298, 306, 314] {
            let mut low = img.clone();
            for y in (down..480).rev() {
                for x in 386..486 {
                    let at = |y: u32| (y * img.w + x) as usize;
                    low.px[at(y)] = img.px[at(y - down)];
                }
            }
            let r = Library::get().read(&Canvas::new(low));
            let b = (r.bubbles.iter())
                .find(|b| b.center.0.abs_diff(436) < 6 && b.center.1 > 440)
                .unwrap_or_else(|| panic!("{down}: {:?}", r.bubbles));
            // (No score: found by its paper, not its tail.)
            assert_eq!((b.score, b.kind), (0.0, BubbleKind::Medal), "{down}: {b:?}");
        }
    }

    #[test]
    fn the_shopkeepers_medal_is_never_tapped_and_customers_are() {
        // Live, runs 22 to 26: it was tapped three times in a row, again and again, and each
        // time did nothing.
        let mut r = read("shop_958x1000.png");
        let medal = bubble_at(&r, (640, 485)).center;
        let customers = r.bubbles.len() - 1;
        let clicks = unanswered_clicks(&mut real_brain(Settings::default()), &r, 5 * 60);
        let at = px_of(&r, medal);
        assert!(clicks.iter().all(|&(p, _)| !near(p, at, 20)), "{clicks:?}");
        let served: std::collections::HashSet<_> = clicks
            .iter()
            .filter(|(_, why)| why.contains("customer"))
            .map(|(p, _)| *p)
            .collect();
        assert_eq!(served.len(), customers, "{served:?}");
        // Alone, it is no customer to wait for either.
        r.bubbles.retain(|b| b.center == medal);
        let clicks = unanswered_clicks(&mut real_brain(Settings::default()), &r, 5 * 60);
        assert!(
            clicks.iter().all(|(_, why)| !why.contains("customer")),
            "{clicks:?}"
        );
        // A customer whose bubble hangs over it is tapped as ever.
        let beside = Bubble {
            center: (medal.0 + 4, medal.1 + 4),
            kind: BubbleKind::Item,
            ..r.bubbles[0]
        };
        r.bubbles.push(beside);
        let (at, why) = clicked(real_brain(Settings::default()).decide(&r, Instant::now()));
        assert_eq!(at, beside.center, "{why}");
    }

    #[test]
    fn city_screen_is_not_the_shop() {
        let r = read("city_958x1000.png");
        assert!(!r.shop);
        // The city's own bottom bar (Shop and Market, mid-bar in this narrow window), Quest
        // (its badge counts 3 free parties) and the topmost finished upgrade ("COMPLETE").
        assert_eq!(r.buttons.len(), 4, "{:?}", r.buttons);
        assert!(near(r.button(Button::Market).unwrap(), (453, 904), 8));
        assert!(near(r.button(Button::Shop).unwrap(), (332, 907), 8));
        assert!(near(r.button(Button::Quest).unwrap(), (854, 828), 8));
        assert!(near(r.button(Button::Complete).unwrap(), (385, 125), 8));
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

    /// Live (run 26): with snow or a pale wall showing just above the counter's frame, 293/293
    /// read as nothing, 31% ("?93") or 1% ("??3"), by how many of its digits it was over.
    #[test]
    fn energy_reads_whatever_shows_around_the_counter() {
        for (name, energy) in [
            ("camera_off_counter_big_hud_960x540", 100), // 293/293
            ("sell_gambeson_big_hud_960x540", 93),       // 273/293
            ("shop_counter_low_big_hud_960x540", 78),    // 231/293
        ] {
            // Snow above the frame (12 px down) up to column `to` (over the first digit, two,
            // three, all of them), and then right of it too.
            for to in [572, 580, 590, 645] {
                let mut img = fixture(name);
                for y in 0..44 {
                    for x in (556..to).filter(|&x| y < 12 || x >= 637) {
                        img.px[y * 960 + x] = [225, 228, 235];
                    }
                }
                let c = Canvas::with_hud(img, vision::HUD_SIZES[1]);
                let got = Library::get().read(&c).energy_pct;
                assert_eq!(got, Some(energy), "{name}, snow up to {to}");
            }
        }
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
        // A finished trade's green "COLLECT!" card.
        assert!(lib.knows(Button::CollectMarket));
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
    fn tutorial_text_waits_two_seconds_for_its_arrow() {
        let mut b = brain_with(Settings::default(), ALL);
        let text = Reading {
            size: (960, 540),
            tutorial_text: true,
            ..Reading::default()
        };
        let t = Instant::now();
        for ms in [0, 1999] {
            assert!(matches!(
                b.decide(&text, t + Duration::from_millis(ms)),
                Action::Wait(_)
            ));
        }
        assert_eq!(
            click_of(b.decide(&text, t + Duration::from_secs(2))).1,
            Intent::Read
        );
    }

    #[test]
    fn an_unknown_screen_gets_four_seconds_before_recovery() {
        let t = Instant::now();
        for back_out in [None, Some((40, 500))] {
            let mut b = brain_with(Settings::default(), ALL);
            let r = Reading {
                size: (960, 540),
                back_out,
                ..Reading::default()
            };
            for ms in [0, 3999] {
                assert!(matches!(
                    b.decide(&r, t + Duration::from_millis(ms)),
                    Action::Wait(_)
                ));
            }
            let (at, intent) = click_of(b.decide(&r, t + Duration::from_secs(4)));
            assert_eq!(intent, Intent::Recover);
            assert!(back_out.map_or(at.1 < 30, |back| back == at));
        }
    }

    #[test]
    fn a_missed_dialog_tap_retries_at_once_then_from_when_the_game_gave_no_answer() {
        let mut b = brain_with(Settings::default(), ALL);
        let t = Instant::now();
        let at = (900, 480);
        let r = Reading {
            size: (960, 540),
            more: Some(at),
            ..Reading::default()
        };
        assert_eq!(click_of(b.decide(&r, t)), (at, Intent::Read));
        b.clicked(at, t);
        // It may have finished a line all but typed out: the next one moves on.
        let first = t + Duration::from_millis(700);
        b.no_reaction(at, first);
        assert_eq!(click_of(b.decide(&r, first)), (at, Intent::Read));
        b.clicked(at, first);
        let missed = first + Duration::from_millis(700);
        b.no_reaction(at, missed);
        assert!(matches!(
            b.decide(&r, missed + Duration::from_millis(1499)),
            Action::Wait(_)
        ));
        let again = missed + Duration::from_millis(1500);
        assert_eq!(click_of(b.decide(&r, again)), (at, Intent::Read));
        // An answer, and the next one missed is tapped again at once too.
        b.clicked(at, again);
        b.reacted(at);
        assert_eq!(click_of(b.decide(&r, again)), (at, Intent::Read));
        b.clicked(at, again);
        b.no_reaction(at, again);
        assert_eq!(click_of(b.decide(&r, again)), (at, Intent::Read));
    }

    #[test]
    fn even_an_unsettled_sell_or_accept_restarts_the_refusal_wait() {
        let t = Instant::now();
        let refuse = (300, 450);
        let out = Reading {
            size: (960, 540),
            buttons: vec![(Button::Refuse, refuse)],
            ..Reading::default()
        };
        for button in [Button::Sell, Button::Accept] {
            let mut b = brain_with(Settings::default(), ALL);
            assert!(matches!(b.decide(&out, t), Action::Wait(_)));
            // The dialog moved. Only observe sees the button flash back into view.
            let mut moving = out.clone();
            moving.buttons.push((button, (600, 450)));
            b.observe(&moving);
            for ms in [300, 599] {
                b.observe(&out);
                assert!(matches!(
                    b.decide(&out, t + Duration::from_millis(ms)),
                    Action::Wait(_)
                ));
            }
            assert_eq!(
                click_of(b.decide(&out, t + Duration::from_millis(600))),
                (refuse, Intent::Refuse)
            );
        }
    }

    #[test]
    fn a_late_bubble_tap_gets_the_whole_wait_for_its_customer() {
        let mut b = brain_with(Settings::default(), ALL);
        let t = Instant::now();
        let shop = with_customer(&build_shop(0));
        let (at, intent) = click_of(b.decide(&shop, t));
        assert_eq!(intent, Intent::Customer);
        // The bubble bobs as the tap lands, after a long click delay.
        let sent = t + Duration::from_secs(2);
        b.clicked(at, sent);
        b.reacted(at);
        assert!(matches!(
            b.decide(&shop, sent + Duration::from_millis(599)),
            Action::Wait(_)
        ));
        assert_eq!(
            click_of(b.decide(&shop, sent + Duration::from_millis(600))),
            (at, Intent::Customer)
        );
    }

    #[test]
    fn a_bubble_that_opened_nothing_twice_cools_before_its_third_tap() {
        // Three taps for nothing leave a bubble alone for minutes: not within the two seconds
        // a game may be too busy to answer.
        let mut b = brain_with(Settings::default(), ALL);
        let t = Instant::now();
        let mut shop = with_customer(&build_shop(0));
        shop.buttons.clear();
        let mut taps = vec![];
        for ms in (0..60_000).step_by(50) {
            let now = t + Duration::from_millis(ms);
            if let Action::Click { at, intent, .. } = b.decide(&shop, now)
                && intent == Intent::Customer
            {
                taps.push(ms);
                b.clicked(at, now);
                b.reacted(at);
            }
        }
        assert!(taps.len() >= 3, "{taps:?}");
        assert!(taps[1] <= 700, "the second tap comes at once: {taps:?}");
        assert!(taps[2] - taps[1] >= 5_000, "{taps:?}");
    }

    #[test]
    fn a_still_camera_finishes_recentring_early_only_after_go_back_has_had_time() {
        let mut b = build_brain(no_build());
        let t = Instant::now();
        b.restarted(t);
        assert_eq!(act(&mut b, &build_shop(0), t).0, (250, 312));
        let mut r = Reading {
            size: (600, 338),
            buttons: vec![
                (Button::EditShop, (566, 313)),
                (Button::DesignDone, (301, 304)),
            ],
            ..Reading::default()
        };
        assert_eq!(act(&mut b, &r, t + Duration::from_secs(1)).0, (566, 313));
        let back = t + Duration::from_secs(2);
        r.buttons.push((Button::GoBack, (300, 304)));
        assert_eq!(act(&mut b, &r, back).0, (300, 304));
        r.buttons.pop();
        for (ms, still) in [(499, 400), (500, 299)] {
            b.view_still(Duration::from_millis(still));
            assert!(matches!(
                b.decide(&r, back + Duration::from_millis(ms)),
                Action::Wait(_)
            ));
        }
        b.view_still(Duration::from_millis(300));
        assert_eq!(
            click_of(b.decide(&r, back + Duration::from_millis(501))),
            ((301, 304), Intent::Close)
        );
    }

    #[test]
    fn an_errand_gives_up_early_only_on_a_known_screen_at_rest() {
        let mut b = Brain::new(no_build(), |_| true);
        let t = Instant::now();
        let mut r = Reading {
            size: (960, 540),
            buttons: vec![
                (Button::Quest, (450, 480)),
                (Button::Shop, (30, 510)),
                (Button::Market, (130, 510)),
            ],
            ..Reading::default()
        };
        assert_eq!(act(&mut b, &r, t).0, (450, 480));
        r.buttons = vec![(Button::QuestArea, (260, 430))];
        let area = t + Duration::from_secs(1);
        assert_eq!(act(&mut b, &r, area).0, (260, 430));
        // No Explore. The view must be known and still for three seconds.
        r.buttons.clear();
        b.view_still(Duration::from_secs(3));
        let at = |s| area + Duration::from_secs(s);
        assert!(matches!(b.decide(&r, at(3)), Action::Wait(_)));
        // (The areas still showing: the tap on one wasn't taken. A dialog up without Explore is
        // closed sooner.)
        r.buttons = vec![(Button::Close, (930, 60)), (Button::QuestArea, (260, 430))];
        b.view_still(Duration::from_secs(2));
        assert!(matches!(b.decide(&r, at(5)), Action::Wait(_)));
        b.view_still(Duration::from_secs(3));
        let a = b.decide(&r, at(6));
        assert!(matches!(a, Action::Click { .. }), "given up: {a:?}");
    }

    #[test]
    fn a_yellow_crafting_message_counts_only_as_it_appears() {
        // The card and the rest of the picture stay put. Only the line across the title changes.
        let before = Frame {
            width: Thumb::W,
            height: Thumb::H,
            rgba: [60, 60, 60, 255].repeat((Thumb::W * Thumb::H) as usize),
        };
        let line = |y: u32, rgb: [u8; 3]| {
            let mut f = Frame {
                rgba: before.rgba.clone(),
                ..before
            };
            for x in 34..60 {
                let i = (y * Thumb::W + x) as usize * 4;
                f.rgba[i..i + 3].copy_from_slice(&rgb);
            }
            Thumb::new(&f)
        };
        let yellow = [255, 210, 40];
        let shown = line(9, yellow);
        let plain = Thumb::new(&before);
        assert!(!shown.reacted(&plain, (0.25, 0.6)));
        assert!(shown.message_shown(&plain));
        assert!(!plain.message_shown(&shown));
        assert!(!line(9, [255; 3]).message_shown(&plain));
        assert!(!line(30, yellow).message_shown(&plain));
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
        // The same customer isn't clicked twice in a row while the game reacts, nor another
        // while their dialog may be opening.
        brain.clicked(first, now);
        let soon = brain.decide(&r, now + Duration::from_millis(500));
        assert!(matches!(soon, Action::Wait(_)), "{soon:?}");
        let (second, _) = clicked(brain.decide(&r, now + Duration::from_millis(700)));
        assert_ne!(first, second);
    }

    #[test]
    fn goes_back_to_the_shop_from_the_city() {
        // With nothing left to do there (no finished upgrades, no free hero parties).
        let mut r = read("city_958x1000.png");
        r.buttons
            .retain(|(b, _)| matches!(b, Button::Shop | Button::Market));
        let mut brain = brain_with(Settings::default(), BASIC);
        let (at, why) = clicked(brain.decide(&r, Instant::now()));
        assert!(near(at, (332, 907), 8), "{at:?}");
        assert!(why.contains("shop"), "{why}");
    }

    #[test]
    fn one_press_leaves_the_city() {
        // Live (28 of 34 returns): the city moving passed for a reaction to Shop within
        // milliseconds, Shop still showing, and it was pressed again 234 to 490 ms later.
        let mut city = read("city_958x1000.png");
        city.buttons
            .retain(|(b, _)| matches!(b, Button::Shop | Button::Market));
        let mut brain = brain_with(Settings::default(), BASIC);
        let t0 = Instant::now();
        let ms = |n: u64| t0 + Duration::from_millis(n);
        let mut sent = 0;
        // Twice over: a press that really did nothing is made again, a second later.
        for _ in 0..2 {
            let (at, why) = clicked(brain.decide(&city, ms(sent)));
            assert!(why.contains("shop"), "{why}");
            brain.clicked(at, ms(sent));
            brain.reacted(at);
            for n in [5, 250, 500, 990] {
                let a = brain.decide(&city, ms(sent + n));
                assert!(matches!(a, Action::Wait(_)), "{n} ms: {a:?}");
            }
            sent += 1_000;
        }
        // The shop itself waits for nothing.
        let shop = read("shop_958x1000.png");
        let mut brain = real_brain(Settings::default());
        let (at, _) = clicked(brain.decide(&city, t0));
        brain.clicked(at, t0);
        brain.reacted(at);
        let (_, why) = clicked(brain.decide(&shop, ms(300)));
        assert!(why.contains("customer"), "{why}");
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
        // The next customer in their place, nothing for them either: given its own time.
        let from = t0 + Duration::from_secs(3);
        b.clicked(at, from);
        b.reacted(at);
        for ms in [500, 700] {
            let next = b.decide(&r, from + Duration::from_millis(ms));
            assert!(matches!(next, Action::Wait(_)), "{ms} ms: {next:?}");
        }
        let (again, _) = clicked(b.decide(&r, from + Duration::from_millis(850)));
        assert_eq!(again, at);
    }

    #[test]
    fn a_customer_isnt_refused_for_want_of_sell_when_a_fresh_look_shows_it() {
        let frame = |name: &str| {
            let img = fixture(name);
            Frame {
                width: img.w,
                height: img.h,
                rgba: img
                    .px
                    .iter()
                    .flat_map(|p| [p[0], p[1], p[2], 255])
                    .collect(),
            }
        };
        let (none, sells) = (
            frame("sell_out_of_stock_1280x673.png"),
            frame("sell_1280x673.png"),
        );
        let r = read("sell_out_of_stock_1280x673.png");
        let at = r.button(Button::Refuse).expect("Refuse");
        let check = |unsold| coinkeeper::bot::Recheck::new(&none, &r, 1.0, at).out_of_stock(unsold);
        assert_eq!(check(true).check(&none), Ok(()));
        assert_eq!(
            check(false).check(&sells),
            Ok(()),
            "Refuse is there just as it was"
        );
        assert!(check(true).check(&sells).is_err());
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
        // ...where finished upgrades come first...
        let city = read("city_market_1280x673.png");
        let (at, why) = clicked(b.decide(&city, t0 + Duration::from_secs(2)));
        assert_eq!(at, city.button(Button::Complete).unwrap(), "{why}");
        // ...then (no more upgrades, no free party) into the market...
        let mut city = city.clone();
        city.buttons
            .retain(|(k, _)| matches!(k, Button::Shop | Button::Market));
        let (at, _) = clicked(b.decide(&city, t0 + Duration::from_secs(3)));
        assert!(near(at, (142, 475), 6), "{at:?}");
        // ...where nothing is waiting to be collected, but a trade slot is free: an offer.
        let market = read("market_1280x673.png");
        let (at, why) = clicked(b.decide(&market, t0 + Duration::from_secs(6)));
        assert!(near(at, (383, 329), 6), "{at:?}");
        assert!(why.contains("sale"), "{why}");
        // With every slot taken: buyers' requests, then it is closed again...
        let mut b = real_brain(Settings::default());
        let mut full = market.clone();
        full.buttons.retain(|(k, _)| *k != Button::MarketSlot);
        let (at, why) = clicked(b.decide(&full, t0));
        assert_eq!(Some(at), full.button(Button::RequestsTab), "{why}");
        let (at, _) = clicked(b.decide(&full, t0 + Duration::from_secs(1)));
        assert!(near(at, (614, 151), 6), "{at:?}");
        // ...and with nothing (else) to do in the city, back to the shop.
        let mut b = real_brain(Settings {
            use_market: false,
            ..Settings::default()
        });
        let (at, why) = clicked(b.decide(&city, t0));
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
        // ...and look through it for something to craft (on Recent: the weapons next).
        let menu = Reading {
            size: (960, 540),
            craft_menu: true,
            craft_tab: Some(0),
            buttons: vec![(Button::Close, (941, 61))],
            ..Reading::default()
        };
        let (at, why) = clicked(b.decide(&menu, t0 + Duration::from_secs(3)));
        assert_eq!(at, vision::craft_tab_at((960, 540), 1), "{why}");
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
        // Buildings and quests are in the city too, so it goes there either way...
        let mut b = brain_with(s.clone(), market);
        let (at, why) = clicked(b.decide(&shop(Some(9)), t0));
        assert_eq!(at, (29, 507));
        assert!(!why.contains("market"), "{why}");

        // ...but only enters the market when it may.
        let city = |level| Reading {
            size: (960, 540),
            shop_level: level,
            buttons: vec![(Button::Shop, (29, 507)), (Button::Market, (141, 507))],
            ..Reading::default()
        };
        let mut b = brain_with(s.clone(), market);
        assert_eq!(clicked(b.decide(&city(Some(30)), t0)).0, (141, 507));
        for level in [Some(9), None] {
            let mut b = brain_with(s.clone(), market);
            assert_eq!(
                clicked(b.decide(&city(level), t0)).0,
                (29, 507),
                "{level:?}"
            );
        }
        let off = Settings {
            use_market: false,
            ..s
        };
        let mut b = brain_with(off, market);
        assert_eq!(clicked(b.decide(&city(Some(30)), t0)).0, (29, 507));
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
    fn notices_a_price_button_greying_out() {
        // Discounting greys out Discount and Surcharge: too little for the thumbnail, plain in
        // the pixels right around the click; nothing changes around Sell.
        use coinkeeper::bot::Patch;
        let as_frame = |img: &Image| Frame {
            width: img.w,
            height: img.h,
            rgba: img
                .px
                .iter()
                .flat_map(|p| [p[0], p[1], p[2], 255])
                .collect(),
        };
        let before = as_frame(&fixture("sell_1280x673"));
        let after = as_frame(&fixture("sell_discounted_1280x673"));
        let r = read("sell_1280x673.png");
        let frac = |b: Button| {
            let at = r.button(b).unwrap();
            (at.0 as f32 / r.size.0 as f32, at.1 as f32 / r.size.1 as f32)
        };
        for b in [Button::Discount, Button::Surcharge] {
            let at = frac(b);
            assert!(
                !Thumb::new(&after).reacted(&Thumb::new(&before), at),
                "{b:?}"
            );
            let change = Patch::new(&after, at).change(&Patch::new(&before, at));
            assert!(change >= Patch::REACTED, "{b:?}: {change}");
        }
        let at = frac(Button::Sell);
        assert!(Patch::new(&after, at).change(&Patch::new(&before, at)) < Patch::REACTED);
        assert_eq!(
            Patch::new(&before, at).change(&Patch::new(&before, at)),
            0.0
        );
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
        // After its own Refuse: Yes.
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

    #[test]
    fn reads_the_popup_that_refuses_a_sale() {
        let dialog = read("sell_hero_960x540.png");
        assert!(dialog.selling());
        assert!(near(dialog.button(Button::Sell).unwrap(), (601, 346), 6));
        assert!(near(dialog.button(Button::Refuse).unwrap(), (316, 346), 6));
        // "Missing requirements" covers Sell and Refuse: only its X is seen (its Market and
        // Craft buttons are nothing the bot knows).
        let popup = read("missing_requirements_960x540.png");
        assert!(!popup.selling(), "{:?}", popup.buttons);
        assert_eq!(popup.buttons.len(), 1, "{:?}", popup.buttons);
        assert!(near(popup.button(Button::Close).unwrap(), (609, 192), 6));
    }

    /// Decide on `r` and click as the bot loop would: sent, and the game reacted.
    fn act(b: &mut Brain, r: &Reading, now: Instant) -> ((u32, u32), Intent) {
        match b.decide(r, now) {
            Action::Click { at, intent, .. } => {
                b.clicked(at, now);
                b.reacted(at);
                (at, intent)
            }
            other => panic!("expected a click, got {other:?}"),
        }
    }

    #[test]
    fn a_customer_the_game_wont_sell_to_is_turned_away_not_sold_to_forever() {
        let dialog = read("sell_hero_960x540.png");
        let popup = read("missing_requirements_960x540.png");
        let warning = read("refuse_warning_1600x900.png");
        let shop = read("craft_running_1280x673.png");
        let mut b = real_brain(Settings::default());
        let t0 = Instant::now();
        let s = |n: u64| t0 + Duration::from_millis(500 * n);

        let (at, intent) = act(&mut b, &dialog, s(0));
        assert_eq!(intent, Intent::Sell);
        assert!(near(at, (601, 346), 6));
        // The game says no: no sale, the popup is closed with its X...
        let (at, intent) = act(&mut b, &popup, s(1));
        assert_eq!(b.take_done(), None, "a refused sale was counted");
        assert!(
            b.take_notes()
                .iter()
                .any(|n| n.contains("turning the customer away"))
        );
        assert_eq!(intent, Intent::Close);
        assert!(near(at, (609, 192), 6));
        // ...and back on the dialog, the customer is turned away instead of Sell again.
        let (at, intent) = act(&mut b, &dialog, s(2));
        assert_eq!(intent, Intent::Refuse);
        assert!(near(at, (316, 346), 6));
        assert_eq!(act(&mut b, &warning, s(3)).1, Intent::ConfirmRefuse);
        assert_eq!(b.take_done(), None);
        // The shop again: they are gone, and the next customer is sold to as usual.
        b.decide(&shop, s(4));
        assert_eq!(b.take_done(), Some(Intent::Refuse));
        assert_eq!(act(&mut b, &dialog, s(5)).1, Intent::Sell);
        assert_eq!(b.take_done(), None, "not sold yet");
        b.decide(&shop, s(6));
        assert_eq!(b.take_done(), Some(Intent::Sell));
    }

    #[test]
    fn a_sale_counts_once_the_dialog_is_gone() {
        let t0 = Instant::now();
        let s = |n: u64| t0 + Duration::from_millis(500 * n);
        let blank = Reading {
            size: (960, 540),
            ..Reading::default()
        };
        let shop = read("craft_running_1280x673.png");
        let mut b = real_brain(Settings::default());
        assert_eq!(
            act(&mut b, &read("sell_hero_960x540.png"), s(0)).1,
            Intent::Sell
        );
        // The dialog fading out isn't the sale yet; the shop showing is.
        b.decide(&blank, s(1));
        assert_eq!(b.take_done(), None);
        b.decide(&shop, s(2));
        assert_eq!(b.take_done(), Some(Intent::Sell));
        assert_eq!(b.take_done(), None, "counted once");

        // A discount changes the price: it counts as the dialog stays, Discount greyed out.
        let mut b = real_brain(Settings {
            discount_below_energy_pct: 50,
            ..Settings::default()
        });
        let (_, intent) = act(&mut b, &read("sell_1280x673.png"), s(0));
        assert_eq!(intent, Intent::Discount);
        b.decide(&read("sell_discounted_1280x673.png"), s(1));
        assert_eq!(b.take_done(), Some(Intent::Discount));

        // Surcharge still lit right after it (greying out): wait, don't press it again; count
        // it once it is grey. One that never greys out: sell at the asking price.
        let surcharge = || Settings {
            surcharge_at_energy_pct: 10,
            ..Settings::default()
        };
        let lit = read("sell_1280x673.png");
        let mut b = real_brain(surcharge());
        assert_eq!(act(&mut b, &lit, s(0)).1, Intent::Surcharge);
        assert!(matches!(b.decide(&lit, s(1)), Action::Wait(_)));
        assert_eq!(b.take_done(), None);
        b.decide(&read("sell_discounted_1280x673.png"), s(2));
        assert_eq!(b.take_done(), Some(Intent::Surcharge));
        let mut b = real_brain(surcharge());
        act(&mut b, &lit, s(0));
        let mut presses = Vec::new();
        for n in 1..20 {
            if let Action::Click { at, intent, .. } = b.decide(&lit, s(n)) {
                presses.push(intent);
                b.clicked(at, s(n));
                b.reacted(at);
                if intent == Intent::Sell {
                    break;
                }
            }
        }
        assert_eq!(presses, [Intent::Surcharge, Intent::Sell]);
        assert_eq!(b.take_done(), None);

        // A sale whose screen after never makes sense doesn't count.
        let mut b = real_brain(Settings::default());
        act(&mut b, &read("sell_hero_960x540.png"), s(0));
        for n in 1..30 {
            b.decide(&blank, s(n));
        }
        assert_eq!(b.take_done(), None);
    }

    #[test]
    fn a_price_press_the_game_dropped_is_made_once_more() {
        // Live: 5 of 805 Surcharge and Discount presses never greyed the button out, and each
        // was waited on for 5 s; the other 800 did within 449 ms.
        let lit = read("sell_1280x673.png");
        let grey = read("sell_discounted_1280x673.png");
        let t0 = Instant::now();
        let ms = |n: u64| t0 + Duration::from_millis(n);
        let surcharge = || {
            real_brain(Settings {
                surcharge_at_energy_pct: 10,
                ..Settings::default()
            })
        };
        // Looks at the lit button until something is pressed: when, and what.
        let next = |b: &mut Brain, from: u64| {
            (from..from + 8000)
                .step_by(50)
                .find_map(|t| match b.decide(&lit, ms(t)) {
                    Action::Click { at, intent, .. } => {
                        b.clicked(at, ms(t));
                        b.reacted(at);
                        Some((t - from, intent))
                    }
                    _ => None,
                })
                .expect("nothing was pressed")
        };
        let mut b = surcharge();
        assert_eq!(act(&mut b, &lit, ms(0)).1, Intent::Surcharge);
        let (waited, intent) = next(&mut b, 50);
        assert_eq!(intent, Intent::Surcharge);
        assert!((600..=1000).contains(&waited), "{waited} ms");
        // That one is taken: counted once, and sold at the new price.
        assert!(matches!(b.decide(&lit, ms(3000)), Action::Wait(_)));
        assert_eq!(act(&mut b, &grey, ms(3150)).1, Intent::Sell);
        assert_eq!(b.take_done(), Some(Intent::Surcharge));
        assert_eq!(b.take_done(), None);

        // Dropped again: no third press, sold at the asking price.
        let mut b = surcharge();
        act(&mut b, &lit, ms(0));
        assert_eq!(next(&mut b, 50).1, Intent::Surcharge);
        let (waited, intent) = next(&mut b, 2000);
        assert_eq!(intent, Intent::Sell);
        assert!((600..=1000).contains(&waited), "{waited} ms");
        assert_eq!(b.take_done(), None);

        // The first greying out as late as it ever did: no second press.
        let mut b = surcharge();
        act(&mut b, &lit, ms(0));
        for t in (20..=460).step_by(40) {
            assert!(matches!(b.decide(&lit, ms(t)), Action::Wait(_)), "{t} ms");
        }
        assert_eq!(act(&mut b, &grey, ms(500)).1, Intent::Sell);
        assert_eq!(b.take_done(), Some(Intent::Surcharge));
    }

    #[test]
    fn a_price_press_with_no_reaction_is_made_once_more_then_sold_at_the_asking_price() {
        let lit = read("sell_1280x673.png");
        let t0 = Instant::now();
        let ms = |n: u64| t0 + Duration::from_millis(n);
        for (surcharge, price) in [(10, Intent::Surcharge), (0, Intent::Discount)] {
            let mut b = real_brain(Settings {
                surcharge_at_energy_pct: surcharge,
                discount_below_energy_pct: 50,
                ..Settings::default()
            });
            // Presses on the dialog, which never changes, until Sell. `seen`: which of them
            // passed for a reaction all the same.
            let mut presses = |from: u64, seen: &[usize]| {
                let mut got = Vec::new();
                for t in (from..from + 10_000).step_by(50) {
                    if let Action::Click { at, intent, .. } = b.decide(&lit, ms(t)) {
                        b.clicked(at, ms(t));
                        if intent == Intent::Sell {
                            b.reacted(at);
                            b.decide(&read("craft_running_1280x673.png"), ms(t + 1_000));
                            got.push(intent);
                            break;
                        }
                        if seen.contains(&got.len()) {
                            b.reacted(at);
                        } else {
                            b.no_reaction(at, ms(t + 40));
                        }
                        got.push(intent);
                    }
                }
                got
            };
            let want = [price, price, Intent::Sell];
            assert_eq!(presses(0, &[]), want);
            // The next customer afresh; the two kinds of miss count together.
            assert_eq!(presses(20_000, &[0]), want);
            assert_eq!(presses(40_000, &[1]), want);
        }
        // The user takes the PC with Sell next: another customer may be there once they're done.
        for paused in [false, true] {
            let mut b = real_brain(Settings {
                surcharge_at_energy_pct: 10,
                ..Settings::default()
            });
            let next = |b: &mut Brain, from: u64| {
                (from..from + 10_000)
                    .step_by(50)
                    .find_map(|t| match b.decide(&lit, ms(t)) {
                        Action::Click { at, intent, .. } => Some((at, intent, t)),
                        Action::Wait(_) => None,
                    })
                    .expect("a click")
            };
            let mut from = 0;
            for _ in 0..2 {
                let (at, intent, t) = next(&mut b, from);
                assert_eq!(intent, Intent::Surcharge);
                b.clicked(at, ms(t));
                b.no_reaction(at, ms(t + 40));
                from = t + 50;
            }
            assert_eq!(next(&mut b, from).1, Intent::Sell);
            b.click_failed();
            if paused {
                b.paused();
            }
            let want = if paused {
                Intent::Surcharge
            } else {
                Intent::Sell
            };
            assert_eq!(next(&mut b, 60_000).1, want);
        }
    }

    #[test]
    fn a_refusal_the_game_dropped_is_pressed_again_at_once() {
        // Live: Refuse did nothing (1 of 158), and the customer sat there 5.3 s more.
        let oos = read("sell_out_of_stock_1280x673.png");
        let t0 = Instant::now();
        let ms = |n: u64| t0 + Duration::from_millis(n);
        let refuse = |b: &mut Brain, r: &Reading, t: u64| {
            let (at, intent) = click_of(b.decide(r, ms(t)));
            assert_eq!(intent, Intent::Refuse, "at {t} ms");
            b.clicked(at, ms(t));
            b.no_reaction(at, ms(t + 700));
        };
        let mut b = real_brain(Settings::default());
        b.decide(&oos, ms(0));
        refuse(&mut b, &oos, 400);
        refuse(&mut b, &oos, 1150);
        // Only once: after that its spot cools as before.
        assert!(matches!(b.decide(&oos, ms(1900)), Action::Wait(_)));
        assert!(matches!(b.decide(&oos, ms(6000)), Action::Wait(_)));
        refuse(&mut b, &oos, 7200);

        // Sell showing by then: sold to, not refused.
        let mut b = real_brain(Settings::default());
        b.decide(&oos, ms(0));
        refuse(&mut b, &oos, 400);
        let sell = read("sell_hero_960x540.png");
        assert_eq!(click_of(b.decide(&sell, ms(1150))).1, Intent::Sell);

        // A customer the game won't sell to, their dialog showing Sell as the next one's may:
        // no quick second press.
        let mut b = real_brain(Settings::default());
        act(&mut b, &sell, ms(0));
        act(&mut b, &read("missing_requirements_960x540.png"), ms(500));
        refuse(&mut b, &sell, 1000);
        assert!(matches!(b.decide(&sell, ms(1750)), Action::Wait(_)));
        refuse(&mut b, &sell, 7100);
    }

    #[test]
    fn sell_that_keeps_not_working_turns_the_customer_away() {
        // Whatever comes up instead (here: nothing the bot knows, then the dialog again), the
        // third Sell the game reacted to without the customer leaving is the last.
        let dialog = read("sell_hero_960x540.png");
        let mut b = real_brain(Settings::default());
        let t0 = Instant::now();
        let mut intents = vec![];
        for n in 0..4 {
            let now = t0 + Duration::from_secs(6 * n);
            intents.push(act(&mut b, &dialog, now).1);
            // Right after a Sell the game reacted to, the bot lets the dialog close rather than
            // press again (or, after the third, turn the customer away).
            if n < 3 {
                let soon = now + Duration::from_secs(1);
                assert!(
                    matches!(b.decide(&dialog, soon), Action::Wait(ref w) if w.contains("sale")),
                    "pressed again at once: {:?}",
                    b.decide(&dialog, soon)
                );
            }
        }
        assert_eq!(
            intents,
            [Intent::Sell, Intent::Sell, Intent::Sell, Intent::Refuse]
        );
        assert_eq!(b.take_done(), None);
        assert!(!b.take_notes().is_empty());
    }

    /// Three customers wanting a Gambeson, their dialogs with Sell and Refuse only: told apart
    /// by the card over the counter alone.
    fn gambeson_queue() -> [Reading; 3] {
        [
            fixture("sell_gambeson_big_hud_960x540"),
            gambeson_for_the_next_customer(false),
            gambeson_for_the_next_customer(true),
        ]
        .map(|img| {
            let mut r = Library::get().read(&Canvas::with_hud(img, vision::HUD_SIZES[1]));
            r.buttons
                .retain(|(k, _)| matches!(k, Button::Sell | Button::Refuse));
            r
        })
    }

    /// `r` out of stock: no Sell.
    fn unsold(r: &Reading) -> Reading {
        let mut r = r.clone();
        r.buttons.retain(|&(k, _)| k != Button::Sell);
        r
    }

    /// One look of the bot loop at `r`. `settled`: the screen holds still, so it also decides
    /// on it, and what it presses the game reacts to.
    fn look(b: &mut Brain, r: &Reading, now: Instant, settled: bool) -> Option<Intent> {
        b.observe(r);
        b.watch_unsold(r, now);
        match settled.then(|| b.decide(r, now))? {
            Action::Click { at, intent, .. } => {
                b.clicked(at, now);
                b.reacted(at);
                Some(intent)
            }
            Action::Wait(_) => None,
        }
    }

    fn all_done(b: &mut Brain) -> Vec<Intent> {
        std::iter::from_fn(|| b.take_done()).collect()
    }

    #[test]
    fn the_customer_after_the_last_sell_allowed_is_not_turned_away() {
        // Live: "Pressed Sell 3 times and the customer is still there; turning them away", and
        // that third Sell counted as a sale the same second. With the next customer's dialog
        // straight in its place (about one sale in six), they were refused in their stead.
        let [first, next, _] = gambeson_queue();
        let t0 = Instant::now();
        let at = |ms: u64| t0 + Duration::from_millis(ms);
        // Sell pressed until the last one allowed: when that was.
        let last_sell = |b: &mut Brain| {
            let sells: Vec<u64> = (0..=6_000)
                .step_by(50)
                .filter(|&ms| {
                    let on = look(b, &first, at(ms), true);
                    assert!(matches!(on, None | Some(Intent::Sell)), "{ms}: {on:?}");
                    on.is_some() && ms >= 5_000
                })
                .collect();
            assert_eq!(all_done(b), []);
            sells[0]
        };
        // It sold: the next customer is sold to as well, never refused.
        let mut b = real_brain(Settings::default());
        let sold = last_sell(&mut b);
        let on = (sold + 400..sold + 2_000)
            .step_by(50)
            .find_map(|ms| Some((ms - sold, look(&mut b, &next, at(ms), true)?)));
        assert_eq!(on, Some((450, Intent::Sell)));
        assert_eq!(all_done(&mut b), [Intent::Sell]);
        // It did nothing: the same customer is turned away, and that is no sale.
        let mut b = real_brain(Settings::default());
        let sold = last_sell(&mut b);
        let on = (sold + 50..sold + 6_000)
            .step_by(50)
            .find_map(|ms| Some((ms - sold, look(&mut b, &first, at(ms), true)?)));
        assert!(
            matches!(on, Some((1_200..=1_300, Intent::Refuse))),
            "{on:?}"
        );
        look(&mut b, &read("craft_running_1280x673.png"), at(9_000), true);
        assert_eq!(all_done(&mut b), [Intent::Refuse]);
    }

    #[test]
    fn the_customer_after_one_turned_away_starts_afresh() {
        let [first, next, moving] = gambeson_queue();
        let popup = read("missing_requirements_960x540.png");
        let t0 = Instant::now();
        let at = |ms: u64| t0 + Duration::from_millis(ms);
        // The game won't sell to the first one: refused, and the game reacts.
        let refused = || {
            let mut b = real_brain(Settings::default());
            assert_eq!(look(&mut b, &first, at(0), true), Some(Intent::Sell));
            assert_eq!(look(&mut b, &popup, at(500), true), Some(Intent::Close));
            assert_eq!(look(&mut b, &first, at(1_000), true), Some(Intent::Refuse));
            b
        };
        // Live, 47 of 162: the next one's dialog straight in its place, no warning, no shop.
        let mut b = refused();
        for ms in [1_200, 1_250, 1_300] {
            look(&mut b, &next, at(ms), false);
        }
        assert_eq!(look(&mut b, &next, at(1_600), true), Some(Intent::Sell));
        assert_eq!(all_done(&mut b), [Intent::Refuse]);
        // Its card still moving on the first look decided on: neither refused nor sold to yet.
        let mut b = refused();
        assert_eq!(look(&mut b, &moving, at(1_600), true), None);
        assert_eq!(look(&mut b, &next, at(1_650), true), None);
        assert_eq!(all_done(&mut b), []);
        assert_eq!(look(&mut b, &next, at(1_700), true), Some(Intent::Sell));
        // The reaction was false, the same dialog still there: refused again, not sold to.
        let mut b = refused();
        look(&mut b, &first, at(1_300), false);
        assert_eq!(look(&mut b, &first, at(1_600), true), Some(Intent::Refuse));
        assert_eq!(all_done(&mut b), []);
    }

    #[test]
    fn each_customer_turned_away_counts_once() {
        // Live, 4 of 162 refusals brought the warning up, and only those were counted.
        let [first, next, _] = gambeson_queue();
        let out = unsold(&first);
        let warning = read("refuse_warning_1600x900.png");
        let shop = read("craft_running_1280x673.png");
        let t0 = Instant::now();
        let at = |ms: u64| t0 + Duration::from_millis(ms);
        let refused = || {
            let mut b = real_brain(Settings::default());
            look(&mut b, &out, at(0), true);
            assert_eq!(look(&mut b, &out, at(400), true), Some(Intent::Refuse));
            assert_eq!(all_done(&mut b), [], "not gone yet");
            b
        };
        // The shop next.
        let mut b = refused();
        look(&mut b, &shop, at(700), true);
        look(&mut b, &shop, at(750), true);
        assert_eq!(all_done(&mut b), [Intent::Refuse]);
        // The next customer, sold to on the first look that can be: nothing waited for.
        let mut b = refused();
        for ms in [600, 650, 700] {
            look(&mut b, &next, at(ms), false);
        }
        assert_eq!(look(&mut b, &next, at(1_000), true), Some(Intent::Sell));
        assert_eq!(all_done(&mut b), [Intent::Refuse]);
        // The next one out of stock too: refused as soon as ever, and counted as well.
        let mut b = refused();
        for ms in [600, 650, 700] {
            look(&mut b, &unsold(&next), at(ms), false);
        }
        let on = look(&mut b, &unsold(&next), at(1_000), true);
        assert_eq!(on, Some(Intent::Refuse));
        look(&mut b, &shop, at(1_300), true);
        assert_eq!(all_done(&mut b), [Intent::Refuse, Intent::Refuse]);
        // The warning, its Yes pressed twice (live: the first one's reaction came too soon),
        // then the shop or a dialog.
        for after in [&shop, &first] {
            let mut b = refused();
            for ms in [800, 850] {
                let on = look(&mut b, &warning, at(ms), true);
                assert_eq!(on, Some(Intent::ConfirmRefuse));
            }
            assert_eq!(all_done(&mut b), []);
            look(&mut b, after, at(1_300), true);
            look(&mut b, after, at(1_350), true);
            assert_eq!(all_done(&mut b), [Intent::Refuse]);
        }
        // A Refuse the game dropped, whether or not something passed for its reaction, is none.
        for reacts in [false, true] {
            let dropped = || {
                let mut b = real_brain(Settings::default());
                b.decide(&out, at(0));
                let (spot, intent) = click_of(b.decide(&out, at(400)));
                assert_eq!(intent, Intent::Refuse);
                b.clicked(spot, at(400));
                if reacts {
                    b.reacted(spot);
                } else {
                    b.no_reaction(spot, at(1_100));
                }
                look(&mut b, &out, at(1_150), false);
                b
            };
            // Pressed again, and gone: once.
            let mut b = dropped();
            assert_eq!(look(&mut b, &out, at(1_500), true), Some(Intent::Refuse));
            assert_eq!(all_done(&mut b), []);
            look(&mut b, &shop, at(1_800), true);
            assert_eq!(all_done(&mut b), [Intent::Refuse], "{reacts}");
            // Sold to after all.
            let mut b = dropped();
            assert_eq!(look(&mut b, &first, at(1_500), true), Some(Intent::Sell));
            look(&mut b, &shop, at(1_800), true);
            assert_eq!(all_done(&mut b), [Intent::Sell], "{reacts}");
        }
        // One held back was never pressed.
        let mut b = real_brain(Settings::default());
        b.decide(&out, at(0));
        let (spot, _) = click_of(b.decide(&out, at(400)));
        b.held_briefly(spot, at(400));
        look(&mut b, &shop, at(700), true);
        assert_eq!(all_done(&mut b), []);
    }

    #[test]
    fn a_slow_game_gets_five_seconds_to_sell_before_the_customer_is_turned_away() {
        // Sell pressed again every 1.2 s or so: three tries are over in 2.5 s, in which a game
        // busy with something else may not have answered any.
        let dialog = read("sell_hero_960x540.png");
        for reacts in [true, false] {
            let mut b = real_brain(Settings::default());
            let t0 = Instant::now();
            let (mut sells, mut refused) = (vec![], None);
            for ms in (0..30_000).step_by(50) {
                let now = t0 + Duration::from_millis(ms);
                if let Action::Click { at, intent, .. } = b.decide(&dialog, now) {
                    if intent != Intent::Sell {
                        assert_eq!(intent, Intent::Refuse);
                        refused = Some(ms);
                        break;
                    }
                    sells.push(ms);
                    b.clicked(at, now);
                    if reacts {
                        b.reacted(at);
                    } else {
                        b.no_reaction(at, now + Duration::from_millis(40));
                    }
                }
            }
            let refused = refused.expect("never turned away");
            assert!(sells.len() >= 3, "{reacts}: {sells:?}");
            assert!(refused >= 5_000, "{reacts}: {sells:?}, {refused}");
        }
    }

    #[test]
    fn a_queue_whose_dialogs_follow_each_other_is_sold_to() {
        // Each sale's dialog makes way straight for the next customer's, with no shop seen in
        // between; the gold going up tells the sales apart from Sell doing nothing.
        let mut dialog = read("sell_hero_960x540.png");
        let gold = 30_240_000;
        let mut b = real_brain(Settings::default());
        let t0 = Instant::now();
        for n in 0..5u64 {
            let now = t0 + Duration::from_secs(6 * n);
            dialog.gold = Some(gold + 1_000 * n);
            if n > 0 {
                b.observe(&dialog);
            }
            let (_, intent) = act(&mut b, &dialog, now);
            assert_eq!(intent, Intent::Sell, "customer {n}");
            if n > 0 {
                assert_eq!(b.take_done(), Some(Intent::Sell), "customer {n}");
            }
        }
        assert!(b.take_notes().is_empty(), "{:?}", b.take_notes());

        // Gold too rounded to show a sale (30.24M), but the price buttons: greyed out on the
        // customer just discounted, lit on the next one's dialog.
        let spent = read("sell_discounted_1280x673.png");
        let mut fresh = read("sell_1280x673.png");
        fresh.gold = spent.gold;
        assert!(fresh.button(Button::Surcharge).is_some());
        assert!(fresh.button(Button::Surcharge).is_some());
        let mut b = real_brain(Settings::default());
        let t0 = Instant::now();
        assert_eq!(act(&mut b, &spent, t0).1, Intent::Sell);
        let soon = t0 + Duration::from_secs(1);
        b.observe(&fresh);
        let next = b.decide(&fresh, soon);
        assert_eq!(b.take_done(), Some(Intent::Sell));
        assert!(
            !matches!(next, Action::Wait(ref w) if w.contains("sale")),
            "{next:?}"
        );
    }

    /// `img` moved `dx`, `dy` whole pixels (the edge it leaves repeated).
    fn moved(img: &Image, dx: i32, dy: i32) -> Image {
        let mut o = img.clone();
        for y in 0..img.h as i32 {
            for x in 0..img.w as i32 {
                let (sx, sy) = (
                    (x - dx).clamp(0, img.w as i32 - 1),
                    (y - dy).clamp(0, img.h as i32 - 1),
                );
                o.px[(y as u32 * img.w + x as u32) as usize] =
                    img.px[(sy as u32 * img.w + sx as u32) as usize];
            }
        }
        o
    }

    /// `img` half a pixel off: each pixel the mean of itself and the one `dx`, `dy` before it.
    fn half_off(img: &Image, dx: i32, dy: i32) -> Image {
        let before = moved(img, dx, dy);
        let mut o = img.clone();
        for (p, q) in o.px.iter_mut().zip(&before.px) {
            *p = [0, 1, 2].map(|k| ((u16::from(p[k]) + u16::from(q[k])) / 2) as u8);
        }
        o
    }

    /// `img` at half its size (each pixel the mean of four).
    fn halved(img: &Image) -> Image {
        let (w, h) = (img.w / 2, img.h / 2);
        let px = (0..h)
            .flat_map(|y| (0..w).map(move |x| (x, y)))
            .map(|(x, y)| {
                let p = |dx: u32, dy: u32| img.px[((2 * y + dy) * img.w + 2 * x + dx) as usize];
                [0, 1, 2].map(|k| {
                    let sum: u16 = [p(0, 0), p(1, 0), p(0, 1), p(1, 1)]
                        .iter()
                        .map(|q| u16::from(q[k]))
                        .sum();
                    (sum / 4) as u8
                })
            })
            .collect();
        Image { w, h, px }
    }

    /// `img` (960x540) in a 4:3 window: the same picture with 90 rows more above and below.
    fn four_by_three(img: &Image) -> Image {
        let mut px = vec![[40, 30, 20]; 960 * 90];
        px.extend_from_slice(&img.px);
        px.extend(std::iter::repeat_n([40, 30, 20], 960 * 90));
        Image { w: 960, h: 720, px }
    }

    /// The Gambeson card of `sell_gambeson_big_hud_960x540` as the next customer wanting one
    /// too would show it: one fewer in stock (its stock count's digit gone dark like its
    /// ring), or another price (its "290" made "292").
    fn gambeson_for_the_next_customer(price: bool) -> Image {
        let mut img = fixture("sell_gambeson_big_hud_960x540");
        let at = |x: u32, y: u32| (y * 960 + x) as usize;
        for y in 126..156 {
            for x in 0..15 {
                if price {
                    img.px[at(541 + x, y)] = img.px[at(510 + x, y)];
                }
            }
        }
        if !price {
            let ring = img.px[at(400, 100)];
            for y in 102..115 {
                for x in 406..416 {
                    img.px[at(x, y)] = ring;
                }
            }
        }
        img
    }

    #[test]
    fn tells_one_customers_dialog_from_the_next_ones() {
        // The card over the counter (the item, how many in stock, its price) is each
        // customer's own. Found on its cream face wherever the counter is, at either HUD size.
        let large = |img: Image| vision::sale_card(&Canvas::with_hud(img, vision::HUD_SIZES[1]));
        let gambeson_img = fixture("sell_gambeson_big_hud_960x540");
        let gambeson = large(gambeson_img.clone()).expect("a card");
        let cards = [
            read("sell_1280x673.png").sale_card,
            read("sell_discounted_1280x673.png").sale_card,
            read("sell_out_of_stock_1280x673.png").sale_card,
            Some(gambeson.clone()),
            big("sell_arrows_big_hud_960x540").sale_card,
        ]
        .map(|c| c.expect("a card"));
        for c in &cards {
            let cream =
                c.px.iter()
                    .filter(|p| p[0] >= 225 && p[1] >= 212 && p[2] >= 175)
                    .count();
            assert!(cream * 2 >= c.px.len(), "{}x{}: {cream} cream", c.w, c.h);
        }
        // Another item, or the same knife at another price (Discount): another card.
        for (i, a) in cards.iter().enumerate() {
            assert!(!vision::other_card(a, a), "{i}");
            for (j, b) in cards.iter().enumerate().skip(i + 1) {
                assert!(vision::other_card(a, b), "{i} {j}");
            }
        }
        // The same card read again: a few whole pixels off, in another light, or with the shop
        // behind the dialog changed (here painted over outside the card): the same customer.
        let mut painted = gambeson_img.clone();
        for y in 0..540 {
            for x in 0..960 {
                if !(380..580).contains(&x) || !(85..180).contains(&y) {
                    painted.px[(y * 960 + x) as usize] = [90, 60, 40];
                }
            }
        }
        let mut lighter = gambeson_img.clone();
        lighter
            .px
            .iter_mut()
            .for_each(|p| *p = p.map(|c| c.saturating_add(12)));
        for (what, img) in [
            ("half a pixel off", half_off(&gambeson_img, 1, 1)),
            ("moved", moved(&gambeson_img, 3, -2)),
            ("moved back", moved(&gambeson_img, -5, 4)),
            ("lighter", lighter),
            ("painted", painted),
        ] {
            let again = large(img).expect(what);
            assert!(!vision::other_card(&gambeson, &again), "{what}");
        }
        // The next customer wanting a Gambeson too: one fewer in stock, or another price.
        for price in [false, true] {
            let next = large(gambeson_for_the_next_customer(price)).expect("a card");
            assert!(vision::other_card(&gambeson, &next), "price {price}");
        }
        // The same in a 4:3 window, and in a window half the size.
        for (what, resize) in [
            ("4:3", four_by_three as fn(&Image) -> Image),
            ("half the size", halved),
        ] {
            let same = large(resize(&gambeson_img)).expect(what);
            let again = large(resize(&half_off(&gambeson_img, 1, 0))).expect(what);
            assert!(!vision::other_card(&same, &again), "{what}");
            let next = large(resize(&gambeson_for_the_next_customer(false))).expect(what);
            assert!(vision::other_card(&same, &next), "{what}");
        }
        // A gift's card is yellow (its dialog is judged as before), and no dialog has none.
        assert!(read("gift_960x540.png").sale_card.is_none());
        assert!(big("gift_offer_big_hud_960x540").sale_card.is_none());
        assert!(big("craft_slots_free_big_hud_960x540").sale_card.is_none());
    }

    #[test]
    fn a_queue_sold_at_the_asking_price_isnt_turned_away() {
        // Live (v0.4.5, gold at 36M): each sale's dialog made way straight for the next
        // customer's, at the asking price (no price button greyed out) and the gold as shown
        // the same (36.87M). Three such sales in a row passed for Sell not working, and the
        // next customer was turned away. The card over the counter tells the customers apart,
        // even ones wanting the same item: one fewer is in stock, or it is priced otherwise.
        let asking = |img: Image| {
            let mut r = Library::get().read(&Canvas::with_hud(img, vision::HUD_SIZES[1]));
            // (Its price buttons greyed out, as after a price change or at low energy.)
            r.buttons
                .retain(|(k, _)| matches!(k, Button::Sell | Button::Refuse));
            r
        };
        let queue = [
            asking(fixture("sell_gambeson_big_hud_960x540")),
            asking(gambeson_for_the_next_customer(false)),
            asking(gambeson_for_the_next_customer(true)),
        ];
        let mut b = real_brain(Settings::default());
        let t0 = Instant::now();
        for n in 0..6u64 {
            let now = t0 + Duration::from_secs(2 * n);
            let dialog = &queue[n as usize % 3];
            if n > 0 {
                // (A look at the next customer's dialog before, half a second after the last Sell:
                // a card that changed counts once it shows the same twice running.)
                let look = b.decide(dialog, now - Duration::from_millis(1500));
                assert!(matches!(look, Action::Wait(_)), "{n}: {look:?}");
            }
            let (_, intent) = act(&mut b, dialog, now);
            assert_eq!(intent, Intent::Sell, "customer {n}");
            if n > 0 {
                assert_eq!(b.take_done(), Some(Intent::Sell), "customer {n}");
            }
        }
        assert!(b.take_notes().is_empty(), "{:?}", b.take_notes());
        // The same customer's dialog after Sell (nothing changed on it) still counts as Sell
        // not working.
        let first = &queue[0];
        let mut b = real_brain(Settings::default());
        let intents: Vec<_> = (0..4u64)
            .map(|n| {
                let now = t0 + Duration::from_secs(6 * n);
                let intent = act(&mut b, first, now).1;
                b.decide(first, now + Duration::from_secs(1));
                intent
            })
            .collect();
        assert_eq!(
            intents,
            [Intent::Sell, Intent::Sell, Intent::Sell, Intent::Refuse]
        );
        // A Sell the game reacted to whose dialog then stays just as it was didn't take: it is
        // pressed again after SALE_RETRY_AFTER (1.2 s), not after the whole OUTCOME_WAIT.
        let mut b = real_brain(Settings::default());
        act(&mut b, first, t0);
        let soon = b.decide(first, t0 + Duration::from_millis(300));
        assert!(
            matches!(soon, Action::Wait(ref w) if w.contains("sale")),
            "{soon:?}"
        );
        let again = b.decide(first, t0 + Duration::from_millis(1600));
        assert!(
            matches!(
                again,
                Action::Click {
                    intent: Intent::Sell,
                    ..
                }
            ),
            "{again:?}"
        );
        // A card that changes at every look (still moving) isn't taken for the next customer.
        let mut b = real_brain(Settings::default());
        act(&mut b, first, t0);
        for k in 1..=6u64 {
            let look = b.decide(
                &queue[1 + k as usize % 2],
                t0 + Duration::from_millis(500 * k),
            );
            assert!(
                matches!(look, Action::Wait(ref w) if w.contains("sale")),
                "{k}: {look:?}"
            );
        }
        assert_eq!(b.take_done(), None);
    }

    #[test]
    fn a_sell_the_opening_dialog_ignored_is_pressed_again_once_its_card_holds_still() {
        // Live (runs of v0.5.1 dev, 7 of 989 Sells): pressed some 500 ms after the dialog opened,
        // Sell did nothing, the dialog's own motion passing for a reaction. Its card moved once
        // more, and the bot then sat 5 s in front of it.
        let as_read =
            |img: Image| Library::get().read(&Canvas::with_hud(img, vision::HUD_SIZES[1]));
        let dialog = as_read(fixture("sell_gambeson_big_hud_960x540"));
        let moving = as_read(gambeson_for_the_next_customer(true));
        // (Energy unread: neither surcharged nor discounted.)
        let [dialog, moving] = [dialog, moving].map(|r| Reading {
            energy_pct: None,
            ..r
        });
        let closed = read("craft_running_1280x673.png");
        let t0 = Instant::now();
        let at = |ms: u64| t0 + Duration::from_millis(ms);
        let mut b = real_brain(Settings::default());
        assert_eq!(act(&mut b, &dialog, t0).1, Intent::Sell);
        // Not while the card moves, nor until it has held still for SALE_RETRY_AFTER (1.2 s).
        for (ms, r) in [
            (400, &dialog),
            (600, &moving),
            (800, &dialog),
            (1650, &dialog),
            (1950, &dialog),
        ] {
            let look = b.decide(r, at(ms));
            assert!(
                matches!(look, Action::Wait(ref w) if w.contains("sale")),
                "{ms}: {look:?}"
            );
        }
        assert_eq!(act(&mut b, &dialog, at(2050)).1, Intent::Sell);
        assert_eq!(
            b.take_done(),
            None,
            "the press that did nothing was counted"
        );
        // The second press sells: one sale counted.
        b.decide(&closed, at(2300));
        assert_eq!(b.take_done(), Some(Intent::Sell));
        assert_eq!(b.take_done(), None);
    }

    #[test]
    fn a_collect_that_only_opens_a_popup_is_left_alone() {
        // E.g. a finished craft that can't be collected: tapping "Ready" brings up a popup with
        // an X, and closing it shows the same "Ready" again.
        let ready = (846, 477);
        let shop = Reading {
            size: (960, 540),
            shop: true,
            buttons: vec![
                (Button::City, (29, 507)),
                (Button::Craft, (920, 500)),
                (Button::CollectCraft, ready),
            ],
            ..Reading::default()
        };
        let popup = Reading {
            size: (960, 540),
            buttons: vec![(Button::Close, (609, 192))],
            ..Reading::default()
        };
        let mut b = brain_with(Settings::default(), ALL);
        let t0 = Instant::now();
        let s = |n: u64| t0 + Duration::from_millis(500 * n);
        assert_eq!(act(&mut b, &shop, s(0)), (ready, Intent::CollectCraft));
        assert_eq!(act(&mut b, &popup, s(1)).1, Intent::Close);
        assert_eq!(
            b.take_done(),
            None,
            "a collect that didn't happen was counted"
        );
        let again = b.decide(&shop, s(2));
        assert!(
            !matches!(again, Action::Click { at, .. } if near(at, ready, 25)),
            "tapped the same Ready again: {again:?}"
        );
        assert!(
            b.take_notes()
                .iter()
                .any(|n| n.contains("only opens a popup"))
        );
        // Still left alone a few minutes on, tried again later.
        let later = b.decide(&shop, t0 + Duration::from_secs(4 * 60));
        assert!(!matches!(later, Action::Click { at, .. } if near(at, ready, 25)));
        let much_later = b.decide(&shop, t0 + Duration::from_secs(6 * 60));
        assert!(matches!(much_later, Action::Click { at, .. } if at == ready));

        // A collect that works isn't blocked: the shop shows next, its Ready gone, and it counts.
        let mut b = brain_with(Settings::default(), ALL);
        act(&mut b, &shop, s(0));
        let mut collected = shop.clone();
        collected
            .buttons
            .retain(|(b, _)| *b != Button::CollectCraft);
        b.decide(&collected, s(2));
        b.decide(&collected, s(4));
        assert_eq!(b.take_done(), Some(Intent::CollectCraft));
    }

    #[test]
    fn a_full_inventory_doesnt_keep_the_bot_tapping_finished_crafts_over_customers() {
        // Live, v0.4.2: four finished crafts, the inventory full. Every tap on a "Ready" got
        // "Your inventory is full." (floating text, no popup) and the slot stayed Ready; the bot
        // tapped them ~3 a second for 10 min while a customer waited at the counter, and logged
        // each tap as "Collected a finished craft" (66 in 25 min in v0.4.3, none real).
        let readies = [(504, 500), (591, 500), (681, 500), (768, 500)];
        let customer = Bubble {
            center: (400, 250),
            tail: (400, 270),
            kind: BubbleKind::Item,
            yellow: false,
            scale: 1.0,
            score: 0.9,
        };
        let shop = |ready: (u32, u32)| Reading {
            size: (960, 540),
            shop: true,
            buttons: vec![
                (Button::City, (29, 507)),
                (Button::Craft, (902, 508)),
                (Button::CollectCraft, ready),
            ],
            crafts_ready: 4,
            bubbles: vec![customer],
            ..Reading::default()
        };
        let mut b = brain_with(no_build(), ALL);
        let t0 = Instant::now();
        let s = |ms: u64| t0 + Duration::from_millis(ms);
        let (mut taps, mut served, mut counted) = (0, 0, 0);
        for n in 0..40u64 {
            let now = s(n * 400);
            let a = b.decide(&shop(readies[n as usize % 4]), now);
            counted += usize::from(b.take_done() == Some(Intent::CollectCraft));
            if let Action::Click { at, intent, .. } = a {
                b.clicked(at, now);
                b.reacted(at);
                match intent {
                    Intent::CollectCraft => taps += 1,
                    Intent::Customer => {
                        served += 1;
                        // (Their dialog opens, and they are served.)
                        b.decide(&sell_dialog(Some(50)), now + Duration::from_millis(200));
                    }
                    other => panic!("{other:?}"),
                }
            }
        }
        assert!(
            served > 0,
            "never served the customer ({taps} taps on Ready)"
        );
        assert!(taps <= 3, "{taps} taps on crafts the game won't take");
        assert_eq!(
            counted, 0,
            "collects the game said no to were counted and logged"
        );
        assert!(
            b.take_notes().iter().any(|n| n.contains("inventory full")),
            "no word in the log of why"
        );
        assert!(
            b.needs_player(s(16_000))
                .iter()
                .any(|n| n.starts_with("Inventory full")),
            "nothing tells the player"
        );
        let collects = |a: &Action| {
            matches!(
                a,
                Action::Click {
                    intent: Intent::CollectCraft,
                    ..
                }
            )
        };
        // Still left alone two minutes on (no customer now)...
        let alone = Reading {
            bubbles: vec![],
            ..shop(readies[0])
        };
        let later = b.decide(&alone, t0 + Duration::from_secs(2 * 60));
        assert!(!collects(&later), "{later:?}");
        // ...tried again once the pause is over.
        let after = b.decide(&alone, t0 + Duration::from_secs(4 * 60));
        assert!(collects(&after), "{after:?}");

        // A sale makes room: a finished craft is tapped again, and the first tap the game says
        // no to pauses collecting again.
        let mut b = brain_with(no_build(), ALL);
        for n in 0..40u64 {
            let now = s(n * 400);
            if let Action::Click { at, .. } = b.decide(&alone, now) {
                b.clicked(at, now);
                b.reacted(at);
            }
        }
        let t = s(20_000);
        assert!(!collects(&b.decide(&alone, t)), "not paused");
        let sell = sell_dialog(Some(10));
        assert_eq!(act(&mut b, &sell, t).1, Intent::Sell);
        let (at, intent) = act(&mut b, &alone, t + Duration::from_secs(1));
        assert_eq!(
            (at, intent),
            (readies[0], Intent::CollectCraft),
            "after a sale"
        );
        b.decide(&alone, t + Duration::from_millis(2200));
        let a = b.decide(&alone, t + Duration::from_millis(2800));
        assert!(!collects(&a), "{a:?}");
        let a = b.decide(&alone, t + Duration::from_secs(60));
        assert!(!collects(&a), "paused again: {a:?}");

        // A click that wasn't sent (decided on, then held back) doesn't count towards a burst.
        let mut b = brain_with(no_build(), ALL);
        for n in 0..20u64 {
            let now = s(n * 400);
            let a = b.decide(&alone, now);
            assert!(collects(&a), "unsent {n}: {a:?}");
        }
    }

    #[test]
    fn a_shop_full_of_finished_crafts_is_all_collected_and_counted() {
        // Back after a while away: ten finished crafts. Each tap takes one (its "Ready" gone, the
        // others moving up, the one found moving about): all collected one after the other and
        // each counted, no pause. (In v0.4.3 any 8 taps within a minute paused collecting.)
        let readies = [(504, 500), (591, 500), (681, 500), (768, 500)];
        let shop = |n: u32| {
            let mut buttons = vec![(Button::City, (29, 507)), (Button::Craft, (902, 508))];
            if n > 0 {
                buttons.push((Button::CollectCraft, readies[n as usize % 4]));
            }
            Reading {
                size: (960, 540),
                shop: true,
                buttons,
                crafts_ready: n,
                ..Reading::default()
            }
        };
        let mut b = brain_with(no_build(), ALL);
        let mut t = Instant::now();
        let mut counted = 0;
        for n in (1..=10u32).rev() {
            assert_eq!(
                act(&mut b, &shop(n), t).1,
                Intent::CollectCraft,
                "collect {}",
                11 - n
            );
            counted += usize::from(b.take_done() == Some(Intent::CollectCraft));
            b.decide(&shop(n - 1), t + Duration::from_millis(1000));
            t += Duration::from_millis(1600);
        }
        b.decide(&shop(0), t);
        counted += usize::from(b.take_done() == Some(Intent::CollectCraft));
        assert_eq!(counted, 10, "collects counted (and logged)");
        assert!(
            !b.take_notes().iter().any(|n| n.contains("inventory")),
            "paused collecting"
        );
        assert!(b.needs_player(t).is_empty());
    }

    #[test]
    fn a_collect_sent_late_is_still_judged_by_the_view_it_was_chosen_on() {
        // A slow read or click: the tap goes out over a second after the shop view it was
        // chosen on. One fewer "Ready" after it is still a collect (it used to take the count
        // before as 1, and four to three as the game saying no).
        let shop = |n: u32| Reading {
            size: (960, 540),
            shop: true,
            buttons: vec![
                (Button::City, (29, 507)),
                (Button::Craft, (902, 508)),
                (Button::CollectCraft, (504, 500)),
            ],
            crafts_ready: n,
            ..Reading::default()
        };
        let mut b = brain_with(no_build(), ALL);
        let t = Instant::now();
        let (at, intent) = match b.decide(&shop(4), t) {
            Action::Click { at, intent, .. } => (at, intent),
            other => panic!("{other:?}"),
        };
        assert_eq!(intent, Intent::CollectCraft);
        b.clicked(at, t + Duration::from_millis(1800));
        b.reacted(at);
        b.decide(&shop(3), t + Duration::from_millis(3000));
        b.decide(&shop(3), t + Duration::from_millis(3600));
        assert_eq!(b.take_done(), Some(Intent::CollectCraft));
    }

    #[test]
    fn a_furniture_upgrade_with_no_room_isnt_tapped_forever() {
        // Live, v0.4.2: "COMPLETE" over an upgraded furniture, and every tap got "Not enough
        // space to upgrade. Please move the furniture and try again." and design mode, which the
        // bot left: again every 1.5 s.
        let complete = (780, 220);
        let shop = Reading {
            size: (960, 540),
            shop: true,
            buttons: vec![
                (Button::City, (29, 507)),
                (Button::Craft, (902, 508)),
                (Button::FurnitureComplete, complete),
            ],
            ..Reading::default()
        };
        let design = Reading {
            size: (960, 540),
            buttons: vec![(Button::DesignDone, (880, 500))],
            ..Reading::default()
        };
        let mut b = brain_with(no_build(), ALL);
        let t0 = Instant::now();
        let mut taps = 0;
        for n in 0..40u64 {
            let now = t0 + Duration::from_secs(n * 4);
            let r = if n % 2 == 0 { &shop } else { &design };
            if let Action::Click { at, .. } = b.decide(r, now) {
                b.clicked(at, now);
                b.reacted(at);
                taps += usize::from(at == complete);
            }
        }
        assert_eq!(taps, 3, "taps on a COMPLETE the game won't take");
        assert!(
            b.take_notes().iter().any(|n| n.contains("move furniture")),
            "nothing tells the player what to do"
        );
        // Tried again half an hour on (the player may have made room).
        let later = b.decide(&shop, t0 + Duration::from_secs(31 * 60));
        assert!(
            matches!(later, Action::Click { at, .. } if at == complete),
            "{later:?}"
        );
    }

    #[test]
    fn a_complete_that_shows_somewhere_new_each_tap_isnt_tapped_forever() {
        // A tap on "COMPLETE" can take the camera to it, so the one the game won't take may
        // show a little elsewhere each time: no spot reaches its own three taps, but all the
        // taps together still stop.
        let shop = |at: (u32, u32)| Reading {
            size: (960, 540),
            shop: true,
            buttons: vec![
                (Button::City, (29, 507)),
                (Button::Craft, (902, 508)),
                (Button::FurnitureComplete, at),
            ],
            ..Reading::default()
        };
        let design = Reading {
            size: (960, 540),
            buttons: vec![(Button::DesignDone, (880, 500))],
            ..Reading::default()
        };
        let mut b = brain_with(no_build(), ALL);
        let t0 = Instant::now();
        let mut taps = 0;
        for n in 0..60u64 {
            let now = t0 + Duration::from_secs(n * 4);
            // Never twice within 25 px of an earlier spot.
            let spot = (
                100 + (n as u32 / 2 % 10) * 70,
                150 + (n as u32 / 2 % 3) * 60,
            );
            let r = if n % 2 == 0 {
                shop(spot)
            } else {
                design.clone()
            };
            if let Action::Click { at, .. } = b.decide(&r, now) {
                b.clicked(at, now);
                b.reacted(at);
                taps += usize::from(at == spot && n % 2 == 0);
            }
        }
        assert!(taps <= 6, "{taps} taps on a COMPLETE the game won't take");
        assert!(
            b.take_notes().iter().any(|n| n.contains("move furniture")),
            "nothing tells the player what to do"
        );
        // Nor when it stays put three taps at a time (each spot left alone in turn keeps its
        // taps in the count of them all).
        let mut b = brain_with(no_build(), ALL);
        let mut taps = 0;
        for n in 0..60u64 {
            let now = t0 + Duration::from_secs(n * 4);
            let spot = (100 + (n as u32 / 6 % 10) * 70, 200);
            let r = if n % 2 == 0 {
                shop(spot)
            } else {
                design.clone()
            };
            if let Action::Click { at, .. } = b.decide(&r, now) {
                b.clicked(at, now);
                b.reacted(at);
                taps += usize::from(at == spot && n % 2 == 0);
            }
        }
        assert!(
            taps <= 6,
            "{taps} taps on COMPLETEs the game won't take, three per spot"
        );
    }

    #[test]
    fn a_complete_left_alone_stays_alone_when_the_camera_moves() {
        // Live (v0.4.5 dev): left alone after three taps, the same "COMPLETE" showed somewhere
        // else after the counter was brought back into view, and got three taps more (each
        // into design mode and out) after every re-centring.
        let shop = |at: (u32, u32)| Reading {
            size: (600, 338),
            shop: true,
            buttons: vec![
                (Button::City, (29, 305)),
                (Button::Craft, (542, 306)),
                (Button::FurnitureComplete, at),
            ],
            ..Reading::default()
        };
        let design = Reading {
            size: (600, 338),
            buttons: vec![
                (Button::EditShop, (566, 313)),
                (Button::DesignDone, (301, 304)),
            ],
            ..Reading::default()
        };
        let (before, after) = ((303, 119), (212, 30));
        let mut b = brain_with(no_build(), ALL);
        let t0 = Instant::now();
        let taps = |b: &mut Brain, spot: (u32, u32), from: u64| {
            let mut taps = 0;
            for n in 0..20u64 {
                let now = t0 + Duration::from_secs(from + n * 4);
                let r = if n % 2 == 0 {
                    shop(spot)
                } else {
                    design.clone()
                };
                if let Action::Click { at, .. } = b.decide(&r, now) {
                    b.clicked(at, now);
                    b.reacted(at);
                    taps += usize::from(at == spot && n % 2 == 0);
                }
            }
            taps
        };
        assert_eq!(taps(&mut b, before, 0), 3);
        assert_eq!(
            taps(&mut b, after, 100),
            0,
            "the same tag, the camera moved"
        );
    }

    #[test]
    fn a_complete_that_keeps_not_fitting_is_tried_again_less_and_less_often() {
        // Live (v0.5.0 dev): left alone, the "COMPLETE" went out of view while the camera
        // stayed on the counter; after 2 min it was tried again (three taps into design mode and
        // out), didn't fit, and so on every 2 to 5 min. Each time, the wait doubles.
        let shop = |complete: bool| Reading {
            size: (600, 338),
            shop: true,
            buttons: [(Button::City, (29, 305)), (Button::Craft, (542, 306))]
                .into_iter()
                .chain(complete.then_some((Button::FurnitureComplete, (303, 119))))
                .collect(),
            ..Reading::default()
        };
        let design = Reading {
            size: (600, 338),
            buttons: vec![
                (Button::EditShop, (566, 313)),
                (Button::DesignDone, (301, 304)),
            ],
            ..Reading::default()
        };
        let mut b = brain_with(no_build(), ALL);
        let t0 = Instant::now();
        // Three taps that don't go in, from `from` s: left alone (the last "COMPLETE" seen
        // 72 s on).
        let fail = |b: &mut Brain, from: u64| {
            for n in 0..20u64 {
                let now = t0 + Duration::from_secs(from + n * 4);
                let r = if n % 2 == 0 {
                    shop(true)
                } else {
                    design.clone()
                };
                if let Action::Click { at, .. } = b.decide(&r, now) {
                    b.clicked(at, now);
                    b.reacted(at);
                }
            }
            assert!(b.take_notes().iter().any(|n| n.contains("won't go in")));
        };
        // Out of view until `secs` s: tried again then?
        let retried = |b: &mut Brain, secs: u64| {
            b.decide(&shop(false), t0 + Duration::from_secs(secs));
            b.take_notes().iter().any(|n| n.contains("no longer shows"))
        };
        fail(&mut b, 0);
        assert!(!retried(&mut b, 72 + 110));
        assert!(retried(&mut b, 72 + 125));
        fail(&mut b, 400);
        assert!(!retried(&mut b, 472 + 230), "4 min the second time");
        assert!(retried(&mut b, 472 + 245));
        fail(&mut b, 1_000);
        assert!(!retried(&mut b, 1_072 + 470), "8 min the third");
        assert!(retried(&mut b, 1_072 + 485));
    }

    #[test]
    fn two_finished_upgrades_close_together_are_both_finished() {
        // Each "COMPLETE" counts its own taps: two pieces finishing about the same time (each
        // tapped again while the camera moves) are no reason to leave either alone. (In v0.4.3
        // any three taps on "COMPLETE" within 5 min held them all.)
        let (one, other) = ((302, 140), (450, 200));
        let shop = |at: (u32, u32)| Reading {
            size: (960, 540),
            shop: true,
            buttons: vec![
                (Button::City, (29, 507)),
                (Button::Craft, (902, 508)),
                (Button::FurnitureComplete, at),
            ],
            ..Reading::default()
        };
        let design = Reading {
            size: (960, 540),
            buttons: vec![(Button::DesignDone, (880, 500))],
            ..Reading::default()
        };
        let mut b = brain_with(no_build(), ALL);
        let t0 = Instant::now();
        for (n, at) in [one, other, one, other].into_iter().enumerate() {
            let t = t0 + Duration::from_secs(8 * n as u64);
            assert_eq!(act(&mut b, &shop(at), t).0, at, "tap {n}");
            act(&mut b, &design, t + Duration::from_secs(4));
        }
        assert!(!b.take_notes().iter().any(|n| n.contains("move furniture")));
        assert!(b.needs_player(t0 + Duration::from_secs(40)).is_empty());
    }

    #[test]
    fn no_furniture_upgrade_is_started_while_a_finished_one_has_no_room() {
        // Live, v0.4.3: a Trunk's finished upgrade had no room to go in (its "COMPLETE" left
        // alone), and every look for furniture to upgrade ended at "Trunk is ready to upgrade.
        // Finish it before starting a new one.", over the gem "Instant upgrade".
        let complete = (302, 140);
        let mut shop = build_shop(30_000_000);
        shop.buttons.push((Button::FurnitureComplete, complete));
        let design = Reading {
            size: (600, 338),
            buttons: vec![(Button::DesignDone, (301, 304))],
            ..Reading::default()
        };
        let mut b = build_brain(upgrades_only());
        trust_gold(&mut b, 30_000_000);
        let t0 = Instant::now();
        let looks = |a: &Action| matches!(a, Action::Click { why, .. } if why.contains("furniture to upgrade"));
        let (mut taps, mut looked) = (0, 0);
        for n in 0..40u64 {
            let now = t0 + Duration::from_secs(n * 4);
            let r = if n % 2 == 0 { &shop } else { &design };
            let a = b.decide(r, now);
            looked += usize::from(looks(&a));
            if let Action::Click { at, .. } = a {
                b.clicked(at, now);
                b.reacted(at);
                taps += usize::from(at == complete);
            }
        }
        assert_eq!(taps, 3, "taps on a COMPLETE the game won't take");
        assert_eq!(looked, 0, "looked for furniture to upgrade meanwhile");
        let t = t0 + Duration::from_secs(160);
        assert!(
            b.needs_player(t)
                .iter()
                .any(|n| n.contains("floor space") && n.contains("move furniture")),
            "{:?}",
            b.needs_player(t)
        );
        // The player made room and finished it: no "COMPLETE" for a while, and looks start
        // again.
        let plain = build_shop(30_000_000);
        let looked_again =
            (0..6u64).any(|n| looks(&b.decide(&plain, t + Duration::from_secs(n * 30))));
        assert!(looked_again, "never looked for furniture again");
        assert!(b.needs_player(t + Duration::from_secs(180)).is_empty());
    }

    #[test]
    fn answers_no_when_a_finished_upgrade_must_be_completed_first() {
        // Live, v0.4.3: "Furniture Upgrade - Trunk is ready to upgrade. Finish it before starting
        // a new one." (No, Yes) over a Leather Bin's upgrade dialog, its gem "Instant upgrade"
        // behind: not recognized, and tapped past.
        let r = at_big("finish_first_big_hud_960x540");
        let no = r.button(Button::FinishFirstNo).expect("its No");
        assert!(near(px_of(&r, no), (630, 632), 30), "{:?}", px_of(&r, no));
        assert_eq!(r.buttons.len(), 1, "{:?}", r.buttons);
        let (at, intent) = match real_brain(Settings::default()).decide(&r, Instant::now()) {
            Action::Click { at, intent, .. } => (at, intent),
            other => panic!("{other:?}"),
        };
        assert_eq!((at, intent), (no, Intent::Close));
        // (Far from the gem button behind it, and from the Yes.)
        assert!(!near(px_of(&r, at), (1330, 750), 250));
        assert!(!near(px_of(&r, at), (968, 632), 200));
        // Nowhere else, at either HUD size.
        for &(name, ..) in SCREENS {
            for hud in vision::HUD_SIZES {
                let r = read_hud(name, hud).clone();
                let here = name == "finish_first_big_hud_960x540" && hud > 1.0;
                assert_eq!(
                    r.button(Button::FinishFirstNo).is_some(),
                    here,
                    "{name} at {hud}"
                );
            }
        }

        // The Upgrade it answered isn't counted, nor its gold spent; and no look for furniture
        // starts while the finished one waits (it only brings this popup back).
        let t0 = Instant::now();
        let mut b = build_brain(upgrades_only());
        let t = to_upgrade_dialog(&mut b, t0);
        let up = upgrade_dialog(Furniture::Bin, 25_000, 30_000_000);
        assert_eq!(act(&mut b, &up, t).1, Intent::Upgrade);
        let popup = Reading {
            size: (600, 338),
            upgrade_busy: true,
            buttons: vec![(Button::FinishFirstNo, (236, 237))],
            ..Reading::default()
        };
        assert_eq!(
            act(&mut b, &popup, t + Duration::from_secs(1)),
            ((236, 237), Intent::Close)
        );
        assert_eq!(b.take_done(), None);
        assert_eq!(b.take_spent(), None);
        assert!(
            b.take_notes().iter().any(|n| n.contains("completed")),
            "nothing in the log"
        );
    }

    #[test]
    fn counts_every_finished_craft() {
        // Each tap on a finished craft is judged by how many "Ready" labels the shop shows after
        // it, whichever one vision would tap.
        for (name, hud, n) in [
            ("crafts_ready_960x540", 1.0, 4),
            ("craft_ready_1280x673", 1.0, 1),
            ("craft_ready_pulse_1280x673", 1.0, 1),
            ("craft_running_1280x673", 1.0, 0),
            ("crafts_ready_big_hud_960x540", 1.6, 4),
            ("shop_big_hud_960x540", 1.6, 0),
            ("upgrade_complete_shop_big_hud_960x540", 1.6, 1),
        ] {
            let r = read_hud(name, hud).clone();
            assert!(r.shop, "{name}");
            assert_eq!(r.crafts_ready, n, "{name}");
        }
    }

    #[test]
    fn a_tap_on_another_kind_of_recipe_counts_as_a_reaction() {
        // Live, v0.4.2: 26 taps on the crafting menu's tabs and kinds in 20 min were "No
        // reaction" (each waited out for 2.5 s, some tapped again). Picking another kind (heavy
        // armor, then shoes) redraws the cards, not much of the whole picture, nor much around
        // the small icon tapped.
        use coinkeeper::game::screen::Frame;
        let thumb = |name: &str| {
            let img = fixture(name);
            Thumb::new(&Frame {
                width: img.w,
                height: img.h,
                rgba: img
                    .px
                    .iter()
                    .flat_map(|p| [p[0], p[1], p[2], 255])
                    .collect(),
            })
        };
        let (heavy, shoes) = (
            thumb("craft_heavy_armor_big_hud_960x540"),
            thumb("craft_locked_big_hud_960x540"),
        );
        let r = at_big("craft_heavy_armor_big_hud_960x540");
        let kind = r.craft_kinds[9];
        let at = (
            kind.0 as f32 / r.size.0 as f32,
            kind.1 as f32 / r.size.1 as f32,
        );
        assert!(!shoes.reacted(&heavy, at), "(the check it used to miss)");
        assert!(shoes.cards_changed(&heavy, at));
        assert!(!heavy.cards_changed(&heavy, at));
        // A tap on a category tab is seen either way.
        let swords = thumb("craft_swords_big_hud_960x540");
        let tab = vision::craft_tab_at(r.size, 2);
        let at = (
            tab.0 as f32 / r.size.0 as f32,
            tab.1 as f32 / r.size.1 as f32,
        );
        assert!(heavy.reacted(&swords, at) && heavy.cards_changed(&swords, at));
    }

    #[test]
    fn a_kind_with_no_cards_to_show_counts_as_selected() {
        // Live, runs of v0.5.1 dev: from one enchantment with nothing in it ("Empty!") to the
        // next, only the box around the selected kind moves; the tap was waited out as "No
        // reaction" (the box is barely darker than the bar: 29 of 255). Here: the heavy armor's
        // capture with that box, down to the icon, moved to the sixth kind.
        use coinkeeper::bot::kind_selected;
        use coinkeeper::game::screen::Frame;
        let frame = |img: &Image| Frame {
            width: img.w,
            height: img.h,
            rgba: img
                .px
                .iter()
                .flat_map(|p| [p[0], p[1], p[2], 255])
                .collect(),
        };
        let name = "craft_heavy_armor_big_hud_960x540";
        let r = at_big(name);
        let img = fixture(name);
        let (from, to) = (r.craft_kinds[0], r.craft_kinds[5]);
        let scale = img.w as f32 / r.size.0 as f32;
        let x = |k: (u32, u32)| ((k.0 - 15) as f32 * scale).round() as u32;
        let mut moved = img.clone();
        for py in 468..486 {
            for dx in 0..(30.0 * scale) as u32 {
                let (a, b) = (
                    (py * img.w + x(from) + dx) as usize,
                    (py * img.w + x(to) + dx) as usize,
                );
                moved.px.swap(a, b);
            }
        }
        let (was, now) = (frame(&img), frame(&moved));
        assert_eq!(r.craft_kind, Some(0));
        for (i, &k) in r.craft_kinds.iter().enumerate() {
            assert_eq!(kind_selected(&was, r.size, k), i == 0, "before, {i}");
            assert_eq!(kind_selected(&now, r.size, k), i == 5, "after, {i}");
        }
        let at = (to.0 as f32 / r.size.0 as f32, to.1 as f32 / r.size.1 as f32);
        assert!(
            !Thumb::new(&now).cards_changed(&Thumb::new(&was), at),
            "(the check that misses it)"
        );
    }

    #[test]
    fn a_dialogs_next_line_counts_as_its_tap_taken() {
        // Live: the tap on the "more" marker showed the next line, but around the small marker
        // little changed, so it counted as no reaction (and was tapped again 6 s later).
        let thumb = |name: &str| {
            let img = fixture(name);
            Thumb::new(&Frame {
                width: img.w,
                height: img.h,
                rgba: img
                    .px
                    .iter()
                    .flat_map(|p| [p[0], p[1], p[2], 255])
                    .collect(),
            })
        };
        let r = at_big("dialog_line_one_big_hud_960x540");
        let more = r.more.expect("the more marker");
        let at = (
            more.0 as f32 / r.size.0 as f32,
            more.1 as f32 / r.size.1 as f32,
        );
        let (one, two) = (
            thumb("dialog_line_one_big_hud_960x540"),
            thumb("dialog_line_two_big_hud_960x540"),
        );
        assert!(!two.reacted(&one, at), "(the check it used to miss)");
        assert!(two.line_changed(&one, at));
        assert!(!one.line_changed(&one, at));
    }

    #[test]
    fn a_dialogs_line_typing_out_counts_as_its_tap_taken() {
        // Live: a tap finished the line the game was typing out, or moved on to a short one, and
        // too little of the box changed for it: 2.2 s to the next tap, for each line.
        let full = fixture("dialog_line_one_big_hud_960x540");
        let r = at_big("dialog_line_one_big_hud_960x540");
        let more = r.more.expect("the more marker");
        let at = (
            more.0 as f32 / r.size.0 as f32,
            more.1 as f32 / r.size.1 as f32,
        );
        let thumb = |img: &Image| {
            Thumb::new(&Frame {
                width: img.w,
                height: img.h,
                rgba: img
                    .px
                    .iter()
                    .flat_map(|p| [p[0], p[1], p[2], 255])
                    .collect(),
            })
        };
        // The line's dark letters, but for those left of `upto` (a share of the width), not
        // typed yet.
        let typed = |upto: f32| {
            let mut img = full.clone();
            let from = (img.w as f32 * upto) as u32;
            for y in img.h * 3 / 4..img.h * 92 / 100 {
                for x in from.max(img.w / 10)..img.w * 9 / 10 {
                    let p = &mut img.px[(y * img.w + x) as usize];
                    if p.iter().all(|&v| v < 200) {
                        *p = [239, 230, 211];
                    }
                }
            }
            img
        };
        let (none, half) = (thumb(&typed(0.0)), thumb(&typed(0.4)));
        let all = thumb(&full);
        for (was, now) in [(&none, &half), (&half, &all), (&all, &half)] {
            assert!(
                now.change_below(was, 0.75) < 0.04,
                "(the check that missed)"
            );
            assert!(now.line_changed(was, at));
        }
        // The "more" marker blinking, or a scene without the box, is no line.
        let mut blink = full.clone();
        let (cx, cy) = (full.w * 9 / 10, full.h * 9 / 10);
        for y in cy - 12..cy + 12 {
            for x in cx - 15..cx + 15 {
                blink.px[(y * full.w + x) as usize] = [176, 165, 150];
            }
        }
        assert!(!thumb(&blink).line_changed(&all, at));
        let scene = |c: [u8; 3]| {
            let mut img = full.clone();
            img.px.fill([90, 90, 90]);
            for x in 0..60 {
                for y in 0..40 {
                    img.px[((img.h - 100 + y) * img.w + 200 + x) as usize] = c;
                }
            }
            thumb(&img)
        };
        assert!(!scene([40; 3]).line_changed(&scene([239, 230, 211]), at));
    }

    #[test]
    fn a_kind_known_to_work_is_given_up_on_sooner() {
        use coinkeeper::bot::quick_timeout;
        let ms = Duration::from_millis;
        let took = |t: u64| std::collections::VecDeque::from(vec![ms(t); 16]);
        // Live: menu taps answered in 20 to 70 ms.
        assert_eq!(quick_timeout(true, &took(20)), ms(200));
        assert_eq!(quick_timeout(true, &took(60)), ms(220));
        assert_eq!(quick_timeout(false, &took(60)), ms(400));
        // A game slowed down gets longer all the same.
        for known in [false, true] {
            assert_eq!(quick_timeout(known, &took(250)), ms(600));
            assert_eq!(quick_timeout(known, &took(500)), ms(700));
        }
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
    fn a_gift_that_cant_be_taken_is_turned_away() {
        // Live (v0.5.0 dev): with the inventory full, Accept does nothing ("Your inventory is
        // full." over the dialog). After three presses with no reaction, Refuse.
        let r = read("gift_960x540.png");
        let mut b = real_brain(Settings::default());
        let t0 = Instant::now();
        for n in 0..3u64 {
            let now = t0 + Duration::from_secs(n * 6);
            match b.decide(&r, now) {
                Action::Click { at, intent, .. } => {
                    assert_eq!((Some(at), intent), (r.button(Button::Accept), Intent::Gift));
                    b.clicked(at, now);
                    b.no_reaction(at, now + Duration::from_secs(2));
                }
                other => panic!("{other:?}"),
            }
        }
        let (at, intent) = click_of(b.decide(&r, t0 + Duration::from_secs(20)));
        assert_eq!(
            (Some(at), intent),
            (r.button(Button::Refuse), Intent::Refuse)
        );
        assert!(
            b.take_notes()
                .iter()
                .any(|n| n.contains("nothing happened"))
        );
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
    fn taps_the_middle_of_a_letterboxed_scene() {
        // "Click to open the gift!": black bars, the gift between them, no text box. Tapping
        // the bar above does nothing; the gift opens from the middle.
        let mut img = Image {
            w: 960,
            h: 540,
            px: vec![[120, 60, 40]; 960 * 540],
        };
        for y in (0..51).chain(472..540) {
            for x in 0..960 {
                img.px[(y * 960 + x) as usize] = [0, 0, 0];
            }
        }
        assert_eq!(story(&img), Some((480, 270)));
        // A screen fading to black is no scene.
        let black = Image {
            w: 960,
            h: 540,
            px: vec![[0, 0, 0]; 960 * 540],
        };
        assert_eq!(story(&black), None);
    }

    #[test]
    fn energy_takes_only_a_whole_number() {
        assert_eq!(parse_energy("118/290"), Some(40));
        assert_eq!(parse_energy("93/290"), Some(32));
        assert_eq!(parse_energy("290/290"), Some(100));
        assert_eq!(parse_energy("118"), None);
        // A digit that didn't read is never dropped: the first two were 31% and 1% (discounts at
        // full energy), and "/" and "," may be what is left of a digit too.
        for lost in [
            "?93/293", "??3/293", "2?3/293", "1?8/290", "118/29?", "/93/293", ",93/293", "2,3/293",
            "2/4/293", "/293", "293/", "",
        ] {
            assert_eq!(parse_energy(lost), None, "{lost:?}");
        }
        // A stray digit read into the number is a misread, not full energy.
        assert_eq!(parse_energy("1422/290"), None);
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
        // The market with nothing to collect and offers off (the market setting): closed.
        let mut b = real_brain(Settings {
            use_market: false,
            ..Settings::default()
        });
        assert_eq!(
            intent(b.decide(&read("market_1280x673.png"), t0)),
            Intent::Close
        );
    }

    #[test]
    fn the_next_customers_dialog_without_sell_is_no_sale_still_going_through() {
        // Live: after a sale the next customer's dialog took its place, Sell gone but Refuse
        // still there (a dialog closing after a sale loses both together), its item card not
        // telling them apart. The bot took it for the sale still going through and waited
        // 1.2 s (5 s when the card moved) before turning them away.
        let mut b = brain_with(settings(80), ALL);
        let t0 = Instant::now();
        let (_, intent) = act(&mut b, &sell_dialog(Some(50)), t0);
        assert_eq!(intent, Intent::Sell);
        let mut next = sell_dialog(Some(50));
        next.buttons = vec![(Button::Refuse, (300, 450))];
        for ms in [100, 300] {
            b.observe(&next);
            assert!(matches!(
                b.decide(&next, t0 + Duration::from_millis(ms)),
                Action::Wait(_)
            ));
        }
        let done: Vec<_> = std::iter::from_fn(|| b.take_done()).collect();
        assert!(done.contains(&Intent::Sell), "the sale counted: {done:?}");
        // Turned away 300 ms after their dialog first showed without Sell.
        let (at, why) = clicked(b.decide(&next, t0 + Duration::from_millis(400)));
        assert_eq!(at, (300, 450), "{why}");
    }

    #[test]
    fn a_dialog_without_sell_counts_from_its_first_look() {
        // Live: the 300 ms a dialog must show without Sell were counted only once it could be
        // pressed (380 ms after it opened), one wait after the other.
        let t0 = Instant::now();
        let at = |ms| t0 + Duration::from_millis(ms);
        let mut with_sell = sell_dialog(Some(50));
        with_sell.buttons = vec![(Button::Sell, (480, 450)), (Button::Refuse, (300, 450))];
        let mut without = with_sell.clone();
        without.buttons.remove(0);
        // The looks while it opens, then the first one decided on.
        let decide = |looks: &[(u64, &Reading)]| {
            let mut b = brain_with(settings(80), ALL);
            for &(ms, r) in looks {
                b.observe(r);
                b.watch_unsold(r, at(ms));
            }
            b.decide(&without, at(looks.last().unwrap().0))
        };
        let (spot, why) = clicked(decide(&[(0, &without), (200, &without), (390, &without)]));
        assert_eq!(spot, (300, 450), "{why}");
        // Sell showing on a look, or the dialog gone, starts the count over.
        for r in [&with_sell, &Reading::default()] {
            assert!(matches!(
                decide(&[(0, &without), (200, r), (230, &without), (390, &without)]),
                Action::Wait(_)
            ));
        }
    }

    #[test]
    fn a_new_price_is_in_once_both_price_buttons_greyed_out() {
        let t0 = Instant::now();
        let at = |ms| t0 + Duration::from_millis(ms);
        let lit = sell_dialog(Some(90));
        let without = |gone: &[Button]| {
            let mut r = lit.clone();
            r.buttons.retain(|(b, _)| !gone.contains(b));
            r
        };
        let one = without(&[Button::Surcharge]);
        let both = without(&[Button::Surcharge, Button::Discount]);
        let pressed = |intent, on: &Reading| {
            let mut p = Repriced::default();
            p.look(None, on, at(0));
            p.pressed(intent, on);
            p
        };
        // The pressed one drops out of a look, comes back, then both go: only that is it, and
        // at once.
        let mut p = pressed(Intent::Surcharge, &lit);
        let mut before = &lit;
        for (ms, r, settled) in [
            (150, &lit, false),
            (180, &one, false),
            (210, &lit, false),
            (240, &both, true),
        ] {
            p.look(Some(before), r, at(ms));
            assert_eq!(p.settled(r, at(ms)), settled, "{ms} ms");
            before = r;
        }
        // Sell itself moving waits for it to hold still.
        let mut moved = both.clone();
        moved.buttons[0].1.1 += 9;
        p.look(Some(&both), &moved, at(270));
        assert!(!p.settled(&moved, at(270)));
        assert!(p.settled(&moved, at(350)));
        // Neither showing says nothing with no price pressed (the dialog may still be opening,
        // its price buttons yet to come), nor when only one was offered to begin with.
        for (intent, on) in [(Intent::Customer, &lit), (Intent::Surcharge, &one)] {
            let mut p = pressed(intent, on);
            p.look(Some(on), &both, at(240));
            assert!(!p.settled(&both, at(240)), "{intent:?}");
        }
    }

    #[test]
    fn a_sell_misread_on_a_look_is_no_sale_gone_through() {
        // Sell missing from the dialog on one look and back on the next is the same customer,
        // not yet sold to: no sale counted, no second press while it goes through.
        let mut b = brain_with(settings(80), ALL);
        let t0 = Instant::now();
        let mut dialog = sell_dialog(Some(50));
        dialog.buttons.push((Button::Refuse, (300, 450)));
        let (_, intent) = act(&mut b, &dialog, t0);
        assert_eq!(intent, Intent::Sell);
        let mut misread = dialog.clone();
        misread.buttons.retain(|&(b, _)| b != Button::Sell);
        for (ms, r) in [
            (100, &misread),
            (200, &dialog),
            (300, &misread),
            (400, &dialog),
        ] {
            b.observe(r);
            match b.decide(r, t0 + Duration::from_millis(ms)) {
                Action::Wait(_) => {}
                Action::Click { at, why, .. } => panic!("{ms} ms: {at:?} {why}"),
            }
        }
        let done: Vec<_> = std::iter::from_fn(|| b.take_done()).collect();
        assert!(!done.contains(&Intent::Sell), "{done:?}");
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
        // A finished craft's marker bobbing (or coming and going as it bobs) doesn't count.
        let mut bobbing = a.clone();
        bobbing.buttons.push((Button::CollectCraft, (300, 200)));
        assert!(a.same_ui(&bobbing) && bobbing.same_ui(&a));
        // The bottom bar sliding in doesn't count either: a click on it waits for it alone.
        let shop = read("shop_958x1000.png");
        assert!(
            shop.buttons.iter().any(|(b, _)| b.on_bar()),
            "{:?}",
            shop.buttons
        );
        let mut sliding = shop.clone();
        sliding
            .buttons
            .iter_mut()
            .filter(|(b, _)| b.on_bar())
            .for_each(|(_, p)| p.1 += 12);
        assert!(shop.same_ui(&sliding));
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
        // Their tiers, from the number in each card's corner (read at 1280x673, cards a little
        // off their 16:9 places).
        let tiers: Vec<Option<u32>> = r.craft_cards.iter().map(|k| k.tier).collect();
        let want = [3, 2, 4, 3, 3, 4, 2].map(Some);
        assert_eq!(tiers, want, "{:?}", r.craft_cards);
        // The card to craft: the highest tier there is everything for (Studded Armor, 4).
        assert!(near(r.button(Button::CraftAgain).unwrap(), (258, 364), 6));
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
        // No free slot: the crafting menu stays shut (the bot may go about other errands).
        let a = b.decide(&shop(false), t0);
        assert!(
            !matches!(&a, Action::Click { at, .. } if *at == (902, 508)),
            "{a:?}"
        );
        // (Off to the city, which never opened: nothing else is started until that is clear.)
        let (at, why) = clicked(b.decide(&shop(true), t0 + Duration::from_secs(2)));
        assert_eq!(at, (902, 508), "{why}");
    }

    #[test]
    fn crafting_menu_reads_on_every_category() {
        // The shop's Craft badge: four slots free.
        let shop = big("craft_slots_free_big_hud_960x540");
        assert!(shop.shop && shop.craft_slot_free);
        assert_eq!(shop.craft_slots, Some(4));
        // Each category the menu can be on (the medicine tab, with only two cards, used to be
        // taken for something else): which is selected, its kinds, and every card's place,
        // whether there is everything for it, and its tier.
        // A card: where (x), whether there is everything for it, its tier.
        type Shown = Vec<(u32, bool, Option<u32>)>;
        let cards = |r: &Reading| -> Shown {
            r.craft_cards
                .iter()
                .map(|k| (k.at.0, k.craftable, k.tier))
                .collect()
        };
        let screens: [(&str, usize, usize, Shown); 4] = [
            (
                "craft_recent_big_hud_960x540",
                0,
                0,
                [52, 155, 258, 361, 464, 568]
                    .into_iter()
                    .zip([4, 2, 3, 4, 3, 2])
                    .map(|(x, t)| (x, false, Some(t)))
                    .collect(),
            ),
            (
                "craft_swords_big_hud_960x540",
                1,
                7,
                vec![
                    (155, false, Some(4)),
                    (361, false, Some(3)),
                    (464, true, Some(2)),
                    (568, true, Some(1)),
                ],
            ),
            (
                "craft_heavy_armor_big_hud_960x540",
                2,
                10,
                vec![
                    (155, false, Some(3)),
                    (258, true, Some(2)),
                    (361, true, Some(1)),
                ],
            ),
            (
                "craft_medicine_big_hud_960x540",
                3,
                6,
                vec![(155, false, Some(2)), (258, true, Some(1))],
            ),
        ];
        for (name, tab, kinds, want) in screens {
            let r = big(name);
            assert!(r.craft_menu && !r.shop, "{name}");
            assert_eq!(r.craft_tab, Some(tab), "{name}");
            assert_eq!(cards(&r), want, "{name}");
            assert!(
                near(r.button(Button::Close).unwrap(), (574, 61), 4),
                "{name}"
            );
            if tab > 0 {
                assert_eq!(r.craft_kinds.len(), kinds, "{name}: {:?}", r.craft_kinds);
                assert_eq!(r.craft_kind, Some(0), "{name}");
            }
            // Its category tabs are where the bot clicks them.
            assert!(near(vision::craft_tab_at(r.size, 2), (491, 317), 1));
        }
        // Nothing of the sort at the usual HUD size, nor on any other screen.
        for name in ["craft_swords_big_hud_960x540", "inventory_1600x900"] {
            let r = read(name);
            assert!(!r.craft_menu && r.craft_tab.is_none(), "{name}");
        }
    }

    #[test]
    fn crafting_menu_reads_under_the_begun_crafting_message() {
        // For two seconds after each craft begins, its message covers the menu's title: the
        // menu (and its cards) read all the same, rather than wait for the message to go.
        let r = big("craft_begun_big_hud_960x540");
        assert!(r.craft_menu && !r.shop);
        assert_eq!(r.craft_tab, Some(2));
        // The card under way, Bracers, reads like the others, though the green badge on it (one
        // is being crafted) covers the spot a card is told by: another can be started. (Live,
        // Studded Armor so went missing, and a tier 2 was crafted instead of the tier 4.)
        let cards = |r: &Reading| -> Vec<_> {
            r.craft_cards
                .iter()
                .map(|k| (k.at.0, k.craftable, k.tier))
                .collect()
        };
        let want = |bracers| {
            [
                (52, false, Some(3)),
                (155, bracers, Some(2)),
                (258, true, Some(1)),
            ]
        };
        assert_eq!(cards(&r), want(true));
        assert!(near(r.button(Button::CraftAgain).unwrap(), (155, 194), 4));
        // The same with too little leather for another: its need turns red (as the Thief's
        // Gloves' "0/2" beside it, copied over its "7"), and the badge doesn't hide that.
        let mut short = fixture("craft_begun_big_hud_960x540");
        for y in 409..425 {
            for x in 86..112 {
                let (from, to) = (y * 960 + x, y * 960 + x + 149);
                short.px[to] = short.px[from];
            }
        }
        let short = Library::get().read(&Canvas::with_hud(short, vision::HUD_SIZES[1]));
        assert_eq!(cards(&short), want(false));
    }

    /// The crafting menu at the large HUD as the game shows it: the real captures for what they
    /// are of (★ Recent; swords, heavy armor and herbs, each its category's first kind), and for
    /// every other kind a copy of the swords capture with no card in it. The game remembers
    /// each category's last kind.
    struct CraftMenu {
        tab: usize,
        kind: [usize; 5],
        /// Every card shows short of something...
        bare: bool,
        /// ...or will once this many more crafts are started (what is on hand runs out).
        stock: Option<u32>,
        taps: Vec<(u32, u32)>,
        closed: bool,
    }

    /// Kinds per category in [`CraftMenu`]: the captures' counts, and three enchantments.
    const MENU_KINDS: [usize; 5] = [0, 7, 10, 6, 3];

    impl CraftMenu {
        fn on(tab: usize) -> Self {
            Self {
                tab,
                kind: [0; 5],
                bare: false,
                stock: None,
                taps: Vec::new(),
                closed: false,
            }
        }

        fn screen(&self) -> Reading {
            let k = self.kind[self.tab];
            let real = match (self.tab, k) {
                (0, _) => Some("craft_recent_big_hud_960x540"),
                (1, 0) => Some("craft_swords_big_hud_960x540"),
                (2, 0) => Some("craft_heavy_armor_big_hud_960x540"),
                (3, 0) => Some("craft_medicine_big_hud_960x540"),
                _ => None,
            };
            let mut r = big(real.unwrap_or("craft_swords_big_hud_960x540"));
            if real.is_none() {
                r.craft_tab = Some(self.tab);
                r.craft_kinds = (0..MENU_KINDS[self.tab] as u32)
                    .map(|i| (16 + 31 * i, 315))
                    .collect();
                r.craft_kind = Some(k);
                r.craft_cards.clear();
            }
            if self.bare || real.is_none() {
                r.craft_cards.iter_mut().for_each(|c| c.craftable = false);
                r.buttons.retain(|(b, _)| *b != Button::CraftAgain);
            }
            r
        }

        /// The game's answer to a click at `at` on `r`. A click on anything else (a card short
        /// of something, which offers to buy what is missing with gems) fails the test.
        fn press(&mut self, r: &Reading, at: (u32, u32)) {
            if let Some(t) = (0..5).find(|&t| vision::craft_tab_at(r.size, t) == at) {
                self.tab = t;
            } else if let Some(k) = r.craft_kinds.iter().position(|&p| p == at) {
                self.kind[self.tab] = k;
            } else if r.craft_cards.iter().any(|c| c.craftable && c.at == at) {
                self.taps.push(at);
                if let Some(n) = self.stock.as_mut() {
                    *n = n.saturating_sub(1);
                    self.bare |= *n == 0;
                }
            } else if r.button(Button::Close) == Some(at) {
                self.closed = true;
            } else {
                panic!("clicked {at:?}, nothing to click there: {r:?}");
            }
        }
    }

    /// From `shop`, open the crafting menu (at `t0`) and play `menu` to the bot until it closes
    /// it: why it made each click in the menu.
    fn craft_trip(b: &mut Brain, shop: &Reading, menu: &mut CraftMenu, t0: Instant) -> Vec<String> {
        open_craft_menu(b, shop, t0);
        let mut whys = Vec::new();
        for i in 1..200 {
            let r = menu.screen();
            match menu_step(b, menu, &r, t0 + Duration::from_secs(i)) {
                Ok(why) => whys.push(why),
                Err(wait) => panic!("expected a click, got a wait ({wait}) after {whys:#?}"),
            }
            if menu.closed {
                return whys;
            }
        }
        panic!("never closed the menu: {whys:#?}");
    }

    /// From `shop`, press Craft at `t0` (after a second look at the shop, if the free slots
    /// it reads need it).
    fn open_craft_menu(b: &mut Brain, shop: &Reading, t0: Instant) {
        let a = match b.decide(shop, t0) {
            Action::Wait(why) => {
                assert!(why.contains("crafting slots"), "{why}");
                b.decide(shop, t0)
            }
            a => a,
        };
        let (at, _) = clicked(a);
        b.clicked(at, t0);
        b.reacted(at);
        assert_eq!(
            Some(at),
            shop.button(Button::Craft),
            "opens the crafting menu"
        );
    }

    #[test]
    fn a_craft_press_the_game_ignored_is_made_again_at_once() {
        let mut b = brain_with(no_build(), ALL);
        let craft = (565, 315);
        let shop = Reading {
            size: (600, 338),
            shop: true,
            buttons: vec![(Button::Craft, craft)],
            craft_slot_free: true,
            ..Reading::default()
        };
        let t = Instant::now();
        let missed = t + Duration::from_millis(700);
        let press = |b: &mut Brain, now: Instant| {
            let pressed = matches!(b.decide(&shop, now), Action::Click { at, .. } if at == craft);
            if pressed {
                b.clicked(craft, now);
            }
            pressed
        };
        assert!(press(&mut b, t));
        b.no_reaction(craft, missed);
        assert!(press(&mut b, missed), "at once");
        // Not over and over: the menu is waited for after a second one.
        let again = missed + Duration::from_millis(700);
        b.no_reaction(craft, again);
        assert!(!press(&mut b, again));
        assert!(!press(&mut b, again + Duration::from_secs(5)));
    }

    /// The bot's next move on the crafting menu showing `r` at `now`: a click (sent, and played
    /// on `menu`) and why, or why it waits.
    fn menu_step(
        b: &mut Brain,
        menu: &mut CraftMenu,
        r: &Reading,
        now: Instant,
    ) -> Result<String, String> {
        match b.decide(r, now) {
            Action::Click { at, why, .. } => {
                b.clicked(at, now);
                b.reacted(at);
                menu.press(r, at);
                Ok(why)
            }
            Action::Wait(why) => Err(why),
        }
    }

    fn looks(whys: &[String]) -> usize {
        whys.iter().filter(|w| w.starts_with("Looking")).count()
    }

    #[test]
    fn fills_every_free_slot_with_the_best_recipe_in_any_category() {
        // Live, overnight: four slots free for five hours, the bot only ever on Recent, where
        // every recipe lacked a quest component, while iron piled up for Arming Swords, Iron
        // Mail and Breastplates in other categories.
        let mut b = real_brain(Settings {
            use_market: false,
            ..Settings::default()
        });
        let shop = big("craft_slots_free_big_hud_960x540");
        let t0 = Instant::now();
        let mut menu = CraftMenu::on(0);
        let whys = craft_trip(&mut b, &shop, &mut menu, t0);
        // Every kind of every category looked at once (the one selected on arriving needs no
        // click)...
        assert_eq!(looks(&whys), 1 + 6 + 1 + 9 + 1 + 5 + 1 + 2, "{whys:#?}");
        // ...then the best recipe there is everything for, tier 2 (Arming Sword, found before
        // the Iron Mail of the same tier), into all four free slots, and the menu closed.
        assert_eq!(menu.taps, [(464, 194); 4], "{whys:#?}");
        assert!(whys.last().unwrap().contains("Closing"), "{whys:#?}");

        // A slot frees up later, and the game reopens the menu on the medicine tab where it
        // was left: straight to the recipe found a moment ago, no looking through it all again.
        let mut one = shop.clone();
        one.craft_slots = Some(1);
        let mut menu = CraftMenu::on(3);
        let whys = craft_trip(&mut b, &one, &mut menu, t0 + Duration::from_secs(300));
        assert_eq!(looks(&whys), 0, "{whys:#?}");
        assert_eq!(menu.tab, 1, "{whys:#?}");
        assert_eq!(menu.taps, [(464, 194)], "{whys:#?}");
        assert_eq!(whys.len(), 3, "weapons, the card, close: {whys:#?}");
    }

    #[test]
    fn a_crafting_kind_gets_one_immediate_retry_a_look_and_two_looks_a_temporary_lock() {
        let shop = Reading {
            size: (600, 338),
            shop: true,
            buttons: vec![(Button::Craft, (565, 315))],
            craft_slot_free: true,
            ..Reading::default()
        };
        let menu = Reading {
            size: shop.size,
            buttons: vec![(Button::Close, (570, 60))],
            craft_menu: true,
            craft_tab: Some(4),
            craft_kind: Some(0),
            craft_kinds: vec![(16, 315), (47, 315), (78, 315)],
            ..Reading::default()
        };
        let t = Instant::now() + Duration::from_secs(60 * 60);
        let locked = menu.craft_kinds[2];
        for unlocked in [false, true] {
            let mut b = brain_with(no_build(), ALL);
            let mut r = menu.clone();
            let before = t - Duration::from_secs(15 * 60);
            for (start, ms, retry) in [
                (before, 200, false),
                (before, 600, true),
                (t, 200, false),
                (t, 600, true),
            ] {
                if !retry {
                    b.paused();
                    open_craft_menu(&mut b, &shop, start);
                    r.craft_kind = Some(0);
                    assert_eq!(act(&mut b, &r, start).0, r.craft_kinds[1]);
                    r.craft_kind = Some(1);
                }
                let now = start + Duration::from_millis(ms);
                let (at, _) = clicked(b.decide(&r, now));
                assert_eq!(at, locked);
                b.clicked(at, now);
                assert_eq!(b.retries_kind(at), retry);
                assert!(!b.retries_kind(r.craft_kinds[0]));
                b.no_reaction(
                    at,
                    now + Duration::from_millis(if retry { 700 } else { 400 }),
                );
            }
            // Leave and come back. Once the kind actually shows, its lock goes away early.
            if unlocked {
                b.paused();
                let later = t + Duration::from_secs(60);
                open_craft_menu(&mut b, &shop, later);
                r.craft_kind = Some(2);
                b.decide(&r, later);
            }
            for minutes in [15, 61] {
                b.paused();
                let later = t + Duration::from_secs(60 * minutes);
                open_craft_menu(&mut b, &shop, later);
                r.craft_kind = Some(0);
                assert_eq!(act(&mut b, &r, later).0, r.craft_kinds[1]);
                r.craft_kind = Some(1);
                let (next, _) = clicked(b.decide(&r, later));
                assert_eq!(
                    next == locked,
                    unlocked || minutes == 61,
                    "{minutes} min, unlocked {unlocked}"
                );
            }
        }
    }

    #[test]
    fn a_missed_crafting_tab_keeps_the_previous_kind_in_view() {
        let mut b = brain_with(no_build(), ALL);
        let t = Instant::now();
        let shop = Reading {
            size: (600, 338),
            shop: true,
            craft_slot_free: true,
            buttons: vec![(Button::Craft, (565, 315))],
            ..Reading::default()
        };
        open_craft_menu(&mut b, &shop, t);
        let mut r = Reading {
            size: shop.size,
            buttons: vec![(Button::Close, (570, 60))],
            craft_menu: true,
            craft_tab: Some(4),
            craft_kinds: vec![(16, 315)],
            ..Reading::default()
        };
        // The selected kind doesn't read. Only one icon showed at first.
        assert_eq!(act(&mut b, &r, t).0, r.craft_kinds[0]);
        let (tab, _) = clicked(b.decide(&r, t));
        assert_eq!(tab, vision::craft_tab_at(r.size, 1));
        b.clicked(tab, t);
        b.no_reaction(tab, t + Duration::from_millis(400));
        // Still on enchantments, with the second kind now visible.
        r.craft_kinds.push((47, 315));
        assert_eq!(
            click_of(b.decide(&r, t + Duration::from_secs(1))).0,
            r.craft_kinds[1]
        );
    }

    #[test]
    fn a_completely_hidden_craft_title_needs_both_the_message_and_tabs() {
        // Enough of the title can survive the real message to match on its own.
        // Cover it altogether, leaving the cards, tab bar and X as captured.
        let mut img = fixture("craft_begun_big_hud_960x540");
        let read =
            |img: &Image| Library::get().read(&Canvas::with_hud(img.clone(), vision::HUD_SIZES[1]));
        for y in 60..140 {
            img.px[y * 960 + 300..y * 960 + 800].fill([60, 40, 60]);
        }
        assert!(!read(&img).craft_menu);
        for y in 84..96 {
            for x in (360..600).step_by(8) {
                img.px[y * 960 + x..y * 960 + x + 4].fill([255, 210, 20]);
            }
        }
        let r = read(&img);
        assert!(r.craft_menu && r.craft_tab == Some(2));
        assert!(r.button(Button::CraftAgain).is_some());
        img.px[525 * 960..].fill([0; 3]);
        assert!(!read(&img).craft_menu);
    }

    #[test]
    fn waits_for_the_crafting_menu_to_finish_coming_in() {
        // Live: the menu's tab bar read on its first frame, before its X, its kinds and its
        // cards; the tab tapped then was held back (the menu still moving) and its spot left
        // alone for a second. Taps wait for the X.
        let mut b = real_brain(Settings {
            use_market: false,
            ..Settings::default()
        });
        let shop = big("craft_slots_free_big_hud_960x540");
        let t0 = Instant::now();
        open_craft_menu(&mut b, &shop, t0);
        let menu = CraftMenu::on(3);
        let mut coming = menu.screen();
        coming.buttons.retain(|(b, _)| *b != Button::Close);
        coming.craft_kinds.clear();
        coming.craft_kind = None;
        coming.craft_cards.clear();
        match b.decide(&coming, t0 + Duration::from_millis(150)) {
            Action::Wait(why) => assert!(why.contains("Opening"), "{why}"),
            other => panic!("{other:?}"),
        }
        let (_, why) = clicked(b.decide(&menu.screen(), t0 + Duration::from_millis(200)));
        assert!(why.starts_with("Looking"), "{why}");
        // A menu whose X never reads is gone through all the same, a moment later.
        let mut b = real_brain(Settings {
            use_market: false,
            ..Settings::default()
        });
        open_craft_menu(&mut b, &shop, t0);
        let mut no_x = menu.screen();
        no_x.buttons.retain(|(b, _)| *b != Button::Close);
        assert!(matches!(
            b.decide(&no_x, t0 + Duration::from_secs(1)),
            Action::Wait(_)
        ));
        let (_, why) = clicked(b.decide(&no_x, t0 + Duration::from_secs(4)));
        assert!(why.starts_with("Looking"), "{why}");
    }

    #[test]
    fn a_locked_kind_stays_locked_for_the_next_look() {
        // Live: the enchantments past the ones unlocked don't react to a tap. They were tapped
        // twice on every look through the menu (some 3 s each time): the selected kind doesn't
        // read there, the bot took the one it had asked for as showing, and forgot the lock.
        let mut b = real_brain(Settings {
            use_market: false,
            ..Settings::default()
        });
        let shop = big("craft_slots_free_big_hud_960x540");
        let locked = (4, 2);
        let trip = |b: &mut Brain, menu: &mut CraftMenu, t0: Instant| -> Vec<(u32, u32)> {
            open_craft_menu(b, &shop, t0);
            let mut taps = Vec::new();
            for i in 1..200 {
                let mut r = menu.screen();
                if menu.tab == 4 {
                    r.craft_kind = None;
                }
                let now = t0 + Duration::from_secs(i);
                match b.decide(&r, now) {
                    Action::Click { at, .. } => {
                        b.clicked(at, now);
                        if menu.tab == locked.0
                            && r.craft_kinds.iter().position(|&p| p == at) == Some(locked.1)
                        {
                            taps.push(at);
                            b.no_reaction(at, now + Duration::from_millis(700));
                        } else {
                            b.reacted(at);
                            menu.press(&r, at);
                        }
                    }
                    Action::Wait(why) => panic!("expected a click, got a wait ({why})"),
                }
                if menu.closed {
                    return taps;
                }
            }
            panic!("never closed the menu");
        };
        let t0 = Instant::now();
        let mut menu = CraftMenu::on(0);
        assert_eq!(
            trip(&mut b, &mut menu, t0).len(),
            2,
            "tapped, and once more"
        );
        // A look through it all again later (the last one too old to go by): the same, in case
        // the game only ignored those taps. After that: not tapped.
        for (n, taps) in [(1, 2), (2, 0), (3, 0)] {
            let mut menu = CraftMenu::on(0);
            let at = t0 + Duration::from_secs(n * 15 * 60);
            assert_eq!(trip(&mut b, &mut menu, at).len(), taps, "look {n}");
        }
    }

    #[test]
    fn a_kind_selected_already_is_no_locked_kind() {
        // The enchantments' selected kind doesn't read: the bot taps their first kind, selected
        // already, and nothing changes. That is no lock: the others are looked at too, and it
        // is looked at again next time.
        let mut b = real_brain(Settings {
            use_market: false,
            ..Settings::default()
        });
        let shop = big("craft_slots_free_big_hud_960x540");
        let trip = |b: &mut Brain, menu: &mut CraftMenu, t0: Instant| -> Vec<usize> {
            open_craft_menu(b, &shop, t0);
            let mut kinds = Vec::new();
            for i in 1..200 {
                let mut r = menu.screen();
                if menu.tab == 4 {
                    r.craft_kind = None;
                }
                let now = t0 + Duration::from_secs(i);
                match b.decide(&r, now) {
                    Action::Click { at, .. } => {
                        b.clicked(at, now);
                        let kind = r.craft_kinds.iter().position(|&p| p == at);
                        if menu.tab == 4
                            && let Some(k) = kind
                        {
                            kinds.push(k);
                        }
                        if menu.tab == 4 && kind == Some(menu.kind[4]) {
                            b.no_reaction(at, now + Duration::from_millis(700));
                        } else {
                            b.reacted(at);
                            menu.press(&r, at);
                        }
                    }
                    Action::Wait(why) => panic!("expected a click, got a wait ({why})"),
                }
                if menu.closed {
                    return kinds;
                }
            }
            panic!("never closed the menu");
        };
        let t0 = Instant::now();
        assert_eq!(trip(&mut b, &mut CraftMenu::on(0), t0), [0, 1, 2]);
        let later = t0 + Duration::from_secs(15 * 60);
        assert_eq!(trip(&mut b, &mut CraftMenu::on(0), later), [0, 1, 2]);
    }

    #[test]
    fn an_ignored_tap_is_not_taken_for_the_kind_showing() {
        // Weapons open on their first kind, which doesn't read, and the only recipe known is in
        // the second. A tap on that kind is ignored: it isn't showing for that (its recipe was
        // dropped, and the first kind tapped instead, for nothing).
        let mut b = real_brain(no_market());
        let mut shop = big("craft_slots_free_big_hud_960x540");
        shop.craft_slots = Some(1);
        let t0 = Instant::now();
        let s = |n: u64| t0 + Duration::from_secs(n);
        // As the menu shows: the captured swords, with cards, are the second kind here.
        let screen = |menu: &CraftMenu, read: bool| {
            let mut at = CraftMenu::on(menu.tab);
            at.kind = menu.kind;
            if menu.tab == 1 {
                at.kind[1] = match menu.kind[1] {
                    0 => 1,
                    1 => 0,
                    k => k,
                };
            }
            at.bare = menu.tab != 1;
            let mut r = at.screen();
            r.craft_kind = (read || menu.tab != 1).then_some(menu.kind[menu.tab]);
            r
        };
        let mut menu = CraftMenu::on(1);
        open_craft_menu(&mut b, &shop, s(0));
        for n in 1..200 {
            let r = screen(&menu, true);
            menu_step(&mut b, &mut menu, &r, s(n)).unwrap();
            if menu.closed {
                break;
            }
        }
        assert_eq!(menu.taps.len(), 1);

        // The next trip: the first four taps on the second kind (known to work) are ignored.
        let mut menu = CraftMenu::on(1);
        open_craft_menu(&mut b, &shop, s(300));
        let second = screen(&menu, false).craft_kinds[1];
        let mut now = s(301);
        for _ in 0..4 {
            let (at, why) = clicked(b.decide(&screen(&menu, false), now));
            assert_eq!(at, second, "{why}");
            b.clicked(at, now);
            now += Duration::from_millis(700);
            b.no_reaction(at, now);
        }
        let r = screen(&menu, false);
        menu_step(&mut b, &mut menu, &r, now).unwrap();
        let r = screen(&menu, false);
        let why = menu_step(&mut b, &mut menu, &r, now).unwrap();
        assert!(why.starts_with("Crafting"), "{why}");
    }

    #[test]
    fn a_kind_ignored_three_times_in_one_trip_counts_as_one_look() {
        // On the way to a recipe a kind is tapped three times. All three ignored, that kind was
        // locked for an hour in a single trip: two trips are meant to find it so.
        let mut shop = big("craft_slots_free_big_hud_960x540");
        shop.craft_slots = Some(1);
        // A trip that opens on another kind of weapon, the only recipe being in the swords: how
        // many taps on the swords (`ignored`, or not), and how many crafts.
        let trip = |b: &mut Brain, t0: Instant, read: bool, ignored: bool| {
            open_craft_menu(b, &shop, t0);
            let mut menu = CraftMenu::on(1);
            menu.kind[1] = 3;
            let mut taps = 0;
            for n in 1..200 {
                menu.bare = menu.tab != 1;
                let mut r = menu.screen();
                if menu.tab == 1 && !read {
                    r.craft_kind = None;
                }
                let now = t0 + Duration::from_secs(n);
                let (at, _) = clicked(b.decide(&r, now));
                b.clicked(at, now);
                if menu.tab == 1 && r.craft_kinds.first() == Some(&at) {
                    taps += 1;
                    if ignored {
                        b.no_reaction(at, now + Duration::from_millis(700));
                        continue;
                    }
                }
                b.reacted(at);
                menu.press(&r, at);
                if menu.closed {
                    return (taps, menu.taps.len());
                }
            }
            panic!("never closed the menu");
        };
        let t0 = Instant::now();
        let at = |n: u64| t0 + Duration::from_secs(n * 300);
        for works in [true, false] {
            let mut b = real_brain(no_market());
            // Found while no kind read as selected: the swords aren't known to work.
            assert_eq!(trip(&mut b, at(0), false, false).1, 1);
            assert_eq!(trip(&mut b, at(1), true, true), (3, 0));
            if works {
                assert_eq!(trip(&mut b, at(2), true, false).1, 1, "locked by one trip");
            } else {
                assert_eq!(trip(&mut b, at(2), true, true), (2, 0));
                // (Nothing to craft: the next look is ten minutes later.)
                assert_eq!(trip(&mut b, at(5), true, true), (0, 0), "found so twice");
            }
        }
    }

    #[test]
    fn a_locked_first_kind_does_not_hide_the_others() {
        // The first enchantment is locked, and which one shows doesn't read: the others are
        // looked at all the same (the whole category used to be passed over).
        let mut b = real_brain(no_market());
        let shop = big("craft_slots_free_big_hud_960x540");
        let trip = |b: &mut Brain, t0: Instant, read: bool| {
            open_craft_menu(b, &shop, t0);
            let mut menu = CraftMenu::on(0);
            menu.bare = true;
            menu.kind[4] = 1;
            let mut taps = Vec::new();
            for n in 1..200 {
                let now = t0 + Duration::from_secs(n);
                let mut r = menu.screen();
                if menu.tab == 4 && !read {
                    r.craft_kind = None;
                }
                let (at, _) = clicked(b.decide(&r, now));
                b.clicked(at, now);
                let kind = r.craft_kinds.iter().position(|&p| p == at);
                if menu.tab == 4
                    && let Some(k) = kind
                {
                    taps.push(k);
                    if k == 0 || k == menu.kind[4] {
                        b.no_reaction(at, now + Duration::from_millis(700));
                        continue;
                    }
                }
                b.reacted(at);
                menu.press(&r, at);
                if menu.closed {
                    return taps;
                }
            }
            panic!("never closed the menu: {taps:?}");
        };
        let t0 = Instant::now();
        let look = |n: u64| t0 + Duration::from_secs(n * 15 * 60);
        assert_eq!(trip(&mut b, look(0), true), [0, 2, 0], "tapped twice");
        assert_eq!(trip(&mut b, look(1), true), [0, 2, 0], "and next time");
        assert_eq!(trip(&mut b, look(2), false), [1, 2], "locked");
        // Where no kind read, the one tapped first is only guessed to be showing: the one really
        // showing (tapped for nothing) isn't locked for that, but tapped again each time.
        let mut b = real_brain(no_market());
        for n in 0..3 {
            assert_eq!(trip(&mut b, look(n), false), [0, 1, 2, 1], "{n}");
        }
    }

    #[test]
    fn a_kind_that_works_is_never_locked() {
        // Live: the game ignored taps on the seventh kind (armor's and weapons', which work),
        // twice in a row, and the bot took it for locked: none of its recipes for an hour.
        let mut b = real_brain(no_market());
        let shop = big("craft_slots_free_big_hud_960x540");
        let gloves = 6;
        let first = Instant::now();
        // A look through it all, with every tap on that kind of armor ignored (or only those
        // from the kind before it): which kind showed when it was tapped.
        let trip = |b: &mut Brain, t0: Instant, ignored: &dyn Fn(usize) -> bool| {
            open_craft_menu(b, &shop, t0);
            let mut menu = CraftMenu::on(0);
            let mut from = Vec::new();
            for n in 1..200 {
                let now = t0 + Duration::from_secs(n);
                let r = menu.screen();
                let (at, _) = clicked(b.decide(&r, now));
                b.clicked(at, now);
                if menu.tab == 2 && r.craft_kinds.get(gloves) == Some(&at) {
                    // Known to work once it has shown: no longer wait on a second miss.
                    assert_eq!(b.knows_kind(at), t0 > first);
                    assert_eq!(b.retries_kind(at), t0 == first && !from.is_empty());
                    from.push(menu.kind[2]);
                    if ignored(menu.kind[2]) {
                        b.no_reaction(at, now + Duration::from_millis(700));
                        continue;
                    }
                }
                b.reacted(at);
                menu.press(&r, at);
                if menu.closed {
                    return from;
                }
            }
            panic!("never closed the menu: {from:?}");
        };
        let look = |n: u64| first + Duration::from_secs(n * 15 * 60);
        assert_eq!(trip(&mut b, look(0), &|_| false), [5]);
        // It ignored one tap: tapped once more, after the others.
        assert_eq!(trip(&mut b, look(1), &|from| from == 5), [5, 9]);
        // It ignores them all: tapped a few times on every look, never locked.
        for n in 2..5 {
            assert_eq!(
                trip(&mut b, look(n), &|_| true),
                [5, 9, 9, 9, 9],
                "look {n}"
            );
        }
        assert_eq!(trip(&mut b, look(5), &|_| false), [5]);
    }

    #[test]
    fn crafts_whichever_category_the_menu_opens_on() {
        // Left on the medicine tab, the bot took the menu for something else, closed it, and
        // reopened it every 13 s until it restarted the game.
        let mut b = real_brain(Settings {
            use_market: false,
            ..Settings::default()
        });
        let mut menu = CraftMenu::on(3);
        let mut two = big("craft_slots_free_big_hud_960x540");
        two.craft_slots = Some(2);
        let whys = craft_trip(&mut b, &two, &mut menu, Instant::now());
        // Herbs first (where it opened), the rest after; two crafts, no more than the free
        // slots.
        assert!(whys[0].contains("other"), "{whys:#?}");
        assert_eq!(looks(&whys), 5 + 1 + 6 + 1 + 9 + 1 + 2, "{whys:#?}");
        assert_eq!(menu.taps, [(464, 194); 2], "{whys:#?}");
    }

    #[test]
    fn one_craft_when_the_free_slots_dont_read() {
        let mut b = real_brain(Settings {
            use_market: false,
            ..Settings::default()
        });
        let mut shop = big("craft_slots_free_big_hud_960x540");
        shop.craft_slots = None;
        let mut menu = CraftMenu::on(1);
        let whys = craft_trip(&mut b, &shop, &mut menu, Instant::now());
        assert_eq!(menu.taps.len(), 1, "{whys:#?}");
    }

    #[test]
    fn taps_a_crafting_card_again_when_the_click_was_not_sent() {
        let mut b = real_brain(Settings {
            use_market: false,
            ..Settings::default()
        });
        let t0 = Instant::now();
        let mut one = big("craft_slots_free_big_hud_960x540");
        one.craft_slots = Some(1);
        craft_trip(&mut b, &one, &mut CraftMenu::on(1), t0);
        // The next trip knows where to go: the swords' Arming Sword.
        let t1 = t0 + Duration::from_secs(300);
        act(&mut b, &one, t1);
        let swords = CraftMenu::on(1).screen();
        let (card, why) = clicked(b.decide(&swords, t1 + Duration::from_secs(1)));
        assert_eq!(card, (464, 194), "{why}");
        // The user was busy with the mouse: the tap never happened. Tap it again rather than
        // closing the menu as if the slot were taken.
        b.click_failed();
        let (again, _) = clicked(b.decide(&swords, t1 + Duration::from_secs(2)));
        assert_eq!(again, card);
        b.clicked(again, t1 + Duration::from_secs(2));
        b.reacted(again);
        let (close, _) = clicked(b.decide(&swords, t1 + Duration::from_secs(3)));
        assert_eq!(close, swords.button(Button::Close).unwrap());
    }

    #[test]
    fn a_crafting_kind_whose_tap_was_not_sent_is_not_taken_for_the_one_showing() {
        let mut b = real_brain(Settings {
            use_market: false,
            ..Settings::default()
        });
        let t0 = Instant::now();
        let mut one = big("craft_slots_free_big_hud_960x540");
        one.craft_slots = Some(1);
        open_craft_menu(&mut b, &one, t0);
        // A menu whose showing kind can't be read off the bar.
        let mut menu = CraftMenu::on(1);
        menu.bare = true;
        let screen = |m: &CraftMenu| {
            let mut r = m.screen();
            r.craft_kind = None;
            r
        };
        let mut unsent = 0;
        for n in 1..60 {
            let now = t0 + Duration::from_secs(n);
            let r = screen(&menu);
            let Action::Click { at, why, .. } = b.decide(&r, now) else {
                continue;
            };
            if r.craft_kinds.contains(&at) {
                // The user was busy with the mouse: the same kind is tapped next, not passed over.
                b.click_failed();
                let (again, why2) = clicked(b.decide(&r, now + Duration::from_millis(100)));
                assert_eq!(again, at, "{n}: {why}, then {why2}");
                unsent += 1;
            }
            b.clicked(at, now + Duration::from_millis(100));
            b.reacted(at);
            menu.press(&r, at);
            if menu.closed {
                break;
            }
        }
        assert!(unsent >= 3, "{unsent}");
    }

    #[test]
    fn a_round_whose_first_click_was_not_sent_is_as_due_as_before() {
        // Live, 143 of 439 presses on Craft were dropped for the bottom bar still sliding in,
        // and the next came 8 s later: only a click that went in starts a round's timer.
        let t0 = Instant::now();
        let ms = |n: u64| t0 + Duration::from_millis(n);
        let off = || Settings {
            use_market: false,
            ..no_build()
        };
        let mut craft = big("craft_slots_free_big_hud_960x540");
        craft.craft_slots = Some(1);
        // (With crafts under way the mark hides how many slots are left.)
        let mut notice = big("craft_notice_big_hud_960x540");
        (notice.craft_slot_free, notice.craft_slots) = (false, None);
        let mut quiet = read("crafts_ready_960x540.png");
        quiet.buttons.retain(|(b, _)| *b != Button::CollectCraft);
        quiet.bubbles.clear();
        quiet.craft_slot_free = false;
        let mut no_goals = quiet.clone();
        no_goals.buttons.retain(|(b, _)| *b != Button::Goals);
        let sale = read("sell_1280x673.png");
        for (shop, button, settings) in [
            (&craft, Button::Craft, off()),
            (&notice, Button::Craft, off()),
            (&quiet, Button::Goals, off()),
            (&no_goals, Button::City, off()),
        ] {
            let want = shop.button(button).unwrap();
            let mut b = real_brain(settings);
            let (at, why) = clicked(b.decide(shop, t0));
            assert_eq!(at, want, "{why}");
            b.click_failed();
            // A customer's sale in between doesn't lose it either.
            act(&mut b, &sale, ms(400));
            let (at, why) = clicked(b.decide(shop, ms(800)));
            assert_eq!(at, want, "{button:?}: {why}");
            // Sent, it counts: not again at once (the sale drops the round).
            b.clicked(at, ms(800));
            b.reacted(at);
            act(&mut b, &sale, ms(1_200));
            let a = b.decide(shop, ms(1_600));
            assert!(
                !matches!(a, Action::Click { at, .. } if at == want),
                "{button:?}: {a:?}"
            );
        }
        // A look into expanding the shop.
        let shop = Reading {
            shop_level: Some(20),
            ..build_shop(30_000_000)
        };
        let mut b = build_brain(Settings {
            build_upgrades: false,
            ..Settings::default()
        });
        let expands = |a: &Action| matches!(a, Action::Click { why, .. } if why.contains("expand"));
        let a = b.decide(&shop, t0);
        assert!(expands(&a), "{a:?}");
        b.click_failed();
        act(&mut b, &sale, ms(400));
        let a = b.decide(&shop, ms(800));
        assert!(expands(&a), "{a:?}");
    }

    #[test]
    fn a_bottom_bar_button_is_pressed_only_once_it_holds_still() {
        use coinkeeper::bot::BarSlide;
        let t0 = Instant::now();
        let ms = |n: u64| t0 + Duration::from_millis(n);
        let at = |craft: Option<u32>, city: Option<u32>| Reading {
            buttons: [(Button::Craft, 880, craft), (Button::City, 60, city)]
                .into_iter()
                .filter_map(|(b, x, y)| Some((b, (x, y?))))
                .collect(),
            ..Reading::default()
        };
        let mut bar = BarSlide::default();
        let rest = |bar: &BarSlide, n| [Button::Craft, Button::City].map(|b| bar.at_rest(b, ms(n)));
        // Craft slides in, City after it (as live): each is waited for on its own.
        bar.see(&at(Some(330), None), ms(0));
        bar.see(&at(Some(312), None), ms(60));
        bar.see(&at(Some(312), Some(330)), ms(210));
        assert_eq!(rest(&bar, 259), [false, false]);
        assert_eq!(rest(&bar, 260), [true, false]);
        // City looks still for 179 ms, then moves on.
        bar.see(&at(Some(312), Some(330)), ms(389));
        assert_eq!(rest(&bar, 389), [true, false]);
        bar.see(&at(Some(312), Some(312)), ms(390));
        assert_eq!(rest(&bar, 589), [true, false]);
        assert_eq!(rest(&bar, 590), [true, true]);
        // Creeping on by 2 px a look is no rest, however long it goes on.
        for n in 1..=20 {
            bar.see(
                &at(Some(312 - 2 * n), Some(312)),
                ms(600 + 90 * u64::from(n)),
            );
            assert_eq!(rest(&bar, 600 + 90 * u64::from(n)), [n < 2, true], "{n}");
        }
        // Gone behind a menu, then back where it was: waited for afresh.
        bar.see(&at(None, None), ms(5_000));
        assert_eq!(rest(&bar, 5_000), [false, false]);
        bar.see(&at(Some(272), Some(312)), ms(9_000));
        assert_eq!(rest(&bar, 9_199), [false, false]);
        assert_eq!(rest(&bar, 9_200), [true, true]);
    }

    #[test]
    fn the_view_holds_still_once_the_camera_does_whoever_walks_about() {
        use coinkeeper::bot::{VIEW_STILL_FOR, ViewStill};
        let t0 = Instant::now();
        let ms = |n: u64| t0 + Duration::from_millis(n);
        // The shop floor's tiles with the camera at `camera`, and a customer at `walker`.
        let look = |camera: u32, walker: u32| {
            let px = (0..960 * 540).flat_map(|i| {
                let (x, y) = (i % 960, i / 960);
                let tile = ((x + camera) / 60 + y / 60) % 2 == 0;
                let customer = (walker..walker + 50).contains(&x) && (200..300).contains(&y);
                match (customer, tile) {
                    (true, _) => [200, 40, 40, 255],
                    (_, true) => [150, 120, 90, 255],
                    _ => [60, 50, 40, 255],
                }
            });
            Thumb::new(&Frame {
                width: 960,
                height: 540,
                rgba: px.collect(),
            })
        };
        let mut view = ViewStill::new(t0);
        view.see(&look(0, 100), ms(500));
        // Gliding: moved since the look before, at every look.
        for (n, camera) in [(530, 10), (560, 20), (590, 30), (1_000, 40)] {
            view.see(&look(camera, 100), ms(n));
            assert_eq!(view.held(ms(n)), Duration::ZERO, "at {n} ms");
        }
        // At rest, the customer walking on: still since the last look that moved.
        for (n, walker) in [(1_030, 110), (1_060, 140), (1_200, 300), (1_300, 340)] {
            view.see(&look(40, walker), ms(n));
            assert_eq!(view.held(ms(n)), Duration::from_millis(n - 1_000));
        }
        assert_eq!(view.held(ms(1_300)), VIEW_STILL_FOR);
        // Off again: from the start.
        view.see(&look(70, 340), ms(1_330));
        view.see(&look(70, 340), ms(1_400));
        assert_eq!(view.held(ms(1_400)), Duration::from_millis(70));
    }

    #[test]
    fn a_crafting_card_that_did_not_react_is_tapped_again_but_never_past_the_free_slots() {
        // Live: a card tap that did nothing was waited on for 5.2 s before the next.
        let t0 = Instant::now();
        let s = |n: u64| t0 + Duration::from_secs(n);
        let mut b = real_brain(no_market());
        let mut shop = big("craft_slots_free_big_hud_960x540");
        shop.craft_slots = Some(1);
        craft_trip(&mut b, &shop, &mut CraftMenu::on(1), s(0));
        shop.craft_slots = Some(2);
        open_craft_menu(&mut b, &shop, s(300));
        let swords = CraftMenu::on(1).screen();
        let (card, why) = clicked(b.decide(&swords, s(301)));
        assert!(why.starts_with("Crafting"), "{why}");
        b.clicked(card, s(301));
        let missed = s(301) + Duration::from_millis(700);
        b.no_reaction(card, missed);
        // At once, the same card.
        let (again, why) = clicked(b.decide(&swords, missed));
        assert_eq!(again, card, "{why}");
        b.clicked(again, missed);
        b.no_reaction(again, missed + Duration::from_millis(700));
        // Two slots were free, two taps sent: either may have started a craft unseen, so no
        // third (a full queue offers a slot for gems).
        let (at, why) = clicked(b.decide(&swords, s(303)));
        assert_eq!(Some(at), swords.button(Button::Close), "{why}");
    }

    #[test]
    fn a_card_held_back_does_not_keep_the_next_view_waiting() {
        // Live: the first craft used up the materials, so the second tap on its card was held
        // back; the best recipe left, in another view, had its card at the same spot, and
        // waited 0.65 s for it to cool.
        let t0 = Instant::now();
        let s = |n: u64| t0 + Duration::from_secs(n);
        let mut b = real_brain(no_market());
        let mut shop = big("craft_slots_free_big_hud_960x540");
        shop.craft_slots = Some(1);
        craft_trip(&mut b, &shop, &mut CraftMenu::on(1), s(0));
        shop.craft_slots = Some(2);
        open_craft_menu(&mut b, &shop, s(300));
        let swords = CraftMenu::on(1).screen();
        let (card, _) = clicked(b.decide(&swords, s(301)));
        b.held_briefly(card, s(301));
        // The same view, the card craftable still: its spot cools first.
        let ms = |n: u64| s(301) + Duration::from_millis(n);
        assert!(matches!(b.decide(&swords, ms(50)), Action::Wait(_)));
        // Used up: on to the armor, whose best card is moved to the spot held back.
        let mut bare = swords.clone();
        bare.craft_cards
            .iter_mut()
            .for_each(|c| c.craftable = false);
        let (tab, why) = clicked(b.decide(&bare, ms(100)));
        assert_eq!(tab, vision::craft_tab_at(bare.size, 2), "{why}");
        b.clicked(tab, ms(150));
        b.reacted(tab);
        let mut armor = CraftMenu::on(2).screen();
        armor.craft_cards.retain(|c| c.craftable);
        armor.craft_cards.truncate(1);
        armor.craft_cards[0].at = card;
        let (at, why) = clicked(b.decide(&armor, ms(300)));
        assert_eq!(at, card, "{why}");
        assert!(why.starts_with("Crafting"), "{why}");
    }

    #[test]
    fn gives_up_a_crafting_card_held_back_for_something_costly() {
        let mut b = real_brain(Settings {
            use_market: false,
            ..Settings::default()
        });
        let t0 = Instant::now();
        let mut one = big("craft_slots_free_big_hud_960x540");
        one.craft_slots = Some(1);
        craft_trip(&mut b, &one, &mut CraftMenu::on(1), t0);
        let t1 = t0 + Duration::from_secs(300);
        act(&mut b, &one, t1);
        let swords = CraftMenu::on(1).screen();
        let (card, _) = clicked(b.decide(&swords, t1 + Duration::from_secs(1)));
        assert_eq!(card, (464, 194));
        // Something priced in gems showed at the card as the click was about to go: not that
        // one, then. The next best of its tier, the Iron Mail, is in the armor.
        b.held(card, t1 + Duration::from_secs(1));
        let (at, why) = clicked(b.decide(&swords, t1 + Duration::from_secs(2)));
        assert_eq!(at, vision::craft_tab_at(swords.size, 2), "{why}");
    }

    #[test]
    fn leaves_a_locked_recipe_alone_though_nothing_on_it_is_red() {
        let r = big("craft_locked_big_hud_960x540");
        let cards: Vec<_> = r
            .craft_cards
            .iter()
            .map(|c| (c.craftable, c.tier))
            .collect();
        assert_eq!(
            cards,
            [(false, Some(2)), (true, Some(1)), (true, Some(1))],
            "{:?}",
            r.craft_cards
        );
        // The ones with a locked card before keep their reading.
        let swords = big("craft_swords_big_hud_960x540");
        assert!(
            swords
                .craft_cards
                .iter()
                .any(|c| c.craftable && c.tier == Some(2))
        );
    }

    #[test]
    fn opens_the_crafting_menu_to_clear_the_red_mark_on_craft() {
        // Live, after a morning of crafting: a red "!" on Craft instead of the count of free
        // slots (a recipe's milestone), all four slots free, and no craft started for as long
        // as it showed. Opening the menu clears it.
        let empty = big("craft_notice_big_hud_960x540");
        assert!(empty.shop && empty.craft_notice, "{:?}", empty.seen);
        for &(name, ..) in SCREENS {
            assert!(!read(name).craft_notice, "{name}");
        }
        assert!(!big("craft_slots_free_big_hud_960x540").craft_notice);
        // (Live, v0.4.5 in testing, the mark stayed however often the menu was opened: no
        // craft for 50 minutes. No slot shows left of Craft there, so none is busy: one craft
        // at least may start.)
        assert!(empty.craft_slot_free && empty.craft_slots == Some(1));
        // A craft in the first slot (one ready to collect, from a capture with the same bar)
        // and the mark hides how many are left: none is known to be free.
        let mut busy = fixture("craft_notice_big_hud_960x540");
        let under_way = fixture("shop_kings_token_counter_big_hud_960x540");
        for y in 440..530 {
            for x in 720..815 {
                let i = (y * 960 + x) as usize;
                busy.px[i] = under_way.px[i];
            }
        }
        let busy = Library::get().read(&Canvas::with_hud(busy, vision::HUD_SIZES[1]));
        assert!(
            busy.craft_notice && !busy.craft_slot_free && busy.craft_slots.is_none(),
            "{:?}",
            busy.seen
        );
        let mut b = real_brain(Settings {
            use_market: false,
            ..Settings::default()
        });
        let mut menu = CraftMenu::on(1);
        craft_trip(&mut b, &empty, &mut menu, Instant::now());
        assert_eq!(menu.taps.len(), 1, "{:?}", menu.taps);
        // With crafts under way the mark hides how many slots are left.
        let mut notice = empty.clone();
        notice.craft_slot_free = false;
        notice.craft_slots = None;

        let mut b = real_brain(Settings {
            use_market: false,
            ..Settings::default()
        });
        let t0 = Instant::now();
        let s = |n: u64| t0 + Duration::from_secs(n);
        let craft = notice.button(Button::Craft).unwrap();
        let (at, why) = clicked(b.decide(&notice, t0));
        assert_eq!(at, craft, "{why}");
        b.clicked(at, t0);
        b.reacted(at);
        // In the menu: no look round it and no craft (how many slots are free didn't show),
        // just out again.
        let menu = CraftMenu::on(1).screen();
        let (at, why) = clicked(b.decide(&menu, s(2)));
        assert_eq!(Some(at), menu.button(Button::Close), "{why}");
        b.clicked(at, s(2));
        b.reacted(at);
        // A mark that stays isn't chased.
        let a = b.decide(&notice, s(60));
        assert!(
            !matches!(&a, Action::Click { at, .. } if *at == craft),
            "{a:?}"
        );
        let (at, _) = clicked(b.decide(&notice, s(11 * 60)));
        assert_eq!(at, craft);
    }

    #[test]
    fn leaves_the_crafting_menu_when_nothing_can_be_made() {
        let mut b = real_brain(Settings {
            use_market: false,
            ..Settings::default()
        });
        let shop = big("craft_slots_free_big_hud_960x540");
        let t0 = Instant::now();
        let mut menu = CraftMenu::on(0);
        menu.bare = true;
        let whys = craft_trip(&mut b, &shop, &mut menu, t0);
        // Looked everywhere, crafted nothing, closed it, and said so.
        assert_eq!(looks(&whys), 1 + 6 + 1 + 9 + 1 + 5 + 1 + 2, "{whys:#?}");
        assert!(menu.taps.is_empty());
        assert!(
            b.take_notes().iter().any(|n| n.contains("Nothing")),
            "says it found nothing to craft"
        );
        // ...and doesn't look again for a good while (every look is some 30 clicks).
        let later = t0 + Duration::from_secs(5 * 60);
        let a = b.decide(&shop, later);
        assert!(
            !matches!(&a, Action::Click { at, .. } if Some(*at) == shop.button(Button::Craft)),
            "{a:?}"
        );
    }

    /// Every view of [`CraftMenu`] looked at from weapons on (the one selected on arriving
    /// needs no click): weapons' other kinds, then each other category and its other kinds.
    const SURVEY_LOOKS: usize = 6 + 1 + 9 + 1 + 5 + 1 + 2;

    /// The bot pressed Craft on `shop` (or waited one more look at its free slots to).
    fn presses_craft(a: &Action, shop: &Reading) -> bool {
        match a {
            Action::Click { at, .. } => Some(*at) == shop.button(Button::Craft),
            Action::Wait(why) => why.contains("crafting slots"),
        }
    }

    fn no_market() -> Settings {
        Settings {
            use_market: false,
            ..Settings::default()
        }
    }

    #[test]
    fn a_crafting_survey_is_forgiven_as_it_goes_but_not_a_menu_that_stays_open() {
        // A look through every category of the crafting menu is some 30 clicks. Forgiven only
        // once back in the shop, a survey could tip the no-progress guard (30 clicks) half-way
        // through and restart the game.
        let t0 = Instant::now();
        let s = |n: u64| t0 + Duration::from_secs(n);
        let mut b = real_brain(no_build());
        let floor = big("craft_slots_free_big_hud_960x540");
        open_craft_menu(&mut b, &floor, s(0));
        // The menu still opening (the shop still showing): the trip is under way, not a round
        // of checks over with its clicks unforgiven.
        assert!(matches!(b.decide(&floor, s(1)), Action::Wait(_)));
        assert_eq!(b.take_excused(), 0);
        let mut menu = CraftMenu::on(0);
        menu.bare = true;
        // Each click of the survey is left out of the count as it is made.
        let mut clicks = 1;
        for n in 2..200 {
            let r = menu.screen();
            let why = menu_step(&mut b, &mut menu, &r, s(n)).unwrap();
            clicks += 1;
            assert_eq!(b.routine_clicks(), clicks, "{why}");
            if menu.closed {
                break;
            }
        }
        assert!(menu.closed && clicks > 20, "{clicks}");
        // The menu stays open (its X didn't take): closing it again is no click of the trip's.
        let r = menu.screen();
        let (at, why) = clicked(b.decide(&r, s(300)));
        assert_eq!(Some(at), r.button(Button::Close), "{why}");
        b.clicked(at, s(300));
        assert_eq!(b.routine_clicks(), clicks);
        b.decide(&floor, s(302));
        assert_eq!(b.take_excused(), clicks);
    }

    #[test]
    fn a_pause_forgets_the_crafting_trip_under_way() {
        // The user may craft by hand meanwhile, taking the slots the trip counted on: tapping
        // on would meet a full queue (which offers to buy a slot with gems).
        let t0 = Instant::now();
        let s = |n: u64| t0 + Duration::from_secs(n);
        let mut b = real_brain(no_market());
        let mut one = big("craft_slots_free_big_hud_960x540");
        one.craft_slots = Some(1);
        craft_trip(&mut b, &one, &mut CraftMenu::on(1), s(0));
        // The next trip: Craft pressed, then the user takes over.
        open_craft_menu(&mut b, &one, s(300));
        b.paused();
        // Back, the menu showing where the user left it: closed, no card tapped.
        let swords = CraftMenu::on(1).screen();
        let (at, why) = clicked(b.decide(&swords, s(400)));
        assert_eq!(Some(at), swords.button(Button::Close), "{why}");
        // What the trips saw is forgotten too: the next one looks through it all again.
        let whys = craft_trip(&mut b, &one, &mut CraftMenu::on(1), s(500));
        assert_eq!(looks(&whys), SURVEY_LOOKS, "{whys:#?}");
    }

    #[test]
    fn more_than_one_free_slot_only_once_two_shop_views_agree() {
        // One view's badge read 2, the next 4: either may be a misread (taps into a full
        // queue offer to buy a slot with gems). One craft, then.
        let mut b = real_brain(no_market());
        let t0 = Instant::now();
        let mut shop = big("craft_slots_free_big_hud_960x540");
        shop.craft_slots = Some(2);
        let a = b.decide(&shop, t0);
        assert!(
            matches!(&a, Action::Wait(w) if w.contains("crafting slots")),
            "{a:?}"
        );
        shop.craft_slots = Some(4);
        let mut menu = CraftMenu::on(1);
        let whys = craft_trip(&mut b, &shop, &mut menu, t0 + Duration::from_secs(1));
        assert_eq!(menu.taps.len(), 1, "{whys:#?}");
    }

    #[test]
    fn a_craft_the_game_says_no_to_ends_the_trip() {
        // Live: a card tap brought up a popup instead of a craft, and once it closed the bot
        // went on in the menu ("That button only opens a popup saying no; leaving it alone for
        // 5 min (StartCraft)"). Now the popup is closed, then the menu, and no card tapped.
        let t0 = Instant::now();
        let s = |n: u64| t0 + Duration::from_secs(n);
        let mut b = real_brain(no_market());
        let mut one = big("craft_slots_free_big_hud_960x540");
        one.craft_slots = Some(1);
        craft_trip(&mut b, &one, &mut CraftMenu::on(1), s(0));
        let mut two = one.clone();
        two.craft_slots = Some(2);
        open_craft_menu(&mut b, &two, s(300));
        let mut menu = CraftMenu::on(1);
        let swords = menu.screen();
        let why = menu_step(&mut b, &mut menu, &swords, s(301)).unwrap();
        assert!(why.starts_with("Crafting"), "{why}");
        // The game's answer: a popup over the menu.
        let mut popup = swords.clone();
        popup.buttons = vec![(Button::Close, (609, 192))];
        let (at, why) = clicked(b.decide(&popup, s(302)));
        assert_eq!(at, (609, 192), "{why}");
        b.clicked(at, s(302));
        b.reacted(at);
        assert!(b.take_notes().iter().any(|n| n.contains("said no")));
        // The menu again: closed, no other card tapped (the second slot is left alone).
        let (at, why) = clicked(b.decide(&swords, s(303)));
        assert_eq!(Some(at), swords.button(Button::Close), "{why}");
        // ...and not opened again for a while.
        let a = b.decide(&two, s(400));
        assert!(!presses_craft(&a, &two), "{a:?}");
        // A whole new look later finds that recipe again, and leaves it alone: the next best is
        // crafted instead (live, the game said no to the same one every 2 min).
        let refused = swords
            .craft_cards
            .iter()
            .find(|c| c.craftable)
            .map(|c| c.at);
        let mut later = CraftMenu::on(1);
        let whys = craft_trip(&mut b, &one, &mut later, s(302 + 11 * 60));
        assert_eq!(later.taps.len(), 1, "{whys:#?}");
        assert_ne!(Some(later.taps[0]), refused, "{whys:#?}");
    }

    #[test]
    fn a_crafting_look_cut_short_goes_on_from_there_next_time() {
        let t0 = Instant::now();
        let s = |n: u64| t0 + Duration::from_secs(n);
        let mut b = real_brain(no_market());
        let mut one = big("craft_slots_free_big_hud_960x540");
        one.craft_slots = Some(1);
        open_craft_menu(&mut b, &one, s(0));
        let mut menu = CraftMenu::on(0);
        let mut whys = Vec::new();
        for n in 1..6 {
            let r = menu.screen();
            whys.push(menu_step(&mut b, &mut menu, &r, s(n)).unwrap());
        }
        // A view of the menu that doesn't read (mid-animation, its X still there): waited out,
        // not taken for the menu closing.
        let mut blur = menu.screen();
        blur.craft_menu = false;
        blur.craft_tab = None;
        blur.craft_kinds.clear();
        blur.craft_kind = None;
        blur.craft_cards.clear();
        assert!(menu_step(&mut b, &mut menu, &blur, s(6)).is_err());
        // Something comes up over the menu (an X of its own): the trip is over, that closed.
        let mut popup = menu.screen();
        popup.buttons.insert(0, (Button::Close, (609, 192)));
        let (at, why) = clicked(b.decide(&popup, s(7)));
        assert_eq!(at, (609, 192), "{why}");
        // The next trip goes on from where that one left off: every view looked at once.
        let more = craft_trip(&mut b, &one, &mut menu, s(60));
        assert_eq!(looks(&whys) + looks(&more), 1 + SURVEY_LOOKS, "{more:#?}");
        assert_eq!(menu.taps.len(), 1, "{more:#?}");
    }

    #[test]
    fn slots_left_free_for_want_of_anything_craftable_wait_like_nothing_to_craft() {
        // Three slots free, materials for one craft: once it is started and nothing else can be
        // made, the menu isn't opened again 8 s later for another look through it all.
        let t0 = Instant::now();
        let s = |n: u64| t0 + Duration::from_secs(n);
        let mut b = real_brain(no_market());
        let mut three = big("craft_slots_free_big_hud_960x540");
        three.craft_slots = Some(3);
        let mut menu = CraftMenu::on(1);
        menu.stock = Some(1);
        let whys = craft_trip(&mut b, &three, &mut menu, s(0));
        assert_eq!(menu.taps.len(), 1, "{whys:#?}");
        let mut two = three.clone();
        two.craft_slots = Some(2);
        for n in [60, 300, 301] {
            let a = b.decide(&two, s(n));
            assert!(!presses_craft(&a, &two), "{n}: {a:?}");
        }
    }

    #[test]
    fn a_crafting_view_held_back_is_looked_at_after_all() {
        // A click toward a kind held back for a moment (the spot changed) used to count as
        // that kind looked at: one whose recipes were never seen.
        let t0 = Instant::now();
        let s = |n: u64| t0 + Duration::from_secs(n);
        let mut b = real_brain(no_market());
        let mut one = big("craft_slots_free_big_hud_960x540");
        one.craft_slots = Some(1);
        open_craft_menu(&mut b, &one, s(0));
        let mut menu = CraftMenu::on(1);
        let r = menu.screen();
        let (at, why) = clicked(b.decide(&r, s(1)));
        assert!(why.starts_with("Looking"), "{why}");
        b.held_briefly(at, s(1));
        // Waited for, then clicked again...
        assert!(matches!(b.decide(&r, s(1)), Action::Wait(_)));
        let later = s(1) + Duration::from_millis(1500);
        let (again, _) = clicked(b.decide(&r, later));
        assert_eq!(again, at);
        b.clicked(again, later);
        b.reacted(again);
        menu.press(&r, again);
        // ...and every view looked at.
        let mut whys = Vec::new();
        for n in 3..200 {
            let r = menu.screen();
            whys.push(menu_step(&mut b, &mut menu, &r, s(n)).unwrap());
            if menu.closed {
                break;
            }
        }
        assert_eq!(1 + looks(&whys), SURVEY_LOOKS, "{whys:#?}");
        assert_eq!(menu.taps.len(), 1, "{whys:#?}");
    }

    #[test]
    fn taps_the_card_where_the_menu_reopens_without_tapping_its_kind_again() {
        // Live: the game reopens the menu on the tab and kind last crafted from, the selected
        // kind didn't read, and the bot tapped it again ("No reaction to: Going to the best
        // recipe there is everything for (weapons)") nearly every trip.
        let t0 = Instant::now();
        let s = |n: u64| t0 + Duration::from_secs(n);
        let mut b = real_brain(no_market());
        let mut one = big("craft_slots_free_big_hud_960x540");
        one.craft_slots = Some(1);
        craft_trip(&mut b, &one, &mut CraftMenu::on(1), s(0));
        open_craft_menu(&mut b, &one, s(300));
        let mut swords = CraftMenu::on(1).screen();
        swords.craft_kind = None;
        let (at, why) = clicked(b.decide(&swords, s(301)));
        // The card straight away.
        assert_eq!(at, (464, 194), "{why}");
        assert!(why.starts_with("Crafting"), "{why}");
    }

    // ---- rewards, buildings, quests, market offers -----------------------------------------

    fn click_of(a: Action) -> ((u32, u32), Intent) {
        match a {
            Action::Click { at, intent, .. } => (at, intent),
            other => panic!("expected a click, got {other:?}"),
        }
    }

    #[test]
    fn claims_free_rewards() {
        let t0 = Instant::now();
        for (name, at) in [
            ("goals_claim_960x540.png", (384, 238)),
            ("achievements_960x540.png", (379, 255)),
        ] {
            let r = read(name);
            let (got, intent) = click_of(real_brain(Settings::default()).decide(&r, t0));
            assert!(near(got, at, 6), "{name}: {got:?}");
            assert_eq!(intent, Intent::Claim, "{name}");
        }
        // "TITLE ACQUIRED!" after claiming a title: Continue (never Equip beside it).
        let r = read("title_acquired_960x540.png");
        let (got, _) = click_of(real_brain(Settings::default()).decide(&r, t0));
        assert!(near(got, (550, 403), 6), "{got:?}");
        // A worker's "LEVEL UP!" (its Continue has smaller text): Continue.
        let r = read("worker_levelup_960x540.png");
        let (got, _) = click_of(real_brain(Settings::default()).decide(&r, t0));
        assert!(near(got, (595, 397), 6), "{got:?}");
        // Goals with nothing finished: no claim.
        assert_eq!(
            read("quest_team_960x540.png").button(Button::ClaimReward),
            None
        );
    }

    #[test]
    fn checks_goals_from_the_shop() {
        let r = read("crafts_ready_960x540.png");
        let goals = r
            .button(Button::Goals)
            .expect("Goals in the shop's bottom bar");
        let mut shop = r.clone();
        shop.buttons.retain(|(b, _)| *b != Button::CollectCraft);
        shop.bubbles.clear();
        shop.craft_slot_free = false;
        let (at, _) = click_of(real_brain(Settings::default()).decide(&shop, Instant::now()));
        assert_eq!(at, goals);
    }

    #[test]
    fn collects_finished_buildings() {
        let t0 = Instant::now();
        // The city's COMPLETE bars, every one of the 8 found.
        let c = Canvas::new(fixture("city_958x1000.png"));
        assert_eq!(vision::complete_bars(c.image()).len(), 8);
        let r = read("city_958x1000.png");
        let (at, intent) = click_of(real_brain(Settings::default()).decide(&r, t0));
        assert_eq!(at, r.button(Button::Complete).unwrap());
        assert_eq!(intent, Intent::Building);
        // Nothing like them behind a dialog or in the shop.
        for name in [
            "market_1280x673.png",
            "shop_958x1000.png",
            "quest_team_960x540.png",
        ] {
            assert_eq!(read(name).button(Button::Complete), None, "{name}");
        }
        // "LEVEL UP!", then the building's own dialog, which offers to invest gold or gems:
        // closed.
        let (at, _) = click_of(
            real_brain(Settings::default()).decide(&read("building_levelup_960x540.png"), t0),
        );
        assert!(near(at, (594, 396), 6), "{at:?}");
        let invest = read("building_invest_960x540.png");
        let (at, intent) = click_of(real_brain(Settings::default()).decide(&invest, t0));
        assert!(near(at, (751, 163), 6), "{at:?}");
        assert_eq!(intent, Intent::Close);
    }

    #[test]
    fn sends_heroes_on_quests() {
        let t0 = Instant::now();
        let mut b = real_brain(Settings {
            use_market: false,
            ..Settings::default()
        });
        // The city (from city_958x1000, upgrades already collected): Quest counts free parties.
        let mut city = read("city_958x1000.png");
        city.buttons.retain(|(k, _)| *k != Button::Complete);
        let (at, why) = clicked(b.decide(&city, t0));
        assert_eq!(at, city.button(Button::Quest).unwrap(), "{why}");
        // An ordinary area ("Explore Area"; not the boss, the event tower or a locked area)...
        let areas = read("quest_areas_960x540.png");
        let (at, _) = clicked(b.decide(&areas, t0 + Duration::from_secs(2)));
        assert!(near(at, (262, 433), 6), "{at:?}");
        // ...with the party the game picked.
        let team = read("quest_team_960x540.png");
        let (at, intent) = click_of(b.decide(&team, t0 + Duration::from_secs(4)));
        assert!(near(at, (649, 398), 6), "{at:?}");
        assert_eq!(intent, Intent::QuestStart);
        // A green "+" instead of a count on Quest buys a party with gems: not a free party.
        let r = read("city_quest_ready_960x540.png");
        assert_eq!(r.button(Button::Quest), None, "{:?}", r.buttons);
    }

    #[test]
    fn collects_finished_quests() {
        let t0 = Instant::now();
        // A party is back ("Ready" by Quest, in the city).
        let r = read("city_quest_ready_960x540.png");
        assert_eq!(r.button(Button::CollectCraft), None);
        let (at, _) = click_of(real_brain(Settings::default()).decide(&r, t0));
        assert!(near(at, (840, 511), 6), "{at:?}");
        // Its battle replay is skipped...
        let (at, _) =
            click_of(real_brain(Settings::default()).decide(&read("quest_battle_960x540.png"), t0));
        assert!(near(at, (907, 519), 6), "{at:?}");
        // ...and the loot taken with the free Collect, never the paid gold "Collect All".
        let loot = read("quest_loot_960x540.png");
        let (at, intent) = click_of(real_brain(Settings::default()).decide(&loot, t0));
        assert!(near(at, (407, 404), 6), "{at:?}");
        assert_eq!(intent, Intent::QuestCollect);
    }

    // ---- Market offers and trade slots (Large HUD captures) ----

    /// A large-HUD market screenshot as read, cached.
    fn big(name: &str) -> Reading {
        at_big(name)
    }

    /// Paints `r` of `img` in the colour at its top left corner.
    pub(super) fn wipe(img: &mut Image, r: Rect) {
        let c = img.get(r.x, r.y);
        for y in r.y..r.y + r.h {
            for x in r.x..r.x + r.w {
                img.px[(y * img.w + x) as usize] = c;
            }
        }
    }

    /// The new offer's price step at 4,200 gold (4,095, 130% of its base value 3,150, is the
    /// target): the one at 3,300, its first two digits the 4 of "48 Hours" and the 2 of "12
    /// Hours" (the same font and size, on the same plain box).
    pub(super) fn offer_at_4200() -> Image {
        let mut img = fixture("offer_price_up_big_hud_960x540");
        for (from, x0, to, w) in [
            ("offer_duration_48h_big_hud_960x540", 457, 474, 10),
            ("offer_duration_big_hud_960x540", 465, 488, 11),
        ] {
            let digits = fixture(from);
            for y in 361..384 {
                for i in 0..w {
                    img.px[(y * 960 + to + i) as usize] = digits.get(x0 + i, y);
                }
            }
        }
        img
    }

    /// The listings with their finished trade taken away (collected first, see
    /// `collects_finished_market_trades`), so only the free slot and the "+" are left.
    fn listings() -> Reading {
        let mut r = big("market_listings_big_hud_960x540");
        r.buttons.retain(|(b, _)| *b != Button::CollectMarket);
        r
    }

    /// The new offer's summary (a usual-HUD capture; offer_summary_big_hud_960x540 is the real
    /// large-HUD one) as it would read for `qty` at `each` gold after tax, 12 hours, gold coin.
    /// Its own price (18,000) doesn't read: kept at 960x540, its digits are about 7 pixels tall,
    /// faint and touching (a binarized second read got no further), where a live 1600x900 frame
    /// has them as large as offer_summary_big_hud_960x540's "3,780", which reads.
    fn summary(qty: u64, each: u64) -> Reading {
        let mut r = read("offer_confirm_960x540.png");
        r.offer = Some(OfferForm {
            step: OfferStep::Summary,
            value: Some(qty),
            info: [Some(each), None],
            gold: true,
            hours: Some(12),
        });
        r
    }

    /// A reading of the offer's dialog with its number box showing `v`.
    fn with_value(mut r: Reading, v: u64) -> Reading {
        if let Some(f) = &mut r.offer {
            f.value = Some(v);
            if f.step == OfferStep::Duration {
                f.hours = Some(v);
            }
        }
        r
    }

    #[test]
    fn reads_the_market_offer_screens_with_a_large_hud() {
        // The listings: a free slot, the "+" that buys one (never Edit Shop's plot there).
        let r = big("market_listings_big_hud_960x540");
        assert!(r.market);
        assert!(r.button(Button::MarketSlot).is_some());
        assert!(r.button(Button::AddSlot).is_some());
        assert_eq!(r.button(Button::ExpandPlot), None);
        // Trade Slot Purchase: the gold button and its price; the gem one is never a button.
        let r = big("slot_purchase_big_hud_960x540");
        assert_eq!(r.slot_price, Some(250_000));
        let gold = r.button(Button::SlotGold).expect("Buy With Gold");
        assert!(
            near(px_of(&r, gold), (630, 630), 30),
            "{:?}",
            px_of(&r, gold)
        );
        assert_eq!(r.gold, Some(30_360_000));
        // The picker: every whole card's count and value (one count too small to read here).
        let r = big("offer_picker_big_hud_960x540");
        let cards: Vec<(Option<u64>, Option<u64>)> =
            r.offer_cards.iter().map(|c| (c.count, c.value)).collect();
        assert_eq!(
            cards,
            [
                (Some(22), Some(420)),
                (Some(21), Some(3150)),
                (None, Some(530)),
                (Some(5), Some(2000)),
                (Some(4), Some(5700)),
            ]
        );
        // The steps: which one, the number, the two above it, the gold coin.
        let form = |name: &str| big(name).offer.unwrap_or_else(|| panic!("{name}"));
        let q = form("offer_quantity_big_hud_960x540");
        assert_eq!(
            (q.step, q.value, q.info),
            (OfferStep::Quantity, Some(1), [Some(21), Some(99)])
        );
        assert_eq!(form("offer_quantity_max_big_hud_960x540").value, Some(6));
        let p = form("offer_price_big_hud_960x540");
        assert_eq!(
            (p.step, p.value, p.info, p.gold),
            (
                OfferStep::Price,
                Some(3150),
                [Some(3150), Some(10_650)],
                true
            )
        );
        assert_eq!(form("offer_price_up_big_hud_960x540").value, Some(3300));
        // ("12 Hours" past its clock icon; the tax "10%" is no number, its "%" doesn't read.)
        let d = form("offer_duration_big_hud_960x540");
        assert_eq!(
            (d.step, d.hours, d.info),
            (OfferStep::Duration, Some(12), [None, Some(4320)])
        );
        assert_eq!(form("offer_duration_48h_big_hud_960x540").hours, Some(48));
        // The arrows sit by the number ("⏭" only where there is a most to go to).
        let r = big("offer_price_big_hud_960x540");
        let more = r.button(Button::OfferMore).expect("▶");
        assert!(
            near(px_of(&r, more), (1019, 620), 25),
            "{:?}",
            px_of(&r, more)
        );
        let max = r.button(Button::OfferMax).expect("⏭");
        assert!(
            near(px_of(&r, max), (1100, 620), 25),
            "{:?}",
            px_of(&r, max)
        );
        let less = r.button(Button::OfferLess).expect("◀");
        assert!(
            near(px_of(&r, less), (580, 620), 25),
            "{:?}",
            px_of(&r, less)
        );
        assert_eq!(
            big("offer_duration_big_hud_960x540").button(Button::OfferMax),
            None
        );
        // Nothing else reads as an offer, a slot's price or its gold button.
        let names = SCREENS
            .iter()
            .map(|s| s.0)
            .chain(PIECES.iter().map(|p| p.0));
        for name in names {
            for hud in vision::HUD_SIZES {
                let r = read_hud(name, hud).clone();
                let usual = matches!(name, "offer_quantity_960x540" | "offer_confirm_960x540");
                let large = name.starts_with("offer_")
                    && name.ends_with("_big_hud_960x540")
                    && !matches!(
                        name,
                        "offer_big_hud_960x540"
                            | "offer_warning_big_hud_960x540"
                            | "offer_picker_big_hud_960x540"
                    );
                if !(usual && hud == 1.0 || large && hud > 1.0) {
                    assert_eq!(r.offer, None, "{name} at {hud}");
                }
                if !name.contains("slot_purchase") {
                    assert_eq!(r.slot_price, None, "{name} at {hud}");
                }
            }
        }
    }

    #[test]
    fn market_numbers_parse_like_the_game_prints_them() {
        use coinkeeper::bot::vision::parse_number;
        assert_eq!(parse_number("3,150"), Some(3150));
        // "12 Hours" after a clock icon (its letters read as "?" or as look-alike digits).
        assert_eq!(parse_number("?? 12 ?0??5"), Some(12));
        assert_eq!(parse_number(",,250,000"), Some(250_000));
        assert_eq!(parse_number("? 3,150."), Some(3150));
        // A digit lost or a group cut short reads as nothing, never as a smaller number.
        assert_eq!(parse_number("3,15"), None);
        assert_eq!(parse_number("31,5000"), None);
        assert_eq!(parse_number("????"), None);
        assert_eq!(parse_number("0"), None);
        // A character that didn't read, anywhere in the number's word, may be a digit:
        // nothing, never the digits around it ("?70" may be 170, "2?5" 215, "17?" 170). A
        // sign stuck to it ("10%", "100+") reads the same way, so it is nothing too.
        for bad in [
            "?70",
            "x?70",
            "2?5",
            "1?,000",
            "3,1?0",
            "17?",
            "12?4 ?0??5",
            "10??",
        ] {
            assert_eq!(parse_number(bad), None, "{bad}");
        }
    }

    /// What `b` does about `r`, showing since a moment before `now` (the number on a new
    /// offer's step counts only once it has held still).
    fn on_step(b: &mut Brain, r: &Reading, now: Instant) -> Action {
        b.offer_shows(r, now - Duration::from_millis(100));
        b.decide(r, now)
    }

    #[test]
    fn fills_free_trade_slots_with_the_most_valuable_stacks() {
        let t0 = Instant::now();
        let s = |ms: u64| t0 + Duration::from_millis(ms);
        let mut b = real_brain(Settings::default());
        let mut step = |r: &Reading, ms: u64| match on_step(&mut b, r, s(ms)) {
            Action::Click { at, why, intent } => (at, why, intent),
            other => panic!("expected a click, got {other:?}"),
        };
        let at_px = |name: &str, at| px_of(&big(name), at);
        // A free trade slot ("Ready"; not the "+")...
        let (at, _, _) = step(&listings(), 0);
        assert!(near(
            at_px("market_listings_big_hud_960x540", at),
            (727, 430),
            30
        ));
        // ...an offer (not a request)...
        let r = big("create_listing_big_hud_960x540");
        let (at, _, _) = step(&r, 2_000);
        assert_eq!(Some(at), r.button(Button::CreateOffer));
        // ...of the stack worth most beyond the one kept for customers: Studded Armor, 20 x
        // 3,150 (not the 22 Black Robes at 420, nor the 4 Balisongs at 5,700)...
        let r = big("offer_picker_big_hud_960x540");
        let (at, why, _) = step(&r, 4_000);
        assert_eq!(at, r.offer_cards[1].at, "{why}");
        // ...as many as the game takes ("⏭": 6 of the 21)...
        let r = big("offer_quantity_big_hud_960x540");
        let (at, _, _) = step(&r, 6_000);
        assert_eq!(Some(at), r.button(Button::OfferMax));
        let r = big("offer_quantity_max_big_hud_960x540");
        let (at, why, _) = step(&r, 7_000);
        assert_eq!(Some(at), r.button(Button::Next), "{why}");
        assert!(why.contains("Offering 6"), "{why}");
        // ...priced up from the base value 3,150 ("▶", each once the last one showed)...
        let r = big("offer_price_big_hud_960x540");
        let (at, _, _) = step(&r, 9_000);
        assert_eq!(Some(at), r.button(Button::OfferMore));
        let up = big("offer_price_up_big_hud_960x540");
        let (at, _, _) = step(&up, 10_000);
        assert_eq!(Some(at), up.button(Button::OfferMore));
        // (Still 3,300 a moment later: the press hasn't shown yet.)
        assert!(matches!(on_step(&mut b, &up, s(10_500)), Action::Wait(_)));
        let mut step = |r: &Reading, ms: u64| match on_step(&mut b, r, s(ms)) {
            Action::Click { at, why, intent } => (at, why, intent),
            other => panic!("expected a click, got {other:?}"),
        };
        // ...to at least 130% of it (4,095): 4,800 goes...
        let (at, why, _) = step(&with_value(up.clone(), 4800), 12_000);
        assert_eq!(Some(at), up.button(Button::Next), "{why}");
        assert!(why.contains("4800 gold each (152%"), "{why}");
        // ...for 12 hours, 4,320 coming in after the 10% tax...
        let r = big("offer_duration_big_hud_960x540");
        let (at, _, _) = step(&r, 14_000);
        assert_eq!(Some(at), r.button(Button::Next));
        // ...confirmed when the summary shows the same.
        let r = summary(6, 4320);
        let (at, why, intent) = step(&r, 16_000);
        assert_eq!(
            (Some(at), intent),
            (r.button(Button::Confirm), Intent::ListOffer)
        );
        assert!(why.contains("6 at 4800 gold each"), "{why}");
        // Then the next free slot, straight away.
        let (at, _, _) = step(&listings(), 18_000);
        assert_eq!(Some(at), listings().button(Button::MarketSlot));
    }

    #[test]
    fn an_arrow_press_is_timed_from_when_it_was_sent() {
        let t0 = Instant::now();
        let s = |ms: u64| t0 + Duration::from_millis(ms);
        // A brain with an offer under way, at its price step (quantity 6 set).
        let started = || {
            let mut b = real_brain(Settings::default());
            for (r, ms) in [
                (listings(), 0),
                (big("create_listing_big_hud_960x540"), 2_000),
                (big("offer_picker_big_hud_960x540"), 4_000),
                (big("offer_quantity_big_hud_960x540"), 6_000),
                (big("offer_quantity_max_big_hud_960x540"), 7_000),
            ] {
                clicked(on_step(&mut b, &r, s(ms)));
            }
            b
        };
        let r = big("offer_price_big_hud_960x540");
        let more = r.button(Button::OfferMore).expect("▶");
        // "▶" decided on at 9.0 s, sent only at 10.2 s (the gap between clicks, a mouse in
        // use in Background mode).
        let mut b = started();
        let (at, why) = clicked(on_step(&mut b, &r, s(9_000)));
        assert_eq!(at, more, "{why}");
        assert!(!b.judges_by_number(at), "not sent yet");
        b.clicked(at, s(10_200));
        // Its number, not a look at the whole screen, tells whether it did anything.
        assert!(b.judges_by_number(at));
        assert!(!b.judges_by_number(r.button(Button::Next).unwrap()));
        // At 11.0 s, 2 s after deciding but 0.8 s after sending, the price not changed yet is
        // no end of its range: wait for it (it used to stop raising and price it at 3,150).
        assert!(
            matches!(on_step(&mut b, &r, s(11_000)), Action::Wait(_)),
            "{:?}",
            on_step(&mut b, &r, s(11_000))
        );
        // It changes: the next press.
        let up = big("offer_price_up_big_hud_960x540");
        let (at, why) = clicked(on_step(&mut b, &up, s(11_200)));
        assert_eq!(Some(at), up.button(Button::OfferMore), "{why}");
        // A press that really does nothing (the number still the same 1.5 s after it was
        // sent) is the end of its range: the price stands.
        let mut b = started();
        let (at, _) = clicked(on_step(&mut b, &r, s(9_000)));
        b.clicked(at, s(10_200));
        assert!(matches!(on_step(&mut b, &r, s(11_600)), Action::Wait(_)));
        let (at, why) = clicked(on_step(&mut b, &r, s(11_800)));
        assert_eq!(Some(at), r.button(Button::Next), "{why}");
    }

    #[test]
    fn a_new_offer_waits_for_its_next_screen_and_a_number_at_rest() {
        let t0 = Instant::now();
        let s = |ms: u64| t0 + Duration::from_millis(ms);
        // An offer whose quantity is set: Next sent at 7.0 s.
        let quantity = big("offer_quantity_max_big_hud_960x540");
        let next = quantity.button(Button::Next).expect("Next");
        let started = || {
            let mut b = real_brain(Settings::default());
            for (r, ms) in [
                (listings(), 0),
                (big("create_listing_big_hud_960x540"), 2_000),
                (big("offer_picker_big_hud_960x540"), 4_000),
                (big("offer_quantity_big_hud_960x540"), 6_000),
                (quantity.clone(), 7_000),
            ] {
                let (at, _) = clicked(on_step(&mut b, &r, s(ms)));
                b.clicked(at, s(ms));
            }
            b
        };
        // The dialog between two steps: its X shows, Next and the arrows don't (live, some
        // 130 ms). Neither closed nor, while the quantity still shows, Next pressed again.
        let mut between = quantity.clone();
        between.offer = None;
        between
            .buttons
            .retain(|(k, _)| matches!(k, Button::Close | Button::Back));
        let close = between.button(Button::Close).expect("its X");
        let mut b = started();
        b.reacted(next);
        for (r, ms) in [(&quantity, 7_100), (&between, 7_130), (&between, 7_230)] {
            let a = on_step(&mut b, r, s(ms));
            assert!(matches!(a, Action::Wait(_)), "{ms}: {a:?}");
        }
        // Still only that a second later: closed after all.
        let (at, why) = clicked(on_step(&mut b, &between, s(8_100)));
        assert_eq!(at, close, "{why}");
        // The price step caught in passing, not read yet, and the quantity back on the next
        // looks: its Next, at the same spot, isn't pressed again (that could skip the price).
        let mut b = started();
        b.reacted(next);
        let mut passing = big("offer_price_big_hud_960x540");
        passing.offer.as_mut().unwrap().value = None;
        for (r, ms) in [(&passing, 7_710), (&quantity, 7_750), (&quantity, 7_820)] {
            b.offer_shows(r, s(ms));
            let a = b.decide(r, s(ms));
            assert!(matches!(a, Action::Wait(_)), "{ms}: {a:?}");
        }
        // The price step shows, though no reaction to Next was seen: raised at once...
        let mut b = started();
        b.no_reaction(next, s(7_700));
        let price = big("offer_price_big_hud_960x540");
        let (more, _) = clicked(on_step(&mut b, &price, s(7_750)));
        assert_eq!(Some(more), price.button(Button::OfferMore));
        b.clicked(more, s(7_800));
        // ...but a price just changed counts only once it held still (3,150 on its way to
        // 3,300 can read as 300, which would press "▶" once too often)...
        let up = big("offer_price_up_big_hud_960x540");
        for (v, ms) in [(3150, 7_850), (300, 7_880), (300, 7_910), (4200, 7_950)] {
            let r = with_value(up.clone(), v);
            b.offer_shows(&r, s(ms));
            let a = b.decide(&r, s(ms));
            assert!(matches!(a, Action::Wait(_)), "{v}: {a:?}");
        }
        // ...and then Next, at the same spot as the quantity's, doesn't wait out a cooldown.
        let (at, why) = clicked(b.decide(&with_value(up, 4200), s(8_020)));
        assert_eq!(at, next, "{why}");
        assert!(why.contains("4200 gold each"), "{why}");
    }

    #[test]
    fn a_press_on_a_new_offer_is_held_back_once_its_numbers_changed() {
        use coinkeeper::bot::Recheck;
        let frame = |img: &Image| Frame {
            width: img.w,
            height: img.h,
            rgba: img
                .px
                .iter()
                .flat_map(|p| [p[0], p[1], p[2], 255])
                .collect(),
        };
        let hud = vision::HUD_SIZES[1];
        // "▶" and Next decided on at 3,300: the arrow looks the same whatever the price.
        let shown = frame(&fixture("offer_price_up_big_hud_960x540"));
        let r = big("offer_price_up_big_hud_960x540");
        let later = frame(&offer_at_4200());
        let price = |f: &Frame| {
            let r = Library::get().read(&Canvas::from_frame_hud(f, hud));
            r.offer.and_then(|f| f.value)
        };
        assert_eq!((price(&shown), price(&later)), (Some(3_300), Some(4_200)));
        for b in [Button::OfferMore, Button::OfferLess, Button::Next] {
            let recheck = Recheck::new(&shown, &r, hud, r.button(b).unwrap());
            assert_eq!(recheck.check(&shown), Ok(()), "{b:?}");
            assert!(
                recheck.check(&later).unwrap_err().contains("numbers"),
                "{b:?}"
            );
        }
        // Its X closes it whatever it reads.
        let recheck = Recheck::new(&shown, &r, hud, r.button(Button::Close).unwrap());
        assert_eq!(recheck.check(&later), Ok(()));
        // What comes in after tax, not read when Next was decided on, reads now (it may not
        // match the price set): held back, to be judged first.
        let full = fixture("offer_duration_big_hud_960x540");
        let mut unread = full.clone();
        wipe(&mut unread, Rect::new(576, 318, 60, 20));
        let unread = frame(&unread);
        let r = Library::get().read(&Canvas::from_frame_hud(&unread, hud));
        assert_eq!(r.offer.map(|f| f.info[1]), Some(None));
        let recheck = Recheck::new(&unread, &r, hud, r.button(Button::Next).unwrap());
        assert_eq!(recheck.check(&unread), Ok(()));
        assert!(
            recheck
                .check(&frame(&full))
                .unwrap_err()
                .contains("numbers")
        );
    }

    #[test]
    fn confirm_is_held_back_once_any_row_of_the_offer_changed() {
        use coinkeeper::bot::Recheck;
        let frame = |img: &Image| Frame {
            width: img.w,
            height: img.h,
            rgba: img
                .px
                .iter()
                .flat_map(|p| [p[0], p[1], p[2], 255])
                .collect(),
        };
        let hud = vision::HUD_SIZES[1];
        let offer = |f: &Frame| {
            let r = Library::get().read(&Canvas::from_frame_hud(f, hud));
            r.offer.expect("the summary")
        };
        // 6 at 3,780 gold each after tax, for 12 hours.
        let img = fixture("offer_summary_big_hud_960x540");
        let shown = frame(&img);
        let r = big("offer_summary_big_hud_960x540");
        let confirm = r.button(Button::Confirm).expect("Confirm");
        let recheck = Recheck::new(&shown, &r, hud, confirm);
        assert_eq!(recheck.check(&shown), Ok(()));
        let was = offer(&shown);
        // One row at a time, by its own digits: the price's 3 as the quantity, its 7 over the 8
        // (all the summary shows of the price is what each brings after tax), the 1 of 12 hours
        // gone; and the gold coin turned into a gem's blue.
        let copied = |(x, y): (u32, u32), (to_x, to_y): (u32, u32), w: u32, h: u32| {
            let mut other = img.clone();
            for (dx, dy) in (0..h).flat_map(|dy| (0..w).map(move |dx| (dx, dy))) {
                let to = (to_y + dy) * img.w + to_x + dx;
                other.px[to as usize] = img.get(x + dx, y + dy);
            }
            other
        };
        let mut hours = img.clone();
        wipe(&mut hours, Rect::new(549, 325, 8, 14));
        let mut coin = img.clone();
        for y in 295..314 {
            for x in 546..562 {
                let p = &mut coin.px[y * 960 + x];
                let [r, g, b] = p.map(i32::from);
                if r > 190 && g > 80 && r - b > 120 {
                    *p = [60, 160, 230];
                }
            }
        }
        for (what, other, want) in [
            (
                "quantity",
                copied((567, 297), (593, 268), 9, 14),
                OfferForm {
                    value: Some(3),
                    ..was
                },
            ),
            (
                "proceeds",
                copied((579, 297), (585, 297), 6, 14),
                OfferForm {
                    info: [Some(3_770), None],
                    ..was
                },
            ),
            (
                "duration",
                hours,
                OfferForm {
                    hours: Some(2),
                    ..was
                },
            ),
            ("price in gold", coin, OfferForm { gold: false, ..was }),
        ] {
            let other = frame(&other);
            assert_eq!(offer(&other), want, "{what}");
            let held = recheck.check(&other).expect_err(what);
            assert!(held.contains("numbers"), "{what}: {held}");
        }
    }

    #[test]
    fn an_offer_that_isnt_as_set_is_closed_not_listed() {
        let t0 = Instant::now();
        let s = |ms: u64| t0 + Duration::from_millis(ms);
        // A brain with an offer under way, at its price step (quantity 6 set).
        let started = |settings: Settings| {
            let mut b = real_brain(settings);
            for (r, ms) in [
                (listings(), 0),
                (big("create_listing_big_hud_960x540"), 2_000),
                (big("offer_picker_big_hud_960x540"), 4_000),
                (big("offer_quantity_big_hud_960x540"), 6_000),
                (big("offer_quantity_max_big_hud_960x540"), 7_000),
            ] {
                clicked(on_step(&mut b, &r, s(ms)));
            }
            b
        };
        let closes = |b: &mut Brain, r: &Reading, ms: u64| {
            let (at, why) = clicked(on_step(b, r, s(ms)));
            assert_eq!(Some(at), r.button(Button::Close), "{why}");
        };
        // A price not in gold.
        let mut r = big("offer_price_big_hud_960x540");
        r.offer.as_mut().unwrap().gold = false;
        let mut b = started(Settings::default());
        closes(&mut b, &r, 9_000);
        assert!(b.take_notes().iter().any(|n| n.contains("isn't in gold")));
        // A base value that isn't the value the item card showed (a misread).
        let mut r = big("offer_price_big_hud_960x540");
        r.offer.as_mut().unwrap().info[0] = Some(31_500);
        closes(&mut started(Settings::default()), &r, 9_000);
        // A price over 3x the base value comes down ("◀"), never goes up.
        let r = with_value(big("offer_price_big_hud_960x540"), 9_600);
        let (at, _) = clicked(on_step(&mut started(Settings::default()), &r, s(9_000)));
        assert_eq!(Some(at), r.button(Button::OfferLess));
        // Even a markup set far too high stops at 3x.
        let mut b = started(Settings {
            market_markup_pct: 1000,
            ..Settings::default()
        });
        let (at, why) = clicked(on_step(&mut b, &with_value(r.clone(), 9_450), s(9_000)));
        assert_eq!(Some(at), r.button(Button::Next), "{why}");
        assert!(why.contains("(300%"), "{why}");
        // 48 hours comes back to 12 ("◀").
        let r = big("offer_duration_48h_big_hud_960x540");
        let mut b = started(Settings::default());
        clicked(on_step(
            &mut b,
            &with_value(big("offer_price_up_big_hud_960x540"), 4800),
            s(9_000),
        ));
        let (at, _) = clicked(on_step(&mut b, &r, s(11_000)));
        assert_eq!(Some(at), r.button(Button::OfferLess));
        // What comes in after tax not matching the price (4,320 is 90% of 4,800, not 4,200).
        let mut b = started(Settings::default());
        clicked(on_step(
            &mut b,
            &with_value(big("offer_price_up_big_hud_960x540"), 4200),
            s(9_000),
        ));
        closes(&mut b, &big("offer_duration_big_hud_960x540"), 11_000);
        // A summary with another quantity or price.
        for wrong in [summary(5, 4320), summary(6, 3000)] {
            let mut b = started(Settings::default());
            for (r, ms) in [
                (
                    with_value(big("offer_price_up_big_hud_960x540"), 4800),
                    9_000,
                ),
                (big("offer_duration_big_hud_960x540"), 11_000),
            ] {
                clicked(on_step(&mut b, &r, s(ms)));
            }
            closes(&mut b, &wrong, 13_000);
        }
        // Nothing to spare beyond what's kept for customers: the picker is closed.
        let mut b = real_brain(Settings {
            market_keep: 30,
            ..Settings::default()
        });
        clicked(on_step(&mut b, &listings(), s(0)));
        clicked(on_step(
            &mut b,
            &big("create_listing_big_hud_960x540"),
            s(2_000),
        ));
        closes(&mut b, &big("offer_picker_big_hud_960x540"), 4_000);
        // ...and not tried again this visit.
        let (at, _) = clicked(on_step(&mut b, &listings(), s(6_000)));
        assert_ne!(Some(at), listings().button(Button::MarketSlot));
        // An offer the bot didn't start is closed (never Next or Confirm).
        for (name, r) in [
            ("quantity", big("offer_quantity_big_hud_960x540")),
            ("summary", summary(6, 4320)),
        ] {
            let (at, why) = clicked(real_brain(Settings::default()).decide(&r, s(0)));
            assert_eq!(Some(at), r.button(Button::Close), "{name}: {why}");
        }
        // The market off: no offers at all.
        let mut off = real_brain(Settings {
            use_market: false,
            ..Settings::default()
        });
        let (at, _) = clicked(off.decide(&listings(), s(0)));
        assert_ne!(Some(at), listings().button(Button::MarketSlot));
    }

    #[test]
    fn reads_the_offer_summary_with_a_large_hud() {
        // 6 Studded Armor at 3,780 gold each after tax, the gold coin, 12 Hours. (Each row is
        // printed flush right, so where the coin and the number start depends on its width.)
        let r = big("offer_summary_big_hud_960x540");
        let form = r.offer.expect("the summary");
        assert_eq!(
            (form.step, form.value, form.info[0], form.gold, form.hours),
            (OfferStep::Summary, Some(6), Some(3_780), true, Some(12))
        );
        assert!(r.button(Button::Confirm).is_some());
        // A price in gems (the coin's gold gone) isn't one in gold.
        let mut img = fixture("offer_summary_big_hud_960x540");
        for p in &mut img.px {
            let [r, g, b] = p.map(i32::from);
            if r > 190 && g > 80 && r - b > 120 {
                *p = [60, 160, 230];
            }
        }
        let r = Library::get().read(&Canvas::with_hud(img, vision::HUD_SIZES[1]));
        let form = r.offer.expect("the summary");
        assert!(!form.gold && form.info[0] == Some(3_780), "{form:?}");
    }

    #[test]
    fn confirms_an_offer_only_when_its_whole_summary_reads_as_set() {
        let t0 = Instant::now();
        let s = |ms: u64| t0 + Duration::from_millis(ms);
        // An offer of 6 Studded Armor (21 in stock) at 4,200 gold: 3,780 after the 10% tax.
        // `stock` is what the quantity step's "In Inventory" reads.
        let set_up = |settings: Settings, stock: u64| {
            let mut b = real_brain(settings);
            let mut quantity = big("offer_quantity_max_big_hud_960x540");
            quantity.offer.as_mut().unwrap().info[0] = Some(stock);
            let mut duration = big("offer_duration_big_hud_960x540");
            duration.offer.as_mut().unwrap().info[1] = Some(3_780);
            for (r, ms) in [
                (listings(), 0),
                (big("create_listing_big_hud_960x540"), 2_000),
                (big("offer_picker_big_hud_960x540"), 4_000),
                (big("offer_quantity_big_hud_960x540"), 6_000),
                (quantity, 7_000),
                (
                    with_value(big("offer_price_up_big_hud_960x540"), 4_200),
                    9_000,
                ),
                (duration, 11_000),
            ] {
                clicked(on_step(&mut b, &r, s(ms)));
            }
            b
        };
        let summary = big("offer_summary_big_hud_960x540");
        let confirm = summary.button(Button::Confirm);
        let close = summary.button(Button::Close);
        // The real large-HUD summary, every row as set: Confirm.
        let mut b = set_up(Settings::default(), 21);
        let (at, why, intent) = match on_step(&mut b, &summary, s(13_000)) {
            Action::Click { at, why, intent } => (at, why, intent),
            other => panic!("{other:?}"),
        };
        assert_eq!((Some(at), intent), (confirm, Intent::ListOffer), "{why}");
        assert!(why.contains("6 at 4200 gold each"), "{why}");
        // Sent: its dialog closes by itself. Its X isn't pressed meanwhile, whether the summary
        // still shows or only the X does; a second later it is.
        b.clicked(at, s(13_100));
        b.reacted(at);
        let mut fading = summary.clone();
        fading.offer = None;
        fading.buttons.retain(|(k, _)| *k == Button::Close);
        for (r, ms) in [(&summary, 13_250), (&fading, 13_400), (&fading, 14_050)] {
            let a = b.decide(r, s(ms));
            assert!(matches!(a, Action::Wait(_)), "{ms}: {a:?}");
        }
        let (at, why) = clicked(b.decide(&fading, s(14_150)));
        assert_eq!(Some(at), close, "{why}");
        // A row that doesn't read: no Confirm on a guess; a moment later it is closed.
        for unread in [
            |f: &mut OfferForm| f.value = None,
            |f: &mut OfferForm| f.info[0] = None,
            |f: &mut OfferForm| f.hours = None,
        ] {
            let mut r = summary.clone();
            unread(r.offer.as_mut().unwrap());
            let mut b = set_up(Settings::default(), 21);
            assert!(matches!(on_step(&mut b, &r, s(13_000)), Action::Wait(_)));
            assert!(matches!(on_step(&mut b, &r, s(15_000)), Action::Wait(_)));
            let (at, why) = clicked(on_step(&mut b, &r, s(20_000)));
            assert_eq!(Some(at), close, "{why}");
        }
        // Read, but not as set: no gold coin, another price, quantity or duration.
        for wrong in [
            |f: &mut OfferForm| f.gold = false,
            |f: &mut OfferForm| f.info[0] = Some(4_320),
            |f: &mut OfferForm| f.value = Some(5),
            |f: &mut OfferForm| f.hours = Some(48),
        ] {
            let mut r = summary.clone();
            wrong(r.offer.as_mut().unwrap());
            let mut b = set_up(Settings::default(), 21);
            let (at, why) = clicked(on_step(&mut b, &r, s(13_000)));
            assert_eq!(Some(at), close, "{why}");
            assert!(b.take_notes().iter().any(|n| n.contains("summary")));
        }
        // The stock kept for customers raised meanwhile: 6 of 21 would leave only 15 of 16.
        let mut b = set_up(Settings::default(), 21);
        b.set_settings(Settings {
            market_keep: 16,
            ..Settings::default()
        });
        let (at, why) = clicked(on_step(&mut b, &summary, s(13_000)));
        assert_eq!(Some(at), close, "{why}");
        // "In Inventory" misread high (30): the card's 21 counts, the smaller of the two.
        let mut b = set_up(Settings::default(), 30);
        b.set_settings(Settings {
            market_keep: 16,
            ..Settings::default()
        });
        let (at, why) = clicked(on_step(&mut b, &summary, s(13_000)));
        assert_eq!(Some(at), close, "{why}");
        // And the other way round: "In Inventory" 20, under the card's 21, counts.
        let mut b = set_up(Settings::default(), 20);
        b.set_settings(Settings {
            market_keep: 15,
            ..Settings::default()
        });
        let (at, why) = clicked(on_step(&mut b, &summary, s(13_000)));
        assert_eq!(Some(at), close, "{why}");
        // The market turned off meanwhile; or the user had the PC, so it may be an offer of theirs.
        let mut b = set_up(Settings::default(), 21);
        b.set_settings(Settings {
            use_market: false,
            ..Settings::default()
        });
        let (at, why) = clicked(on_step(&mut b, &summary, s(13_000)));
        assert_eq!(Some(at), close, "{why}");
        let mut b = set_up(Settings::default(), 21);
        b.paused();
        let (at, why) = clicked(on_step(&mut b, &summary, s(13_000)));
        assert_eq!(Some(at), close, "{why}");
        // The minimum listing value raised meanwhile: 6 x 3,780 = 22,680 after tax is too little.
        let mut b = set_up(Settings::default(), 21);
        b.set_settings(Settings {
            market_min_listing: 22_681,
            ..Settings::default()
        });
        let (at, why) = clicked(on_step(&mut b, &summary, s(13_000)));
        assert_eq!(Some(at), close, "{why}");
        assert!(b.take_notes().iter().any(|n| n.contains("22681 minimum")));
    }

    #[test]
    fn lists_only_offers_worth_the_minimum_listing_value() {
        let t0 = Instant::now();
        let s = |ms: u64| t0 + Duration::from_millis(ms);
        // Studded Armor (21, base 3,150) is the stack worth most; at 130% it sells for 4,095,
        // 3,685 after tax.
        let picker = big("offer_picker_big_hud_960x540");
        let to_picker = |min: u64| {
            let mut b = real_brain(Settings {
                market_min_listing: min,
                ..Settings::default()
            });
            clicked(on_step(&mut b, &listings(), s(0)));
            clicked(on_step(
                &mut b,
                &big("create_listing_big_hud_960x540"),
                s(2_000),
            ));
            b
        };
        // Not even all 20 spare (73,700 gold) would bring the minimum: the picker is closed.
        let mut b = to_picker(100_000);
        let (at, why) = clicked(on_step(&mut b, &picker, s(4_000)));
        assert_eq!(Some(at), picker.button(Button::Close), "{why}");
        assert!(b.take_notes().iter().any(|n| n.contains("100000 gold")));
        assert!(
            !b.take_picture(),
            "nothing worth listing is routine: no picture"
        );
        // The game takes 6 in one offer (22,110 gold): under 30,000 it is closed there, before
        // its price is set.
        let quantity = big("offer_quantity_max_big_hud_960x540");
        let mut b = to_picker(30_000);
        for (r, ms) in [
            (&picker, 4_000),
            (&big("offer_quantity_big_hud_960x540"), 6_000),
        ] {
            clicked(on_step(&mut b, r, s(ms)));
        }
        let (at, why) = clicked(on_step(&mut b, &quantity, s(7_000)));
        assert_eq!(Some(at), quantity.button(Button::Close), "{why}");
        assert!(
            b.take_notes()
                .iter()
                .any(|n| n.contains("22110 gold after tax"))
        );
        assert!(
            b.take_picture(),
            "an offer given up on half way: a picture of why"
        );
        // At 22,000 it goes on to the price.
        let mut b = to_picker(22_000);
        for (r, ms) in [
            (&picker, 4_000),
            (&big("offer_quantity_big_hud_960x540"), 6_000),
        ] {
            clicked(on_step(&mut b, r, s(ms)));
        }
        let (at, why) = clicked(on_step(&mut b, &quantity, s(7_000)));
        assert_eq!(Some(at), quantity.button(Button::Next), "{why}");
    }

    #[test]
    fn an_empty_item_picker_is_opened_again_only_once_stock_may_have_changed() {
        // Live in v0.4.1, with nothing spare to sell, every market visit (every 15 minutes)
        // opened the item picker only to close it, and kept a "gave-up" picture of it each time.
        let t0 = Instant::now();
        let m = |min: u64| t0 + Duration::from_secs(min * 60);
        let sec = |t: Instant, n: u64| t + Duration::from_secs(n);
        // One stack, 1 in stock, keeping 3: with the minimum listing value (5,000 gold) two
        // must be spare at 3,685 each after tax, so 4 more must come in first.
        let mut picker = big("offer_picker_big_hud_960x540");
        picker.offer_cards = vec![vision::OfferCard {
            at: (300, 250),
            count: Some(1),
            value: Some(3150),
        }];
        let settings = Settings {
            market_keep: 3,
            ..Settings::default()
        };
        let mut b = real_brain(settings.clone());
        // On the listings: does it tap the free slot?
        let opens = |b: &mut Brain, t: Instant| {
            let r = listings();
            matches!(b.decide(&r, t), Action::Click { at, .. } if Some(at) == r.button(Button::MarketSlot))
        };
        // A look: the slot, Create Offer, and the picker closed again.
        let look = |b: &mut Brain, t: Instant| {
            assert!(opens(b, t));
            clicked(b.decide(&big("create_listing_big_hud_960x540"), sec(t, 2)));
            let (at, why) = clicked(b.decide(&picker, sec(t, 4)));
            assert_eq!(Some(at), picker.button(Button::Close), "{why}");
        };
        let collect_craft = |b: &mut Brain, t: Instant| {
            let r = Reading {
                size: (960, 540),
                shop: true,
                buttons: vec![(Button::CollectCraft, (850, 500))],
                ..Reading::default()
            };
            assert_eq!(act(b, &r, t).1, Intent::CollectCraft);
            // Its "Ready" gone afterwards: collected.
            let shown = Reading {
                buttons: Vec::new(),
                ..r
            };
            b.decide(&shown, t + Duration::from_secs(2));
            assert_eq!(b.take_done(), Some(Intent::CollectCraft));
        };
        look(&mut b, m(0));
        assert!(
            b.take_notes()
                .iter()
                .any(|n| n.contains("nothing to spare"))
        );
        assert!(!b.take_picture(), "a routine outcome: no picture");
        // The next visits leave the picker shut (saying so once).
        assert!(!opens(&mut b, m(20)));
        assert!(
            b.take_notes()
                .iter()
                .any(|n| n.contains("not opening the item picker"))
        );
        assert!(!opens(&mut b, m(40)));
        assert!(b.take_notes().is_empty());
        // A craft collected (two items at most): still short.
        collect_craft(&mut b, m(41));
        assert!(!opens(&mut b, m(60)));
        // Another: there may be enough now.
        collect_craft(&mut b, m(61));
        look(&mut b, m(80));
        assert!(!opens(&mut b, m(100)));
        // Keeping fewer for customers: something may be spare now.
        b.set_settings(Settings {
            market_keep: 1,
            ..settings.clone()
        });
        look(&mut b, m(120));
        assert!(!opens(&mut b, m(140)));
        // And whatever the stock, after two hours (something it couldn't count).
        assert!(!opens(&mut b, m(239)));
        look(&mut b, m(241));
        // A finished trade collected whose gold didn't read may be an offer that didn't sell,
        // its items back.
        let mut trade = listings();
        trade.buttons.push((Button::CollectMarket, (600, 200)));
        trade.trade_gold = None;
        assert_eq!(act(&mut b, &trade, m(260)).1, Intent::Collect);
        look(&mut b, m(261));
        // So may a quest's loot (a handful of items, any number): not two hours of the picker
        // left shut over it.
        assert!(!opens(&mut b, m(280)));
        let loot = Reading {
            size: (960, 540),
            buttons: vec![(Button::CollectLoot, (600, 400))],
            ..Reading::default()
        };
        assert_eq!(act(&mut b, &loot, m(281)).1, Intent::QuestCollect);
        look(&mut b, m(282));
    }

    #[test]
    fn collects_a_quests_loot_with_a_large_hud() {
        // "QUEST COMPLETE!" with the HUD large: its Collect sits low on the screen. The free
        // purple Collect, never the crowned gold "Collect All" beside it.
        let r = at_big("quest_complete_big_hud_960x540");
        assert!(r.recognized());
        let at = r.button(Button::CollectLoot).expect("Collect");
        assert!(near(px_of(&r, at), (605, 805), 30), "{:?}", px_of(&r, at));
        let t0 = Instant::now();
        let mut b = real_brain(Settings::default());
        let (got, intent) = click_of(b.decide(&r, t0));
        assert_eq!((got, intent), (at, Intent::QuestCollect));
        assert!(!near(px_of(&r, got), (1000, 805), 150), "Collect All");
        assert!(!b.wants_restart(t0 + Duration::from_secs(600)));
        // Only there: a masterpiece's Collect (the same purple button) is its own.
        let m = at_big("masterpiece_big_hud_960x540");
        assert_eq!(m.button(Button::CollectLoot), None);
    }

    #[test]
    fn closes_page_unlocked_with_its_ok() {
        // The Collection Book's "PAGE UNLOCKED" with the HUD large: its green OK, never "Open
        // Collection Book" beside it (which leaves for the book).
        let r = at_big("page_unlocked_big_hud_960x540");
        assert!(r.recognized());
        let at = r.button(Button::Continue).expect("OK");
        assert!(near(px_of(&r, at), (968, 818), 30), "{:?}", px_of(&r, at));
        let t0 = Instant::now();
        let mut b = real_brain(Settings::default());
        let (got, intent) = click_of(b.decide(&r, t0));
        assert_eq!((got, intent), (at, Intent::Close));
        let (x, _) = px_of(&r, got);
        assert!(x > 820, "Open Collection Book ends at x 785: {x}");
        assert!(!b.wants_restart(t0 + Duration::from_secs(600)));
        // Read at the usual HUD size it makes no sense, so the larger one is tried.
        assert!(!read("page_unlocked_big_hud_960x540").recognized());
        // The green OK alone (no "PAGE UNLOCKED" over it) is no button.
        let mut ok_only = fixture("page_unlocked_big_hud_960x540");
        for p in &mut ok_only.px[..960 * 120] {
            *p = [0; 3];
        }
        let r = Library::get().read(&Canvas::with_hud(ok_only, vision::HUD_SIZES[1]));
        assert_eq!(r.button(Button::Continue), None, "{:?}", r.seen);
    }

    #[test]
    fn buys_trade_slots_with_gold_only_within_the_limits() {
        use coinkeeper::bot::{Recheck, Spend};
        use coinkeeper::types::{BuildMode, BuildTask};
        let t0 = Instant::now();
        let s = |ms: u64| t0 + Duration::from_millis(ms);
        // Every slot in use: the "+", then the gold button.
        let mut full = listings();
        full.buttons.retain(|(b, _)| *b != Button::MarketSlot);
        let dialog = big("slot_purchase_big_hud_960x540");
        let buy = |settings: Settings| {
            let mut b = real_brain(settings);
            b.observe(&full);
            b.observe(&full);
            let a = b.decide(&full, s(0));
            b.observe(&dialog);
            (b, a)
        };
        let (mut b, a) = buy(Settings::default());
        let (at, _) = clicked(a);
        assert_eq!(Some(at), full.button(Button::AddSlot));
        let (at, why) = match b.decide(&dialog, s(2_000)) {
            Action::Click { at, why, intent } => {
                assert_eq!(intent, Intent::BuySlot);
                (at, why)
            }
            other => panic!("{other:?}"),
        };
        assert_eq!(Some(at), dialog.button(Button::SlotGold), "{why}");
        let spend = Spend {
            task: BuildTask::TradeSlot,
            price: 250_000,
            gold: 30_360_000,
        };
        assert_eq!(b.spending(), Some(spend));
        // Right before the press: the same price and gold on a fresh frame, nothing priced in
        // gems at the spot. Aimed at "Buy With Gems" it would be held back.
        let img = fixture("slot_purchase_big_hud_960x540");
        let frame = Frame {
            width: img.w,
            height: img.h,
            rgba: img
                .px
                .iter()
                .flat_map(|p| [p[0], p[1], p[2], 255])
                .collect(),
        };
        let big_hud = vision::HUD_SIZES[1];
        let check = Recheck::new(&frame, &dialog, big_hud, at).spending(Some(spend));
        assert_eq!(check.check(&frame), Ok(()));
        let gems = (at.0 + 127, at.1);
        let work = Canvas::with_hud(img.clone(), big_hud);
        assert!(vision::costly_at(work.image(), gems), "Buy With Gems");
        assert!(!vision::costly_at(work.image(), at), "Buy With Gold");
        assert!(
            Recheck::new(&frame, &dialog, big_hud, gems)
                .check(&frame)
                .is_err()
        );
        // Pressed: the dialog closes onto the market, whose X sits elsewhere than the dialog's.
        // That is the purchase going through (counted, its gold spent), not a popup saying no;
        // and the new slot is filled straight away.
        b.clicked(at, s(2_000));
        b.reacted(at);
        let market = listings();
        let (x, dialog_x) = (market.button(Button::Close), dialog.button(Button::Close));
        assert!(
            !near(x.unwrap(), dialog_x.unwrap(), 25),
            "{x:?} {dialog_x:?}"
        );
        let (next, why) = clicked(b.decide(&market, s(3_000)));
        assert_eq!(b.take_done(), Some(Intent::BuySlot));
        assert_eq!(b.take_spent(), Some(250_000));
        assert_eq!(Some(next), market.button(Button::MarketSlot), "{why}");
        // Not within the limits: its X. Over the price limit, over the share of gold building
        // may spend, below the gold always kept, building off, or a dialog the bot didn't open.
        for settings in [
            Settings {
                market_slot_max_price: 200_000,
                ..Settings::default()
            },
            Settings {
                build_max_pct: 0,
                ..Settings::default()
            },
            Settings {
                build_keep_gold: 30_200_000,
                ..Settings::default()
            },
        ] {
            let (mut b, _) = buy(settings);
            let (at, why) = clicked(b.decide(&dialog, s(2_000)));
            assert_eq!(Some(at), dialog.button(Button::Close), "{why}");
        }
        let (at, _) = clicked(real_brain(Settings::default()).decide(&dialog, s(0)));
        assert_eq!(Some(at), dialog.button(Button::Close));
        // Nor one open after the "+" wasn't pressed (the user busy with the mouse, or the click
        // held back): it's one they opened. Not pressed, the "+" is as due as it was before.
        for held in [false, true] {
            let (mut b, a) = buy(Settings::default());
            let (at, _) = clicked(a);
            if held {
                b.held_briefly(at, s(1_000));
            } else {
                b.click_failed();
                assert_eq!(clicked(b.decide(&full, s(1_500))).0, at);
                b.click_failed();
            }
            let (at, why) = clicked(b.decide(&dialog, s(2_000)));
            assert_eq!(Some(at), dialog.button(Button::Close), "held {held}: {why}");
        }
        // Never even looked at with building off, or no slot buying.
        for settings in [
            Settings {
                build_mode: BuildMode::Off,
                ..Settings::default()
            },
            Settings {
                market_slot_max_price: 0,
                ..Settings::default()
            },
        ] {
            let (_, a) = buy(settings);
            let (at, _) = clicked(a);
            assert_ne!(Some(at), full.button(Button::AddSlot));
        }
        // With a slot free, that is filled instead.
        let (at, _) = clicked(real_brain(Settings::default()).decide(&listings(), s(0)));
        assert_eq!(Some(at), listings().button(Button::MarketSlot));
    }

    #[test]
    fn only_the_purchase_itself_is_held_to_its_price() {
        let t0 = Instant::now();
        let s = |ms: u64| t0 + Duration::from_millis(ms);
        let mut full = listings();
        full.buttons.retain(|(b, _)| *b != Button::MarketSlot);
        let dialog = big("slot_purchase_big_hud_960x540");
        let mut b = real_brain(Settings::default());
        b.observe(&full);
        b.observe(&full);
        clicked(b.decide(&full, s(0)));
        b.observe(&dialog);
        let (at, intent) = click_of(b.decide(&dialog, s(2_000)));
        assert_eq!(intent, Intent::BuySlot);
        assert!(b.spending().is_some());
        b.clicked(at, s(2_000));
        b.reacted(at);
        // "Trade Slot Purchase" still up after the purchase (closing, or showing the next
        // slot's price): its X is no purchase, so the price and gold aren't checked again for
        // it (in v0.4.0 it was held back: "the price no longer reads 250000 gold").
        let (x, why) = clicked(b.decide(&dialog, s(2_500)));
        assert_eq!(Some(x), dialog.button(Button::Close), "{why}");
        assert_eq!(b.spending(), None);
        b.clicked(x, s(2_500));
        b.reacted(x);
        // Back on the market: bought, with its gold spent; and nothing after it is held to it.
        let market = listings();
        let (next, _) = clicked(b.decide(&market, s(3_500)));
        assert_eq!(b.take_done(), Some(Intent::BuySlot));
        assert_eq!(b.take_spent(), Some(250_000));
        assert_eq!(Some(next), market.button(Button::MarketSlot));
        assert_eq!(b.spending(), None);
    }

    #[test]
    fn no_gem_button_is_ever_clicked() {
        // On every screenshot, at both HUD sizes: nothing read as a button is priced in gems,
        // and whatever a brain decides to click there isn't either: a fresh one, one in the
        // middle of an offer, and one that just opened a trade slot's purchase.
        let t0 = Instant::now();
        let s = |ms: u64| t0 + Duration::from_millis(ms);
        let mut full = listings();
        full.buttons.retain(|(b, _)| *b != Button::MarketSlot);
        let brains = || {
            let fresh = real_brain(Settings::default());
            let mut offering = real_brain(Settings::default());
            clicked(offering.decide(&listings(), s(0)));
            let mut buying = real_brain(Settings::default());
            buying.observe(&full);
            buying.observe(&full);
            clicked(buying.decide(&full, s(0)));
            [fresh, offering, buying]
        };
        each_screen(|name, hud| {
            let c = Canvas::with_hud(fixture(name), hud);
            let r = read_hud(name, hud);
            // (Buy From Market's gem price is read, but only ever pressed when the gem
            // settings allow it: see trades_only_by_its_settings.)
            for (b, at) in r.buttons.iter().filter(|(b, _)| *b != Button::BuyGems) {
                assert!(!vision::costly_at(c.image(), *at), "{name} {hud}: {b:?}");
            }
            for mut b in brains() {
                b.observe(r);
                b.observe(r);
                if let Action::Click { at, why, .. } = b.decide(r, s(2_000)) {
                    assert!(!vision::costly_at(c.image(), at), "{name} {hud}: {why}");
                }
            }
        });
    }

    #[test]
    fn collects_finished_market_trades() {
        let t0 = Instant::now();
        // A filled request's card, green with "COLLECT!" (not the "+" that buys a slot, nor
        // the listing still running).
        let r = read("market_trade_done_960x540.png");
        let (at, intent) = click_of(real_brain(Settings::default()).decide(&r, t0));
        assert!(near(at, (455, 289), 8), "{at:?}");
        assert_eq!(intent, Intent::Collect);
        // Also with the market setting off: it's the shop's own trade.
        let mut off = real_brain(Settings {
            use_market: false,
            ..Settings::default()
        });
        let (_, intent) = click_of(off.decide(&r, t0));
        assert_eq!(intent, Intent::Collect);
        // Nothing else reads as one.
        let names = SCREENS
            .iter()
            .map(|s| s.0)
            .chain(PIECES.iter().map(|p| p.0));
        for name in names.filter(|n| *n != "market_trade_done_960x540") {
            assert_eq!(read(name).button(Button::CollectMarket), None, "{name}");
        }
    }

    #[test]
    fn never_taps_what_costs_gems() {
        // Buying a trade slot (gold or gems): closed.
        let r = read("trade_slot_purchase_960x540.png");
        let (at, intent) = click_of(real_brain(Settings::default()).decide(&r, Instant::now()));
        assert!(near(at, (609, 209), 6), "{at:?}");
        assert_eq!(intent, Intent::Close);
        // Gem buttons and gem icons are recognized as costly...
        let img = fixture("trade_slot_purchase_960x540.png");
        assert!(vision::costly_at(&img, (543, 343)), "Buy With Gems");
        let invest = fixture("building_invest_960x540.png");
        assert!(vision::costly_at(&invest, (678, 391)), "Invest 40 gems");
        let shop = Canvas::new(fixture("shop_958x1000.png"));
        let gem = shop.image().w - 75;
        assert!(
            vision::costly_at(shop.image(), (gem, 17)),
            "the HUD's gem icon"
        );
        // ...and nothing the bot clicks on any screenshot is.
        each_screen(|name, hud| {
            if hud != 1.0 {
                return;
            }
            let c = Canvas::new(fixture(name));
            for (b, at) in &read_hud(name, 1.0).buttons {
                assert!(
                    !vision::costly_at(c.image(), *at),
                    "{name}: {b:?} at {at:?}"
                );
            }
        });
    }

    #[test]
    fn an_x_is_pressed_with_a_gem_beside_it_but_not_with_a_gem_button_under_it() {
        // Live, an offer for real money stayed open for minutes: the blue tip of its ribbon, by
        // its X, passed for a gem price.
        use coinkeeper::bot::Recheck;
        let img = fixture("trade_slot_purchase_960x540.png");
        let frame = |img: &Image| Frame {
            width: img.w,
            height: img.h,
            rgba: (img.px.iter())
                .flat_map(|p| [p[0], p[1], p[2], 255])
                .collect(),
        };
        let r = read("trade_slot_purchase_960x540.png");
        let x = r.button(Button::Close).expect("X");
        // The HUD's gem icon, left of the X.
        let shop = Canvas::new(fixture("shop_958x1000.png"));
        let icon = shop
            .image()
            .crop(Rect::new(shop.image().w - 135, 0, 42, 40));
        let mut gem = img.clone();
        for v in 0..icon.h {
            for u in 0..icon.w {
                let (px, py) = (x.0 - 60 + u, x.1 - 20 + v);
                gem.px[(py * img.w + px) as usize] = icon.get(u, v);
            }
        }
        assert!(vision::costly_at(&gem, x), "a gem by the X");
        let check = Recheck::new(&frame(&img), &r, 1.0, x);
        assert_eq!(check.check(&frame(&gem)), Ok(()));
        // Any other button there is held back.
        let mut other = r.clone();
        other.seen.iter_mut().for_each(|(label, _)| {
            if label == "Close" {
                *label = "Next".into();
            }
        });
        let check_other = Recheck::new(&frame(&img), &other, 1.0, x);
        let why = check_other.check(&frame(&gem)).unwrap_err();
        assert!(why.contains("gems"), "{why}");
        // And so is the X with a gem button in its place, or gone.
        let mut button = img.clone();
        for v in x.1 - 18..x.1 + 18 {
            for u in x.0 - 60..x.0 + 60 {
                button.px[(v * img.w + u) as usize] = [80, 215, 235];
            }
        }
        let why = check.check(&frame(&button)).unwrap_err();
        assert!(why.contains("gems"), "{why}");
        let mut gone = img.clone();
        for v in x.1 - 18..x.1 + 18 {
            for u in x.0 - 60..x.0 + 60 {
                gone.px[(v * img.w + u) as usize] = [90, 40, 70];
            }
        }
        assert!(check.check(&frame(&gone)).is_err());
    }

    #[test]
    fn rechecks_the_target_right_before_clicking() {
        use coinkeeper::bot::Recheck;
        let img = fixture("goals_claim_960x540.png");
        let frame = |img: &Image| Frame {
            width: img.w,
            height: img.h,
            rgba: img
                .px
                .iter()
                .flat_map(|p| [p[0], p[1], p[2], 255])
                .collect(),
        };
        let at = (384, 238);
        let check = Recheck::new(&frame(&img), &read("goals_claim_960x540.png"), 1.0, at);
        assert_eq!(check.check(&frame(&img)), Ok(()));
        // A popup slid over the spot.
        let mut covered = img.clone();
        for y in 200..280 {
            for x in 330..460 {
                covered.px[y * 960 + x] = [90, 40, 70];
            }
        }
        assert!(check.check(&frame(&covered)).is_err());
        // A gem button slid in there.
        let mut gems = img.clone();
        for y in 220..256 {
            for x in 330..445 {
                gems.px[y * 960 + x] = [80, 215, 235];
            }
        }
        assert!(check.check(&frame(&gems)).is_err());
        // The window resized to the same shape reads just the same, but the click was aimed by
        // its old size.
        let bigger = img.resize(1280, 720);
        assert_eq!(work_size(1280, 720), work_size(960, 540));
        let why = check.check(&frame(&bigger)).unwrap_err();
        assert!(why.contains("changed size"), "{why}");

        // A customer's bubble bobbing a few pixels between deciding and clicking is still that
        // customer; the bubble gone (they walked off, a dialog opened) is not.
        let shop = Canvas::new(fixture("shop_958x1000.png"));
        let img = shop.image().clone();
        let r = Library::get().read(&shop);
        let b = r
            .bubbles
            .iter()
            .find(|b| b.kind != BubbleKind::Talk)
            .expect("a customer");
        let check = Recheck::new(&frame(&img), &r, 1.0, b.center);
        let mut bobbed = img.clone();
        for y in 0..img.h {
            for x in 0..img.w {
                bobbed.px[(y * img.w + x) as usize] = img.get(x, y.saturating_sub(4));
            }
        }
        assert_eq!(check.check(&frame(&bobbed)), Ok(()));
        let mut gone = img.clone();
        let half = (44.0 * b.scale) as u32 + 6;
        for y in b.center.1.saturating_sub(half)..b.center.1 + half + 30 {
            for x in b.center.0.saturating_sub(half)..b.center.0 + half {
                gone.px[(y * img.w + x) as usize] = [120, 70, 40];
            }
        }
        assert!(check.check(&frame(&gone)).is_err());
    }

    #[test]
    fn a_part_of_a_read_sees_a_label_exactly_where_the_whole_read_does() {
        // The check before a press looks only for what its target's label depends on. It has to
        // miss and find the label exactly as a whole read does: on every screenshot, for every
        // label any of them shows (a "Ready" in the city, a bubble behind a dialog...).
        let labels: std::collections::BTreeSet<&str> = SCREENS
            .iter()
            .map(|s| s.0)
            .chain(PIECES.iter().map(|p| p.0))
            .flat_map(|n| vision::HUD_SIZES.map(|h| read_hud(n, h)))
            .flat_map(|r| r.seen.iter().map(|(l, _)| l.as_str()))
            .collect();
        let lib = Library::get();
        let checked = Mutex::new(HashMap::new());
        each_screen(|name, hud| {
            let c = Canvas::with_hud(fixture(name), hud);
            let whole = read_hud(name, hud);
            for &label in &labels {
                let Some(part) = lib.seen_as(&c, label) else {
                    continue;
                };
                let seen = whole.seen.iter().filter(|(l, _)| l == label);
                let seen: Vec<Rect> = seen.map(|&(_, r)| r).collect();
                assert_eq!(part, seen, "{label} on {name} at HUD {hud}");
                *checked.lock().unwrap().entry(label).or_insert(0) += seen.len();
            }
        });
        // What most presses land on is checked that way, and was there to be seen.
        let checked = checked.into_inner().unwrap();
        for label in [
            "Customer",
            "Talk",
            "Sell",
            "Surcharge",
            "Discount",
            "Refuse",
            "CollectCraft",
            "Craftable",
            "Craft",
            "Close",
            "City",
        ] {
            assert!(checked.get(label).is_some_and(|&n| n > 0), "{label}");
        }
        // A Sell button counts, but not with the "Warning!" up (no screenshot has one that still
        // matches behind it, so put one there).
        let sale = Canvas::new(fixture("sell_1280x673.png"));
        let sell = lib.seen_as(&sale, "Sell").unwrap()[0];
        let button = sale.image().crop(sell);
        let warning = Canvas::new(fixture("refuse_warning_1600x900.png"));
        let mut blank = warning.image().clone();
        blank.px.fill([0; 3]);
        for (name, img, counts) in [
            ("nothing else", &blank, 1),
            ("the warning", warning.image(), 0),
        ] {
            let mut img = img.clone();
            for y in 0..button.h {
                let (to, from) = ((sell.y + y) * img.w + sell.x, y * button.w);
                img.px[to as usize..][..button.w as usize]
                    .copy_from_slice(&button.px[from as usize..][..button.w as usize]);
            }
            let c = Canvas::new(img);
            assert_eq!(lib.seen_as(&c, "Sell").unwrap().len(), counts, "{name}");
            let whole = lib.read(&c);
            let whole = whole.seen.iter().filter(|(l, _)| l == "Sell").count();
            assert_eq!(whole, counts, "{name}, the whole read");
        }
        // Anything not known to be told by a part of the read takes all of it.
        let c = Canvas::new(fixture("shop_958x1000.png"));
        assert_eq!(lib.seen_as(&c, "Back"), None);
        assert_eq!(lib.seen_as(&c, "Tutorial arrow"), None);
    }

    #[test]
    fn a_bigger_hud_is_reported_not_restarted() {
        let t0 = Instant::now();
        // The shop with the game's HUD size turned up: nothing of ours matches...
        let r = read("big_hud_960x540.png");
        assert!(r.hud_too_big, "{:?}", r.buttons);
        assert!(!r.shop);
        // ...so say what to change, and never restart the game over it.
        let mut b = real_brain(Settings::default());
        for s in [0, 300, 900] {
            match b.decide(&r, t0 + Duration::from_secs(s)) {
                Action::Wait(why) => assert!(why.contains("HUD Size"), "{why}"),
                other => panic!("{other:?}"),
            }
        }
        assert!(!b.wants_restart(t0 + Duration::from_secs(901)));
        // The usual HUD is never taken for it.
        let names = SCREENS
            .iter()
            .map(|s| s.0)
            .chain(PIECES.iter().map(|p| p.0));
        for name in names.filter(|n| !n.contains("big_hud")) {
            assert!(!read(name).hud_too_big, "{name}");
        }
    }

    #[test]
    fn reads_the_shop_with_a_bigger_hud() {
        let big = vision::HUD_SIZES[1];
        // Read as if the HUD were the usual size: nothing of ours, only the bigger-HUD sign.
        let usual = read("shop_big_hud_960x540.png");
        assert!(!usual.shop && usual.hud_too_big);
        // Read at its own size: the shop, its counters, and the customers in the right places.
        let c = Canvas::with_hud(fixture("shop_big_hud_960x540"), big);
        assert_eq!(c.hud(), big);
        let r = Library::get().read(&c);
        assert!(r.shop, "{:?}", r.buttons);
        assert!(!r.hud_too_big);
        assert_eq!(r.size, (600, 338));
        assert_eq!(
            (r.shop_level, r.energy_pct, r.gold, r.gems),
            (Some(30), Some(73), Some(30_240_000), Some(347))
        );
        let customers: Vec<_> = r
            .bubbles
            .iter()
            .filter(|b| b.kind != BubbleKind::Talk)
            .collect();
        // (Three bubbles, and the King's crown token, which is none: his vaults sell for real
        // money.)
        assert_eq!(customers.len(), 2, "{:?}", r.bubbles);
        // The front customer (screen pixels 850, 380 of 1600x900) is served first.
        let (at, why) = clicked(real_brain(Settings::default()).decide(&r, Instant::now()));
        assert!(why.contains("customer"), "{why}");
        let (x, y) = (at.0 * 1600 / r.size.0, at.1 * 900 / r.size.1);
        assert!(x.abs_diff(850) < 40 && y.abs_diff(380) < 40, "{x},{y}");

        // Its dialogs too: the warning after turning a customer away, with Yes (1600x900
        // pixels 968, 632) and No (630, 632). A warning the bot didn't cause gets No.
        let c = Canvas::with_hud(fixture("offer_warning_big_hud_960x540"), big);
        let r = Library::get().read(&c);
        let yes = r
            .button(Button::ConfirmRefuse)
            .expect("Yes under the Warning! title");
        let px = |p: (u32, u32)| (p.0 * 1600 / r.size.0, p.1 * 900 / r.size.1);
        assert!(near(px(yes), (968, 632), 30), "{:?}", px(yes));
        let (at, why) = clicked(real_brain(Settings::default()).decide(&r, Instant::now()));
        assert!(why.contains("No"), "{why}");
        assert!(near(px(at), (630, 632), 40), "{:?}", px(at));

        // The guild gift's "Choose a guildmate", which nothing but Confirm (800, 730) leaves,
        // and then Finish in the same place.
        for name in [
            "guild_gift_big_hud_960x540",
            "guild_gift_finish_big_hud_960x540",
        ] {
            let r = read_hud(name, big).clone();
            let (at, why) = clicked(real_brain(Settings::default()).decide(&r, Instant::now()));
            assert!(why.contains("guild gift"), "{name}: {why}");
            assert!(near(px(at), (800, 730), 30), "{name}: {:?}", px(at));
        }

        // "MASTERPIECE!": Collect (600, 800), never the gem upgrade right of it, and the
        // last look before clicking doesn't take Collect for something costly.
        let img = fixture("masterpiece_big_hud_960x540");
        let r = Library::get().read(&Canvas::with_hud(img.clone(), big));
        let (at, why) = clicked(real_brain(Settings::default()).decide(&r, Instant::now()));
        assert!(why.contains("masterpiece"), "{why}");
        assert!(near(px(at), (600, 800), 30), "{:?}", px(at));
        let frame = Frame {
            width: img.w,
            height: img.h,
            rgba: img
                .px
                .iter()
                .flat_map(|p| [p[0], p[1], p[2], 255])
                .collect(),
        };
        let check = coinkeeper::bot::Recheck::new(&frame, &r, big, at);
        assert_eq!(check.check(&frame), Ok(()));
        // A click on the upgrade (1000, 800) would be held back.
        let upgrade = (1000 * r.size.0 / 1600, 800 * r.size.1 / 900);
        let check = coinkeeper::bot::Recheck::new(&frame, &r, big, upgrade);
        let held = check.check(&frame).unwrap_err();
        assert!(held.contains("gems"), "{held}");
    }

    #[test]
    fn masterpiece_collect_counts_only_under_its_title() {
        let names = SCREENS
            .iter()
            .map(|s| s.0)
            .chain(PIECES.iter().map(|p| p.0));
        for name in names.filter(|n| !n.starts_with("masterpiece")) {
            for hud in vision::HUD_SIZES {
                let r = read_hud(name, hud).clone();
                assert!(r.button(Button::Masterpiece).is_none(), "{name} at {hud}");
            }
        }
    }

    #[test]
    fn the_quick_shop_check_never_misses_the_shop() {
        // Looking for the shop at another HUD size, the bot first checks only for its bottom
        // bar: wherever a whole read finds the shop, so does that check.
        let lib = Library::get();
        each_screen(|name, hud| {
            if read_hud(name, hud).shop {
                let c = Canvas::with_hud(fixture(name), hud);
                assert!(lib.shop_bar(&c), "{name} at {hud}");
            }
        });
        let big = Canvas::with_hud(fixture("shop_big_hud_960x540"), vision::HUD_SIZES[1]);
        assert!(lib.shop_bar(&big));
        assert!(!lib.shop_bar(&Canvas::new(fixture("shop_big_hud_960x540"))));
    }

    #[test]
    fn gift_confirm_counts_only_under_its_title() {
        // Green buttons elsewhere are never taken for the gift's Confirm.
        let names = SCREENS
            .iter()
            .map(|s| s.0)
            .chain(PIECES.iter().map(|p| p.0));
        for name in names.filter(|n| !n.starts_with("guild_gift")) {
            for hud in vision::HUD_SIZES {
                let r = read_hud(name, hud).clone();
                assert!(r.button(Button::GiftConfirm).is_none(), "{name} at {hud}");
            }
        }
    }

    // ---- Building: furniture upgrades and shop expansions ----

    #[test]
    fn reads_the_building_screens_with_a_bigger_hud() {
        let big = vision::HUD_SIZES[1];
        let at_big = |name: &str| read_hud(name, big).clone();
        let px = |r: &Reading, p: (u32, u32)| (p.0 * 1600 / r.size.0, p.1 * 900 / r.size.1);
        let decide =
            |r: &Reading| clicked(real_brain(Settings::default()).decide(r, Instant::now()));

        // The upgrade dialog: its kind and gold price; the gold Upgrade at (990, 750).
        let r = at_big("upgrade_rack_big_hud_960x540");
        assert_eq!(r.upgrade, Some((Furniture::Rack, Some(100_000))));
        let gold = r.button(Button::UpgradeGold).expect("gold Upgrade");
        assert!(near(px(&r, gold), (990, 750), 40), "{:?}", px(&r, gold));
        assert!(r.button(Button::UpgradeNext).is_some());
        // Not ours to upgrade (no look for furniture going): closed.
        assert!(decide(&r).1.contains("Closing"));
        let r = at_big("upgrade_bin_big_hud_960x540");
        assert_eq!(r.upgrade.map(|u| u.0), Some(Furniture::Bin));

        // "Expand Shop": the price; the gold Expand under its title.
        let r = at_big("expand_shop_big_hud_960x540");
        assert_eq!(r.expand_price, Some(1_000_000));
        assert!(r.button(Button::ExpandGold).is_some());
        assert!(decide(&r).1.contains("Closing"));

        // An upgrade already going (two ways of saying so): closed, never "finish with gems".
        for name in [
            "upgrade_busy_big_hud_960x540",
            "upgrade_running_big_hud_960x540",
        ] {
            let r = at_big(name);
            assert!(r.upgrade_busy, "{name}");
            assert!(r.upgrade.is_none(), "{name}");
            assert!(decide(&r).1.contains("Closing"), "{name}");
        }

        // A finished upgrade: "COMPLETE" in the shop is tapped, "UPGRADE FINISHED!" is OK'd.
        let r = at_big("upgrade_complete_shop_big_hud_960x540");
        assert!(r.button(Button::FurnitureComplete).is_some());
        let r = at_big("upgrade_finished_big_hud_960x540");
        assert!(r.upgrade_finished);
        assert!(r.button(Button::Continue).is_some());

        // Design mode and Edit Shop, not on an errand there: left (Done, Go back).
        let r = at_big("design_big_hud_960x540");
        assert!(r.button(Button::EditShop).is_some());
        assert!(decide(&r).1.contains("design mode"));
        let r = at_big("edit_shop_big_hud_960x540");
        assert!(r.button(Button::ExpandPlot).is_some());
        assert!(decide(&r).1.contains("Edit Shop"));

        // A piece's bar: Back (bottom middle at this HUD size), unless looking for an upgrade.
        let r = at_big("furniture_bar_big_hud_960x540");
        assert!(r.button(Button::FurnitureUpgrade).is_some());
        let (at, why) = decide(&r);
        assert!(why.contains("furniture menu"), "{why}");
        assert!(near(px(&r, at), (860, 815), 40), "{:?}", px(&r, at));

        // The game's side menu: closed on its "≡" (1535, 48).
        let r = at_big("game_menu_big_hud_960x540");
        let (at, why) = decide(&r);
        assert!(why.contains("menu"), "{why}");
        assert!(near(px(&r, at), (1535, 48), 40), "{:?}", px(&r, at));

        // A quest area's Explore Area (1245, 795), low on the screen at this HUD size.
        let r = at_big("quest_explore_big_hud_960x540");
        let explore = r.button(Button::Explore).expect("Explore Area");
        assert!(
            near(px(&r, explore), (1245, 795), 40),
            "{:?}",
            px(&r, explore)
        );

        // The sell dialog's item arrows aren't the upgrade dialog's.
        let r = at_big("sell_arrows_big_hud_960x540");
        assert!(r.button(Button::UpgradeNext).is_none());
        assert!(r.upgrade.is_none());
    }

    #[test]
    fn the_gold_upgrade_passes_the_last_look_and_instant_upgrade_does_not() {
        let big = vision::HUD_SIZES[1];
        let img = fixture("upgrade_rack_big_hud_960x540");
        let r = Library::get().read(&Canvas::with_hud(img.clone(), big));
        let frame = Frame {
            width: img.w,
            height: img.h,
            rgba: img
                .px
                .iter()
                .flat_map(|p| [p[0], p[1], p[2], 255])
                .collect(),
        };
        let gold = r.button(Button::UpgradeGold).unwrap();
        let check = coinkeeper::bot::Recheck::new(&frame, &r, big, gold);
        assert_eq!(check.check(&frame), Ok(()));
        let instant = (1330 * r.size.0 / 1600, 750 * r.size.1 / 900);
        let check = coinkeeper::bot::Recheck::new(&frame, &r, big, instant);
        assert!(check.check(&frame).unwrap_err().contains("gems"));
    }

    // ---- Screens it once got stuck on all night ----

    fn at_big(name: &str) -> Reading {
        read_hud(name, vision::HUD_SIZES[1]).clone()
    }

    /// Where vision taps the scene `img` (taken at the large HUD), in `img`'s pixels.
    fn story(img: &Image) -> Option<(u32, u32)> {
        let c = Canvas::with_hud(img.clone(), vision::HUD_SIZES[1]);
        let (w, h) = c.size();
        Library::get()
            .story_tap(&c)
            .map(|(x, y)| (x * img.w / w, y * img.h / h))
    }

    /// Work-space point `p` of `r` in 1600x900 window pixels.
    fn px_of(r: &Reading, p: (u32, u32)) -> (u32, u32) {
        (p.0 * 1600 / r.size.0, p.1 * 900 / r.size.1)
    }

    #[test]
    fn collects_finished_quests_with_a_bigger_hud() {
        // Live (v0.4.4, big HUD, at night): three parties back, "Ready" by each, and none seen
        // in an hour of city trips. Their icons are bigger than the usual HUD's and reach left
        // of the bottom-right corner "Ready" was looked for in. (The picture the bot kept when
        // it restarted the game.)
        let r = at_big("city_quests_ready_big_hud_960x540");
        let at = r.button(Button::CollectQuest).expect("a party back");
        let icons = [(985, 823), (1133, 823), (1281, 823)];
        assert!(
            icons.iter().any(|&i| near(px_of(&r, at), i, 30)),
            "{:?}",
            px_of(&r, at)
        );
        // In the city: no finished craft, and the tap is a quest's.
        assert_eq!(r.button(Button::CollectCraft), None);
        let (tap, why) = clicked(real_brain(Settings::default()).decide(&r, Instant::now()));
        assert_eq!(tap, at, "{why}");
        assert!(why.contains("quest"), "{why}");
    }

    #[test]
    fn continues_past_a_workers_level_up_by_its_green_button() {
        // Live: crafting all day levelled a worker up, letterboxed, its Continue not matching
        // the button's picture. Tapped in the middle as a scene, 48 times, until the game was
        // restarted for getting nothing done.
        // (Stored at 960x540 its Continue matches; live, at 1600x900, it didn't: then the
        // screen is read as a scene, and tapped at its green button.)
        let at = story(&fixture("worker_level_up_big_hud_960x540"))
            .expect("read as a scene to tap through");
        assert!(near(at, (662, 472), 20), "{at:?}");
        let r = at_big("worker_level_up_big_hud_960x540");
        let at = r.button(Button::Continue).or(r.more).unwrap();
        assert!(near(px_of(&r, at), (1104, 786), 30), "{:?}", px_of(&r, at));
        // A scene with nothing to press is still tapped in the middle.
        let gift = Image {
            w: 600,
            h: 338,
            px: (0..600 * 338)
                .map(|i| {
                    let y = i / 600;
                    if (20..318).contains(&y) {
                        [90, 60, 40]
                    } else {
                        [0; 3]
                    }
                })
                .collect(),
        };
        assert_eq!(story(&gift), Some((300, 169)));
    }

    #[test]
    fn never_taps_the_kings_crown_token_whose_vaults_sell_for_real_money() {
        // Live, v0.4.4 in testing: three Steam purchase windows ($29.99) in a minute. The King's
        // customer shows a crown token; tapping it opens "THE KING'S VAULTS", packs for real
        // money, the $29.99 one drawn right where the bubble was. His bubble is no customer.
        for (name, at) in [
            ("shop_kings_vault_bubble_big_hud_960x540", (1132, 738)),
            ("shop_big_hud_960x540", (895, 283)),
            // (v0.4.5: still told apart from boots shaded blue with orange cuffs.)
            ("shop_kings_token_counter_big_hud_960x540", (685, 264)),
        ] {
            let r = at_big(name);
            assert!(
                !r.bubbles.iter().any(|b| near(px_of(&r, b.center), at, 40)),
                "{name}: {:?}",
                r.bubbles
            );
            let mut b = real_brain(Settings::default());
            let t = Instant::now();
            for n in 0..20 {
                if let Action::Click { at: tap, why, .. } =
                    b.decide(&r, t + Duration::from_secs(4 * n))
                {
                    assert!(!near(px_of(&r, tap), at, 60), "{name}: {why}");
                    b.clicked(tap, t + Duration::from_secs(4 * n));
                }
            }
        }
        // Half hidden by the crafting bar (found by its paper), the crown may not show: its teal
        // is enough there.
        let mut covered = fixture("shop_kings_vault_bubble_big_hud_960x540");
        for y in 444..540 {
            for x in 600..760 {
                covered.px[y * 960 + x] = [40, 30, 50];
            }
        }
        let r = Library::get().read(&Canvas::with_hud(covered, vision::HUD_SIZES[1]));
        assert!(
            !r.bubbles
                .iter()
                .any(|b| near(px_of(&r, b.center), (1132, 738), 60)),
            "{:?}",
            r.bubbles
        );
        // Nor does anything else lead there: a tutorial arrow pointing at it is not followed.
        let mut r = at_big("shop_kings_vault_bubble_big_hud_960x540");
        let token = r.no_tap.first().copied().expect("the token's spot");
        let (cx, cy) = token.center();
        r.arrow = Some(vision::Arrow {
            tip: (cx, cy - 45),
            dir: Dir::Down,
            score: 1.0,
        });
        let mut b = real_brain(Settings::default());
        let t = Instant::now();
        for n in 0..10 {
            if let Action::Click { at: tap, why, .. } = b.decide(&r, t + Duration::from_secs(4 * n))
            {
                assert!(!token.pad(4).contains(tap.0, tap.1), "{why}");
                b.clicked(tap, t + Duration::from_secs(4 * n));
            }
        }
        // Its vaults, if they open, are closed by their X and nothing else.
        let r = at_big("kings_vaults_big_hud_960x540");
        assert_eq!(r.buttons.len(), 1, "{:?}", r.buttons);
        let (tap, why) = clicked(real_brain(Settings::default()).decide(&r, Instant::now()));
        assert!(near(px_of(&r, tap), (1141, 248), 25), "{tap:?} {why}");
    }

    #[test]
    fn serves_a_customer_whose_boots_look_a_little_like_the_crown_token() {
        // Live, v0.4.5 in testing: black boots shaded blue with orange cuffs passed for the
        // coin's teal and the crown's gold, and the customer was left waiting for minutes.
        let r = at_big("shop_boots_bubble_big_hud_960x540");
        assert!(r.no_tap.is_empty(), "{:?}", r.no_tap);
        assert!(
            r.bubbles
                .iter()
                .any(|b| near(px_of(&r, b.center), (501, 336), 40)),
            "{:?}",
            r.bubbles
        );
        let mut b = real_brain(Settings::default());
        let t = Instant::now();
        // (The shopkeeper's gift bubble beside it doesn't react to taps, as live.)
        let mut taps = vec![];
        for n in 0..16 {
            let now = t + Duration::from_secs(4 * n);
            if let Action::Click { at, why, .. } = b.decide(&r, now) {
                taps.push((px_of(&r, at), why));
                b.clicked(at, now);
                b.no_reaction(at, now + Duration::from_secs(2));
            }
        }
        assert!(
            taps.iter().any(|(at, _)| near(*at, (501, 336), 40)),
            "{taps:?}"
        );
    }

    #[test]
    fn continues_past_a_workers_level_up_as_captured_live() {
        // Live, v0.4.4 in testing, at 1600x900: its Continue matched no button picture, and the
        // screen was tapped past (at its top) until the game was restarted. Its green button
        // reads "Continue" under the "LEVEL UP!": that is tapped.
        let r = at_big("worker_level_up_live_big_hud_1600x900");
        let (tap, why) = clicked(real_brain(Settings::default()).decide(&r, Instant::now()));
        assert!(near(px_of(&r, tap), (1104, 786), 30), "{tap:?} {why}");
        // The shop's own level up (v0.4.5 in testing, level 32): its "LEVEL UP!" is gold, not
        // white, and it was tapped past for two minutes until the game was restarted.
        let r = at_big("shop_level_up_big_hud_960x540");
        let (tap, why) = clicked(real_brain(Settings::default()).decide(&r, Instant::now()));
        assert!(near(px_of(&r, tap), (1096, 778), 30), "{tap:?} {why}");
    }

    #[test]
    fn never_taps_a_green_button_on_a_scene_unless_it_is_a_level_ups_continue() {
        // While testing v0.4.4 a Steam purchase window ($29.99) opened over the game. Real-money
        // offers are big green buttons ("Subscribe Now! $9.99/1 month"), like a level up's
        // Continue: a letterboxed screen's green button is tapped only if it is the only one,
        // reads "Continue" and sits under the big white "LEVEL UP!"; a screen with any other
        // green button gets no tap at all.
        let level_up = fixture("worker_level_up_big_hud_960x540");
        assert!(story(&level_up).is_some());
        // The same screen with the button's word painted out: a green button that may be a
        // price.
        let mut blank = level_up.clone();
        for y in 452..492 {
            for x in 580..745 {
                blank.px[y * 960 + x] = [40, 230, 90];
            }
        }
        assert_eq!(story(&blank), None);
        // A dungeon's level up (after a quest): one Continue in the middle under the big white
        // "LEVEL UP!".
        let dungeon = fixture("dungeon_level_up_960x540");
        let at = story(&dungeon).expect("the dungeon's Continue");
        assert!(near(at, (480, 477), 20), "{at:?}");
        // Without that title, the same button is left alone.
        let mut untitled = dungeon.clone();
        for y in 40..160 {
            for x in 250..710 {
                untitled.px[y * 960 + x] = [60, 60, 70];
            }
        }
        assert_eq!(story(&untitled), None);
        // With the title, but the store's "Subscribe Now! $9.99/1 month" on its button instead.
        let store = fixture("store_offers_big_hud_960x540");
        let mut priced = dungeon.clone();
        for y in 0..57 {
            for x in 0..186 {
                priced.px[(450 + y) * 960 + 387 + x] = store.px[(393 + y) * 960 + 78 + x];
            }
        }
        assert_eq!(story(&priced), None);
        // The bot gets past the real one (live, v0.4.4 in testing: after a quest came back).
        let r = at_big("dungeon_level_up_960x540");
        let (tap, why) = clicked(real_brain(Settings::default()).decide(&r, Instant::now()));
        assert!(near(px_of(&r, tap), (800, 795), 40), "{tap:?} {why}");
        // A scene with a green button and nothing else (an offer, letterboxed): nothing.
        let offer = Image {
            w: 600,
            h: 338,
            px: (0..600 * 338)
                .map(|i| {
                    let (x, y) = (i % 600, i / 600);
                    if !(20..318).contains(&y) {
                        [0; 3]
                    } else if (230..370).contains(&x) && (240..275).contains(&y) {
                        [40, 230, 90]
                    } else {
                        [90, 60, 40]
                    }
                })
                .collect(),
        };
        assert_eq!(story(&offer), None);
        // Nor with purple artwork above its button, or a white header where the title goes.
        let mut art = offer.clone();
        for y in 200..220 {
            for x in 290..310 {
                art.px[y * 600 + x] = [190, 60, 170];
            }
        }
        for y in 40..80 {
            for x in 220..380 {
                art.px[y * 600 + x] = [255; 3];
            }
        }
        assert_eq!(story(&art), None);
        // The store's offers (real money, big green buttons) are closed by their X, never
        // pressed.
        let r = at_big("store_offers_big_hud_960x540");
        assert_eq!(r.more, None, "{r:?}");
        for (b, at) in &r.buttons {
            assert_eq!(*b, Button::Close, "{b:?} at {at:?}");
        }
    }

    #[test]
    fn leaves_the_pet_screen_by_its_back_button() {
        let r = at_big("pet_view_big_hud_960x540");
        assert!(r.pet, "{:?}", r.seen);
        // The building's green upgrade arrow behind the pet is no tutorial arrow to follow.
        assert!(r.arrow.is_none(), "{:?}", r.arrow);
        let back = r.button(Button::Back).expect("Back");
        assert!(
            near(px_of(&r, back), (1040, 805), 30),
            "{:?}",
            px_of(&r, back)
        );
        let (at, why) = clicked(real_brain(Settings::default()).decide(&r, Instant::now()));
        assert!(why.contains("pet"), "{why}");
        assert_eq!(at, back);
    }

    #[test]
    fn leaves_the_pet_alone_once_a_customer_bubble_turned_out_to_be_it() {
        let shop = read("shop_958x1000.png");
        let pet = at_big("pet_view_big_hud_960x540");
        let t0 = Instant::now();
        let mut b = real_brain(Settings::default());
        let (first, why) = clicked(b.decide(&shop, t0));
        assert!(why.contains("customer"), "{why}");
        let (_, why) = clicked(b.decide(&pet, t0 + Duration::from_secs(2)));
        assert!(why.contains("pet"), "{why}");
        b.reacted(first);
        // Like any bubble that opened something else, left alone for a while (not for long:
        // a real customer may stand there next).
        let a = b.decide(&shop, t0 + Duration::from_secs(60));
        if let Action::Click { at, .. } = a {
            assert!(!near(at, first, 30), "tapped it again at once");
        }
    }

    #[test]
    fn continues_past_a_heros_level_up() {
        // Its Continue sits low (below the middle two thirds), under a letterboxed scene that
        // was taken for a story to tap through.
        let r = at_big("hero_level_up_big_hud_960x540");
        let go = r.button(Button::Continue).expect("Continue");
        assert!(near(px_of(&r, go), (1142, 788), 30), "{:?}", px_of(&r, go));
        let (at, why) = clicked(real_brain(Settings::default()).decide(&r, Instant::now()));
        assert_eq!(at, go, "{why}");
        assert!(why.contains("reward"), "{why}");
    }

    #[test]
    fn backs_out_of_a_screen_where_only_a_back_button_is_known() {
        // The pet screen with its Feed button painted over: nothing on it is known but Back. It
        // stays an unknown screen (so the bot still taps past it and restarts if that fails),
        // whose Back is tried first.
        let mut img = fixture("pet_view_big_hud_960x540");
        for y in 420..540 {
            for x in 850..960 {
                img.px[y * 960 + x] = [120, 60, 30];
            }
        }
        let r = Library::get().read(&Canvas::with_hud(img, vision::HUD_SIZES[1]));
        assert!(!r.pet && !r.recognized(), "{:?}", r.buttons);
        let back = r.back_out.expect("Back");
        assert!(
            near(px_of(&r, back), (1040, 805), 30),
            "{:?}",
            px_of(&r, back)
        );
        let t0 = Instant::now();
        let s = |n: u64| t0 + Duration::from_secs(n);
        let mut b = real_brain(Settings::default());
        assert!(matches!(b.decide(&r, t0), Action::Wait(_)));
        let (at, why) = clicked(b.decide(&r, s(9)));
        assert_eq!(at, back);
        assert!(why.contains("Back"), "{why}");
        // It did nothing: tap past the screen while it cools down (the two take turns), and
        // restart the game in the end.
        b.clicked(at, s(9));
        let (at, why) = clicked(b.decide(&r, s(12)));
        assert_ne!(at, back);
        assert!(why.contains("Tapping past"), "{why}");
        assert!(b.wants_restart(s(121)));
    }

    /// What v0.3.0 read on every screenshot (`name hud | buttons`, sorted), so the new screens'
    /// buttons can't have changed what the bot sees anywhere else.
    const V030_BUTTONS: &str = "\
city_958x1000 1 | Complete@385,125 Market@453,904 Quest@854,828 Shop@333,906
city_958x1000 1.6 |
city_market_1280x673 1 | Complete@477,113 Market@142,475 Quest@902,474 Shop@29,475
city_market_1280x673 1.6 |
craft_menu_1280x673 1 | Close@941,61 CraftAgain@52,364
craft_menu_1280x673 1.6 | Close@588,38
craft_ready_1280x673 1 | City@29,475 CollectCraft@846,477 Craft@909,476 Design@252,482 Goals@142,480
craft_ready_1280x673 1.6 |
craft_ready_pulse_1280x673 1 | City@29,475 CollectCraft@846,477 Craft@909,476 Design@252,482 Goals@142,480
craft_ready_pulse_1280x673 1.6 |
craft_running_1280x673 1 | City@29,475 Craft@909,476 Design@252,482 Goals@142,480
craft_running_1280x673 1.6 |
crafts_ready_960x540 1 | City@29,507 CollectCraft@840,511 Craft@902,508 Design@250,514 Goals@141,512
crafts_ready_960x540 1.6 |
dialog_1280x673 1 |
dialog_1280x673 1.6 |
furniture_960x540 1 | Back@864,507
furniture_960x540 1.6 |
gift_960x540 1 | Accept@611,347 Refuse@316,346
gift_960x540 1.6 |
inventory_1600x900 1 | Close@934,61 OfferItem@52,431
inventory_1600x900 1.6 |
item_received_960x540 1 | Continue@480,510
item_received_960x540 1.6 |
market_1280x673 1 | Close@613,150 ExpandPlot@383,248 MarketSlot@383,329
market_1280x673 1.6 |
pass_popup_1280x673 1 | Close@670,145
pass_popup_1280x673 1.6 | Close@419,90
refuse_warning_1600x900 1 | ConfirmRefuse@544,338
refuse_warning_1600x900 1.6 |
reward_960x540 1 | Continue@480,506
reward_960x540 1.6 |
story_960x540 1 |
story_960x540 1.6 |
sell_1280x673 1 | Discount@610,209 Refuse@318,319 Sell@605,319 Surcharge@639,263
sell_1280x673 1.6 |
sell_discounted_1280x673 1 | Refuse@318,319 Sell@605,319
sell_discounted_1280x673 1.6 |
sell_out_of_stock_1280x673 1 | Refuse@318,319
sell_out_of_stock_1280x673 1.6 |
shop_958x1000 1 | City@333,906 Craft@861,830 Design@571,911 Goals@452,909
shop_958x1000 1.6 |
shop_big_hud_960x540 1 |
shop_big_hud_960x540 1.6 | City@29,305 Craft@542,306 Design@250,312 Goals@141,310
offer_warning_big_hud_960x540 1 |
offer_warning_big_hud_960x540 1.6 | ConfirmRefuse@364,237
offer_big_hud_960x540 1 |
offer_big_hud_960x540 1.6 | Refuse@136,245
guild_gift_big_hud_960x540 1 |
guild_gift_big_hud_960x540 1.6 | GiftConfirm@300,274
guild_gift_finish_big_hud_960x540 1 |
guild_gift_finish_big_hud_960x540 1.6 | GiftConfirm@300,274
masterpiece_big_hud_960x540 1 |
masterpiece_big_hud_960x540 1.6 | Masterpiece@225,301
upgrade_rack_big_hud_960x540 1 |
upgrade_rack_big_hud_960x540 1.6 | Close@571,58 UpgradeGold@371,282 UpgradeNext@243,171
upgrade_bin_big_hud_960x540 1 |
upgrade_bin_big_hud_960x540 1.6 | Close@571,58 UpgradeGold@371,282 UpgradeNext@243,171
expand_shop_big_hud_960x540 1 |
expand_shop_big_hud_960x540 1.6 | Close@429,85 ExpandGold@231,258 GoBack@300,304
upgrade_busy_big_hud_960x540 1 |
upgrade_busy_big_hud_960x540 1.6 | Close@429,108
upgrade_running_big_hud_960x540 1 |
upgrade_running_big_hud_960x540 1.6 | Close@449,57
upgrade_finished_big_hud_960x540 1 |
upgrade_finished_big_hud_960x540 1.6 | Continue@300,308
upgrade_complete_shop_big_hud_960x540 1 |
upgrade_complete_shop_big_hud_960x540 1.6 | City@29,305 CollectCraft@480,309 Craft@542,306 Design@250,312 FurnitureComplete@304,84 Goals@141,310
design_big_hud_960x540 1 |
design_big_hud_960x540 1.6 | DesignDone@301,304 EditShop@566,313
edit_shop_big_hud_960x540 1 |
edit_shop_big_hud_960x540 1.6 | ExpandPlot@203,120 GoBack@300,304
furniture_bar_big_hud_960x540 1 |
furniture_bar_big_hud_960x540 1.6 | Back@323,305 FurnitureUpgrade@444,303
game_menu_big_hud_960x540 1 |
game_menu_big_hud_960x540 1.6 | MenuClose@575,18
quest_explore_big_hud_960x540 1 |
quest_explore_big_hud_960x540 1.6 | Close@583,21 Explore@469,297
sell_arrows_big_hud_960x540 1 |
sell_arrows_big_hud_960x540 1.6 | Refuse@137,245
pet_view_big_hud_960x540 1 |
pet_view_big_hud_960x540 1.6 |
hero_level_up_big_hud_960x540 1 |
hero_level_up_big_hud_960x540 1.6 |
steam_error_960x540 1 |
steam_error_960x540 1.6 | Close@429,108
tutorial_1280x720 1 | City@29,507 Craft@902,508 Design@250,514 Goals@141,512
tutorial_1280x720 1.6 |
achievements_960x540 1 | ClaimReward@379,255 Close@625,160
achievements_960x540 1.6 |
building_invest_960x540 1 | Close@751,163
building_invest_960x540 1.6 |
building_levelup_960x540 1 | Continue@594,396
building_levelup_960x540 1.6 |
city_quest_ready_960x540 1 | CollectQuest@840,511 Market@141,507 Shop@29,507
city_quest_ready_960x540 1.6 |
goals_claim_960x540 1 | ClaimReward@384,238 Close@607,156
goals_claim_960x540 1.6 |
market_create_960x540 1 | Close@614,163 CreateOffer@415,227
market_create_960x540 1.6 |
offer_confirm_960x540 1 | Close@614,163 Confirm@543,378
offer_confirm_960x540 1.6 |
offer_items_960x540 1 | Close@934,61 OfferItem@52,431
offer_items_960x540 1.6 |
offer_quantity_960x540 1 | Close@614,163 Next@543,378
offer_quantity_960x540 1.6 |
quest_areas_960x540 1 | Close@934,61 QuestArea@262,433
quest_areas_960x540 1.6 |
quest_battle_960x540 1 | SkipBattle@907,519
quest_battle_960x540 1.6 |
quest_loot_960x540 1 | CollectLoot@407,404
quest_loot_960x540 1.6 |
quest_team_960x540 1 | Close@763,123 Explore@649,398
quest_team_960x540 1.6 |
title_acquired_960x540 1 | Continue@550,403 Continue@552,403
title_acquired_960x540 1.6 |
trade_slot_purchase_960x540 1 | Close@609,209
trade_slot_purchase_960x540 1.6 |
big_hud_960x540 1 |
big_hud_960x540 1.6 | City@29,305
worker_levelup_960x540 1 | Continue@595,397
worker_levelup_960x540 1.6 |
market_trade_done_960x540 1 | Close@609,167 CollectMarket@455,289 ExpandPlot@380,264
market_trade_done_960x540 1.6 |
sell_hero_960x540 1 | Refuse@316,346 Sell@601,346
sell_hero_960x540 1.6 |
missing_requirements_960x540 1 | Close@609,192
missing_requirements_960x540 1.6 |
";

    #[test]
    fn the_new_screens_change_nothing_the_bot_saw_before() {
        // Every screenshot reads the same buttons as in v0.3.0 at both HUD sizes, except the
        // ones v0.3.1 learned to get out of and v0.4.0's market requests. And none but the
        // pet's reads as the pet's.
        let changed = [
            // v0.4.2: the card to craft is the highest tier there is everything for (Studded Armor,
            // 4), no longer the first.
            ("craft_menu_1280x673 1", "Close@941,61 CraftAgain@258,364"),
            ("pet_view_big_hud_960x540 1.6", "Back@390,304"),
            ("hero_level_up_big_hud_960x540 1.6", "Continue@429,295"),
            ("steam_error_960x540 1", "Retry@480,378"),
            ("steam_error_960x540 1.6", "Close@429,108 Retry@300,236"),
            // v0.4.0: the market's Requests tab, and its new screens (nothing at the usual
            // HUD size: they were captured at the larger one).
            (
                "market_1280x673 1",
                "AddSlot@383,248 Close@613,150 MarketSlot@383,329 OffersTab@469,185 RequestsTab@530,185",
            ),
            (
                "market_trade_done_960x540 1",
                "AddSlot@380,264 Close@609,167 CollectMarket@455,289 OffersTab@465,202 \
                 RequestsTab@526,202",
            ),
            // v0.4.0: offers and trade slots: the quantity step's arrows (placed from its Next),
            // and Trade Slot Purchase's gold button (never the gem one).
            (
                "offer_quantity_960x540 1",
                "Close@614,163 Next@543,378 OfferLess@397,333 OfferMax@593,333 OfferMore@562,333",
            ),
            (
                "trade_slot_purchase_960x540 1",
                "Close@609,209 SlotGold@416,337",
            ),
        ];
        let new_screens = [
            (
                "buy_offer_gems_big_hud_960x540 1.6",
                "BuyGems@364,278 BuyGold@237,278 Close@432,67",
            ),
            (
                "fulfill_lowball_big_hud_960x540 1.6",
                "Close@432,67 FillRequest@237,278",
            ),
            (
                "fulfill_request_big_hud_960x540 1.6",
                "Close@432,67 FillRequest@237,278",
            ),
            (
                "market_collect_big_hud_960x540 1.6",
                "AddSlot@200,163 Close@429,66 CollectMarket@202,270 OffersTab@285,101 \
                 RequestsTab@346,101",
            ),
            // (With the Your Listings tab the bot goes back to before leaving.)
            (
                "market_requests_again_big_hud_960x540 1.6",
                "Close@429,66 ListingsTab@193,101 OffersTab@253,100",
            ),
            (
                "market_requests_big_hud_960x540 1.6",
                "Close@429,66 ListingsTab@193,101 OffersTab@253,100",
            ),
            // (M1: offers and trade slots.)
            (
                "create_listing_big_hud_960x540 1.6",
                "Close@434,62 CreateOffer@235,126",
            ),
            (
                "market_listings_big_hud_960x540 1.6",
                "AddSlot@200,163 Close@429,66 CollectMarket@202,270 MarketSlot@273,162 \
                 OffersTab@285,101 RequestsTab@346,101",
            ),
            (
                "offer_duration_48h_big_hud_960x540 1.6",
                "Close@434,62 Next@363,277 OfferLess@217,232 OfferMore@382,232",
            ),
            (
                "offer_duration_big_hud_960x540 1.6",
                "Close@434,62 Next@363,277 OfferLess@217,232 OfferMore@382,232",
            ),
            (
                "offer_picker_big_hud_960x540 1.6",
                "Close@574,61 OfferItem@52,229",
            ),
            (
                "offer_price_big_hud_960x540 1.6",
                "Close@434,62 Next@363,277 OfferLess@217,232 OfferMax@413,232 OfferMore@382,232",
            ),
            (
                "offer_price_up_big_hud_960x540 1.6",
                "Close@434,62 Next@363,277 OfferLess@217,232 OfferMax@413,232 OfferMore@382,232",
            ),
            (
                "offer_quantity_big_hud_960x540 1.6",
                "Close@434,62 Next@363,277 OfferLess@217,232 OfferMax@413,232 OfferMore@382,232",
            ),
            (
                "offer_quantity_max_big_hud_960x540 1.6",
                "Close@434,62 Next@363,277 OfferLess@217,232 OfferMax@413,232 OfferMore@382,232",
            ),
            (
                "slot_purchase_big_hud_960x540 1.6",
                "Close@429,108 SlotGold@236,236",
            ),
            // The offer's summary and a quest's loot, at the large HUD.
            (
                "offer_summary_big_hud_960x540 1.6",
                "Close@434,62 Confirm@363,277",
            ),
            ("quest_complete_big_hud_960x540 1.6", "CollectLoot@227,303"),
            ("page_unlocked_big_hud_960x540 1.6", "Continue@363,307"),
            // v0.4.1: the camera off the counter (on a finished expansion, its smaller
            // "COMPLETE" now seen) and on it, and a trunk's upgrade dialog.
            (
                "camera_off_counter_big_hud_960x540 1.6",
                "City@29,305 Craft@542,306 Design@250,312 FurnitureComplete@318,133 Goals@141,310",
            ),
            (
                "camera_on_counter_big_hud_960x540 1.6",
                "City@29,305 Craft@542,306 Design@250,312 Goals@141,310",
            ),
            (
                "upgrade_trunk_big_hud_960x540 1.6",
                "Close@571,58 UpgradeGold@371,282 UpgradeNext@243,171",
            ),
            // A furniture upgrade still going: its tag (arrow, timer) is no "COMPLETE".
            (
                "upgrade_in_progress_big_hud_960x540 1.6",
                "City@29,305 Craft@542,306 Design@250,312 Goals@141,310",
            ),
            // v0.4.2: crafting at the large HUD; the menu on every category, the best card there
            // is everything for (none on Recent).
            (
                "craft_slots_free_big_hud_960x540 1.6",
                "City@29,305 Craft@542,306 Design@250,312 Goals@141,310",
            ),
            ("craft_recent_big_hud_960x540 1.6", "Close@574,61"),
            (
                "craft_swords_big_hud_960x540 1.6",
                "Close@574,61 CraftAgain@464,194",
            ),
            (
                "craft_heavy_armor_big_hud_960x540 1.6",
                "Close@574,61 CraftAgain@258,194",
            ),
            (
                "craft_medicine_big_hud_960x540 1.6",
                "Close@574,61 CraftAgain@258,194",
            ),
            (
                "craft_notice_big_hud_960x540 1.6",
                "City@29,305 Craft@542,306",
            ),
            (
                "craft_locked_big_hud_960x540 1.6",
                "Close@574,61 CraftAgain@155,194",
            ),
            ("worker_level_up_big_hud_960x540 1.6", "Continue@413,296"),
            // v0.4.4: customers queued under the crafting slots, and what their bubbles open.
            (
                "shop_customers_under_bar_big_hud_960x540 1.6",
                "City@29,305 CollectCraft@480,309 Craft@542,306 Design@250,312 FurnitureComplete@302,140 Goals@141,310",
            ),
            (
                "shop_counter_low_big_hud_960x540 1.6",
                "City@29,305 CollectCraft@480,309 Craft@542,306 Design@250,312 FurnitureComplete@302,140 Goals@141,310",
            ),
            (
                "shop_zoomed_in_big_hud_960x540 1.6",
                "City@29,305 Craft@542,306 Design@250,312 FurnitureComplete@303,119 Goals@141,310",
            ),
            (
                "after_sale_big_hud_960x540 1.6",
                "City@29,305 CollectCraft@480,309 Craft@542,306 Design@250,312 FurnitureComplete@302,140 Goals@141,310",
            ),
            // A Steam purchase window: nothing the bot would press (the loop closes the game).
            ("steam_purchase_960x540 1.6", ""),
            ("store_offers_big_hud_960x540 1.6", "Close@579,22"),
            // A quest's battle and the city dimming before it: nothing to press.
            ("quest_battle_ice_cave_960x540 1.6", ""),
            ("city_dimming_960x540 1.6", ""),
            ("dungeon_level_up_960x540 1.6", "Continue@298,298"),
            // The King's crown token (no customer: left out of the bubbles), his vaults, and a
            // worker's level up live at 1600x900 (no button read: tapped as a scene).
            (
                "shop_kings_vault_bubble_big_hud_960x540 1.6",
                "City@29,305 CollectCraft@480,309 Craft@542,306 Design@250,312 FurnitureComplete@303,119 Goals@141,310",
            ),
            ("kings_vaults_big_hud_960x540 1.6", "Close@428,93"),
            ("worker_level_up_live_big_hud_1600x900 1.6", ""),
            (
                "gift_offer_big_hud_960x540 1.6",
                "Accept@431,246 Refuse@136,245",
            ),
            (
                "helper_offer_big_hud_960x540 1.6",
                "Accept@431,246 Refuse@136,245",
            ),
            // (A tap anywhere opens the gift; a story line waits for a tap: `more`, no button.)
            ("gift_open_big_hud_960x540 1.6", ""),
            ("story_big_hud_960x540 1.6", ""),
            (
                "sell_gambeson_big_hud_960x540 1.6",
                "Discount@426,136 Refuse@136,245 Sell@420,245 Surcharge@454,189",
            ),
            (
                "refuse_warning_big_hud_960x540 1.6",
                "ConfirmRefuse@364,237",
            ),
            // v0.4.4: "Finish it before starting a new one." (only its No), and four finished
            // crafts.
            ("finish_first_big_hud_960x540 1.6", "FinishFirstNo@236,237"),
            (
                "crafts_ready_big_hud_960x540 1.6",
                "City@29,305 CollectCraft@480,308 Craft@542,306 Design@250,312 Goals@141,310",
            ),
            // v0.4.5: parties back from quests, read along their row left of Quest.
            (
                "city_quests_ready_big_hud_960x540 1.6",
                "CollectQuest@370,309 Market@141,305 Shop@29,305",
            ),
            // v0.4.5: a customer asking for boots (no crown token).
            (
                "shop_boots_bubble_big_hud_960x540 1.6",
                "City@29,305 Craft@542,306 Design@250,312 FurnitureComplete@182,40 Goals@141,310",
            ),
            // v0.4.5: the shop's own "LEVEL UP!" (its Continue is read as the scene's tap).
            ("shop_level_up_big_hud_960x540 1.6", ""),
            // v0.4.5: the King's crown token over the counter (no button), four crafts Ready.
            (
                "shop_kings_token_counter_big_hud_960x540 1.6",
                "City@29,305 CollectCraft@480,309 Craft@542,306 Design@250,312 \
                 FurnitureComplete@215,33 Goals@141,310",
            ),
            // v0.5.0: the market's Offers tab (also beside the other two, from v0.4.0's
            // screens on), its Buy From Market dialog (both prices, the gem one pressed only
            // when the gem settings allow it), and expired offers put up again.
            (
                "market_offers_big_hud_960x540 1.6",
                "Close@429,66 ListingsTab@193,101 RequestsTab@346,101",
            ),
            (
                "buy_cheap_big_hud_960x540 1.6",
                "BuyGems@364,278 BuyGold@237,278 Close@432,67",
            ),
            (
                "buy_dear_big_hud_960x540 1.6",
                "BuyGems@364,278 BuyGold@237,278 Close@432,67",
            ),
            (
                "buy_full_big_hud_960x540 1.6",
                "BuyGems@364,278 BuyGold@237,278 Close@432,67",
            ),
            (
                "market_expired_big_hud_960x540 1.6",
                "AddSlot@200,163 Close@429,66 Expired@272,188 OffersTab@285,101 RequestsTab@346,101",
            ),
            (
                "offer_expired_big_hud_960x540 1.6",
                "Close@430,76 Relist@363,268",
            ),
            ("offer_relisted_big_hud_960x540 1.6", "Close@430,76"),
            (
                "craft_begun_big_hud_960x540 1.6",
                "Close@574,61 CraftAgain@155,194",
            ),
            // v0.5.1: an NPC's dialog, its first line and its next (no button: its marker is
            // read as `more`).
            ("dialog_line_one_big_hud_960x540 1.6", ""),
            ("dialog_line_two_big_hud_960x540 1.6", ""),
        ];
        let mut want: std::collections::BTreeMap<String, String> = V030_BUTTONS
            .lines()
            .map(|l| {
                let (k, v) = l.split_once(" |").unwrap();
                (k.to_string(), v.trim().to_string())
            })
            .collect();
        for (k, v) in changed {
            assert!(want.insert(k.to_string(), v.to_string()).is_some(), "{k}");
        }
        for (k, v) in new_screens {
            let name = k.split(' ').next().unwrap_or_default();
            want.insert(format!("{name} 1"), String::new());
            assert!(want.insert(k.to_string(), v.to_string()).is_none(), "{k}");
        }
        let mut names: Vec<&str> = SCREENS
            .iter()
            .map(|s| s.0)
            .chain(PIECES.iter().map(|p| p.0))
            .collect();
        names.dedup();
        let mut got = std::collections::BTreeMap::new();
        for name in names {
            for hud in vision::HUD_SIZES {
                let r = read_hud(name, hud).clone();
                let pet = name.starts_with("pet_view") && hud > 1.0;
                assert_eq!(r.pet, pet, "{name} at {hud}");
                let mut buttons: Vec<String> = r
                    .buttons
                    .iter()
                    .map(|(b, p)| format!("{b:?}@{},{}", p.0, p.1))
                    .collect();
                buttons.sort();
                got.insert(format!("{name} {hud}"), buttons.join(" "));
            }
        }
        let diffs: Vec<String> = want
            .iter()
            .filter(|(k, v)| got.get(*k) != Some(*v))
            .map(|(k, v)| format!("{k}: was {v:?}, now {:?}", got.get(k)))
            .chain(
                got.keys()
                    .filter(|k| !want.contains_key(*k))
                    .map(|k| format!("{k}: new, {:?}", got[k])),
            )
            .collect();
        assert!(diffs.is_empty(), "{}", diffs.join("\n"));
    }

    #[test]
    fn retries_the_steam_sign_in_instead_of_closing_its_error() {
        // Read at either HUD size (whichever the bot was using when the game restarted).
        for hud in vision::HUD_SIZES {
            let r = read_hud("steam_error_960x540", hud).clone();
            let retry = r.button(Button::Retry).expect("Retry");
            assert!(
                near(px_of(&r, retry), (800, 630), 30),
                "{hud}: {:?}",
                px_of(&r, retry)
            );
            let t0 = Instant::now();
            let mut b = real_brain(Settings::default());
            let (at, why) = clicked(b.decide(&r, t0));
            assert_eq!(at, retry, "{hud}: {why}");
            assert!(why.contains("Retry"), "{why}");
            // The error came straight back: not the X, and not again at once.
            b.clicked(at, t0);
            b.reacted(at);
            let a = b.decide(&r, t0 + Duration::from_secs(5));
            assert!(
                matches!(&a, Action::Wait(w) if w.contains("Steam")),
                "{a:?}"
            );
            let (again, _) = clicked(b.decide(&r, t0 + Duration::from_secs(31)));
            assert_eq!(again, retry);
        }
    }

    #[test]
    fn retry_is_only_the_steam_errors() {
        let names = SCREENS
            .iter()
            .map(|s| s.0)
            .chain(PIECES.iter().map(|p| p.0));
        for name in names.filter(|n| !n.starts_with("steam_error")) {
            for hud in vision::HUD_SIZES {
                let r = read_hud(name, hud).clone();
                assert!(r.button(Button::Retry).is_none(), "{name} at {hud}");
            }
        }
    }

    #[test]
    fn a_steam_window_that_keeps_coming_back_doesnt_restart_the_game_forever() {
        use coinkeeper::bot::{PURCHASE_CLOSES_WITHIN, PurchaseCloses};
        let t0 = Instant::now();
        let s = |n: u64| t0 + Duration::from_secs(n);
        let mut p = PurchaseCloses::default();
        assert!(p.allow(s(0)));
        assert!(p.allow(s(30)));
        // A third time within the window: wait for the player instead of closing again.
        assert!(!p.allow(s(60)));
        assert!(!p.allow(s(300)));
        // Long after the first close, one more is allowed.
        assert!(p.allow(t0 + PURCHASE_CLOSES_WITHIN + Duration::from_secs(1)));
    }

    #[test]
    fn a_restart_that_gets_nothing_done_waits_longer_each_time() {
        use coinkeeper::bot::{RESTART_HOLD_FIRST, RESTART_HOLD_MAX, Restarts};
        let thumb = |name: &str| {
            let img = fixture(name);
            Thumb::new(&Frame {
                width: img.w,
                height: img.h,
                rgba: img
                    .px
                    .iter()
                    .flat_map(|p| [p[0], p[1], p[2], 255])
                    .collect(),
            })
        };
        let (pet, shop) = (
            thumb("pet_view_big_hud_960x540"),
            thumb("shop_big_hud_960x540"),
        );
        let t0 = Instant::now();
        let m = |n: u64| t0 + Duration::from_secs(n * 60);
        let mut r = Restarts::default();
        assert_eq!(r.allow(&pet, m(0)), Ok(()));
        // The game came back to the same screen: no restart every two minutes all night.
        assert_eq!(r.allow(&pet, m(2)), Err(Some(RESTART_HOLD_FIRST)));
        assert_eq!(r.allow(&pet, m(5)), Err(None));
        assert_eq!(r.allow(&pet, m(12)), Ok(()));
        assert_eq!(r.allow(&pet, m(14)), Err(Some(RESTART_HOLD_FIRST * 2)));
        assert_eq!(r.allow(&pet, m(33)), Err(None));
        assert_eq!(r.allow(&pet, m(34)), Ok(()));
        assert_eq!(r.allow(&pet, m(36)), Err(Some(RESTART_HOLD_FIRST * 4)));
        assert_eq!(r.allow(&pet, m(76)), Ok(()));
        assert_eq!(r.allow(&pet, m(78)), Err(Some(RESTART_HOLD_MAX)));
        // A new screen gets one restart of its own, even during a hold.
        let mut r = Restarts::default();
        assert_eq!(r.allow(&pet, m(0)), Ok(()));
        assert_eq!(r.allow(&shop, m(2)), Ok(()));
        let mut r = Restarts::default();
        assert_eq!(r.allow(&pet, m(0)), Ok(()));
        assert_eq!(r.allow(&pet, m(2)), Err(Some(RESTART_HOLD_FIRST)));
        assert_eq!(r.allow(&shop, m(3)), Ok(()));
        // Two screens taking turns, nothing done in between: held off all the same.
        let mut r = Restarts::default();
        assert_eq!(r.allow(&pet, m(0)), Ok(()));
        assert_eq!(r.allow(&shop, m(2)), Ok(()));
        assert_eq!(r.allow(&pet, m(4)), Err(Some(RESTART_HOLD_FIRST)));
        assert_eq!(r.allow(&shop, m(6)), Err(None));
        assert_eq!(r.allow(&pet, m(14)), Ok(()));
        assert_eq!(r.allow(&shop, m(16)), Err(Some(RESTART_HOLD_FIRST * 2)));
        // A restart for nothing done in ten minutes (which asks no one) counts like any other:
        // the screen it didn't get past holds off the other reasons to restart.
        let mut r = Restarts::default();
        r.note(&pet);
        assert_eq!(r.allow(&pet, m(2)), Err(Some(RESTART_HOLD_FIRST)));
        assert_eq!(r.allow(&shop, m(3)), Ok(()));
        // One during a hold: the hold under way spaced restarts from the one before, so the
        // next reason to restart waits a new hold from this one, not just the old hold's end.
        let mut r = Restarts::default();
        assert_eq!(r.allow(&pet, m(0)), Ok(()));
        assert_eq!(r.allow(&pet, m(2)), Err(Some(RESTART_HOLD_FIRST)));
        r.note(&pet);
        assert_eq!(r.allow(&pet, m(12)), Err(Some(RESTART_HOLD_FIRST * 2)));
        assert_eq!(r.allow(&pet, m(20)), Err(None));
        assert_eq!(r.allow(&pet, m(32)), Ok(()));
    }

    #[test]
    fn ten_minutes_with_nothing_done_restarts_the_game() {
        use coinkeeper::bot::{IDLE_LOOK_GAP, IDLE_RESTART_AFTER, NoProgress};
        assert_eq!(IDLE_RESTART_AFTER, Duration::from_secs(10 * 60));
        let on = Settings::default();
        assert!(on.stuck_restart_secs > 0);
        let shop = Reading {
            size: (960, 540),
            shop: true,
            ..Reading::default()
        };
        let t0 = Instant::now();
        let s = |n: u64| t0 + Duration::from_secs(n);
        // Looking at the game every 10 s from `from` up to `to` s, as the bot loop does: due
        // at the last look?
        let watch = |idle: &mut NoProgress, from: u64, to: u64, s_: &Settings, r: &Reading| {
            let mut due = false;
            for n in (from..=to).step_by(10) {
                due = idle.due(s(n), s_, Some(r));
            }
            due
        };
        let mut idle = NoProgress::new(t0);
        assert!(!watch(&mut idle, 0, 590, &on, &shop));
        assert!(watch(&mut idle, 600, 600, &on, &shop));
        assert!(watch(&mut idle, 610, 3_600, &on, &shop));
        // Something done (or time the bot couldn't play) starts the count over.
        idle.reset(s(3_600));
        assert!(!watch(&mut idle, 3_610, 4_190, &on, &shop));
        assert_eq!(idle.left(s(4_190)), Duration::from_secs(10));
        assert!(watch(&mut idle, 4_200, 4_200, &on, &shop));
        assert_eq!(idle.left(s(4_200)), Duration::ZERO);

        // "Restart the game if stuck" set to 0: never.
        let off = Settings {
            stuck_restart_secs: 0,
            ..Settings::default()
        };
        let mut idle = NoProgress::new(t0);
        assert!(!watch(&mut idle, 0, 7_200, &off, &shop));

        // The bot not looking for a while (the PC asleep) is no idle time: the count starts
        // over at the first look after.
        let mut idle = NoProgress::new(t0);
        assert!(!watch(&mut idle, 0, 300, &on, &shop));
        let back = 300 + IDLE_LOOK_GAP.as_secs() + 3_600;
        assert!(!watch(&mut idle, back, back + 590, &on, &shop));
        assert!(watch(&mut idle, back + 600, back + 600, &on, &shop));
        // Nor is the time before the first look.
        let mut idle = NoProgress::new(t0);
        assert!(idle.due(s(700), &on, Some(&shop)));
    }

    #[test]
    fn waiting_on_a_game_setting_is_no_idle_time() {
        use coinkeeper::bot::{IDLE_LOOK_GAP, NoProgress};
        let on = Settings::default();
        let shop = Reading {
            size: (960, 540),
            shop: true,
            ..Reading::default()
        };
        assert!(!shop.needs_setting());
        // A HUD set bigger than the bot reads, or a portrait window: only the player can fix
        // those, and restarting the game wouldn't.
        let big = Reading {
            hud_too_big: true,
            ..shop.clone()
        };
        assert!(big.needs_setting());
        let tall = Reading {
            size: (540, 960),
            ..Reading::default()
        };
        assert!(tall.too_tall() && tall.needs_setting());

        let t0 = Instant::now();
        let s = |n: u64| t0 + Duration::from_secs(n);
        for wait in [&big, &tall] {
            // An hour waiting on the setting, looking every 10 s: no restart.
            let mut idle = NoProgress::new(t0);
            for n in (0..=3_600).step_by(10) {
                assert!(!idle.due(s(n), &on, Some(wait)), "{n} s");
            }
            // Fixed: ten minutes from then on.
            for n in (3_610..4_200).step_by(10) {
                assert!(!idle.due(s(n), &on, Some(&shop)), "{n} s");
            }
            assert!(idle.due(s(4_200), &on, Some(&shop)));
            // Waiting on the setting, then the PC asleep for an hour: the first look after
            // (last having read the setting screen) restarts nothing.
            let mut idle = NoProgress::new(t0);
            assert!(!idle.due(s(10), &on, Some(wait)));
            assert!(!idle.due(s(3_610), &on, Some(wait)));
            // ... even with looks closer together than a sleep would leave.
            let mut idle = NoProgress::new(t0);
            for n in (0..=3_600).step_by(IDLE_LOOK_GAP.as_secs() as usize / 2) {
                assert!(!idle.due(s(n), &on, Some(wait)), "{n} s");
            }
        }
    }

    #[test]
    fn a_build_is_paid_for_only_if_a_fresh_frame_reads_the_same() {
        use coinkeeper::bot::{Recheck, Spend};
        use coinkeeper::types::BuildTask;
        let big = vision::HUD_SIZES[1];
        let img = fixture("upgrade_rack_big_hud_960x540");
        let r = Library::get().read(&Canvas::with_hud(img.clone(), big));
        let gold = r.gold.expect("gold");
        let frame = Frame {
            width: img.w,
            height: img.h,
            rgba: img
                .px
                .iter()
                .flat_map(|p| [p[0], p[1], p[2], 255])
                .collect(),
        };
        let at = r.button(Button::UpgradeGold).unwrap();
        let spend = |price, gold| {
            Some(Spend {
                task: BuildTask::Upgrade(Furniture::Rack),
                price,
                gold,
            })
        };
        let check = |s| Recheck::new(&frame, &r, big, at).spending(s).check(&frame);
        assert_eq!(check(spend(100_000, gold)), Ok(()));
        // Decided on a misread price, or on gold the screen doesn't show: held back.
        assert!(check(spend(12_500, gold)).unwrap_err().contains("price"));
        assert!(
            check(spend(100_000, gold * 10))
                .unwrap_err()
                .contains("gold")
        );
        assert!(
            check(spend(100_000, gold / 10))
                .unwrap_err()
                .contains("gold")
        );
    }

    #[test]
    fn prices_read_only_when_well_formed_and_plausible() {
        use vision::parse_price;
        assert_eq!(parse_price("500"), Some(500));
        assert_eq!(parse_price("2,500"), Some(2_500));
        assert_eq!(parse_price("2500"), Some(2_500));
        assert_eq!(parse_price("100,000"), Some(100_000));
        assert_eq!(parse_price("1,250,000"), Some(1_250_000));
        // Cut short, a digit lost or doubled, a stray mark: nothing.
        for bad in [
            "1,250,0",
            "1,25,000",
            "1,2500,000",
            "12500000",
            "1,250,000,",
            ",500",
            "",
            "5O0",
            "0,500",
            "50",
            "1,000,000,000,000",
        ] {
            assert_eq!(parse_price(bad), None, "{bad}");
        }
    }

    // ---- the market's requests (Large HUD) -------------------------------------------------

    #[test]
    fn reads_the_markets_requests_tab() {
        // Its highlighted cards (items the shop has), in 1600x900 pixels.
        for (name, want) in [
            ("market_requests_big_hud_960x540", [(800, 430), (1040, 620)]),
            (
                "market_requests_again_big_hud_960x540",
                [(1040, 430), (560, 620)],
            ),
        ] {
            let r = at_big(name);
            assert!(r.market && r.requests_tab, "{name}: {:?}", r.seen);
            assert_eq!(r.button(Button::RequestsTab), None, "{name}");
            let got: Vec<_> = r.request_cards.iter().map(|&p| px_of(&r, p)).collect();
            assert_eq!(got.len(), 2, "{name}: {got:?}");
            for (g, w) in got.iter().zip(want) {
                assert!(near(*g, w, 30), "{name}: {got:?}");
            }
        }
        // Your Listings: the Requests tab to switch to.
        let r = at_big("market_collect_big_hud_960x540");
        assert!(r.market && !r.requests_tab && r.request_cards.is_empty());
        let tab = r.button(Button::RequestsTab).expect("Requests tab");
        assert!(near(px_of(&r, tab), (924, 270), 20), "{:?}", px_of(&r, tab));
        // Nothing of the requests anywhere else.
        let names = SCREENS
            .iter()
            .map(|s| s.0)
            .chain(PIECES.iter().map(|p| p.0));
        for name in names.filter(|n| !n.contains("market") && !n.contains("fulfill")) {
            for hud in vision::HUD_SIZES {
                let r = read_hud(name, hud).clone();
                assert!(
                    !r.market && !r.requests_tab && r.request.is_none(),
                    "{name} at {hud}"
                );
                assert!(r.request_cards.is_empty() && r.trade_gold.is_none() && !r.trade_unread);
            }
        }
    }

    #[test]
    fn reads_long_trade_amounts_at_any_window_size() {
        // The amount is printed flush right on the card, so a longer one starts further left:
        // its "x" (which the amount must follow) used to fall outside the row read.
        // One thread per amount: the 40 full reads one after another took half a minute.
        std::thread::scope(|sc| {
            for (amount, want) in [
                ("x18k", 18_000),
                ("x8", 8),
                ("x81", 81),
                ("x1.8k", 1_800),
                ("x188k", 188_000),
                ("x18.8k", 18_800),
                ("x1.88k", 1_880),
                ("x18.18k", 18_180),
            ] {
                sc.spawn(move || {
                    let card = trade_card_showing(amount);
                    for (w, h) in [
                        (960, 540),
                        (1280, 720),
                        (1366, 768),
                        (1600, 900),
                        (1920, 1080),
                    ] {
                        let img = card.resize(w, h);
                        let r = Library::get().read(&Canvas::with_hud(img, vision::HUD_SIZES[1]));
                        assert!(
                            r.button(Button::CollectMarket).is_some(),
                            "{amount} at {w}x{h}"
                        );
                        assert_eq!(
                            (r.trade_gold, r.trade_unread),
                            (Some(want), false),
                            "{amount} at {w}x{h}"
                        );
                    }
                });
            }
        });
    }

    /// market_collect_big_hud_960x540 with its "x18k" card showing `amount` instead, built
    /// from that card's own characters ("x", "1", "8", "k", and a "." drawn in), right-aligned
    /// where the game prints it (its other card, "x378", is blacked out).
    fn trade_card_showing(amount: &str) -> Image {
        let mut img = fixture("market_collect_big_hud_960x540");
        for y in 198..320 {
            for x in 380..492 {
                img.px[y * 960 + x] = [0; 3];
            }
        }
        // Each character's columns in the card (text and outline), rows 372..400.
        let (rows, right) = (372..400usize, 355usize);
        let cols = |ch: char| match ch {
            'x' => 320..330,
            '1' => 330..336,
            '8' => 336..345,
            'k' => 345..355,
            '.' => 335..336,
            _ => panic!("no {ch:?} on the card"),
        };
        let mut band: Vec<Vec<[u8; 3]>> = Vec::new();
        for ch in amount.chars() {
            let n = if ch == '.' { 4 } else { 1 };
            for _ in 0..n {
                for x in cols(ch) {
                    band.push(rows.clone().map(|y| img.px[y * 960 + x]).collect());
                }
            }
            if ch == '.' {
                let len = band.len();
                // A 2x2 white dot on the line (rows 393 and 394).
                for col in &mut band[len - 3..len - 1] {
                    col[21..23].fill([255; 3]);
                }
            }
        }
        let x0 = right - band.len();
        // What it showed left of there: the coin's dark rim, as in the column before the "x".
        for x in 312..x0 {
            for y in rows.clone() {
                img.px[y * 960 + x] = img.px[y * 960 + 318];
            }
        }
        for (i, col) in band.iter().enumerate() {
            for (j, y) in rows.clone().enumerate() {
                img.px[y * 960 + x0 + i] = col[j];
            }
        }
        img
    }

    #[test]
    fn reads_the_gold_on_each_finished_trade() {
        // Two finished offers: "x18k" (bottom left) first...
        let r = at_big("market_collect_big_hud_960x540");
        let at = r.button(Button::CollectMarket).expect("COLLECT!");
        assert!(near(px_of(&r, at), (535, 720), 30), "{:?}", px_of(&r, at));
        assert_eq!(r.trade_gold, Some(18_000));
        // ...then, with that one collected (its card gone), "x378".
        let mut img = fixture("market_collect_big_hud_960x540");
        for y in 328..452 {
            for x in 262..378 {
                img.px[y * 960 + x] = [0; 3];
            }
        }
        let r = Library::get().read(&Canvas::with_hud(img, vision::HUD_SIZES[1]));
        let at = r.button(Button::CollectMarket).expect("COLLECT!");
        assert!(near(px_of(&r, at), (727, 500), 30), "{:?}", px_of(&r, at));
        assert_eq!((r.trade_gold, r.trade_unread), (Some(378), false));
        // A finished request of the shop's own (cyan "Requests" arrow) pays an item, not gold:
        // nothing to read, nothing missed.
        let r = read("market_trade_done_960x540");
        assert!(r.button(Button::CollectMarket).is_some());
        assert_eq!((r.trade_gold, r.trade_unread), (None, false));
        // An offer's card whose amount doesn't read (its "x" gone): missed, and said so (the
        // bot keeps a picture of it when it collects it).
        let mut img = fixture("market_collect_big_hud_960x540");
        for y in 372..400 {
            for x in 312..330 {
                img.px[y * 960 + x] = img.px[y * 960 + 318];
            }
        }
        let r = Library::get().read(&Canvas::with_hud(img, vision::HUD_SIZES[1]));
        assert!(r.button(Button::CollectMarket).is_some());
        assert_eq!((r.trade_gold, r.trade_unread), (None, true));
        use vision::parse_trade;
        assert_eq!(parse_trade("x378"), Some(378));
        assert_eq!(parse_trade("??378"), Some(378));
        assert_eq!(parse_trade("x1.5M"), Some(1_500_000));
        for bad in ["378", "x", "xk", "x3?8", "3x18k", ""] {
            assert_eq!(parse_trade(bad), None, "{bad}");
        }
    }

    #[test]
    fn reads_a_buyers_request() {
        let r = at_big("fulfill_request_big_hud_960x540");
        let deal = r.request.expect("Fulfill From Inventory");
        assert_eq!(
            (deal.gain, deal.value, deal.stock),
            (Some(5_000), Some(500), Some(23))
        );
        let gold = r.button(Button::FillRequest).expect("Gold Gain");
        assert!(
            near(px_of(&r, gold), (630, 740), 30),
            "{:?}",
            px_of(&r, gold)
        );
        assert!(!r.market);
        let r = at_big("fulfill_lowball_big_hud_960x540");
        let deal = r.request.expect("Fulfill From Inventory");
        assert_eq!(
            (deal.gain, deal.value, deal.stock),
            (Some(92), Some(270), Some(0))
        );
        // "Buy From Market" (the same layout, buying, with a gem price): none of it.
        let r = at_big("buy_offer_gems_big_hud_960x540");
        assert_eq!((r.request, r.button(Button::FillRequest)), (None, None));
        assert!(!r.market, "{:?}", r.seen);
        use vision::parse_count;
        assert_eq!(parse_count(".5,000"), Some(5_000));
        assert_eq!(parse_count("0"), Some(0));
        // A character that didn't read anywhere may be a digit: nothing, never the rest.
        for bad in [
            "", ".", "5,00", "1,0000", "?70", ".?70", "2?5", "70?", "5,?00",
        ] {
            assert_eq!(parse_count(bad), None, "{bad}");
        }
    }

    /// The brain's click on `r` at `t`, as the game took it.
    fn press(b: &mut Brain, r: &Reading, t: Instant) -> ((u32, u32), Intent, String) {
        match b.decide(r, t) {
            Action::Click { at, intent, why } => {
                b.clicked(at, t);
                b.reacted(at);
                (at, intent, why)
            }
            other => panic!("expected a click, got {other:?}"),
        }
    }

    #[test]
    fn fills_requests_that_pay_well_and_closes_the_rest() {
        let t = |s| Instant::now() + Duration::from_secs(s);
        let mut b = real_brain(Settings::default());
        let (listings, tab) = (
            at_big("market_collect_big_hud_960x540"),
            at_big("market_requests_big_hud_960x540"),
        );
        let (deal, low) = (
            at_big("fulfill_request_big_hud_960x540"),
            at_big("fulfill_lowball_big_hud_960x540"),
        );
        assert!(listings.shop_level.is_some() && deal.shop_level.is_some());
        // Nothing else left on Your Listings (no trade to collect): the Requests tab.
        let mut done = listings.clone();
        done.buttons.retain(|(k, _)| *k != Button::CollectMarket);
        let (at, intent, why) = press(&mut b, &done, t(0));
        assert_eq!(Some(at), done.button(Button::RequestsTab), "{why}");
        assert_eq!(intent, Intent::Navigate);
        // The first highlighted card...
        let (at, _, why) = press(&mut b, &tab, t(2));
        assert_eq!(at, tab.request_cards[0], "{why}");
        // ...pays 5,000 for a 500 item, 23 in stock: Gold Gain.
        let (at, intent, why) = press(&mut b, &deal, t(4));
        assert_eq!(intent, Intent::FillRequest, "{why}");
        assert_eq!(Some(at), deal.button(Button::FillRequest));
        assert!(why.contains("5000 gold"), "{why}");
        // Back on the tab: filled, with its gold. That request is gone and the cards after it
        // moved up a place: the next one is where it was, and is opened.
        let (at, _, _) = press(&mut b, &tab, t(6));
        assert_eq!(b.take_done(), Some(Intent::FillRequest));
        assert_eq!(b.take_market_gold(), Some(5_000));
        assert_eq!(at, tab.request_cards[0]);
        // 92 gold for a 270 item (none in stock either): closed.
        let closes = |b: &mut Brain, s| {
            let (at, intent, why) = press(b, &low, t(s));
            assert_eq!(
                (Some(at), intent),
                (low.button(Button::Close), Intent::Close)
            );
            assert!(why.contains("270"), "{why}");
        };
        closes(&mut b, 8);
        // That one stays in its place, opened; the card after it is next.
        let (at, _, _) = press(&mut b, &tab, t(10));
        assert_eq!(at, tab.request_cards[1]);
        closes(&mut b, 12);
        // Every card opened: the market is closed, and the tab not looked at again for now.
        let (at, intent, _) = press(&mut b, &tab, t(14));
        assert_eq!(
            (Some(at), intent),
            (tab.button(Button::ListingsTab), Intent::Navigate),
            "{why}"
        );
        let (at, _, _) = press(&mut b, &listings, t(16));
        assert_ne!(Some(at), listings.button(Button::RequestsTab));
    }

    #[test]
    fn waits_for_a_requests_numbers_rather_than_closing_it() {
        let t0 = Instant::now();
        let t = |ms: u64| t0 + Duration::from_millis(ms);
        let tab = at_big("market_requests_big_hud_960x540");
        let deal = at_big("fulfill_request_big_hud_960x540");
        // "Fulfill From Inventory" sliding in, or out after a fill: its title and X are there,
        // its Gold Gain and numbers not (yet, or any more).
        let mut moving = deal.clone();
        moving.buttons.retain(|(k, _)| *k != Button::FillRequest);
        moving.request = Some(Default::default());
        let waits = |b: &mut Brain, ms| {
            let a = b.decide(&moving, t(ms));
            assert!(matches!(a, Action::Wait(_)), "at {ms} ms: {a:?}");
        };
        let mut b = real_brain(Settings::default());
        let (at, _, _) = press(&mut b, &tab, t(0));
        assert_eq!(at, tab.request_cards[0]);
        // Sliding in: waited on, and filled once it reads (not closed as unreadable).
        waits(&mut b, 300);
        waits(&mut b, 600);
        let (_, intent, why) = press(&mut b, &deal, t(900));
        assert_eq!(intent, Intent::FillRequest, "{why}");
        // Closing after the fill: the fill counts, and the dialog is left to close (in v0.4.0
        // its X was pressed, logging "Not filling that request: its numbers can't be read").
        for ms in [1_100, 1_400, 1_700, 2_000] {
            waits(&mut b, ms);
        }
        assert_eq!(b.take_done(), Some(Intent::FillRequest));
        assert_eq!(b.take_market_gold(), Some(5_000));
        // The next request, as usual.
        let (at, _, _) = press(&mut b, &tab, t(2_300));
        assert_eq!(at, tab.request_cards[0]);
        // One whose numbers never read is closed as such, after a while.
        for ms in (2_600..5_600).step_by(500) {
            waits(&mut b, ms);
        }
        let (at, intent, why) = press(&mut b, &moving, t(5_700));
        assert_eq!(
            (Some(at), intent),
            (moving.button(Button::Close), Intent::Close)
        );
        assert!(why.contains("can't be read"), "{why}");
    }

    #[test]
    fn every_market_visit_gets_back_to_your_listings() {
        let t = |s| Instant::now() + Duration::from_secs(s);
        let tab = at_big("market_requests_big_hud_960x540");
        let low = at_big("fulfill_lowball_big_hud_960x540");
        // The Your Listings tab (its signpost) on the Requests tab, under the market's title.
        let go = tab.button(Button::ListingsTab).expect("Your Listings tab");
        assert!(
            near(px_of(&tab, go), (515, 270), 20),
            "{:?}",
            px_of(&tab, go)
        );
        for name in [
            "market_listings_big_hud_960x540",
            "market_collect_big_hud_960x540",
            "fulfill_request_big_hud_960x540",
            "buy_offer_gems_big_hud_960x540",
        ] {
            assert_eq!(at_big(name).button(Button::ListingsTab), None, "{name}");
        }
        // A look through the requests (both cards closed)...
        let mut b = real_brain(Settings::default());
        for (r, s) in [(&tab, 0), (&low, 2), (&tab, 4), (&low, 6)] {
            press(&mut b, r, t(s));
        }
        // ...ends on Your Listings, never closing the market on Requests.
        let (at, intent, why) = press(&mut b, &tab, t(8));
        assert_eq!((Some(at), intent), (Some(go), Intent::Navigate), "{why}");
        // A later visit the game reopened on Requests, with the requests not due again yet:
        // straight to Your Listings, where trades are collected and slots filled or bought.
        let (at, intent, why) = press(&mut b, &tab, t(120));
        assert_eq!((Some(at), intent), (Some(go), Intent::Navigate), "{why}");
        let fresh = || real_brain(Settings::default());
        let listings = at_big("market_listings_big_hud_960x540");
        let (at, intent, _) = press(&mut fresh(), &listings, t(0));
        assert_eq!(
            (Some(at), intent),
            (listings.button(Button::CollectMarket), Intent::Collect)
        );
        // With the market off it is only closed.
        let mut off = real_brain(Settings {
            use_market: false,
            ..Settings::default()
        });
        let (at, _, _) = press(&mut off, &tab, t(0));
        assert_eq!(Some(at), tab.button(Button::Close));
    }

    #[test]
    fn a_request_card_is_opened_only_once_its_click_is_sent() {
        let t = |ms| Instant::now() + Duration::from_millis(ms);
        let tab = at_big("market_requests_big_hud_960x540");
        let low = at_big("fulfill_lowball_big_hud_960x540");
        let decided = |b: &mut Brain, ms| match b.decide(&tab, t(ms)) {
            Action::Click { at, .. } => at,
            other => panic!("expected a click, got {other:?}"),
        };
        // A click that couldn't be sent (the user busy with the mouse): the same card again.
        let mut b = real_brain(Settings::default());
        assert_eq!(decided(&mut b, 0), tab.request_cards[0]);
        b.click_failed();
        assert_eq!(decided(&mut b, 100), tab.request_cards[0]);
        // One held back (something moved over it): the next card meanwhile, then that one
        // once its spot cooled, not skipped as if it had been opened.
        let mut b = real_brain(Settings::default());
        assert_eq!(decided(&mut b, 0), tab.request_cards[0]);
        b.held_briefly(tab.request_cards[0], t(0));
        let (at, _, _) = press(&mut b, &tab, t(100));
        assert_eq!(at, tab.request_cards[1]);
        press(&mut b, &low, t(2_000));
        let (at, _, _) = press(&mut b, &tab, t(4_000));
        assert_eq!(at, tab.request_cards[0]);
    }

    #[test]
    fn a_request_is_filled_only_with_its_numbers_still_the_same() {
        use coinkeeper::bot::Recheck;
        let name = "fulfill_request_big_hud_960x540";
        let r = at_big(name);
        let img = fixture(name);
        let frame = |img: &Image| Frame {
            width: img.w,
            height: img.h,
            rgba: (img.px.iter())
                .flat_map(|p| [p[0], p[1], p[2], 255])
                .collect(),
        };
        let hud = vision::HUD_SIZES[1];
        let gain = r.button(Button::FillRequest).unwrap();
        // "In Inventory", up and right of Gold Gain, no longer reads 23 (the last digit gone).
        let label = r.seen.iter().find(|(l, _)| l == "FillRequest");
        let label = label.expect("Gold Gain").1;
        let k = label.w as f32 / 50.0 * img.w as f32 / r.size.0 as f32;
        let mut later = img.clone();
        let (x, y) = (label.x * img.w / r.size.0, label.y * img.h / r.size.1);
        let (dx, up) = ((133.0 * k) as u32, (57.0 * k) as u32);
        let row = Rect::new(x + dx, y - up, (50.0 * k) as u32, (18.0 * k) as u32);
        wipe(&mut later, row);
        let fill = Recheck::new(&frame(&img), &r, hud, gain);
        assert_eq!(fill.check(&frame(&img)), Ok(()));
        let held = fill.check(&frame(&later)).unwrap_err();
        assert!(held.contains("request"), "{held}");
        // Its X closes it whatever it reads.
        let close = Recheck::new(&frame(&img), &r, hud, r.button(Button::Close).unwrap());
        assert_eq!(close.check(&frame(&later)), Ok(()));
        // Only filling it is held back when the settings (how many to keep) change meanwhile.
        assert!(fill.gives_away() && !close.gives_away());
    }

    #[test]
    fn a_click_that_may_have_been_sent_isnt_taken_for_one_called_off() {
        // (Stop pressed while the game stalls on a market buy: its price is still charged.)
        use coinkeeper::game::screen;
        for e in [
            screen::CLICK_CANCELLED_ERR,
            screen::CLICK_STALE_ERR,
            screen::USER_BUSY_ERR,
            screen::USER_ACTIVE_ERR,
        ] {
            assert!(screen::never_sent(e), "{e}");
        }
        assert!(!screen::never_sent("The game isn't answering."));
    }

    #[test]
    fn keeps_the_stock_and_only_fills_requests_it_opened() {
        let t = |s| Instant::now() + Duration::from_secs(s);
        let deal = at_big("fulfill_request_big_hud_960x540");
        // A request the bot didn't open: closed, whatever it pays.
        let mut b = real_brain(Settings::default());
        let (at, intent, _) = press(&mut b, &deal, t(0));
        assert_eq!(
            (Some(at), intent),
            (deal.button(Button::Close), Intent::Close)
        );
        // Nor one open after the user had the PC: it may be one they opened.
        let tab = at_big("market_requests_big_hud_960x540");
        let mut b = real_brain(Settings::default());
        press(&mut b, &tab, t(0));
        b.paused();
        let (at, intent, _) = press(&mut b, &deal, t(2));
        assert_eq!(
            (Some(at), intent),
            (deal.button(Button::Close), Intent::Close)
        );
        // Keeping 23 of each item: the 23rd isn't sold...
        let mut b = real_brain(Settings {
            market_keep: 23,
            request_sell_last: false,
            ..Settings::default()
        });
        press(&mut b, &tab, t(0));
        let (at, intent, why) = press(&mut b, &deal, t(2));
        assert_eq!(
            (Some(at), intent),
            (deal.button(Button::Close), Intent::Close)
        );
        assert!(why.contains("23 in stock"), "{why}");
        // ...unless the request pays at least 3x its value (5,000 for a 500 item) and the
        // last ones may go to such a buyer (the default).
        let mut b = real_brain(Settings {
            market_keep: 23,
            ..Settings::default()
        });
        press(&mut b, &tab, t(0));
        let (at, intent, _) = press(&mut b, &deal, t(2));
        assert_eq!(
            (Some(at), intent),
            (deal.button(Button::FillRequest), Intent::FillRequest)
        );
        // Nor with the market off.
        let mut b = real_brain(Settings {
            use_market: false,
            ..Settings::default()
        });
        assert!(matches!(
            b.decide(&tab, t(0)),
            Action::Click {
                intent: Intent::Close,
                ..
            }
        ));
    }

    #[test]
    fn never_presses_a_gem_button_on_the_market() {
        // "Buy From Market": its X, nothing else.
        let r = at_big("buy_offer_gems_big_hud_960x540");
        let (at, intent) = click_of(real_brain(Settings::default()).decide(&r, Instant::now()));
        assert_eq!((Some(at), intent), (r.button(Button::Close), Intent::Close));
        // Its Gems Price is costly (a click there would be held back); Gold Gain isn't.
        let offer = Canvas::with_hud(fixture("buy_offer_gems_big_hud_960x540"), 1.6);
        assert!(vision::costly_at(offer.image(), (363, 285)), "Gems Price");
        for name in [
            "fulfill_request_big_hud_960x540",
            "market_requests_big_hud_960x540",
            "market_collect_big_hud_960x540",
        ] {
            let c = Canvas::with_hud(fixture(name), 1.6);
            let r = read_hud(name, 1.6);
            for &(b, at) in r.buttons.iter() {
                assert!(!vision::costly_at(c.image(), at), "{name}: {b:?}");
            }
            for &at in &r.request_cards {
                assert!(!vision::costly_at(c.image(), at), "{name}: a card");
            }
        }
    }

    #[test]
    fn a_stand_in_energy_reading_runs_out() {
        use coinkeeper::bot::{ENERGY_FRESH, recent_energy};
        let t0 = Instant::now();
        let mut seen = None;
        assert_eq!(recent_energy(Some(50), &mut seen, t0), Some(50));
        // Not read for a moment: the last reading stands in...
        let soon = t0 + ENERGY_FRESH / 2;
        assert_eq!(recent_energy(None, &mut seen, soon), Some(50));
        // ...without counting as a reading itself, so it runs out.
        let later = t0 + ENERGY_FRESH + Duration::from_millis(1);
        assert_eq!(recent_energy(None, &mut seen, later), None);
        assert_eq!(recent_energy(Some(60), &mut seen, later), Some(60));
    }

    #[test]
    fn building_buttons_count_only_on_their_screens() {
        let building = |n: &str| {
            [
                "upgrade_",
                "expand_",
                "design_",
                "edit_shop",
                "furniture_bar",
            ]
            .iter()
            .any(|p| n.starts_with(p))
        };
        let names = SCREENS
            .iter()
            .map(|s| s.0)
            .chain(PIECES.iter().map(|p| p.0));
        for name in names.filter(|n| !building(n)) {
            for hud in vision::HUD_SIZES {
                let r = read_hud(name, hud).clone();
                for b in [
                    Button::UpgradeGold,
                    Button::ExpandGold,
                    Button::FurnitureUpgrade,
                ] {
                    assert!(r.button(b).is_none(), "{b:?} on {name} at {hud}");
                }
                assert!(r.upgrade.is_none() && r.expand_price.is_none(), "{name}");
            }
        }
    }

    /// The shop, mid-afternoon: nothing to do but build. Work space 600x338.
    fn build_shop(gold: u64) -> Reading {
        Reading {
            size: (600, 338),
            shop: true,
            gold: Some(gold),
            buttons: vec![(Button::Design, (250, 312))],
            ..Reading::default()
        }
    }

    fn upgrade_dialog(kind: Furniture, price: u64, gold: u64) -> Reading {
        Reading {
            size: (600, 338),
            gold: Some(gold),
            upgrade: Some((kind, Some(price))),
            buttons: vec![
                (Button::UpgradeGold, (371, 282)),
                (Button::UpgradeNext, (243, 171)),
                (Button::Close, (571, 58)),
            ],
            ..Reading::default()
        }
    }

    /// Up to the upgrade dialog: a tap on the floor, the piece's bar, its Upgrade.
    fn to_upgrade_dialog(b: &mut Brain, t0: Instant) -> Instant {
        trust_gold(b, 30_000_000);
        let (_, why) = clicked(b.decide(&build_shop(30_000_000), t0));
        assert!(why.contains("furniture to upgrade"), "{why}");
        let bar = Reading {
            size: (600, 338),
            buttons: vec![
                (Button::FurnitureUpgrade, (444, 303)),
                (Button::Back, (323, 305)),
            ],
            ..Reading::default()
        };
        let t = t0 + Duration::from_secs(2);
        let (at, why) = clicked(b.decide(&bar, t));
        assert_eq!(at, (444, 303), "{why}");
        t + Duration::from_secs(2)
    }

    /// Two frames in a row showing `gold`: building trusts that much gold on hand.
    fn trust_gold(b: &mut Brain, gold: u64) {
        for _ in 0..2 {
            b.observe(&build_shop(gold));
        }
    }

    /// A brain with the city trip out of the way (it comes first, and isn't what's tested).
    fn build_brain(settings: Settings) -> Brain {
        Brain::new(settings, |b| b != Button::Shop && Library::get().knows(b))
    }

    fn upgrades_only() -> Settings {
        Settings {
            build_expand: false,
            ..Settings::default()
        }
    }

    #[test]
    fn upgrades_a_wanted_piece_with_gold() {
        let t0 = Instant::now();
        let mut b = build_brain(upgrades_only());
        let t = to_upgrade_dialog(&mut b, t0);
        let (at, intent) = act(
            &mut b,
            &upgrade_dialog(Furniture::Rack, 100_000, 30_000_000),
            t,
        );
        assert_eq!((at, intent), ((371, 282), Intent::Upgrade));
        // What the loop checks again right before the press.
        assert_eq!(
            b.spending(),
            Some(coinkeeper::bot::Spend {
                task: coinkeeper::types::BuildTask::Upgrade(Furniture::Rack),
                price: 100_000,
                gold: 30_000_000,
            })
        );
        // Once the dialog is gone, it counts, with the gold it took.
        let after = Reading {
            size: (600, 338),
            buttons: vec![
                (Button::Back, (323, 305)),
                (Button::FurnitureUpgrade, (444, 303)),
            ],
            ..Reading::default()
        };
        b.decide(&after, t + Duration::from_secs(1));
        assert_eq!(b.take_done(), Some(Intent::Upgrade));
        assert_eq!(b.take_spent(), Some(100_000));
        // Then it backs out, and doesn't look again for a while.
        let (_, why) = clicked(b.decide(&after, t + Duration::from_secs(3)));
        assert!(why.contains("furniture menu"), "{why}");
        let a = b.decide(&build_shop(30_000_000), t + Duration::from_secs(60));
        assert!(!matches!(a, Action::Click { .. }), "{a:?}");
    }

    #[test]
    fn steps_past_pieces_it_cant_afford_and_closes_kinds_it_doesnt_want() {
        // Too dear (over 10% of the gold): on to the next piece of the kind.
        let t0 = Instant::now();
        let mut b = build_brain(upgrades_only());
        let t = to_upgrade_dialog(&mut b, t0);
        trust_gold(&mut b, 500_000);
        let (at, why) = clicked(b.decide(&upgrade_dialog(Furniture::Rack, 100_000, 500_000), t));
        assert_eq!(at, (243, 171), "{why}");
        // Gold that read 10 times more on this frame alone (a misread) isn't spent from.
        let mut b = build_brain(upgrades_only());
        let t = to_upgrade_dialog(&mut b, t0);
        trust_gold(&mut b, 3_000_000);
        let misread = upgrade_dialog(Furniture::Rack, 100_000, 30_000_000);
        b.observe(&misread);
        let (at, why) = clicked(b.decide(&misread, t));
        assert_ne!(at, (371, 282), "{why}");
        // A kind it doesn't want at all: closed.
        let mut b = build_brain(Settings {
            build_prefer: vec![Furniture::Bin],
            ..upgrades_only()
        });
        let t = to_upgrade_dialog(&mut b, t0);
        let (at, why) = clicked(b.decide(&upgrade_dialog(Furniture::Rack, 500, 30_000_000), t));
        assert_eq!(at, (571, 58), "{why}");
        // Keeping a reserve: nothing that would dip under it.
        let mut b = build_brain(Settings {
            build_keep_gold: 29_950_000,
            ..upgrades_only()
        });
        let t = to_upgrade_dialog(&mut b, t0);
        let (at, _) = clicked(b.decide(&upgrade_dialog(Furniture::Rack, 100_000, 30_000_000), t));
        assert_ne!(at, (371, 282));
    }

    #[test]
    fn an_upgrade_already_going_is_left_to_finish() {
        let t0 = Instant::now();
        let mut b = build_brain(upgrades_only());
        let t = to_upgrade_dialog(&mut b, t0);
        act(&mut b, &upgrade_dialog(Furniture::Rack, 500, 30_000_000), t);
        // "Already being upgraded" pops up over the dialog: refused, closed, not counted.
        let busy = Reading {
            size: (600, 338),
            upgrade_busy: true,
            buttons: vec![(Button::Close, (429, 108))],
            ..Reading::default()
        };
        let (at, _) = clicked(b.decide(&busy, t + Duration::from_secs(1)));
        assert_eq!(at, (429, 108));
        assert_eq!(b.take_done(), None);
        assert_eq!(b.take_spent(), None);
        // No more looking for a good while (after 20 minutes without a customer it only brings
        // the counter back into view).
        let a = b.decide(&build_shop(30_000_000), t + Duration::from_secs(20 * 60));
        assert!(
            !matches!(&a, Action::Click { why, .. } if why.contains("furniture")),
            "{a:?}"
        );
    }

    #[test]
    fn looks_for_furniture_only_as_often_as_set() {
        let t0 = Instant::now();
        let h = |n: u64| t0 + Duration::from_secs(n * 60 * 60);
        let design = Reading {
            size: (600, 338),
            buttons: vec![(Button::DesignDone, (301, 304))],
            ..Reading::default()
        };
        let furniture =
            |a: &Action| matches!(a, Action::Click { why, .. } if why.contains("furniture"));
        // Does the bot go looking at `t`? (After hours without a customer it first brings the
        // counter back into view: Design, Edit Shop and out.)
        let looks = |b: &mut Brain, t: Instant| {
            let a = b.decide(&build_shop(30_000_000), t);
            if matches!(&a, Action::Click { why, .. } if why.contains("counter")) {
                b.decide(&design, t + Duration::from_secs(2));
                return furniture(&b.decide(&build_shop(30_000_000), t + Duration::from_secs(4)));
            }
            furniture(&a)
        };
        // Every 6 hours by default: one look at the start, then not for 6 hours.
        let mut b = build_brain(upgrades_only());
        assert_eq!(Settings::default().upgrade_every_hours, 6);
        let t = to_upgrade_dialog(&mut b, t0);
        act(&mut b, &upgrade_dialog(Furniture::Rack, 500, 30_000_000), t);
        assert!(!looks(&mut b, h(1)));
        assert!(!looks(&mut b, h(5)));
        assert!(looks(&mut b, h(6) + Duration::from_secs(10)));
        // Every hour, if set so.
        let mut b = build_brain(Settings {
            upgrade_every_hours: 1,
            ..upgrades_only()
        });
        let t = to_upgrade_dialog(&mut b, t0);
        act(&mut b, &upgrade_dialog(Furniture::Rack, 500, 30_000_000), t);
        assert!(looks(&mut b, h(1) + Duration::from_secs(10)));
    }

    #[test]
    fn the_last_look_for_furniture_is_remembered_across_sessions() {
        use coinkeeper::bot::Memory;
        // Each Start used to look for furniture straight away (and spend: 12,500, then 25,000
        // gold one night). When the last look started is kept next to the settings...
        let dir = std::path::PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join("memory");
        let _ = std::fs::remove_dir_all(&dir);
        assert_eq!(Memory::load(&dir), Memory::default());
        let m = Memory {
            upgrade_look: Some(1_700_000_000),
        };
        m.save(&dir);
        assert_eq!(Memory::load(&dir), m);
        // ...and a new session waits out the rest of the interval (6 hours by default).
        let t0 = Instant::now();
        let h = |n: u64| t0 + Duration::from_secs(n * 60 * 60);
        let design = Reading {
            size: (600, 338),
            buttons: vec![(Button::DesignDone, (301, 304))],
            ..Reading::default()
        };
        // Does the bot go looking at `t`? (After hours without a customer it first brings the
        // counter back into view.)
        let looks = |b: &mut Brain, t: Instant| {
            let furniture =
                |a: &Action| matches!(a, Action::Click { why, .. } if why.contains("furniture"));
            let a = b.decide(&build_shop(30_000_000), t);
            if recenters(&a) {
                b.decide(&design, t + Duration::from_secs(2));
                return furniture(&b.decide(&build_shop(30_000_000), t + Duration::from_secs(4)));
            }
            furniture(&a)
        };
        let mut b = build_brain(upgrades_only());
        trust_gold(&mut b, 30_000_000);
        b.upgrade_looked_ago(Duration::from_secs(60 * 60), t0);
        assert!(!looks(&mut b, t0));
        assert!(!b.take_upgrade_look());
        assert!(!looks(&mut b, h(4)));
        assert!(looks(&mut b, h(5) + Duration::from_secs(10)));
        // That look is for the bot loop to remember, once.
        assert!(b.take_upgrade_look());
        assert!(!b.take_upgrade_look());
        // Longer ago than the interval: due at once.
        let mut b = build_brain(upgrades_only());
        trust_gold(&mut b, 30_000_000);
        b.upgrade_looked_ago(Duration::from_secs(7 * 60 * 60), t0);
        assert!(looks(&mut b, t0));
    }

    #[test]
    fn a_look_ends_when_the_arrow_shows_the_same_piece_again() {
        // Trunks it won't buy (over 10% of the gold): the arrow once, then the same trunk again
        // (identical trunks; the screen doesn't even change): the dialog is closed, the look
        // over. Before, it paged on 30 times, each a "No reaction" in the log.
        let t0 = Instant::now();
        let mut b = build_brain(upgrades_only());
        let t = to_upgrade_dialog(&mut b, t0);
        trust_gold(&mut b, 100_000);
        let trunk = upgrade_dialog(Furniture::Storage, 12_500, 100_000);
        let (at, why) = clicked(b.decide(&trunk, t));
        assert_eq!(at, (243, 171), "{why}");
        b.clicked(at, t);
        let (at, why) = clicked(b.decide(&trunk, t + Duration::from_secs(3)));
        assert_eq!(at, (571, 58), "closed: {why}");
        // Round the kind and back to the first: also over.
        let mut b = build_brain(upgrades_only());
        let t = to_upgrade_dialog(&mut b, t0);
        trust_gold(&mut b, 100_000);
        let other = upgrade_dialog(Furniture::Storage, 40_000, 100_000);
        let mut t = t;
        for r in [&trunk, &other] {
            let (at, why) = clicked(b.decide(r, t));
            assert_eq!(at, (243, 171), "{why}");
            b.clicked(at, t);
            b.reacted(at);
            t += Duration::from_secs(3);
        }
        let (at, why) = clicked(b.decide(&trunk, t));
        assert_eq!(at, (571, 58), "closed: {why}");
    }

    #[test]
    fn reads_a_trunks_price_after_its_coin() {
        let r = at_big("upgrade_trunk_big_hud_960x540");
        assert_eq!(r.upgrade, Some((Furniture::Storage, Some(12_500))));
        assert!(r.button(Button::UpgradeGold).is_some());
        // So with 30M gold it's bought (10% allowed), not paged past.
        let t0 = Instant::now();
        let mut b = build_brain(upgrades_only());
        let t = to_upgrade_dialog(&mut b, t0);
        trust_gold(&mut b, r.gold.expect("gold"));
        let (at, intent) = act(&mut b, &r, t);
        assert_eq!(at, r.button(Button::UpgradeGold).unwrap());
        assert_eq!(intent, Intent::Upgrade);
    }

    #[test]
    fn taps_a_finished_expansions_complete_and_brings_the_counter_back() {
        // The camera left on a finished expansion: its "COMPLETE" (drawn smaller than a
        // furniture upgrade's) is seen and tapped, and no customer shows.
        let off = at_big("camera_off_counter_big_hud_960x540");
        assert!(off.shop && off.bubbles.is_empty(), "{:?}", off.seen);
        let complete = off.button(Button::FurnitureComplete).expect("COMPLETE");
        assert!(
            near(px_of(&off, complete), (850, 355), 60),
            "{:?}",
            px_of(&off, complete)
        );
        // The counter in view: customers, and nothing taken for a "COMPLETE".
        let on = at_big("camera_on_counter_big_hud_960x540");
        assert!(on.shop, "{:?}", on.seen);
        assert!(on.bubbles.iter().any(|b| b.kind != BubbleKind::Talk));
        assert!(on.button(Button::FurnitureComplete).is_none());

        let t0 = Instant::now();
        let s = |n: u64| t0 + Duration::from_secs(n);
        let no_build = Settings {
            build_mode: coinkeeper::types::BuildMode::Off,
            use_market: false,
            ..Settings::default()
        };
        let mut b = build_brain(no_build.clone());
        let (at, why) = clicked(b.decide(&off, t0));
        assert_eq!(at, complete, "{why}");
        b.clicked(at, t0);
        // Tapping it may move the camera: Design, Edit Shop and out put it back on the counter.
        // (Its COMPLETE gone, and no craft or Goals errand to get in the way.)
        let quiet = Reading {
            buttons: off
                .buttons
                .iter()
                .copied()
                .filter(|(k, _)| matches!(k, Button::City | Button::Design | Button::Craft))
                .collect(),
            craft_slot_free: false,
            ..off.clone()
        };
        let (at, why) = clicked(b.decide(&quiet, s(3)));
        assert_eq!(Some(at), quiet.button(Button::Design), "{why}");
        assert!(why.contains("counter"), "{why}");
        b.clicked(at, s(3));
        finish_recentre(&mut b, s(3));
        // Back in the shop with customers: served, no more re-centring.
        let (_, why) = clicked(b.decide(&on, s(8)));
        assert!(why.contains("customer"), "{why}");

        // No "COMPLETE" to tap, the counter just out of sight: once no customer has shown for
        // three minutes, the same round trip; not before, and not again straight after.
        let mut b = build_brain(no_build);
        let wait = |b: &mut Brain, t| {
            let a = b.decide(&quiet, t);
            assert!(
                !matches!(&a, Action::Click { why, .. } if why.contains("counter")),
                "{a:?}"
            );
        };
        // (The shop read every few seconds, as the bot does: a long gap is time spent away.)
        for n in (0..=175).step_by(5) {
            wait(&mut b, s(n));
        }
        let (at, why) = clicked(b.decide(&quiet, s(181)));
        assert_eq!(Some(at), quiet.button(Button::Design), "{why}");
        b.clicked(at, s(181));
        finish_recentre(&mut b, s(181));
        wait(&mut b, s(200));
        // Customers in view keep it from happening at all.
        let mut b = build_brain(Settings {
            build_mode: coinkeeper::types::BuildMode::Off,
            use_market: false,
            ..Settings::default()
        });
        for n in [0, 100, 200, 300, 400] {
            let a = b.decide(&on, s(n));
            assert!(
                !matches!(&a, Action::Click { why, .. } if why.contains("counter")),
                "{a:?}"
            );
        }
    }

    #[test]
    fn expands_the_shop_through_design_and_edit_shop() {
        let t0 = Instant::now();
        let (steps, dialog) = expand_screens();
        // Design, Edit Shop, a "+" plot, then the gold Expand (or, over the limit, the X).
        let expand = |s: Settings| {
            let mut b = build_brain(s);
            trust_gold(&mut b, 30_000_000);
            let mut t = t0;
            for (r, want) in &steps {
                let (at, why) = clicked(b.decide(r, t));
                assert_eq!(at, *want, "{why}");
                t += Duration::from_secs(2);
            }
            act(&mut b, &dialog, t)
        };
        assert_eq!(expand(Settings::default()), ((231, 258), Intent::Expand));
        let dear = Settings {
            build_max_pct: 2,
            ..Settings::default()
        };
        assert_eq!(expand(dear), ((429, 85), Intent::Close));
        // Turned off: never goes to look.
        let mut b = build_brain(Settings {
            build_expand: false,
            build_upgrades: false,
            ..Settings::default()
        });
        let a = b.decide(&build_shop(30_000_000), t0);
        assert!(!matches!(a, Action::Click { .. }), "{a:?}");
        // An "Expand Shop" it didn't come for is closed.
        let (at, _) = clicked(build_brain(Settings::default()).decide(&dialog, t0));
        assert_eq!(at, (429, 85));
    }

    /// A screen, and the spot tapped on it.
    type Tap = (Reading, (u32, u32));

    /// What a look into expanding the shop goes through, up to the "+" plot, and the spots it
    /// taps there; then the "Expand Shop" dialog.
    fn expand_screens() -> ([Tap; 3], Reading) {
        let screen = |buttons: &[(Button, (u32, u32))]| Reading {
            size: (600, 338),
            gold: Some(30_000_000),
            buttons: buttons.to_vec(),
            ..Reading::default()
        };
        let design = screen(&[
            (Button::EditShop, (566, 313)),
            (Button::DesignDone, (301, 304)),
        ]);
        let edit = screen(&[
            (Button::ExpandPlot, (203, 120)),
            (Button::GoBack, (300, 304)),
        ]);
        let dialog = Reading {
            expand_price: Some(1_000_000),
            ..screen(&[(Button::ExpandGold, (231, 258)), (Button::Close, (429, 85))])
        };
        let steps = [
            (build_shop(30_000_000), (250, 312)),
            (design, (566, 313)),
            (edit, (203, 120)),
        ];
        (steps, dialog)
    }

    /// From the shop to the tap on a "+" plot, sent at the time returned.
    fn to_expand_plot(b: &mut Brain, t0: Instant) -> Instant {
        trust_gold(b, 30_000_000);
        let mut t = t0;
        for (r, want) in &expand_screens().0 {
            t += Duration::from_secs(2);
            assert_eq!(act(b, r, t).0, *want);
        }
        t
    }

    #[test]
    fn a_paying_click_never_sent_is_tried_again_and_a_sent_one_is_not() {
        // The paying click dropped (the user moving the mouse, another play mode): the dialog
        // was then closed as not the bot's own, and the purchase put off for hours.
        let t0 = Instant::now();
        let ms = Duration::from_millis;
        let mut full = listings();
        full.buttons.retain(|(b, _)| *b != Button::MarketSlot);
        let slot = at_big("slot_purchase_big_hud_960x540");
        let expand_only = || Settings {
            build_upgrades: false,
            ..Settings::default()
        };
        // Each at its dialog, what pays there, and where the next look for one begins.
        type Case = (Intent, Reading, Button, Reading, Box<dyn Fn() -> Brain>);
        let to_slot = full.clone();
        let cases: [Case; 3] = [
            (
                Intent::Upgrade,
                upgrade_dialog(Furniture::Rack, 100_000, 30_000_000),
                Button::UpgradeGold,
                build_shop(30_000_000),
                Box::new(move || {
                    let mut b = build_brain(upgrades_only());
                    to_upgrade_dialog(&mut b, t0);
                    b
                }),
            ),
            (
                Intent::Expand,
                expand_screens().1,
                Button::ExpandGold,
                build_shop(30_000_000),
                Box::new(move || {
                    let mut b = build_brain(expand_only());
                    to_expand_plot(&mut b, t0);
                    b
                }),
            ),
            (
                Intent::BuySlot,
                slot,
                Button::SlotGold,
                full,
                Box::new(move || {
                    let mut b = real_brain(Settings::default());
                    b.observe(&to_slot);
                    b.observe(&to_slot);
                    act(&mut b, &to_slot, t0 + ms(6_000));
                    b
                }),
            ),
        ];
        for (intent, dialog, gold, before, start) in &cases {
            let intent = *intent;
            let pay = dialog.button(*gold).expect("gold button");
            let close = dialog.button(Button::Close).expect("X");
            let at_dialog = |b: &mut Brain, t: Instant| match b.decide(dialog, t) {
                Action::Click { at, intent, .. } => (at, intent),
                other => panic!("{intent:?}: {other:?}"),
            };
            let t = t0 + ms(8_000);
            // Never sent, however long the user goes on (longer than a look may take): pressed
            // as soon as it can be, still held to its price and gold.
            let mut b = start();
            for n in 0..100 {
                assert_eq!(at_dialog(&mut b, t + ms(2_000 * n)), (pay, intent), "{n}");
                assert!(b.spending().is_some());
                b.click_failed();
                assert_eq!(b.spending(), None);
            }
            let t = t + ms(200_000);
            assert_eq!(at_dialog(&mut b, t), (pay, intent));
            assert!(b.spending().is_some());
            // Sent: never a second time, not even once its spot has cooled or a later click
            // couldn't be sent.
            b.clicked(pay, t);
            for n in [500, 7_000, 14_000] {
                assert_eq!(at_dialog(&mut b, t + ms(n)), (close, Intent::Close));
                assert_eq!(b.spending(), None);
                b.click_failed();
            }
            // Nor is another look begun.
            let begins = |a: &Action| {
                matches!(a, Action::Click { why, .. }
                    if why.contains("expanding") || why.contains("furniture to upgrade")
                        || why.contains("another trade slot"))
            };
            let a = b.decide(before, t + ms(21_000));
            assert!(!begins(&a), "{intent:?}: {a:?}");
            // One that failed partway may have been sent: not a second time either.
            let mut b = start();
            let t = t0 + ms(8_000);
            assert_eq!(at_dialog(&mut b, t), (pay, intent));
            b.pay_maybe_sent(t);
            b.click_failed();
            assert_eq!(at_dialog(&mut b, t + ms(500)), (close, Intent::Close));
            // Never sent, and the dialog gone by the next look (the user closed it): looked for
            // again at once, not hours later.
            let mut b = start();
            assert_eq!(at_dialog(&mut b, t), (pay, intent));
            b.click_failed();
            let a = b.decide(before, t + ms(500));
            assert!(begins(&a), "{intent:?}: {a:?}");
            // Never sent, for the user took the PC: a dialog open once they're done may be one
            // they opened. Closed, not paid for; then looked for again.
            let mut b = start();
            assert_eq!(at_dialog(&mut b, t), (pay, intent));
            b.click_failed();
            b.paused();
            assert_eq!(at_dialog(&mut b, t + ms(13_000)), (close, Intent::Close));
            let a = b.decide(before, t + ms(20_000));
            assert!(begins(&a), "{intent:?}: {a:?}");
        }
        // Held back (the price or gold no longer read the same): closed, and looked at again
        // once the spot has cooled.
        for (intent, dialog, gold, before, start) in &cases[..2] {
            let mut b = start();
            let t = t0 + ms(8_000);
            assert_eq!(click_of(b.decide(dialog, t)).1, *intent);
            b.held(dialog.button(*gold).unwrap(), t);
            let looks = |a: Action| {
                matches!(&a, Action::Click { why, .. }
                    if why.contains("expanding") || why.contains("furniture to upgrade"))
            };
            assert!(!looks(b.decide(before, t + ms(1_000))), "{intent:?}");
            assert!(looks(b.decide(before, t + ms(7_000))), "{intent:?}");
        }
    }

    #[test]
    fn a_look_into_expanding_waits_for_its_dialog() {
        // Live, 4 looks of 4 that tapped a "+" plot: "Go back" pressed 90 to 359 ms after, the
        // price never read.
        let t0 = Instant::now();
        let ms = Duration::from_millis;
        let (steps, dialog) = expand_screens();
        let edit = &steps[2].0;
        // The dialog up, its price not read yet (still growing): not one to close.
        let unread = Reading {
            expand_price: None,
            ..dialog.clone()
        };
        let start = || {
            let mut b = build_brain(Settings::default());
            let t = to_expand_plot(&mut b, t0);
            (b, t)
        };
        let (mut b, t) = start();
        for (r, n) in [(edit, 90), (edit, 359), (&unread, 600), (edit, 950)] {
            let a = b.decide(r, t + ms(n));
            assert!(matches!(a, Action::Wait(_)), "{n}: {a:?}");
        }
        assert_eq!(
            act(&mut b, &dialog, t + ms(980)),
            ((231, 258), Intent::Expand)
        );
        // No dialog came: out again.
        let (mut b, t) = start();
        assert!(matches!(b.decide(edit, t + ms(300)), Action::Wait(_)));
        let (at, why) = clicked(b.decide(edit, t + ms(1_100)));
        assert_eq!(at, (300, 304), "{why}");
    }

    #[test]
    fn a_look_into_expanding_that_gives_up_doesnt_keep_the_counter_hidden() {
        // Live, v0.4.5 in testing: Design pressed for an expansion just as the city opened; the
        // errand gave up there, but the look stayed "under way" for two minutes, and back in
        // the shop the counter wasn't brought back into view meanwhile: no sale.
        let t0 = Instant::now();
        let s = |n: u64| t0 + Duration::from_secs(n);
        let city = Reading {
            size: (600, 338),
            buttons: vec![(Button::Shop, (29, 305)), (Button::Market, (141, 305))],
            ..Reading::default()
        };
        let quiet = build_shop(30_000_000);
        let mut b = build_brain(Settings {
            build_upgrades: false,
            use_market: false,
            ..Settings::default()
        });
        trust_gold(&mut b, 30_000_000);
        let (at, why) = clicked(b.decide(&quiet, s(0)));
        assert!(why.contains("expanding"), "{why}");
        b.clicked(at, s(0));
        // In the city, Edit Shop never shows: the errand gives up, then back to the shop.
        let mut n = 2;
        loop {
            assert!(n < 40, "never went back to the shop");
            if let Action::Click { at, .. } = b.decide(&city, s(n)) {
                b.clicked(at, s(n));
                if at == (29, 305) {
                    break;
                }
            }
            n += 2;
        }
        let a = b.decide(&quiet, s(n + 3));
        assert!(recenters(&a), "{a:?}");
    }

    #[test]
    fn a_held_back_trip_is_tried_again_soon() {
        let t0 = Instant::now();
        let mut b = real_brain(Settings::default());
        let shop = Reading {
            size: (967, 508),
            shop: true,
            shop_level: Some(30),
            buttons: vec![(Button::City, (29, 475))],
            ..Reading::default()
        };
        let (at, _) = clicked(b.decide(&shop, t0));
        assert_eq!(at, (29, 475));
        // The spot changed before the press: not a trip made, so not 5 minutes off...
        b.held(at, t0);
        let a = b.decide(&shop, t0 + Duration::from_secs(1));
        assert!(!matches!(a, Action::Click { at: (29, 475), .. }), "{a:?}");
        // ...just until the spot has cooled.
        let (at, why) = clicked(b.decide(&shop, t0 + Duration::from_secs(7)));
        assert_eq!(at, (29, 475), "{why}");
        assert!(why.contains("market"), "{why}");
    }

    #[test]
    fn a_pause_is_not_a_stuck_game() {
        let t0 = Instant::now();
        let mut b = real_brain(Settings::default());
        let unknown = Reading {
            size: (960, 540),
            ..Reading::default()
        };
        b.decide(&unknown, t0);
        assert!(b.wants_restart(t0 + Duration::from_secs(600)));
        // The user took over in Idle mode meanwhile: once back, the clock starts again.
        b.paused();
        b.decide(&unknown, t0 + Duration::from_secs(600));
        assert!(!b.wants_restart(t0 + Duration::from_secs(601)));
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

    // ---- review fixes (v0.4.1) ------------------------------------------------------------

    #[test]
    fn a_price_that_lost_its_first_digits_reads_as_none() {
        use vision::coin_shine;
        let r = |x, y, w, h| Rect::new(x, y, w, h);
        // The trunk's "12,500" as read (960x540): the coin's shine (4x3, up high and 19 px
        // clear of the "1"), then 1, 2, ",", 5, 0, 0.
        let digits = [
            r(580, 452, 4, 16),
            r(587, 452, 8, 16),
            r(598, 465, 2, 6),
            r(603, 452, 9, 16),
            r(614, 452, 9, 16),
            r(625, 452, 10, 16),
        ];
        let shine = r(557, 450, 4, 3);
        let with = |lead: &[Rect], rest: &[Rect]| [lead, rest].concat();
        assert_eq!(coin_shine(&with(&[shine], &digits)), 1);
        // Shine read as two marks: both left out.
        assert_eq!(coin_shine(&with(&[r(550, 449, 2, 4), shine], &digits)), 2);
        // "1,250,000" with its "1" cut off: the "," before "250" sits on the baseline right
        // by its digit, so it stays (and the price is then nothing, not 250,000).
        assert_eq!(coin_shine(&digits[2..]), 0);
        assert_eq!(coin_shine(&with(&[shine], &digits[2..])), 1);
        assert_eq!(vision::parse_price(",500"), None);
        assert_eq!(vision::parse_price(",250,000"), None);

        // The real trunk dialog with "12" of its "12,500" painted out: no price (it read as
        // 500 when every leading mark was dropped), so nothing is bought on it.
        let mut img = fixture("upgrade_trunk_big_hud_960x540");
        let bg = img.px[460 * 960 + 570];
        for y in 446..474 {
            for x in 578..597 {
                img.px[y * 960 + x] = bg;
            }
        }
        let read = Library::get().read(&Canvas::with_hud(img, vision::HUD_SIZES[1]));
        assert_eq!(read.upgrade, Some((Furniture::Storage, None)));
    }

    /// The shop with one bubble that isn't a customer (the shop's pet's) at (400, 150).
    fn shop_with_pet() -> Reading {
        Reading {
            bubbles: vec![Bubble {
                center: (400, 150),
                tail: (400, 170),
                kind: BubbleKind::Item,
                yellow: false,
                scale: 1.0,
                score: 0.9,
            }],
            ..build_shop(30_000_000)
        }
    }

    fn no_build() -> Settings {
        Settings {
            build_mode: coinkeeper::types::BuildMode::Off,
            use_market: false,
            ..Settings::default()
        }
    }

    fn recenters(a: &Action) -> bool {
        matches!(a, Action::Click { why, .. } if why.contains("counter"))
    }

    /// The rest of a re-centring whose Design was tapped at `t`, as read on a big HUD: design
    /// mode's Edit Shop, Edit Shop's Go back (never an expansion plot), then design mode's
    /// Done. (Design, Done alone leave the camera where it was: live, the counter stayed under
    /// the crafting bar.)
    fn finish_recentre(b: &mut Brain, t: Instant) {
        let s = |n: u64| t + Duration::from_secs(n);
        let design = Reading {
            size: (600, 338),
            buttons: vec![
                (Button::EditShop, (566, 313)),
                (Button::DesignDone, (301, 304)),
            ],
            ..Reading::default()
        };
        let edit = Reading {
            size: (600, 338),
            buttons: vec![
                (Button::ExpandPlot, (297, 120)),
                (Button::GoBack, (300, 304)),
            ],
            ..Reading::default()
        };
        for (n, r, want) in [
            (1, &design, (566, 313)),
            (2, &edit, (300, 304)),
            // (Done once the camera had time to settle on the counter.)
            (5, &design, (301, 304)),
        ] {
            if n == 5 {
                // (Not a moment after Go back: the camera still gliding back.)
                let a = b.decide(r, s(3));
                assert!(matches!(a, Action::Wait(_)), "{a:?}");
            }
            let (at, why) = clicked(b.decide(r, s(n)));
            assert_eq!(at, want, "{n}: {why}");
            b.clicked(at, s(n));
        }
    }

    #[test]
    fn a_complete_passing_by_is_no_reason_to_recentre() {
        // Live, v0.5.1 in testing: a "COMPLETE" out of view at the counter showed for a moment as
        // the camera glided. 11 taps in 6 minutes, 8 held back (the tag gone by then), and 6
        // of those still led to a trip through Design and Edit Shop.
        let t0 = Instant::now();
        let ms = |n: u64| t0 + Duration::from_millis(n);
        let quiet = build_shop(30_000_000);
        let mut complete = quiet.clone();
        complete
            .buttons
            .push((Button::FurnitureComplete, (303, 119)));
        let taps = |a: &Action| matches!(a, Action::Click { at, .. } if *at == (303, 119));
        let mut b = build_brain(no_build());
        b.view_still(Duration::ZERO);
        let a = b.decide(&complete, t0);
        assert!(!taps(&a), "the view still moving: {a:?}");
        // At rest it is tapped...
        b.view_still(Duration::from_millis(300));
        let a = b.decide(&complete, ms(300));
        assert!(taps(&a), "{a:?}");
        // ...but held back, the tag gone: the camera wasn't moved, nothing to bring back.
        b.held((303, 119), ms(350));
        let a = b.decide(&quiet, ms(500));
        assert!(!recenters(&a), "{a:?}");
        // One that went in may have moved it.
        let a = b.decide(&complete, ms(8_000));
        assert!(taps(&a), "{a:?}");
        b.clicked((303, 119), ms(8_000));
        b.reacted((303, 119));
        let a = b.decide(&quiet, ms(9_000));
        assert!(recenters(&a), "{a:?}");
    }

    #[test]
    fn the_camera_settles_from_when_go_back_was_sent() {
        // A click waits out its delay before it is sent: the settle before Done runs from
        // the press, not from when Go back was decided on.
        let t0 = Instant::now();
        let s = |n: u64| t0 + Duration::from_secs(n);
        let quiet = build_shop(30_000_000);
        let mut b = build_brain(no_build());
        let mut n = 0;
        let a = loop {
            let a = b.decide(&quiet, s(n));
            if recenters(&a) || n > 400 {
                break a;
            }
            n += 5;
        };
        let (at, why) = clicked(a);
        assert!(why.contains("counter"), "{why}");
        b.clicked(at, s(n));
        let design = Reading {
            size: (600, 338),
            buttons: vec![
                (Button::EditShop, (566, 313)),
                (Button::DesignDone, (301, 304)),
            ],
            ..Reading::default()
        };
        let edit = Reading {
            size: (600, 338),
            buttons: vec![(Button::GoBack, (300, 304))],
            ..Reading::default()
        };
        let (at, _) = clicked(b.decide(&design, s(n + 1)));
        b.clicked(at, s(n + 1));
        let (at, _) = clicked(b.decide(&edit, s(n + 2)));
        assert_eq!(at, (300, 304));
        // Sent two seconds after it was decided on.
        b.clicked(at, s(n + 4));
        let a = b.decide(&design, s(n + 5));
        assert!(matches!(a, Action::Wait(_)), "{a:?}");
        let (at, why) = clicked(b.decide(&design, s(n + 7)));
        assert_eq!(at, (301, 304), "{why}");
    }

    #[test]
    fn a_recentring_held_back_half_way_is_tried_again_at_once() {
        // Back from the city the shop still fades in: Edit Shop's press is held back (the
        // spot changed). The counter stays hidden unless the re-centring starts over.
        let t0 = Instant::now();
        let s = |n: u64| t0 + Duration::from_secs(n);
        let quiet = build_shop(30_000_000);
        let mut b = build_brain(no_build());
        let mut n = 0;
        let a = loop {
            let a = b.decide(&quiet, s(n));
            if recenters(&a) || n > 400 {
                break a;
            }
            n += 5;
        };
        let (at, why) = clicked(a);
        assert!(why.contains("counter"), "{why}");
        b.clicked(at, s(n));
        let design = Reading {
            size: (600, 338),
            buttons: vec![
                (Button::EditShop, (566, 313)),
                (Button::DesignDone, (301, 304)),
            ],
            ..Reading::default()
        };
        let (at, _) = clicked(b.decide(&design, s(n + 1)));
        assert_eq!(at, (566, 313));
        b.held_briefly(at, s(n + 1));
        // Out of design mode, then straight into a new re-centring.
        let (at, why) = clicked(b.decide(&design, s(n + 2)));
        assert_eq!(at, (301, 304), "{why}");
        b.clicked(at, s(n + 2));
        let again = (n + 3..n + 30).any(|m| recenters(&b.decide(&quiet, s(m))));
        assert!(again, "no re-centring after the held press");
    }

    #[test]
    fn a_pets_bubble_doesnt_keep_the_counter_in_view() {
        let t0 = Instant::now();
        let s = |n: u64| t0 + Duration::from_secs(n);
        let mut b = build_brain(no_build());
        // Its bubble is tapped like a customer's; the pet's screen opens and is left.
        let (at, why) = clicked(b.decide(&shop_with_pet(), t0));
        assert_eq!(at, (400, 150), "{why}");
        b.clicked(at, t0);
        let pet = Reading {
            size: (600, 338),
            pet: true,
            buttons: vec![(Button::Back, (50, 300))],
            ..Reading::default()
        };
        let (at, why) = clicked(b.decide(&pet, s(2)));
        assert_eq!(at, (50, 300), "{why}");
        b.clicked(at, s(2));
        // From then on the shop shows only the pet's bubble: not served, and no customer for
        // three minutes brings the counter back into view.
        for n in (5..=175).step_by(5) {
            let a = b.decide(&shop_with_pet(), s(n));
            assert!(
                !matches!(&a, Action::Click { at, .. } if *at == (400, 150)) && !recenters(&a),
                "{n}: {a:?}"
            );
        }
        let a = b.decide(&shop_with_pet(), s(181));
        assert!(recenters(&a), "{a:?}");
    }

    #[test]
    fn time_away_from_the_shop_doesnt_count_as_the_counter_lost() {
        let t0 = Instant::now();
        let s = |n: u64| t0 + Duration::from_secs(n);
        let quiet = build_shop(30_000_000);
        let mut b = build_brain(no_build());
        // Two minutes of an empty shop, then five minutes away (the city, the market)...
        for n in (0..=120).step_by(5) {
            assert!(!recenters(&b.decide(&quiet, s(n))));
        }
        // ...and back: no re-centring straight away, only once the shop itself has shown no
        // customer for three minutes in all.
        for n in (430..=485).step_by(5) {
            let a = b.decide(&quiet, s(n));
            assert!(!recenters(&a), "{n}: {a:?}");
        }
        assert!(recenters(&b.decide(&quiet, s(491))));
        // A customer seen meanwhile restarts the count.
        let mut b = build_brain(no_build());
        let with_customer = Reading {
            bubbles: vec![Bubble {
                center: (200, 150),
                tail: (200, 170),
                kind: BubbleKind::Item,
                yellow: false,
                scale: 1.0,
                score: 0.9,
            }],
            ..quiet.clone()
        };
        for n in (0..=120).step_by(5) {
            b.decide(&quiet, s(n));
        }
        clicked(b.decide(&with_customer, s(125)));
        for n in (130..=300).step_by(5) {
            let a = b.decide(&quiet, s(n));
            assert!(!recenters(&a), "{n}: {a:?}");
        }
    }

    /// Drives `b` through `shop`, read every 5 s from `from` to `to` seconds after `t0`, through
    /// each re-centring (Design, Edit Shop and out): when each one started.
    fn recentre_times(b: &mut Brain, shop: &Reading, t0: Instant, from: u64, to: u64) -> Vec<u64> {
        let s = |n: u64| t0 + Duration::from_secs(n);
        let mut times = Vec::new();
        for n in (from..=to).step_by(5) {
            let a = b.decide(shop, s(n));
            if recenters(&a) {
                times.push(n);
                let (at, _) = clicked(a);
                b.clicked(at, s(n));
                finish_recentre(b, s(n));
            }
        }
        times
    }

    #[test]
    fn a_recentring_that_gives_up_half_way_is_tried_again() {
        // Live (v0.4.5 dev): Edit Shop didn't open after its tap, the re-centring gave up, and
        // the counter stayed out of sight until the next trip to the city 5 minutes later.
        let t0 = Instant::now();
        let s = |n: u64| t0 + Duration::from_secs(n);
        let design = Reading {
            size: (600, 338),
            buttons: vec![
                (Button::EditShop, (566, 313)),
                (Button::DesignDone, (301, 304)),
            ],
            ..Reading::default()
        };
        let quiet = build_shop(30_000_000);
        // The shop read every 5 s from `from` until a re-centring starts: when it does.
        let next = |b: &mut Brain, from: u64| {
            for n in (from..from + 2_000).step_by(5) {
                let a = b.decide(&quiet, s(n));
                if recenters(&a) {
                    let (at, _) = clicked(a);
                    b.clicked(at, s(n));
                    return n;
                }
            }
            panic!("no re-centring from {from}");
        };
        // Design tapped at `n`: onto Edit Shop, which never opens, given up on, and out of
        // design mode.
        let fail = |b: &mut Brain, n: u64| {
            let (at, _) = clicked(b.decide(&design, s(n + 1)));
            assert_eq!(at, (566, 313));
            b.clicked(at, s(n + 1));
            for k in (n + 3..n + 14).step_by(3) {
                assert!(matches!(b.decide(&design, s(k)), Action::Wait(_)), "{k}");
            }
            let (at, why) = clicked(b.decide(&design, s(n + 15)));
            assert_eq!(at, (301, 304), "{why}");
            b.clicked(at, s(n + 15));
        };
        let mut b = build_brain(no_build());
        let n = next(&mut b, 0);
        assert_eq!(n, 180, "the first once no customer has shown for 3 minutes");
        fail(&mut b, n);
        // Tried again at once, twice...
        let mut n = n;
        for _ in 0..2 {
            let again = next(&mut b, n + 20);
            assert_eq!(again, n + 20);
            fail(&mut b, again);
            n = again;
        }
        // ...then not straight away (the wait for customers as usual).
        assert!(next(&mut b, n + 20) > n + 60);
        // A re-centring that goes through starts the count afresh.
        let mut b = build_brain(no_build());
        let n = next(&mut b, 0);
        fail(&mut b, n);
        let n = next(&mut b, n + 20);
        finish_recentre(&mut b, s(n));
        let n = next(&mut b, n + 10);
        fail(&mut b, n);
        assert_eq!(next(&mut b, n + 20), n + 20, "tried again");
    }

    #[test]
    fn the_counter_is_brought_back_after_a_trip_to_the_city() {
        // Live (v0.4.5 dev, big HUD): back from the city, the shop showed the game's own
        // camera, the counter under the crafting bar, and nothing sold until the re-centring
        // minutes later. Now straight away, unless a customer shows first.
        let t0 = Instant::now();
        let s = |n: u64| t0 + Duration::from_secs(n);
        let city = Reading {
            size: (600, 338),
            buttons: vec![(Button::Shop, (29, 305)), (Button::Market, (141, 305))],
            ..Reading::default()
        };
        let quiet = build_shop(30_000_000);
        let mut b = build_brain(no_build());
        // A customer a moment ago: the counter is in view.
        let mut with_customer = quiet.clone();
        with_customer.bubbles = vec![Bubble {
            center: (200, 150),
            tail: (200, 170),
            kind: BubbleKind::Item,
            yellow: false,
            scale: 1.0,
            score: 0.9,
        }];
        clicked(b.decide(&with_customer, s(0)));
        let (at, why) = clicked(b.decide(&city, s(10)));
        assert_eq!(at, (29, 305), "{why}");
        b.clicked(at, s(10));
        let a = b.decide(&quiet, s(13));
        assert!(recenters(&a), "{a:?}");
        let (at, _) = clicked(a);
        b.clicked(at, s(13));
        finish_recentre(&mut b, s(13));
        assert!(!recenters(&b.decide(&quiet, s(20))));
        // A bubble showing on the way back is served first; it doesn't say the counter is in
        // view (live, one that was no customer kept the counter hidden for five minutes).
        let mut b = build_brain(no_build());
        clicked(b.decide(&with_customer, s(0)));
        let (at, _) = clicked(b.decide(&city, s(10)));
        b.clicked(at, s(10));
        let (at, why) = clicked(b.decide(&with_customer, s(13)));
        assert!(why.contains("customer"), "{why}");
        b.clicked(at, s(13));
        // (Its spot cooling, it is left alone, and the counter brought back.)
        let a = b.decide(&with_customer, s(15));
        assert!(recenters(&a), "{a:?}");
    }

    /// Design mode, and Edit Shop in it, as a re-centring sees them.
    fn design_mode() -> Reading {
        Reading {
            size: (600, 338),
            buttons: vec![
                (Button::EditShop, (566, 313)),
                (Button::DesignDone, (301, 304)),
            ],
            ..Reading::default()
        }
    }

    fn edit_shop() -> Reading {
        Reading {
            size: (600, 338),
            buttons: vec![(Button::GoBack, (300, 304))],
            ..Reading::default()
        }
    }

    /// A brain just back in the quiet `shop` from the city at `t0`: a re-centring is due.
    fn back_from_city(settings: Settings, t0: Instant) -> Brain {
        let mut b = build_brain(settings);
        let city = Reading {
            size: (600, 338),
            buttons: vec![(Button::Shop, (29, 305)), (Button::Market, (141, 305))],
            ..Reading::default()
        };
        assert_eq!(act(&mut b, &city, t0).0, (29, 305));
        b
    }

    #[test]
    fn a_recentring_goes_on_from_a_design_mode_that_opened_by_itself() {
        // Live, v0.5.1: a tap on a "COMPLETE" there was no room for opened design mode while the
        // Design press waited for the bottom bar: Design was then waited for, for 3 s, 9 times.
        let t0 = Instant::now();
        let ms = |n: u64| t0 + Duration::from_millis(n);
        let mut b = back_from_city(no_build(), t0);
        let a = b.decide(&build_shop(30_000_000), ms(3_000));
        assert!(recenters(&a), "{a:?}");
        b.click_failed();
        let a = b.decide(&design_mode(), ms(3_500));
        assert!(recenters(&a), "{a:?}");
        assert_eq!(clicked(a).0, (566, 313));
        // Still the shop: Design again at once.
        let mut b = back_from_city(no_build(), t0);
        let shop = build_shop(30_000_000);
        assert!(recenters(&b.decide(&shop, ms(3_000))));
        b.click_failed();
        let a = b.decide(&shop, ms(3_500));
        assert!(recenters(&a), "{a:?}");
        assert_eq!(Some(clicked(a).0), shop.button(Button::Design));
    }

    #[test]
    fn nothing_is_started_from_a_shop_the_city_is_opening_over() {
        // Live, v0.5.1: the shop still showed for 234 to 677 ms after City was pressed; Design was
        // pressed in it (to look into expanding), the city opened, and Edit Shop was waited for.
        let t0 = Instant::now();
        let ms = |n: u64| t0 + Duration::from_millis(n);
        let mut shop = build_shop(30_000_000);
        shop.buttons.push((Button::City, (29, 305)));
        let mut b = real_brain(Settings {
            build_upgrades: false,
            use_market: false,
            ..Settings::default()
        });
        trust_gold(&mut b, 30_000_000);
        let (at, why) = clicked(b.decide(&shop, t0));
        assert_eq!(at, (29, 305), "{why}");
        b.clicked(at, t0);
        b.reacted(at);
        b.view_still(Duration::from_secs(5));
        for n in [50, 300, 700] {
            let a = b.decide(&with_customer(&shop), ms(n));
            assert!(matches!(a, Action::Wait(_)), "{n}: {a:?}");
        }
        // Still the shop: the press wasn't taken, and is made once more...
        let (at, why) = clicked(b.decide(&shop, ms(1_050)));
        assert_eq!(at, (29, 305), "{why}");
        b.clicked(at, ms(1_050));
        assert!(matches!(b.decide(&shop, ms(1_500)), Action::Wait(_)));
        // ...only once: then the shop's work goes on.
        let (at, why) = clicked(b.decide(&shop, ms(2_100)));
        assert!(why.contains("expanding"), "{at:?} {why}");
    }

    #[test]
    fn a_press_an_errand_made_that_wasnt_taken_is_made_once_more() {
        // Live, v0.5.1: Go back pressed while Edit Shop's camera still moved did nothing, and
        // "Done" was waited for in Edit Shop for 3 s; a Done that did nothing cost 6 s.
        let t0 = Instant::now();
        let ms = |n: u64| t0 + Duration::from_millis(n);
        let mut b = back_from_city(no_build(), t0);
        assert_eq!(
            act(&mut b, &build_shop(30_000_000), ms(3_000)).0,
            (250, 312)
        );
        assert_eq!(act(&mut b, &design_mode(), ms(3_500)).0, (566, 313));
        assert_eq!(act(&mut b, &edit_shop(), ms(4_000)).0, (300, 304));
        // (Not while the camera moves, nor sooner than the game may take.)
        b.view_still(Duration::from_millis(100));
        let a = b.decide(&edit_shop(), ms(5_100));
        assert!(matches!(a, Action::Wait(_)), "{a:?}");
        b.view_still(Duration::from_millis(400));
        let a = b.decide(&edit_shop(), ms(4_900));
        assert!(matches!(a, Action::Wait(_)), "{a:?}");
        assert_eq!(act(&mut b, &edit_shop(), ms(5_200)).0, (300, 304));
        // Its settle starts over with it, and the errand goes on.
        let a = b.decide(&design_mode(), ms(5_500));
        assert!(matches!(a, Action::Wait(_)), "{a:?}");
        assert_eq!(act(&mut b, &design_mode(), ms(5_900)).0, (301, 304));
        // Done not taken either: once more, and no more than that.
        let a = b.decide(&design_mode(), ms(6_300));
        assert!(matches!(a, Action::Wait(_)), "{a:?}");
        let a = b.decide(&design_mode(), ms(7_000));
        assert!(recenters(&a), "{a:?}");
        let (at, _) = clicked(a);
        assert_eq!(at, (301, 304));
        b.clicked(at, ms(7_000));
        let a = b.decide(&design_mode(), ms(8_100));
        assert!(!recenters(&a), "{a:?}");
    }

    #[test]
    fn a_quest_dialog_without_explore_is_closed_soon() {
        // Live: of 77 quest areas opened, 61 showed no Explore (no heroes free) and were each
        // waited on for 3 s; the other 16 showed it within 371 ms of the tap.
        let t0 = Instant::now();
        let ms = |n: u64| t0 + Duration::from_millis(n);
        let mut city = read("city_958x1000.png");
        city.buttons.retain(|(k, _)| *k != Button::Complete);
        let areas = read("quest_areas_960x540.png");
        let team = read("quest_team_960x540.png");
        let mut none = team.clone();
        none.buttons.retain(|(k, _)| *k != Button::Explore);
        let close = none.button(Button::Close).expect("the dialog's X");
        let opened = || {
            let mut b = real_brain(Settings {
                use_market: false,
                ..Settings::default()
            });
            act(&mut b, &city, t0);
            act(&mut b, &areas, ms(1_000));
            b.view_still(Duration::from_millis(500));
            b
        };
        let mut b = opened();
        assert!(matches!(b.decide(&none, ms(1_400)), Action::Wait(_)));
        assert_eq!(clicked(b.decide(&none, ms(1_800))).0, close);
        // Explore a little late is still pressed; the list of areas still up is no such dialog.
        let mut b = opened();
        assert!(matches!(b.decide(&none, ms(1_600)), Action::Wait(_)));
        assert_eq!(act(&mut b, &team, ms(1_650)).1, Intent::QuestStart);
        let mut list = none.clone();
        list.buttons.push((Button::QuestArea, (262, 433)));
        assert!(matches!(opened().decide(&list, ms(1_800)), Action::Wait(_)));
    }

    #[test]
    fn a_quiet_shop_is_recentred_less_and_less_often() {
        // Live in v0.4.1 the shop was just quiet, and Design, Done ran every 3 minutes. Each
        // re-centring no customer follows doubles the wait for the next: 3, 6, then 12
        // minutes at most.
        let t0 = Instant::now();
        let quiet = build_shop(30_000_000);
        let mut b = build_brain(no_build());
        assert_eq!(
            recentre_times(&mut b, &quiet, t0, 0, 2_700),
            [180, 540, 1_260, 1_980, 2_700]
        );
        // One customer isn't a busy shop: the wait stays at 12 minutes. (v0.4.1 went back to 3
        // on any customer, and re-centred 17 times in under 3 hours of a shop one came to every
        // few minutes.)
        let s = |n: u64| t0 + Duration::from_secs(n);
        let customer = with_customer(&quiet);
        let serve = |b: &mut Brain, n: u64| {
            let (at, why) = clicked(b.decide(&customer, s(n)));
            assert!(why.contains("customer"), "{why}");
            b.clicked(at, s(n));
        };
        serve(&mut b, 2_800);
        assert_eq!(recentre_times(&mut b, &quiet, t0, 2_805, 3_700), [3_520]);
        // Customers showing steadily for 10 minutes (one a minute, the shop read every 5 s in
        // between): back to 3 minutes.
        for n in (3_705..=4_365).step_by(5) {
            if (n - 3_705) % 60 == 0 {
                serve(&mut b, n);
            } else {
                assert!(!recenters(&b.decide(&quiet, s(n))), "{n}");
            }
        }
        assert_eq!(recentre_times(&mut b, &quiet, t0, 4_370, 4_600), [4_545]);
        // A restarted game starts afresh too: its own camera is brought back to the counter at
        // once, then the wait is 3 minutes again.
        recentre_times(&mut b, &quiet, t0, 4_605, 5_000);
        b.restarted(s(5_000));
        assert_eq!(
            recentre_times(&mut b, &quiet, t0, 5_005, 5_200),
            [5_005, 5_185]
        );
    }

    /// `shop` with a customer waiting.
    fn with_customer(shop: &Reading) -> Reading {
        Reading {
            bubbles: vec![Bubble {
                center: (200, 150),
                tail: (200, 170),
                kind: BubbleKind::Item,
                yellow: false,
                scale: 1.0,
                score: 0.9,
            }],
            ..shop.clone()
        }
    }

    #[test]
    fn a_shop_a_customer_comes_to_every_few_minutes_is_seldom_recentred() {
        // Live in v0.4.1: 17 re-centrings in under 3 hours, each customer putting the wait back
        // to 3 minutes. Now one, after the first 3 quiet minutes; the next wait (6 minutes) is
        // longer than the gap between two customers.
        let t0 = Instant::now();
        let s = |n: u64| t0 + Duration::from_secs(n);
        let quiet = build_shop(30_000_000);
        let customer = with_customer(&quiet);
        let mut b = build_brain(no_build());
        let mut times = Vec::new();
        for from in (0..3 * 60 * 60).step_by(5 * 60) {
            let (at, why) = clicked(b.decide(&customer, s(from)));
            assert!(why.contains("customer"), "{why}");
            b.clicked(at, s(from));
            times.extend(recentre_times(&mut b, &quiet, t0, from + 5, from + 295));
        }
        assert_eq!(times, [180]);
    }

    #[test]
    fn a_look_for_furniture_brings_the_counter_back_straight_after() {
        // Its taps on the shop floor may have moved the camera: the counter is brought back
        // as soon as the look is over, not minutes later for want of a customer (however long
        // the wait has grown in a quiet shop).
        let t0 = Instant::now();
        let s = |n: u64| t0 + Duration::from_secs(n);
        let shop = build_shop(30_000_000);
        let bar = Reading {
            size: (600, 338),
            buttons: vec![
                (Button::FurnitureUpgrade, (444, 303)),
                (Button::Back, (323, 305)),
            ],
            ..Reading::default()
        };
        let mut b = build_brain(upgrades_only());
        trust_gold(&mut b, 30_000_000);
        let (_, intent) = act(&mut b, &shop, s(0));
        assert_eq!(intent, Intent::Navigate);
        assert_eq!(act(&mut b, &bar, s(2)).0, (444, 303));
        let dialog = upgrade_dialog(Furniture::Rack, 100_000, 30_000_000);
        assert_eq!(act(&mut b, &dialog, s(4)).1, Intent::Upgrade);
        // Paid for; Back out of the piece's bar...
        assert_eq!(act(&mut b, &bar, s(6)).0, (323, 305));
        // ...and straight into a re-centring.
        let a = b.decide(&shop, s(8));
        assert!(recenters(&a), "{a:?}");
    }

    #[test]
    fn routine_checks_that_find_nothing_are_not_going_round_in_circles() {
        // A quiet night: the crafting menu with nothing to make every 3 minutes, a re-centring
        // now and then, the city, Goals. Such clicks get nothing counted done, and in v0.4.1
        // they added up to "30 clicks without getting anything done": 3 needless restarts of
        // the game. Back in the shop, a routine round's clicks are forgiven.
        let t0 = Instant::now();
        let s = |n: u64| t0 + Duration::from_secs(n);
        // A survey of every tab of the crafting menu, nothing to make: some 30 clicks, all of
        // them forgiven (two such looks in a quiet spell would otherwise restart the game).
        let mut b = real_brain(no_build());
        let floor = big("craft_slots_free_big_hud_960x540");
        let mut bare = CraftMenu::on(0);
        bare.bare = true;
        let whys = craft_trip(&mut b, &floor, &mut bare, t0);
        let survey = 1 + whys.len() as u32;
        assert!(survey > 20, "{whys:#?}");
        assert_eq!(b.take_excused(), 0, "not before it is back in the shop");
        assert_eq!(
            b.routine_clicks(),
            survey,
            "though the restart check leaves them out already"
        );
        b.decide(&floor, s(300));
        assert_eq!(b.take_excused(), survey, "the whole survey");
        let shop = Reading {
            size: (960, 540),
            shop: true,
            craft_slot_free: true,
            buttons: vec![(Button::City, (29, 507)), (Button::Craft, (902, 508))],
            ..Reading::default()
        };

        // A crafting menu that doesn't read is opened again within seconds: no routine look,
        // its clicks still count.
        let unread = Reading {
            size: (960, 540),
            buttons: vec![(Button::Close, (941, 61))],
            ..Reading::default()
        };
        let mut b = real_brain(no_build());
        assert_eq!(act(&mut b, &shop, s(0)).0, (902, 508));
        assert!(matches!(b.decide(&unread, s(2)), Action::Wait(_)));
        assert_eq!(act(&mut b, &unread, s(15)).0, (941, 61));
        assert_eq!(b.routine_clicks(), 0);
        b.decide(&shop, s(17));
        assert_eq!(b.take_excused(), 0);

        // A re-centring for want of customers: Design, Edit Shop, Go back, Done.
        let quiet = build_shop(30_000_000);
        let mut b = build_brain(no_build());
        assert_eq!(recentre_times(&mut b, &quiet, t0, 0, 180), [180]);
        b.decide(&quiet, s(185));
        assert_eq!(b.take_excused(), 4);
    }

    #[test]
    fn a_look_goes_on_past_an_arrow_not_yet_pressed_or_not_yet_turned() {
        let t0 = Instant::now();
        let ms = |t: Instant, n: u64| t + Duration::from_millis(n);
        let arrow = (243, 171);
        let close = (571, 58);
        // Trunks it won't buy (over 10% of the gold), all different.
        let trunk = upgrade_dialog(Furniture::Storage, 12_500, 100_000);
        let other = upgrade_dialog(Furniture::Storage, 40_000, 100_000);
        let start = || {
            let mut b = build_brain(upgrades_only());
            let t = to_upgrade_dialog(&mut b, t0);
            trust_gold(&mut b, 100_000);
            (b, t)
        };
        // The arrow decided on but not pressed (the mouse was busy): decided on again, not
        // taken for the arrow having come back round.
        let (mut b, t) = start();
        let (at, _) = clicked(b.decide(&trunk, t));
        assert_eq!(at, arrow);
        b.click_failed();
        let (at, why) = clicked(b.decide(&trunk, ms(t, 1_000)));
        assert_eq!(at, arrow, "{why}");
        // Held back (the spot changed under it): waited for, then pressed.
        let (mut b, t) = start();
        let (at, _) = clicked(b.decide(&trunk, t));
        b.held(at, t);
        let a = b.decide(&trunk, ms(t, 1_000));
        assert!(matches!(a, Action::Wait(_)), "{a:?}");
        let (at, why) = clicked(b.decide(&trunk, ms(t, 7_000)));
        assert_eq!(at, arrow, "{why}");
        // Pressed, the dialog not turned yet: a moment's wait, then on with the next piece.
        let (mut b, t) = start();
        let (at, _) = clicked(b.decide(&trunk, t));
        b.clicked(at, t);
        let a = b.decide(&trunk, ms(t, 500));
        assert!(matches!(a, Action::Wait(_)), "{a:?}");
        b.reacted(at);
        let (at, why) = clicked(b.decide(&other, ms(t, 1_200)));
        assert_eq!(at, arrow, "{why}");
        b.clicked(at, ms(t, 1_200));
        b.reacted(at);
        // The first one again: round the kind, the look over.
        let (at, why) = clicked(b.decide(&trunk, ms(t, 4_000)));
        assert_eq!(at, close, "{why}");
    }

    #[test]
    fn passes_over_a_stack_one_offer_cant_make_worth_listing() {
        let t0 = Instant::now();
        let s = |ms: u64| t0 + Duration::from_millis(ms);
        // The picker as read, with one more card: 30 of an item worth 2,000 (29 spare, 58,000
        // gold), under the Studded Armor's 20 spare at 3,150 (63,000), so the armor is picked.
        let mut picker = big("offer_picker_big_hud_960x540");
        let armor = *picker
            .offer_cards
            .iter()
            .find(|c| c.value == Some(3_150))
            .expect("the Studded Armor");
        let helms = vision::OfferCard {
            at: (100, 150),
            count: Some(30),
            value: Some(2_000),
        };
        picker.offer_cards.push(helms);
        let create = big("create_listing_big_hud_960x540");
        let quantity = big("offer_quantity_max_big_hud_960x540");
        let mut b = real_brain(Settings {
            market_min_listing: 30_000,
            ..Settings::default()
        });
        clicked(on_step(&mut b, &listings(), s(0)));
        clicked(on_step(&mut b, &create, s(2_000)));
        let (at, why) = clicked(on_step(&mut b, &picker, s(4_000)));
        assert_eq!(at, armor.at, "{why}");
        clicked(on_step(
            &mut b,
            &big("offer_quantity_big_hud_960x540"),
            s(6_000),
        ));
        // The game takes 6 of it in one offer (22,110 gold after tax): closed.
        let (at, why) = clicked(on_step(&mut b, &quantity, s(7_000)));
        assert_eq!(Some(at), quantity.button(Button::Close), "{why}");
        // The next visit: the helms (29 at 2,340 after tax: 67,860), not the armor again.
        let later = 7_000 + 16 * 60 * 1_000;
        let (at, why) = clicked(on_step(&mut b, &listings(), s(later)));
        assert_eq!(Some(at), listings().button(Button::MarketSlot), "{why}");
        clicked(on_step(&mut b, &create, s(later + 2_000)));
        let (at, why) = clicked(on_step(&mut b, &picker, s(later + 4_000)));
        assert_eq!(at, helms.at, "{why}");
    }

    #[test]
    fn an_offer_paid_in_gems_is_no_gold_missed() {
        // The "x18k" card with its gold coin turned to a gem: no gold, and none missed.
        let mut img = fixture("market_collect_big_hud_960x540");
        for y in 328..372 {
            for x in 262..378 {
                let p = &mut img.px[y * 960 + x];
                let [r, g, b] = p.map(i32::from);
                if r > 190 && g > 80 && r - b > 120 {
                    *p = [60, 160, 230];
                }
            }
        }
        let r = Library::get().read(&Canvas::with_hud(img, vision::HUD_SIZES[1]));
        assert!(r.button(Button::CollectMarket).is_some());
        assert_eq!((r.trade_gold, r.trade_unread), (None, false));
        // Pictures of trades whose gold didn't read: one now and then, not one per card.
        use coinkeeper::bot::{TRADE_PICTURE_EVERY, Throttle};
        let t0 = Instant::now();
        let mut pictures = Throttle::new(TRADE_PICTURE_EVERY);
        assert!(pictures.ready(t0));
        assert!(!pictures.ready(t0 + Duration::from_secs(60)));
        assert!(!pictures.ready(t0 + TRADE_PICTURE_EVERY - Duration::from_secs(1)));
        assert!(pictures.ready(t0 + TRADE_PICTURE_EVERY));
        assert!(!pictures.ready(t0 + TRADE_PICTURE_EVERY + Duration::from_secs(1)));
    }

    #[test]
    fn only_a_finished_tag_is_taken_for_complete() {
        // The finished expansion's tag (green bar 473,206 71x14 at 960x540) is one...
        let tag = fixture("camera_off_counter_big_hud_960x540");
        assert_eq!(vision::complete_bars(&tag).len(), 1);
        let green = |p: [u8; 3]| {
            let [r, g, b] = p.map(i32::from);
            g > 170 && g > r + 80 && g > b + 80
        };
        let white = |p: [u8; 3]| {
            let (lo, hi) = (*p.iter().min().unwrap(), *p.iter().max().unwrap());
            lo >= 165 && hi - lo <= 90
        };
        // ...but not one still filling: the last 20 px of the bar its dark, empty track.
        let mut filling = tag.clone();
        for y in 200..224 {
            for x in 524..546 {
                if green(filling.px[y * 960 + x]) {
                    filling.px[y * 960 + x] = [55, 45, 40];
                }
            }
        }
        assert!(vision::complete_bars(&filling).is_empty());
        // Nor one with no "COMPLETE" over it, a timer across its middle instead.
        let mut timer = tag.clone();
        for y in 190..222 {
            for x in 470..548 {
                if white(timer.px[y * 960 + x]) && !(x >= 540 && y >= 205) {
                    timer.px[y * 960 + x] = if y >= 207 {
                        [60, 225, 90]
                    } else {
                        [120, 90, 60]
                    };
                }
            }
        }
        for y in 210..218 {
            for x in 492..522 {
                timer.px[y * 960 + x] = [250; 3];
            }
        }
        assert!(vision::complete_bars(&timer).is_empty());
    }

    #[test]
    fn an_upgrade_still_going_is_no_complete_tag_to_tap() {
        // Live: a piece's upgrade with "2h 59m" to go (its tag: green arrow, timer) over the
        // shop at 1600x900, the HUD large. Read at either HUD size, nothing is taken for a
        // "COMPLETE".
        let img = fixture("upgrade_in_progress_big_hud_960x540");
        assert!(vision::complete_bars(&img).is_empty());
        for hud in vision::HUD_SIZES {
            let r = Library::get().read(&Canvas::with_hud(img.clone(), hud));
            assert!(r.shop || hud < 1.5, "{hud}: {:?}", r.seen);
            assert!(
                r.button(Button::FurnitureComplete).is_none(),
                "{hud}: {:?}",
                r.buttons
            );
            // Nor is the tag (about 615..695, 205..230 at 1600x900) tapped as anything else.
            let t0 = Instant::now();
            let mut b = build_brain(no_build());
            for n in 0..5 {
                if let Action::Click { at, why, .. } = b.decide(&r, t0 + Duration::from_secs(n)) {
                    let p = px_of(&r, at);
                    assert!(
                        !((590..=720).contains(&p.0) && (180..=250).contains(&p.1)),
                        "{hud}: {why} at {p:?}"
                    );
                    b.clicked(at, t0 + Duration::from_secs(n));
                }
            }
        }
    }

    // ---- v0.4.4: the queue half under the crafting slots (Large HUD captures) ----

    /// The customers' bubbles (not "!") of `r`, in 1600x900 window pixels.
    fn customers_px(r: &Reading) -> Vec<(u32, u32)> {
        r.bubbles
            .iter()
            .filter(|b| b.kind != BubbleKind::Talk)
            .map(|b| px_of(r, b.center))
            .collect()
    }

    fn near_px(r: &Reading, at: (u32, u32), want: (u32, u32), tol: u32) -> bool {
        near(px_of(r, at), want, tol)
    }

    /// Where the game's bottom bar and crafting slots start, in 1600x900 window pixels:
    /// nothing tapped as a customer may be below it.
    const SLOTS_TOP_PX: u32 = 740;

    #[test]
    fn finds_the_customers_queued_under_the_crafting_slots() {
        // Live, v0.4.3: no sale in 40 minutes. Only the shopkeeper's own bubble (975,605) was
        // seen: the yellow gift bubble's tail hung below where tails were looked for, and the
        // front customer's bubble had its tail and lower half under the Ready slots.
        let r = at_big("shop_customers_under_bar_big_hud_960x540");
        assert!(r.shop);
        let found = customers_px(&r);
        assert_eq!(found.len(), 3, "{found:?} in {:#?}", r.bubbles);
        let yellow = r
            .bubbles
            .iter()
            .find(|b| near_px(&r, b.center, (840, 665), 20))
            .unwrap_or_else(|| panic!("no yellow gift bubble in {found:?}"));
        assert!(yellow.yellow, "{yellow:?}");
        // The front customer: tapped on what shows of the bubble (720 of 1600x900 tapped live
        // sold to them), never on the Ready slot below it.
        let front = r
            .bubbles
            .iter()
            .find(|b| near_px(&r, b.center, (920, 716), 14))
            .unwrap_or_else(|| panic!("no front customer in {found:?}"));
        assert!(!front.yellow && px_of(&r, front.center).1 < SLOTS_TOP_PX - 10);
        // The last look before the click finds it there again (the tap isn't held back).
        let img = fixture("shop_customers_under_bar_big_hud_960x540");
        let frame = Frame {
            width: img.w,
            height: img.h,
            rgba: img
                .px
                .iter()
                .flat_map(|p| [p[0], p[1], p[2], 255])
                .collect(),
        };
        let check = coinkeeper::bot::Recheck::new(&frame, &r, vision::HUD_SIZES[1], front.center);
        assert_eq!(check.check(&frame), Ok(()));
        assert!(found.iter().any(|&p| near(p, (975, 605), 14)), "{found:?}");
        // The same queue with a helper's yellow lightning bubble in it (the "!" beside it is a
        // story NPC, never served).
        let r = at_big("shop_counter_low_big_hud_960x540");
        let found = customers_px(&r);
        assert!(found.iter().any(|&p| near(p, (840, 665), 20)), "{found:?}");
        assert!(found.iter().any(|&p| near(p, (975, 605), 14)), "{found:?}");
        assert!(!found.iter().any(|&p| near(p, (922, 712), 30)), "{found:?}");
        // Zoomed in: a bubble all but its top under the third slot.
        let r = at_big("shop_zoomed_in_big_hud_960x540");
        let found = customers_px(&r);
        assert_eq!(found.len(), 1, "{found:?}");
        assert!(near(found[0], (1130, 712), 16), "{found:?}");
        assert!(found[0].1 < SLOTS_TOP_PX - 10, "{found:?}");
    }

    #[test]
    fn a_steam_purchase_window_is_seen_and_no_game_screen_looks_like_one() {
        // Live, v0.4.4 in testing: Steam's "Purchase" window for a $29.99 bundle opened over the
        // game, and the bot tapped it 47 times as a story dialog. The loop now closes the game
        // the moment it shows, before reading or deciding anything.
        let frame_of = |img: &Image| Frame {
            width: img.w,
            height: img.h,
            rgba: img
                .px
                .iter()
                .flat_map(|&[r, g, b]| [r, g, b, 255])
                .collect(),
        };
        let steam = fixture("steam_purchase_960x540");
        assert!(vision::steam_window(&frame_of(&steam)));
        // Smaller (a bigger game window), anywhere (in a corner too), over black or a dimmed
        // shop, in grey: still seen.
        let shop = fixture("shop_big_hud_960x540");
        let (wx, wy, ww, wh) = (120u32, 67u32, 720u32, 405u32);
        for scale in [100u32, 75, 60, 50] {
            for place in 0..5 {
                for grey in [false, true] {
                    for dim in [false, true] {
                        let (sw, sh) = (ww * scale / 100, wh * scale / 100);
                        // The middle, off it, and in each corner.
                        let (ox, oy) = match place {
                            0 => ((960 - sw) / 2, (540 - sh) / 2),
                            1 => ((960 - sw) / 3, (540 - sh) * 2 / 3),
                            2 => (10, 10),
                            3 => (950 - sw, 10),
                            _ => (950 - sw, 530 - sh),
                        };
                        let mut img = shop.clone();
                        for p in img.px.iter_mut() {
                            *p = if dim { p.map(|c| c / 5) } else { [0; 3] };
                        }
                        for y in 0..sh {
                            for x in 0..sw {
                                let mut p = steam.get(wx + x * 100 / scale, wy + y * 100 / scale);
                                if grey {
                                    let v = ((p[0] as u32 + p[1] as u32 + p[2] as u32) / 3) as u8;
                                    p = [v, v, v.saturating_add(2)];
                                }
                                let (px, py) = (ox + x, oy + y);
                                img.px[(py * 960 + px) as usize] = p;
                            }
                        }
                        assert!(
                            vision::steam_window(&frame_of(&img)),
                            "{scale}% at {ox},{oy} grey {grey} dim {dim}"
                        );
                    }
                }
            }
        }
        let mut names: Vec<&str> = SCREENS
            .iter()
            .map(|s| s.0)
            .chain(PIECES.iter().map(|p| p.0))
            .filter(|&n| n != "steam_purchase_960x540")
            .collect();
        names.dedup();
        for name in names {
            assert!(
                !vision::steam_window(&frame_of(&fixture(name))),
                "{name} taken for a Steam purchase window"
            );
        }
    }

    #[test]
    fn bubbles_covered_by_the_bar_are_seen_only_in_the_shop_and_only_where_they_are() {
        // Bubbles found by their paper rather than their tails (no tail score): only the ones
        // the bar or the slots hide, and none on any other screenshot, at either HUD size.
        let mut names: Vec<&str> = SCREENS
            .iter()
            .map(|s| s.0)
            .chain(PIECES.iter().map(|p| p.0))
            .collect();
        names.dedup();
        let mut got = Vec::new();
        for name in names {
            for hud in vision::HUD_SIZES {
                let r = read_hud(name, hud).clone();
                for b in r.bubbles.iter().filter(|b| b.score == 0.0) {
                    assert!(r.shop, "{name} at {hud}: {b:?}");
                    let (x, y) = px_of(&r, b.center);
                    got.push(format!("{name} {hud}: {},{}", x / 10 * 10, y / 10 * 10));
                }
            }
        }
        assert_eq!(
            got,
            [
                // (The yellow gift low in the 1280x673 shop, its tail on the bar.)
                "craft_ready_1280x673 1: 1200,760",
                "craft_ready_pulse_1280x673 1: 1200,760",
                "craft_running_1280x673 1: 1200,760",
                "shop_customers_under_bar_big_hud_960x540 1.6: 920,710",
                "shop_zoomed_in_big_hud_960x540 1.6: 1130,710",
            ]
        );
    }

    /// The bot loop on a screen that never changes: every click goes unanswered (as the live
    /// shop's bubble did, and the crafts the full inventory won't take). The clicks made over
    /// `secs` seconds, in 1600x900 window pixels.
    fn unanswered_clicks(b: &mut Brain, r: &Reading, secs: u64) -> Vec<((u32, u32), String)> {
        let t0 = Instant::now();
        let mut clicks = Vec::new();
        let mut t = Duration::ZERO;
        while t < Duration::from_secs(secs) {
            let now = t0 + t;
            match b.decide(r, now) {
                Action::Click { at, why, .. } => {
                    b.clicked(at, now);
                    t += Duration::from_millis(2600);
                    b.no_reaction(at, t0 + t);
                    clicks.push((px_of(r, at), why));
                }
                _ => t += Duration::from_secs(1),
            }
        }
        clicks
    }

    #[test]
    fn sells_to_the_queue_under_the_ready_slots_instead_of_tapping_the_shopkeeper() {
        // The 0-sales state: inventory full (the finished crafts can't be collected), the
        // queue half under the slots. The front customer is served first, and the shopkeeper's
        // bubble, which never reacts, is soon left alone.
        let r = at_big("shop_customers_under_bar_big_hud_960x540");
        let mut b = real_brain(Settings::default());
        let clicks = unanswered_clicks(&mut b, &r, 5 * 60);
        let served: Vec<_> = clicks
            .iter()
            .filter(|(_, why)| why.contains("customer"))
            .map(|(p, _)| *p)
            .collect();
        let front = served
            .iter()
            .position(|&p| near(p, (920, 716), 14))
            .unwrap_or_else(|| panic!("the front customer never served: {clicks:?}"));
        // Nearest the counter first: no other customer before them.
        assert_eq!(front, 0, "{served:?}");
        assert!(
            served.iter().any(|&p| near(p, (840, 665), 20)),
            "the yellow gift never tapped: {served:?}"
        );
        // None of it below the top of the slots (the Ready label would collect a craft).
        assert!(served.iter().all(|p| p.1 < SLOTS_TOP_PX), "{served:?}");
        let shopkeeper = served.iter().filter(|&&p| near(p, (975, 605), 14)).count();
        assert!(
            (1..=3).contains(&shopkeeper),
            "the shopkeeper's bubble tapped {shopkeeper} times in 5 min: {served:?}"
        );
    }

    #[test]
    fn leaves_a_bubble_alone_after_taps_it_doesnt_react_to() {
        // Only the shopkeeper's bubble on screen (the live shop's every 6 s for 25 min).
        let mut r = at_big("shop_customers_under_bar_big_hud_960x540");
        let size = r.size;
        let shopkeeper =
            |p: (u32, u32)| near((p.0 * 1600 / size.0, p.1 * 900 / size.1), (975, 605), 14);
        r.bubbles.retain(|b| shopkeeper(b.center));
        r.buttons
            .retain(|(k, _)| !matches!(k, Button::CollectCraft | Button::FurnitureComplete));
        assert_eq!(r.bubbles.len(), 1);
        let at = r.bubbles[0].center;
        let t0 = Instant::now();
        let mut b = real_brain(Settings::default());
        for n in 0..3 {
            let now = t0 + Duration::from_secs(10 * n);
            let (tap, why) = clicked(b.decide(&r, now));
            assert_eq!(tap, at, "tap {n}: {why}");
            b.clicked(tap, now);
            b.no_reaction(tap, now + Duration::from_secs(3));
        }
        // Then it's left alone for minutes...
        for s in [40, 120, 280] {
            if let Action::Click { at: tap, why, .. } = b.decide(&r, t0 + Duration::from_secs(s)) {
                assert!(!near(tap, at, 6), "{s} s: {why}");
                b.clicked(tap, t0 + Duration::from_secs(s));
            }
        }
        // ...and tried again after that.
        let late = t0 + Duration::from_secs(10 * 60);
        let tries = (0..20)
            .filter_map(|n| match b.decide(&r, late + Duration::from_secs(7 * n)) {
                Action::Click { at: tap, .. } => {
                    b.clicked(tap, late + Duration::from_secs(7 * n));
                    Some(tap)
                }
                _ => None,
            })
            .filter(|&tap| tap == at)
            .count();
        assert!(tries > 0, "never tried again");
        // A tap that opened a customer's dialog in between starts the count again...
        let mut b = real_brain(Settings::default());
        for n in 0..6 {
            let now = t0 + Duration::from_secs(10 * n);
            let (tap, _) = clicked(b.decide(&r, now));
            assert_eq!(tap, at, "tap {n}");
            b.clicked(tap, now);
            if n % 2 == 0 {
                b.no_reaction(tap, now + Duration::from_secs(3));
            } else {
                b.reacted(tap);
                b.decide(&sell_dialog(Some(50)), now + Duration::from_millis(300));
            }
        }
        // ...but not one the game seemed to react to with no dialog after (live: the
        // shopkeeper's gift bubble bobs; tapped 13 times in a row, every 7 s): the bubble still
        // there after it is a miss.
        let mut b = real_brain(Settings::default());
        let mut taps = 0;
        for n in 0..12 {
            let now = t0 + Duration::from_secs(10 * n);
            if let Action::Click { at: tap, .. } = b.decide(&r, now) {
                b.clicked(tap, now);
                if tap == at {
                    taps += 1;
                    if n % 2 == 0 {
                        b.no_reaction(tap, now + Duration::from_millis(400));
                    } else {
                        b.reacted(tap);
                    }
                }
            }
        }
        assert_eq!(taps, 3, "then left alone");
        // A bubble just tapped isn't tapped again while its dialog may still be opening.
        let mut b = real_brain(Settings::default());
        let (tap, _) = clicked(b.decide(&r, t0));
        b.clicked(tap, t0);
        b.reacted(tap);
        assert!(matches!(
            b.decide(&r, t0 + Duration::from_millis(100)),
            Action::Wait(_)
        ));
        // Nor is another (its dialog would come in over the tap): with two bubbles each
        // seeming to react, they were tapped by turns, neither ever a miss.
        let mut many = at_big("shop_customers_under_bar_big_hud_960x540");
        many.buttons
            .retain(|(k, _)| !matches!(k, Button::CollectCraft | Button::FurnitureComplete));
        assert!(many.bubbles.len() >= 2);
        let mut b = real_brain(Settings::default());
        let (tap, why) = clicked(b.decide(&many, t0));
        assert!(many.bubbles.iter().any(|b| b.center == tap), "{why}");
        b.clicked(tap, t0 + Duration::from_millis(100));
        b.reacted(tap);
        for ms in [200, 500] {
            match b.decide(&many, t0 + Duration::from_millis(ms)) {
                Action::Wait(_) => {}
                Action::Click { at, why, .. } => panic!("{ms} ms: {at:?} {why}"),
            }
        }
        // Nor after the miss that gives up on one: its dialog may still come.
        let mut b = real_brain(Settings::default());
        let mut third = t0;
        for n in 0..3 {
            third = t0 + Duration::from_secs(10 * n);
            let (tap, _) = clicked(b.decide(&r, third));
            b.clicked(tap, third);
            b.no_reaction(tap, third + Duration::from_millis(400));
        }
        let soon = b.decide(&many, third + Duration::from_millis(500));
        assert!(matches!(soon, Action::Wait(_)), "{soon:?}");
        clicked(b.decide(&many, third + Duration::from_millis(700)));
        // Its dialog coming after all: that was a customer, and the next one there is served.
        let mut b = real_brain(Settings::default());
        for n in 0..3 {
            third = t0 + Duration::from_secs(10 * n);
            let (tap, _) = clicked(b.decide(&r, third));
            b.clicked(tap, third);
            b.no_reaction(tap, third + Duration::from_millis(400));
        }
        b.decide(&sell_dialog(Some(50)), third + Duration::from_millis(500));
        let (tap, why) = clicked(b.decide(&r, third + Duration::from_secs(10)));
        assert_eq!(tap, at, "{why}");
        // Misses minutes apart (lag now and then) don't add up to a dead bubble either.
        let mut b = real_brain(Settings::default());
        for n in 0..6 {
            let now = t0 + Duration::from_secs(90 * n);
            let (tap, _) = clicked(b.decide(&r, now));
            assert_eq!(tap, at, "spaced tap {n}");
            b.clicked(tap, now);
            b.no_reaction(tap, now + Duration::from_secs(3));
        }
    }

    #[test]
    fn a_bubble_given_up_on_again_is_left_alone_longer() {
        // Live, v0.4.5 in testing: the shopkeeper's gift bubble was given up on every 5 minutes
        // and tapped again each time after (some 50 taps in ten minutes). Each time again, it
        // is left alone twice as long, up to 20 minutes.
        let mut r = at_big("shop_customers_under_bar_big_hud_960x540");
        let size = r.size;
        let shopkeeper =
            |p: (u32, u32)| near((p.0 * 1600 / size.0, p.1 * 900 / size.1), (975, 605), 14);
        r.bubbles.retain(|b| shopkeeper(b.center));
        r.buttons
            .retain(|(k, _)| !matches!(k, Button::CollectCraft | Button::FurnitureComplete));
        let at = r.bubbles[0].center;
        let t0 = Instant::now();
        let mut b = real_brain(Settings::default());
        // Gives up on it from `from` (seconds), `missed` taps on it already, and returns when it
        // is tapped next (that tap a miss too, once the bubble is still there after it).
        let give_up = |b: &mut Brain, from: u64, missed: u32| -> u64 {
            let mut misses = missed;
            let mut s = from;
            while misses < 3 {
                assert!(s < from + 10 * 60, "stopped tapping it ({misses} misses)");
                let now = t0 + Duration::from_secs(s);
                if let Action::Click { at: tap, .. } = b.decide(&r, now) {
                    b.clicked(tap, now);
                    if tap == at {
                        b.no_reaction(tap, now + Duration::from_secs(3));
                        misses += 1;
                    }
                }
                s += 10;
            }
            let notes = b.take_notes();
            assert!(
                notes.iter().any(|n| n.contains("leaving it alone")),
                "{notes:?}"
            );
            loop {
                assert!(s < from + 60 * 60, "never tried again");
                let now = t0 + Duration::from_secs(s);
                if let Action::Click { at: tap, .. } = b.decide(&r, now) {
                    b.clicked(tap, now);
                    if tap == at {
                        return s;
                    }
                }
                s += 30;
            }
        };
        let mut from = 0;
        let mut gaps = vec![];
        for n in 0..4 {
            let back = give_up(&mut b, from, u32::from(n > 0));
            gaps.push((back - from) / 60);
            from = back;
        }
        // (Minutes from the first miss to the next tap: 5, 10, then 20 at most.)
        assert!(matches!(gaps[..], [5, 10, 20, 20]), "{gaps:?}");
        // A sale at the spot (a real customer there after all) starts it afresh.
        let (at, why) =
            clicked(b.decide(&sell_dialog(Some(100)), t0 + Duration::from_secs(from + 2)));
        assert!(why.contains("customer"), "{why}");
        b.clicked(at, t0 + Duration::from_secs(from + 2));
        let back = give_up(&mut b, from + 10, 0);
        assert_eq!((back - from - 10) / 60, 5);
    }

    #[test]
    fn answers_every_dialog_the_queues_bubbles_open_at_the_large_hud() {
        let t0 = Instant::now();
        let first = |name: &str| {
            let r = at_big(name);
            let mut b = real_brain(Settings::default());
            // (Past the moment a dialog may still be sliding in.)
            b.decide(&r, t0);
            let (at, why) = clicked(b.decide(&r, t0 + Duration::from_secs(4)));
            (px_of(&r, at), why)
        };
        // The yellow gift bubble's "Geo has a gift for you!": Accept (free).
        let on_accept = |p: (u32, u32)| (1000..1380).contains(&p.0) && (615..695).contains(&p.1);
        let (at, why) = first("gift_offer_big_hud_960x540");
        assert!(on_accept(at), "{at:?} {why}");
        // Then "Click to open the gift!": tap it.
        let (at, why) = first("gift_open_big_hud_960x540");
        assert!(why.contains("dialog"), "{why}");
        assert!(at.1 > 150 && at.1 < 780, "{at:?}");
        // The lightning bubble's helper ("+420 energy, FREE!"): Accept, never a gem button.
        let (at, why) = first("helper_offer_big_hud_960x540");
        assert!(on_accept(at), "{at:?} {why}");
        // The "!" NPC's story: read on (its ▼).
        let (at, why) = first("story_big_hud_960x540");
        assert!(why.contains("dialog"), "{why}");
        assert!(near(at, (1490, 836), 30), "{at:?}");
        // The front customer's Gambeson: sold (at 93% energy, surcharged), never refused.
        let (at, why) = first("sell_gambeson_big_hud_960x540");
        assert!(why.contains("Surcharg") || why.contains("Sell"), "{why}");
        assert!(at.0 > 1000, "{at:?} {why}");
    }
    // ---- Trading (v0.5.0) ----

    #[test]
    fn reads_the_markets_offers_tab_and_buy_dialog() {
        let r = at_big("market_offers_big_hud_960x540");
        assert!(r.market && r.offers_tab && !r.requests_tab, "{:?}", r.seen);
        assert_eq!(r.button(Button::OffersTab), None);
        assert!(r.button(Button::RequestsTab).is_some() && r.button(Button::ListingsTab).is_some());
        let got: Vec<_> = r.offer_items.iter().map(|&p| px_of(&r, p)).collect();
        let want = [
            (560, 434),
            (802, 434),
            (1042, 434),
            (560, 623),
            (802, 623),
            (1042, 623),
        ];
        assert_eq!(got.len(), 6, "{got:?}");
        for (g, w) in got.iter().zip(want) {
            assert!(near(*g, w, 25), "{got:?}");
        }
        // "Buy From Market": base value, In Inventory, and both prices.
        for (name, want) in [
            ("buy_cheap_big_hud_960x540", (90, 0, 25, 2)),
            ("buy_dear_big_hud_960x540", (120, 0, 1_020, 2)),
            ("buy_full_big_hud_960x540", (820, 0, 955, 2)),
        ] {
            let r = at_big(name);
            let b = r.buy.unwrap_or_else(|| panic!("{name}: {:?}", r.seen));
            assert_eq!(
                (b.value, b.stock, b.gold, b.gems),
                (Some(want.0), Some(want.1), Some(want.2), Some(want.3)),
                "{name}"
            );
            assert!(!r.market && !r.offers_tab && r.request.is_none(), "{name}");
            let gold = r.button(Button::BuyGold).expect("Gold Price");
            let gems = r.button(Button::BuyGems).expect("Gems Price");
            assert!(
                near(px_of(&r, gold), (632, 740), 25),
                "{:?}",
                px_of(&r, gold)
            );
            assert!(
                near(px_of(&r, gems), (970, 740), 25),
                "{:?}",
                px_of(&r, gems)
            );
        }
        // Your Listings with offers that expired: the first "Expired", and the Offers tab.
        let r = at_big("market_expired_big_hud_960x540");
        let exp = r.button(Button::Expired).expect("Expired");
        assert!(near(px_of(&r, exp), (727, 501), 25), "{:?}", px_of(&r, exp));
        let tab = r.button(Button::OffersTab).expect("Offers tab");
        assert!(near(px_of(&r, tab), (762, 270), 20), "{:?}", px_of(&r, tab));
        let r = at_big("offer_expired_big_hud_960x540");
        let relist = r.button(Button::Relist).expect("Relist Item");
        assert!(
            near(px_of(&r, relist), (967, 714), 25),
            "{:?}",
            px_of(&r, relist)
        );
        assert_eq!(
            at_big("offer_relisted_big_hud_960x540").button(Button::Relist),
            None
        );
        // None of it anywhere else.
        let names = SCREENS
            .iter()
            .map(|s| s.0)
            .chain(PIECES.iter().map(|p| p.0));
        for name in
            names.filter(|n| !n.contains("market") && !n.contains("offer") && !n.contains("buy_"))
        {
            for hud in vision::HUD_SIZES {
                let r = read_hud(name, hud).clone();
                assert!(
                    !r.offers_tab && r.offer_items.is_empty() && r.buy.is_none(),
                    "{name} at {hud}"
                );
                for b in [
                    Button::OffersTab,
                    Button::BuyGold,
                    Button::BuyGems,
                    Button::Expired,
                    Button::Relist,
                ] {
                    assert_eq!(r.button(b), None, "{name} at {hud}: {b:?}");
                }
            }
        }
    }

    #[test]
    fn puts_expired_offers_up_again() {
        let t0 = Instant::now();
        let t = |s| t0 + Duration::from_secs(s);
        let list = at_big("market_expired_big_hud_960x540");
        let dialog = at_big("offer_expired_big_hud_960x540");
        let done = at_big("offer_relisted_big_hud_960x540");
        let mut b = real_brain(Settings::default());
        let (at, intent, why) = press(&mut b, &list, t(0));
        assert_eq!(
            (Some(at), intent),
            (list.button(Button::Expired), Intent::Navigate),
            "{why}"
        );
        let (at, intent, why) = press(&mut b, &dialog, t(2));
        assert_eq!(
            (Some(at), intent),
            (dialog.button(Button::Relist), Intent::Relist),
            "{why}"
        );
        // Relisted: its dialog is closed.
        let (at, intent, why) = press(&mut b, &done, t(4));
        assert_eq!(
            (Some(at), intent),
            (done.button(Button::Close), Intent::Close),
            "{why}"
        );
        // With the market off, neither is pressed.
        let off = Settings {
            use_market: false,
            ..Settings::default()
        };
        for r in [&list, &dialog] {
            if let Action::Click { at, .. } = real_brain(off.clone()).decide(r, t(0)) {
                assert!(
                    Some(at) != r.button(Button::Expired) && Some(at) != r.button(Button::Relist)
                );
            }
        }
    }

    /// Manual trading rules that buy the Squire Sword (worth 90) for 25 gold.
    fn cheap_rules() -> Settings {
        Settings {
            trade_mode: coinkeeper::types::TradeMode::Manual,
            trade_rules: coinkeeper::types::TradeRules {
                min_profit_pct: 50,
                min_gain: 10,
                ..Default::default()
            },
            ..Settings::default()
        }
    }

    /// Your Listings with nothing else to do there (the expired offers left out).
    fn quiet_listings() -> Reading {
        let mut r = at_big("market_expired_big_hud_960x540");
        r.buttons.retain(|(b, _)| *b != Button::Expired);
        r
    }

    #[test]
    fn buys_what_the_market_offers_well_under_its_value() {
        let t0 = Instant::now();
        let t = |ms: u64| t0 + Duration::from_millis(ms);
        let list = quiet_listings();
        let offers = at_big("market_offers_big_hud_960x540");
        let cheap = at_big("buy_cheap_big_hud_960x540");
        let mut b = real_brain(cheap_rules());
        // Your Listings: the Offers tab; there, the first card.
        let (at, intent, why) = press(&mut b, &list, t(0));
        assert_eq!(
            (Some(at), intent),
            (list.button(Button::OffersTab), Intent::Navigate),
            "{why}"
        );
        let (at, intent, why) = press(&mut b, &offers, t(2_000));
        assert_eq!(
            (at, intent),
            (offers.offer_items[0], Intent::Navigate),
            "{why}"
        );
        // The sword: bought for gold, the price and gold checked again before the press
        // (the gold counter trusted once two frames agree, as every frame is observed).
        b.observe(&cheap);
        b.observe(&cheap);
        let (at, intent, why) = match b.decide(&cheap, t(4_000)) {
            Action::Click { at, intent, why } => (at, intent, why),
            other => panic!("{other:?}"),
        };
        assert_eq!(
            (Some(at), intent),
            (cheap.button(Button::BuyGold), Intent::MarketBuy),
            "{why}"
        );
        assert!(why.contains("25 gold"), "{why}");
        let pay = b.buying().expect("a market buy");
        assert_eq!((pay.gems, pay.price, pay.on_hand), (false, 25, 37_280_000));
        b.clicked(at, t(4_000));
        b.reacted(at);
        assert_eq!(b.buying(), None);
        // Until "In Inventory" reads one more, it waits...
        assert!(matches!(b.decide(&cheap, t(5_000)), Action::Wait(_)));
        assert!(b.take_bought().is_empty());
        // ...its prices gone for a moment or not (live, 223-447 ms after the press)...
        let mut blink = cheap.clone();
        blink.buy = None;
        blink
            .buttons
            .retain(|(k, _)| !matches!(k, Button::BuyGold | Button::BuyGems));
        for ms in [5_100, 5_400] {
            let a = b.decide(&blink, t(ms));
            assert!(matches!(a, Action::Wait(_)), "{ms}: {a:?}");
        }
        // ...then counts it, and buys another.
        let mut one = cheap.clone();
        one.buy.as_mut().unwrap().stock = Some(1);
        let (at, intent, why) = press(&mut b, &one, t(6_000));
        assert_eq!(
            (Some(at), intent),
            (one.button(Button::BuyGold), Intent::MarketBuy),
            "{why}"
        );
        let bought = b.take_bought();
        assert_eq!(bought.len(), 1);
        assert_eq!(
            (bought[0].key.value, bought[0].price, bought[0].gems),
            (90, 25, false)
        );
        assert_eq!(b.trader.ledger.items, 1);
        assert!(b.take_trades_changed());
        // That one never shows: the game didn't sell it (live: "Your inventory is full.").
        // The dialog is closed, and nothing more is bought for a while.
        assert!(matches!(b.decide(&one, t(8_000)), Action::Wait(_)));
        let (at, intent, why) = press(&mut b, &one, t(11_000));
        assert_eq!(
            (Some(at), intent),
            (one.button(Button::Close), Intent::Close),
            "{why}"
        );
        assert!(b.take_notes().iter().any(|n| n.contains("didn't sell")));
        assert!(b.take_bought().is_empty());
        if let Action::Click { at, .. } = b.decide(&list, t(20_000)) {
            assert_ne!(Some(at), list.button(Button::OffersTab));
        }
    }

    #[test]
    fn an_item_open_after_the_user_had_the_pc_is_not_bought() {
        let t0 = Instant::now();
        let t = |s: u64| t0 + Duration::from_secs(s);
        let cheap = at_big("buy_cheap_big_hud_960x540");
        for paused in [false, true] {
            let mut b = real_brain(cheap_rules());
            press(&mut b, &quiet_listings(), t(0));
            press(&mut b, &at_big("market_offers_big_hud_960x540"), t(2));
            if paused {
                b.paused();
            }
            b.observe(&cheap);
            b.observe(&cheap);
            let (at, intent, why) = press(&mut b, &cheap, t(20));
            let want = if paused {
                (Button::Close, Intent::Close)
            } else {
                (Button::BuyGold, Intent::MarketBuy)
            };
            assert_eq!((Some(at), intent), (cheap.button(want.0), want.1), "{why}");
        }
    }

    #[test]
    fn a_buy_sent_before_the_user_had_the_pc_is_settled_after() {
        let t0 = Instant::now();
        let t = |s: u64| t0 + Duration::from_secs(s);
        let cheap = at_big("buy_cheap_big_hud_960x540");
        let offers = at_big("market_offers_big_hud_960x540");
        // Another in stock by then: bought. None: it wasn't sold, and trading pauses.
        for stock in [0, 1] {
            let mut b = real_brain(Settings {
                market_slot_max_price: 0,
                ..cheap_rules()
            });
            press(&mut b, &quiet_listings(), t(0));
            press(&mut b, &offers, t(2));
            b.observe(&cheap);
            b.observe(&cheap);
            assert_eq!(press(&mut b, &cheap, t(4)).1, Intent::MarketBuy);
            b.paused();
            let mut after = cheap.clone();
            after.buy.as_mut().unwrap().stock = Some(stock);
            assert_eq!(press(&mut b, &after, t(17)).1, Intent::Close);
            assert_eq!(b.take_bought().len() as u64, stock);
            // The next visit, 16 minutes later.
            let a = b.decide(&quiet_listings(), t(16 * 60));
            let looks = matches!(a, Action::Click { at, .. }
                if Some(at) == quiet_listings().button(Button::OffersTab));
            assert_eq!(looks, stock == 1, "{a:?}");
        }
    }

    #[test]
    fn trades_only_by_its_settings() {
        let t0 = Instant::now();
        let t = |s: u64| t0 + Duration::from_secs(s);
        let list = quiet_listings();
        let dear = at_big("buy_dear_big_hud_960x540");
        let cheap = at_big("buy_cheap_big_hud_960x540");
        let offers = at_big("market_offers_big_hud_960x540");
        // Trading off (the default): no look at the offers, and their dialogs are closed.
        let mut b = real_brain(Settings::default());
        if let Action::Click { at, .. } = b.decide(&list, t(0)) {
            assert_ne!(Some(at), list.button(Button::OffersTab));
        }
        let (at, intent) = click_of(real_brain(Settings::default()).decide(&cheap, t(0)));
        assert_eq!(
            (Some(at), intent),
            (cheap.button(Button::Close), Intent::Close)
        );
        // A dialog the bot didn't open is closed even with trading on.
        let (at, intent) = click_of(real_brain(cheap_rules()).decide(&cheap, t(0)));
        assert_eq!(
            (Some(at), intent),
            (cheap.button(Button::Close), Intent::Close)
        );
        // A look: the Glow Shroom (worth 120) at 1,020 gold isn't bought...
        let open = |s: Settings| {
            let mut b = real_brain(s);
            press(&mut b, &list, t(0));
            press(&mut b, &offers, t(2));
            b.observe(&dear);
            b.observe(&dear);
            b
        };
        let mut b = open(cheap_rules());
        let (at, intent, why) = press(&mut b, &dear, t(4));
        assert_eq!(
            (Some(at), intent),
            (dear.button(Button::Close), Intent::Close),
            "{why}"
        );
        assert!(why.contains("Not buying"), "{why}");
        // ...nor for its 2 gems, with gems off...
        let gems = |on: bool, cap: u32| Settings {
            trade_gems: on,
            trade_gem_cap: cap,
            trade_rules: coinkeeper::types::TradeRules {
                gold_per_gem: 50,
                ..cheap_rules().trade_rules
            },
            ..cheap_rules()
        };
        for s in [gems(false, 10), gems(true, 0), gems(true, 1)] {
            let mut b = open(s);
            let (at, intent, why) = press(&mut b, &dear, t(4));
            assert_eq!(
                (Some(at), intent),
                (dear.button(Button::Close), Intent::Close),
                "{why}"
            );
        }
        // ...but is with gems allowed (120 a gem, over the 50 wanted), within the day's cap.
        let mut b = open(gems(true, 10));
        let (at, intent, why) = match b.decide(&dear, t(4)) {
            Action::Click { at, intent, why } => (at, intent, why),
            other => panic!("{other:?}"),
        };
        assert_eq!(
            (Some(at), intent),
            (dear.button(Button::BuyGems), Intent::MarketBuy),
            "{why}"
        );
        assert_eq!(
            b.buying().map(|p| (p.gems, p.price, p.on_hand)),
            Some((true, 2, 580))
        );
        // Right before the press, the settings as they are then: still all for it, or not.
        assert_eq!(b.still_buys(&gems(true, 10)), Ok(()));
        for s in [gems(true, 1), gems(false, 10), Settings::default()] {
            assert!(b.still_buys(&s).is_err());
        }
        // Sent: the 2 gems count against the day's cap at once, shown or not.
        b.clicked(at, t(4));
        assert_eq!(b.trader.ledger.day_gems, 2);
        let deal = coinkeeper::bot::trade::Offer {
            value: 120,
            stock: 0,
            gold: None,
            gems: Some(2),
        };
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_secs();
        assert!(
            b.trader
                .judge(&gems(true, 3), &deal, 0, 580, 0, now)
                .is_err()
        );
        assert!(
            b.trader
                .judge(&gems(true, 4), &deal, 0, 580, 0, now)
                .is_ok()
        );
        // A click that failed partway may still have bought it: charged all the same, never
        // counted as bought.
        let mut f = open(gems(true, 10));
        click_of(f.decide(&dear, t(4)));
        f.pay_maybe_sent(t(4));
        f.click_failed();
        assert_eq!((f.trader.ledger.day_gems, f.trader.ledger.items), (2, 0));
        assert_eq!(f.buying(), None);
        // Nor tried again a second later (each try would be charged): its dialog is closed.
        let (at, intent) = click_of(f.decide(&dear, t(5)));
        assert_eq!(
            (Some(at), intent),
            (dear.button(Button::Close), Intent::Close)
        );
    }

    #[test]
    fn a_market_buy_is_paid_only_if_a_fresh_frame_reads_the_same() {
        use coinkeeper::bot::{MarketPay, Recheck};
        let big = vision::HUD_SIZES[1];
        let img = fixture("buy_dear_big_hud_960x540");
        let r = Library::get().read(&Canvas::with_hud(img.clone(), big));
        let frame = Frame {
            width: img.w,
            height: img.h,
            rgba: img
                .px
                .iter()
                .flat_map(|p| [p[0], p[1], p[2], 255])
                .collect(),
        };
        let gold = r.button(Button::BuyGold).unwrap();
        let gem = r.button(Button::BuyGems).unwrap();
        let check = |at, pay| Recheck::new(&frame, &r, big, at).buying(pay).check(&frame);
        // (The Glow Shroom: worth 120, none in the shop.)
        let pay = |gems, price, on_hand| {
            Some(MarketPay {
                value: 120,
                stock: 0,
                gems,
                price,
                on_hand,
            })
        };
        assert_eq!(check(gold, pay(false, 1_020, 37_280_000)), Ok(()));
        assert!(
            check(gold, pay(false, 1_000, 37_280_000))
                .unwrap_err()
                .contains("price")
        );
        assert!(
            check(gold, pay(false, 1_020, 3_000_000))
                .unwrap_err()
                .contains("gold")
        );
        // The gem button: only as a gem buy, at its price, with the gems on hand.
        assert_eq!(check(gem, pay(true, 2, 580)), Ok(()));
        assert!(check(gem, pay(true, 3, 580)).unwrap_err().contains("price"));
        assert!(check(gem, pay(true, 2, 100)).unwrap_err().contains("gems"));
        assert!(check(gem, None).unwrap_err().contains("gems"));
        assert!(
            check(gem, pay(false, 1_020, 37_280_000))
                .unwrap_err()
                .contains("gems")
        );
        // A gem buy decided for the gold button's spot isn't pressed there.
        assert!(check(gold, pay(true, 2, 580)).is_err());
        // Nor is any buy decided for another item at the same price.
        for (value, stock) in [(9_000, 0), (120, 3)] {
            let other = MarketPay {
                value,
                stock,
                ..pay(true, 2, 580).unwrap()
            };
            assert!(check(gem, Some(other)).unwrap_err().contains("item"));
        }
    }
}

mod live_settings {
    //! A running bot plays by settings changed mid-session, without Stop and Start. The bot
    //! loop runs for real, against a stand-in game showing real screenshots.

    use super::bot::{fixture, offer_at_4200, wipe};
    use coinkeeper::bot::vision::{self, Button, Canvas, Image, Library, Reading, Rect};
    use coinkeeper::bot::{Action, Bot, Brain, Game, GameWindow};
    use coinkeeper::game::screen::{self, Frame};
    use coinkeeper::types::{BotStatus, PlayMode, Settings};
    use std::collections::HashMap;
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::{Arc, Mutex};
    use std::time::{Duration, Instant};

    /// What the stand-in game saw the bot do.
    #[derive(Clone, Default)]
    struct Seen {
        /// Every press, as the play mode of the window it went to.
        clicks: Vec<PlayMode>,
        attached: Vec<PlayMode>,
        /// `game_path` of every look for the game.
        found: Vec<Option<PathBuf>>,
        launches: u32,
        /// Every look of the bot loop (Idle mode only): when it began, and when its picture was
        /// there. (The bot's own time for it is a little later, before anything else it does.)
        looked: Vec<(Instant, Instant)>,
        /// When each press was asked for (before its wait), and when it landed (the bot takes it
        /// for sent a little later).
        asked: Vec<Instant>,
        landed: Vec<Instant>,
        /// When the window first knew of each press the bot's log says got no reaction (only
        /// with a [`Fake::record`]).
        given_up: Vec<Instant>,
        requested: Vec<Duration>,
        /// For every press, how long its screen had been showing.
        since_shown: Vec<Duration>,
        /// ...and how many looks at it the bot loop took (Idle mode only).
        looks: Vec<u32>,
        /// For every press but the first, how long after the last one its look and it came.
        since_press: Vec<(Duration, Duration)>,
        /// Where each press landed (window pixels), and when.
        at: Vec<((u32, u32), Instant)>,
        /// ...and on which of [`Fake::screens`].
        on: Vec<usize>,
        /// Where the press [`Fake::moves_on`] waited for was to go.
        moved_on_at: Option<(u32, u32)>,
        closes: u32,
    }

    /// How long the bot waited for an answer to its press `i`, which never came: longer than the
    /// first, no longer than the second. A machine that stalls moves the two apart, but never
    /// past the time waited. (`None`: it hasn't given up on that press.)
    fn patience(seen: &Seen, i: usize) -> Option<(Duration, Duration)> {
        let landed = *seen.landed.get(i)?;
        let next = seen.landed.get(i + 1);
        let mut given_up = seen.given_up.iter().copied();
        let given_up = given_up.find(|t| *t > landed && next.is_none_or(|n| t < n))?;
        // The looks at it unanswered. The bot gave up at the last of them, and not yet at the one
        // before: so it waits longer than from the first look (by when it had noted the press as
        // sent) to the picture of that one.
        let looks = seen.looked.iter();
        let looks: Vec<_> = looks
            .filter(|(began, done)| *began > landed && *done <= given_up)
            .collect();
        let more_than = match looks[..] {
            [first, .., waiting, _] => waiting.1 - first.0,
            _ => Duration::ZERO,
        };
        Some((more_than, given_up - landed))
    }

    /// Pictures shown one after the other, and how long each.
    type Passing = Vec<(Arc<Frame>, Duration)>;

    struct Fake {
        /// What the game shows: each press moves on to the next of these (after the last, the
        /// first again), black for a moment in between so presses register.
        screens: Vec<Frame>,
        /// What shows on the way to a screen (its index) instead of black.
        on_the_way: Mutex<HashMap<usize, Passing>>,
        /// ...or one for each look of the bot loop (Idle mode only), however long it takes for
        /// it: the screen shows from the look after them on.
        look_by_look: Mutex<HashMap<usize, Vec<Arc<Frame>>>>,
        shown: std::sync::atomic::AtomicUsize,
        /// Attaching for this play mode is refused while the window stays open.
        refuse: Mutex<Option<PlayMode>>,
        seen: Mutex<Seen>,
        /// Held by a press from its last look at `cancel` until it is recorded; a test holds it
        /// while changing settings, so every press is clearly before or after the change.
        press: Mutex<()>,
        open: AtomicBool,
        /// Launching opens the window again.
        opens: AtomicBool,
        /// Change straight to the next picture, without a black frame registering the press.
        direct: AtomicBool,
        /// The picture gets a little brighter and darker every millisecond (an animation).
        flicker: AtomicBool,
        user_idle: Mutex<Duration>,
        /// A new frame at most this often, like a real game's frame rate (zero: at once).
        frame_gap: Mutex<Duration>,
        /// How long the screen is black after a press.
        blank: Mutex<Duration>,
        /// How long each press waits before its look (as for the user's mouse to be still).
        still_wait: Mutex<Duration>,
        /// During the next press's wait the game moves on to its next screen by itself.
        moves_on: AtomicBool,
        /// Where the bot keeps its log, if a test wants [`Seen::given_up`].
        record: Mutex<Option<PathBuf>>,
    }

    /// What a press landed on.
    #[derive(Clone, Copy, Debug, PartialEq)]
    enum On {
        Button(Button),
        /// A craftable card of the crafting menu, or one of its tabs.
        Card,
        CraftTab(usize),
        Bubble,
        /// The "more" marker of a dialog.
        More,
        Nothing,
    }

    impl On {
        /// What `r` shows at `at`.
        fn of(r: &Reading, at: (u32, u32)) -> Self {
            let near = |p: (u32, u32)| p.0.abs_diff(at.0) <= 3 && p.1.abs_diff(at.1) <= 3;
            if r.craft_cards.iter().any(|c| c.craftable && near(c.at)) {
                Self::Card
            } else if let Some(&(b, _)) = r.buttons.iter().find(|b| near(b.1)) {
                Self::Button(b)
            } else if r.offer_cards.iter().any(|c| near(c.at)) {
                Self::Button(Button::OfferItem)
            } else if let Some(t) = (0..5)
                .filter(|_| r.craft_menu)
                .find(|&t| near(vision::craft_tab_at(r.size, t)))
            {
                Self::CraftTab(t)
            } else if r.bubbles.iter().any(|b| near(b.center)) {
                Self::Bubble
            } else if r.more.is_some_and(near) {
                Self::More
            } else {
                Self::Nothing
            }
        }
    }

    /// The customer the game won't sell to, turned away: Sell, the popup's X, Refuse, Yes.
    const REFUSED_SALE: [On; 4] = [
        On::Button(Button::Sell),
        On::Button(Button::Close),
        On::Button(Button::Refuse),
        On::Button(Button::ConfirmRefuse),
    ];

    fn frame_of(img: &Image) -> Frame {
        Frame {
            width: img.w,
            height: img.h,
            rgba: img
                .px
                .iter()
                .flat_map(|p| [p[0], p[1], p[2], 255])
                .collect(),
        }
    }

    #[derive(Clone)]
    struct FakeGame(Arc<Fake>);

    impl FakeGame {
        fn new(screen: Frame) -> Self {
            Self::script_of(vec![screen])
        }

        fn script_of(screens: Vec<Frame>) -> Self {
            Self(Arc::new(Fake {
                screens,
                on_the_way: Mutex::default(),
                look_by_look: Mutex::default(),
                shown: Default::default(),
                refuse: Mutex::default(),
                seen: Mutex::default(),
                press: Mutex::default(),
                open: AtomicBool::new(true),
                opens: AtomicBool::new(true),
                direct: AtomicBool::new(false),
                flicker: AtomicBool::new(false),
                user_idle: Mutex::new(Duration::MAX),
                frame_gap: Mutex::new(Duration::ZERO),
                blank: Mutex::new(Duration::from_millis(300)),
                still_wait: Mutex::new(Duration::from_millis(100)),
                moves_on: AtomicBool::new(false),
                record: Mutex::default(),
            }))
        }

        fn direct(names: &[&str]) -> Self {
            let fake = Self::script(names);
            fake.0.direct.store(true, Ordering::SeqCst);
            fake
        }

        fn showing(name: &str) -> Self {
            Self::script(&[name])
        }

        /// Showing the screenshots `names`, the next one after each press.
        fn script(names: &[&str]) -> Self {
            Self::script_of(names.iter().map(|n| frame_of(&fixture(n))).collect())
        }

        fn seen(&self) -> Seen {
            self.0.seen.lock().unwrap().clone()
        }

        /// What each press so far landed on. This game moves on whatever is pressed: a test
        /// that means a particular button has to look here.
        fn pressed(&self) -> Vec<On> {
            let seen = self.seen();
            let mut read = HashMap::new();
            let on = seen.at.iter().zip(&seen.on);
            on.map(|(&(at, _), &screen)| {
                let f = &self.0.screens[screen];
                let r = read.entry(screen).or_insert_with(|| {
                    let read = |hud| Library::get().read(&Canvas::from_frame_hud(f, hud));
                    // (The usual size, unless the bigger one shows more.)
                    let read = vision::HUD_SIZES.map(read).into_iter().rev();
                    read.max_by_key(|r| (r.recognized(), r.seen.len())).unwrap()
                });
                On::of(r, (at.0 * r.size.0 / f.width, at.1 * r.size.1 / f.height))
            })
            .collect()
        }
    }

    impl Game for FakeGame {
        type Window = FakeWindow;

        fn find(&mut self, settings: &Settings) -> Result<(), String> {
            let mut seen = self.0.seen.lock().unwrap();
            seen.found.push(settings.game_path.clone());
            Ok(())
        }

        fn attach(&mut self, mode: PlayMode) -> Result<FakeWindow, String> {
            if !self.0.open.load(Ordering::SeqCst) {
                return Err("not running".into());
            }
            if *self.0.refuse.lock().unwrap() == Some(mode) {
                return Err(format!("{} mode refused", mode.name()));
            }
            self.0.seen.lock().unwrap().attached.push(mode);
            Ok(FakeWindow {
                fake: self.0.clone(),
                mode,
                blank_until: None,
                on_the_way: Vec::new(),
                look_by_look: Vec::new(),
                shown_at: Instant::now(),
                last_frame: None,
                looks: Default::default(),
                look_began: Default::default(),
                pressed_at: None,
            })
        }

        fn launch(&mut self, _settings: &Settings) -> Result<(), String> {
            self.0.seen.lock().unwrap().launches += 1;
            if self.0.opens.load(Ordering::SeqCst) {
                self.0.open.store(true, Ordering::SeqCst);
            }
            Ok(())
        }

        fn close(&mut self) -> Result<(), String> {
            self.0.seen.lock().unwrap().closes += 1;
            Ok(())
        }
    }

    struct FakeWindow {
        fake: Arc<Fake>,
        mode: PlayMode,
        blank_until: Option<Instant>,
        /// What shows on the way to the screen showing now, each until when.
        on_the_way: Vec<(Arc<Frame>, Instant)>,
        look_by_look: Vec<Arc<Frame>>,
        /// When the screen showing now appeared (after the blank following a press).
        shown_at: Instant,
        last_frame: Option<Instant>,
        /// Looks since the last press: in Idle mode the bot loop asks once each whether the user
        /// is there (frames don't tell: the live view takes some of its own).
        looks: std::cell::Cell<u32>,
        /// A look of the bot loop began then, and has no picture yet.
        look_began: std::cell::Cell<Option<Instant>>,
        pressed_at: Option<Instant>,
    }

    impl FakeWindow {
        /// Note the presses the bot has given up on since the last time (see
        /// [`Seen::given_up`]).
        fn note_given_up(&self) {
            let Some(dir) = self.fake.record.lock().unwrap().clone() else {
                return;
            };
            let log = std::fs::read_to_string(dir.join("activity.log")).unwrap_or_default();
            let n = log.matches("No reaction to: ").count();
            let mut seen = self.fake.seen.lock().unwrap();
            if n > seen.given_up.len() {
                seen.given_up.resize(n, Instant::now());
            }
        }
    }

    impl GameWindow for FakeWindow {
        fn mode(&self) -> PlayMode {
            self.mode
        }

        fn capture(&mut self) -> Result<Frame, String> {
            if !self.is_open() {
                return Err("closed".into());
            }
            self.note_given_up();
            // Wait for the next frame, as capturing a real window does.
            let gap = *self.fake.frame_gap.lock().unwrap();
            if let Some(due) = self.last_frame.map(|t| t + gap) {
                let now = Instant::now();
                if due > now {
                    std::thread::sleep(due - now);
                }
            }
            self.last_frame = Some(Instant::now());
            let screens = &self.fake.screens;
            let now = Instant::now();
            let passing = self.on_the_way.iter().find(|(_, until)| now < *until);
            let passing = passing.map(|(f, _)| f).or_else(|| {
                // (Only for a second: past that the bot rightly takes an arrow for one that did
                // nothing, however few its looks.)
                let soon = self.pressed_at? + Duration::from_secs(1) > now;
                let look = (self.looks.get() as usize).saturating_sub(1);
                self.look_by_look.get(look).filter(|_| soon)
            });
            let s = passing.map_or_else(
                || &screens[self.fake.shown.load(Ordering::SeqCst) % screens.len()],
                |f| &**f,
            );
            let mut rgba = if self.blank_until.is_some_and(|t| Instant::now() < t) {
                vec![0; s.rgba.len()]
            } else {
                s.rgba.clone()
            };
            if self.fake.flicker.load(Ordering::SeqCst) {
                // Brightness moves with time, not with each capture, like a real game: extra
                // looks (the live view's) don't change what the bot's next look sees.
                let ms = std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .unwrap_or_default()
                    .as_millis();
                // 30 levels (under the tolerance of 32 that hides it): two looks a second apart
                // on a busy machine rarely land on the same one.
                let lift = (ms / 3 % 30) as u8 + 1;
                rgba.iter_mut().for_each(|v| *v = v.saturating_add(lift));
            }
            let frame = Frame {
                width: s.width,
                height: s.height,
                rgba,
            };
            if let Some(began) = self.look_began.take() {
                let mut seen = self.fake.seen.lock().unwrap();
                seen.looked.push((began, Instant::now()));
            }
            Ok(frame)
        }

        fn is_open(&self) -> bool {
            self.fake.open.load(Ordering::SeqCst)
        }

        fn user_idle_for(&self) -> Duration {
            self.looks.set(self.looks.get() + 1);
            self.look_began.set(Some(Instant::now()));
            *self.fake.user_idle.lock().unwrap()
        }

        fn click_checked(
            &mut self,
            x: u32,
            y: u32,
            cancel: &dyn Fn() -> bool,
            still_valid: &mut dyn FnMut(&Frame, &mut dyn FnMut()) -> bool,
            _view: &mut dyn screen::View,
        ) -> Result<(), String> {
            let (asked, requested) = (Instant::now(), self.shown_at.elapsed());
            self.note_given_up();
            // Like Background mode waiting for the user's mouse to be still: a moment in which
            // the click can still be called off.
            let until = Instant::now() + *self.fake.still_wait.lock().unwrap();
            while Instant::now() < until {
                if cancel() {
                    return Err(screen::CLICK_CANCELLED_ERR.into());
                }
                std::thread::sleep(Duration::from_millis(5));
            }
            if self.fake.moves_on.swap(false, Ordering::SeqCst) {
                self.fake.shown.fetch_add(1, Ordering::SeqCst);
                self.fake.seen.lock().unwrap().moved_on_at = Some((x, y));
            }
            let looked = Instant::now();
            let fresh = self.capture()?;
            if !still_valid(&fresh, &mut || {}) {
                return Err(screen::CLICK_STALE_ERR.into());
            }
            let fake = self.fake.clone();
            let _press = fake.press.lock().unwrap();
            if cancel() {
                return Err(screen::CLICK_CANCELLED_ERR.into());
            }
            let shown = self.shown_at.elapsed();
            let mut seen = fake.seen.lock().unwrap();
            seen.clicks.push(self.mode);
            seen.asked.push(asked);
            seen.landed.push(Instant::now());
            seen.requested.push(requested);
            seen.since_shown.push(shown);
            seen.looks.push(self.looks.take());
            let now = Instant::now();
            if let Some(last) = self.pressed_at.replace(now) {
                seen.since_press.push((looked - last, now - last));
            }
            seen.at.push(((x, y), now));
            seen.on
                .push(fake.shown.load(Ordering::SeqCst) % fake.screens.len());
            drop(seen);
            let to = (fake.shown.fetch_add(1, Ordering::SeqCst) + 1) % fake.screens.len();
            let mut until = Instant::now();
            self.on_the_way.clear();
            let looks = fake.look_by_look.lock().unwrap().get(&to).cloned();
            self.look_by_look = looks.unwrap_or_default();
            if !self.look_by_look.is_empty() {
                self.blank_until = None;
            } else if let Some(way) = fake.on_the_way.lock().unwrap().get(&to) {
                for (f, lasts) in way {
                    until += *lasts;
                    self.on_the_way.push((f.clone(), until));
                }
                self.blank_until = None;
            } else if fake.direct.load(Ordering::SeqCst) {
                self.blank_until = None;
            } else {
                until += *fake.blank.lock().unwrap();
                self.blank_until = Some(until);
            }
            self.shown_at = until;
            Ok(())
        }
    }

    /// Live-view pictures handed to the GUI while the bot serves customers in a game that
    /// animates at 60 frames a second: (pictures per second, median gap, 95th-percentile gap,
    /// longest gap), gaps in ms.
    fn live_view_pace(secs: u64) -> (f64, u128, u128, u128) {
        let fake = FakeGame::script(&["sell_1280x673", "craft_running_1280x673"]);
        fake.0.flicker.store(true, Ordering::SeqCst);
        *fake.0.frame_gap.lock().unwrap() = Duration::from_millis(16);
        let bot = Bot::start_with(
            Settings {
                stuck_restart_secs: 0,
                ..Settings::default()
            },
            fake.clone(),
        );
        let times = Arc::new(Mutex::new(Vec::<Instant>::new()));
        let t = times.clone();
        bot.on_preview(move || t.lock().unwrap().push(Instant::now()));
        std::thread::sleep(Duration::from_secs(secs));
        let st = bot.stats();
        println!(
            "bot: {:.1} looks/s, {:.0} ms each, {} clicks",
            st.fps, st.frame_ms, st.clicks
        );
        bot.stop();
        let times = times.lock().unwrap().clone();
        // From the first picture on (the bot starting up doesn't count).
        let mut gaps: Vec<u128> = times
            .windows(2)
            .map(|w| (w[1] - w[0]).as_millis())
            .collect();
        gaps.sort_unstable();
        let at = |q: f64| gaps[((gaps.len() - 1) as f64 * q) as usize];
        let span = (*times.last().unwrap() - times[0]).as_secs_f64();
        (
            (times.len() - 1) as f64 / span,
            at(0.5),
            at(0.95),
            *gaps.last().unwrap(),
        )
    }

    #[test]
    fn live_view_keeps_moving_while_the_bot_works() {
        // Fresh pictures while the bot reads, waits for a click to land and so on: not only
        // once it settles on a decision (that was under 2 a second, with gaps near 1 s).
        // (The 95th percentile, not the single worst gap: a CI machine can stall a moment.)
        let (fps, _, p95, _) = live_view_pace(4);
        assert!(fps >= 5.0, "{fps:.1} pictures/s");
        assert!(p95 < 600, "95th-percentile gap {p95} ms");
    }

    #[test]
    fn live_view_shows_thirty_pictures_a_second_while_the_bot_waits() {
        // A screen the bot only waits on for now (nothing recognized; it taps past it after 4 s,
        // and only what came before that counts), in a game that animates at 60 frames a second:
        // a steady 30 pictures a second (it was 20, and before that 15 at most, and none at all
        // during each wait). (A small window: a slow machine keeps up with its pictures.)
        let fake = FakeGame::new(Frame {
            width: 480,
            height: 270,
            rgba: vec![0; 480 * 270 * 4],
        });
        fake.0.flicker.store(true, Ordering::SeqCst);
        *fake.0.frame_gap.lock().unwrap() = Duration::from_millis(16);
        let bot = Bot::start_with(quick(), fake.clone());
        let times = Arc::new(Mutex::new(Vec::<Instant>::new()));
        let t = times.clone();
        bot.on_preview(move || t.lock().unwrap().push(Instant::now()));
        wait_for("2.5 s of pictures, or a tap", || {
            times.lock().unwrap().len() >= 75 || !fake.seen().asked.is_empty()
        });
        bot.stop();
        let mut times = times.lock().unwrap().clone();
        if let Some(tap) = fake.seen().asked.first() {
            times.retain(|t| t < tap);
        }
        // From the second picture on (the first look takes longer). The quickest ten gaps in a row
        // show the pace: a busy machine only makes some longer, and at 20 a second ten took near
        // 500 ms. The overall rate shows that it never runs ahead of 30 (from any of the first
        // few on: one may have been held up on its way here).
        assert!(times.len() >= 30, "only {} pictures", times.len());
        let times = &times[1..];
        let end = times.len() - 1;
        let fps = |i: usize| (end - i) as f64 / (times[end] - times[i]).as_secs_f64();
        let fps = (0..10).map(fps).fold(f64::INFINITY, f64::min);
        let ten = times.windows(11).map(|w| w[10] - w[0]).min().unwrap();
        assert!(
            ten <= Duration::from_millis(400),
            "ten pictures in {ten:?} at best"
        );
        assert!(fps <= 31.0, "{fps:.1} pictures/s");
    }

    #[test]
    #[ignore = "a measurement: run with --ignored --nocapture"]
    fn measure_live_view_pace() {
        let (fps, median, p95, max) = live_view_pace(10);
        println!(
            "live view: {fps:.1} pictures/s, gaps median {median} ms, 95% {p95} ms, max {max} ms"
        );
    }

    /// Settings that click as fast as the game reacts and never restart the game.
    fn quick() -> Settings {
        Settings {
            click_delay_ms: 0,
            click_jitter_ms: 0,
            stuck_restart_secs: 0,
            ..Settings::default()
        }
    }

    fn wait_for(what: &str, mut done: impl FnMut() -> bool) {
        // Generous: CI runs these beside a hundred other tests on a couple of cores.
        let end = Instant::now() + Duration::from_secs(180);
        while !done() {
            assert!(Instant::now() < end, "timed out waiting for {what}");
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    #[test]
    fn sells_by_thresholds_changed_while_running() {
        // A customer's sell dialog at 32% energy, every button usable; after a press the shop
        // (a sale counts once the dialog is gone), and after the next press a new customer.
        let fake = FakeGame::script(&["sell_1280x673", "craft_running_1280x673"]);
        let mut s = Settings {
            surcharge_at_energy_pct: 0,
            discount_below_energy_pct: 0,
            ..quick()
        };
        let bot = Bot::start_with(s.clone(), fake.clone());
        wait_for("a plain sale", || bot.stats().customers_served >= 1);

        s.surcharge_at_energy_pct = 30;
        bot.update_settings(&s);
        let sold = bot.stats().customers_served;
        wait_for("surcharges", || bot.stats().surcharged >= 2);
        // At most the sale already under way when the change came.
        assert!(
            bot.stats().customers_served <= sold + 1,
            "{:?}",
            bot.stats()
        );

        s.surcharge_at_energy_pct = 0;
        s.discount_below_energy_pct = 50;
        bot.update_settings(&s);
        let surcharged = bot.stats().surcharged;
        wait_for("discounts", || bot.stats().discounted >= 2);
        assert!(
            bot.stats().surcharged <= surcharged + 1,
            "{:?}",
            bot.stats()
        );

        let seen = fake.seen();
        assert_eq!(seen.attached, [PlayMode::Background], "re-attached");
        assert_eq!((seen.found.len(), seen.launches, seen.closes), (1, 0, 0));
        bot.stop();
        let mut prices = fake.pressed();
        let dialog = [Button::Sell, Button::Surcharge, Button::Discount].map(On::Button);
        prices.retain(|p| dialog.contains(p));
        prices.dedup();
        assert_eq!(prices, dialog);
    }

    #[test]
    fn lists_an_offer_press_by_press_without_waiting_out_its_arrows() {
        // After an arrow, the next press goes by its number: no waiting out 700 ms (some 30
        // looks) for a reaction the whole picture never shows. Looks, not time: a slow machine
        // takes longer over each, never more of them. At most: the old number, one caught
        // mid-change, then the new one until it has held still for 60 ms (4 more looks at 60
        // pictures a second, 5 should the first be slow to come in).
        let looks = list_an_offer();
        assert!(
            looks.iter().all(|&n| (2..=8).contains(&n)),
            "looks from each arrow to the next press: {looks:?}"
        );
    }

    /// The bot lists one offer in the stand-in game, every press checked: how many looks it took
    /// from each of its three arrow presses to the next press.
    fn list_an_offer() -> [u32; 3] {
        let big = |name: &str| fixture(&format!("{name}_big_hud_960x540"));
        // The listings with a free slot, their finished trade painted over.
        let mut listings = big("market_listings");
        let r = Library::get().read(&Canvas::with_hud(listings.clone(), vision::HUD_SIZES[1]));
        let (x, y) = r.button(Button::CollectMarket).expect("a finished trade");
        let (x, y) = (x * 960 / r.size.0, y * 540 / r.size.1);
        wipe(&mut listings, Rect::new(x - 40, y - 14, 80, 28));
        // The dialog between two steps: Next and the arrows gone, its X still there.
        let between = |name: &str| {
            let mut img = big(name);
            wipe(&mut img, Rect::new(260, 350, 440, 125));
            Arc::new(frame_of(&img))
        };
        // 3,300 on its way to 4,200, caught reading as 300.
        let mut half = big("offer_price_up");
        wipe(&mut half, Rect::new(472, 360, 16, 24));
        // (What comes in after tax is for another price there: taken away.)
        let mut duration = big("offer_duration");
        wipe(&mut duration, Rect::new(576, 318, 60, 20));
        let fake = FakeGame::script_of(
            [
                &big("shop"),
                &listings,
                &big("create_listing"),
                &big("offer_picker"),
                &big("offer_quantity"),
                &big("offer_quantity_max"),
                &big("offer_price"),
                &big("offer_price_up"),
                &offer_at_4200(),
                &duration,
                &big("offer_summary"),
                &listings,
            ]
            .map(frame_of)
            .into(),
        );
        // An arrow's number changes a look after its press; a step takes longer to show.
        let ms = Duration::from_millis;
        let still = |name: &str| Arc::new(frame_of(&big(name)));
        *fake.0.on_the_way.lock().unwrap() = HashMap::from([
            (6, vec![(between("offer_quantity_max"), ms(250))]),
            (9, vec![(between("offer_price_up"), ms(250))]),
        ]);
        *fake.0.look_by_look.lock().unwrap() = HashMap::from([
            (5, vec![still("offer_quantity")]),
            (7, vec![still("offer_price")]),
            (8, vec![still("offer_price_up"), Arc::new(frame_of(&half))]),
        ]);
        *fake.0.frame_gap.lock().unwrap() = ms(16);
        let bot = Bot::start_with(
            Settings {
                mode: PlayMode::Idle,
                ..quick()
            },
            fake.clone(),
        );
        wait_for("the offer's presses", || fake.seen().at.len() >= 11);
        let at = fake.seen().at;
        // From the quantity on: "⏭", Next, "▶" twice, Next, Next (12 hours), Confirm.
        let (max, more, next) = ((660, 372), (611, 372), (580, 442));
        let r = Library::get().read(&Canvas::with_hud(
            big("offer_summary"),
            vision::HUD_SIZES[1],
        ));
        let (x, y) = r.button(Button::Confirm).expect("the summary's Confirm");
        let confirm = (x * 960 / r.size.0, y * 540 / r.size.1);
        let presses = [max, next, more, more, next, next, confirm];
        for (i, want) in presses.into_iter().enumerate() {
            let got = at[4 + i].0;
            assert!(
                got.0.abs_diff(want.0) <= 40 && got.1.abs_diff(want.1) <= 15,
                "press {i}: {got:?}, not {want:?}; {:?}",
                bot.log()
            );
        }
        wait_for("the offer listed", || bot.stats().offers_listed >= 1);
        let log = bot.log();
        assert!(
            log.iter()
                .any(|l| l.contains("for sale on the market: 6 at 4200 gold each")),
            "{log:?}"
        );
        bot.stop();
        assert_eq!(
            fake.pressed()[1..4],
            [Button::MarketSlot, Button::CreateOffer, Button::OfferItem].map(On::Button)
        );
        let looks = fake.seen().looks;
        [4, 6, 7].map(|i| looks[i + 1])
    }

    #[test]
    fn a_sale_the_game_refuses_is_not_counted_and_does_not_loop() {
        // Sell brings up "Missing requirements"; its X shows the dialog again; then Refuse, the
        // warning, Yes, the shop; and the next customer the same again.
        let fake = FakeGame::script(&[
            "sell_hero_960x540",
            "missing_requirements_960x540",
            "sell_hero_960x540",
            "refuse_warning_1600x900",
            "craft_running_1280x673",
        ]);
        let bot = Bot::start_with(quick(), fake.clone());
        wait_for("two customers turned away", || bot.stats().refused >= 2);
        let st = bot.stats();
        assert_eq!(st.customers_served, 0, "a refused sale was counted");
        // Per customer: Sell, X, Refuse, Yes, and a tap in the shop. Never Sell again.
        assert!(
            fake.seen().clicks.len() <= 11,
            "{} clicks",
            fake.seen().clicks.len()
        );
        let log = bot.log();
        assert!(!log.iter().any(|l| l.starts_with("Sold")), "{log:?}");
        assert!(
            log.iter()
                .any(|l| l.starts_with("The game won't make that sale")),
            "{log:?}"
        );
        bot.stop();
        let pressed = fake.pressed();
        for customer in [&pressed[..4], &pressed[5..9]] {
            assert_eq!(customer, REFUSED_SALE, "{pressed:?}");
        }
    }

    #[test]
    fn keeps_a_log_file_and_pictures_of_unknown_screens() {
        let dir = std::path::PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join("record");
        let _ = std::fs::remove_dir_all(&dir);
        // A screen nothing is known on.
        let fake = FakeGame::script_of(vec![Frame {
            width: 960,
            height: 540,
            rgba: [90u8, 60, 120, 255].repeat(960 * 540),
        }]);
        let bot = Bot::start_recording(quick(), fake.clone(), Some(dir.clone()));
        let shots = || {
            std::fs::read_dir(dir.join("screens"))
                .map(|d| d.flatten().count())
                .unwrap_or(0)
        };
        wait_for("a picture of the unknown screen", || shots() >= 1);
        bot.stop();
        let log = std::fs::read_to_string(dir.join("activity.log")).unwrap();
        let first = log.lines().next().unwrap();
        // "YYYY-MM-DD HH:MM:SS Watching Shop Titans"
        assert_eq!(&first[4..5], "-", "{first}");
        assert!(first.ends_with(" Watching Shop Titans"), "{first}");
        assert!(
            log.contains("Saved a picture of the screen: screens/"),
            "{log}"
        );
        assert_eq!(shots(), 1, "at most one picture a minute");
    }

    #[test]
    fn serves_a_queue_of_customers_without_turning_any_away() {
        // After each Sell the next customer's dialog opens straight away (the shop never shows
        // in between): every one is a sale, counted, and nobody is turned away.
        let fake = FakeGame::showing("sell_1280x673");
        let bot = Bot::start_with(quick(), fake.clone());
        wait_for("four sales", || bot.stats().customers_served >= 4);
        let st = bot.stats();
        assert_eq!(st.refused, 0, "{:?}", bot.log());
        assert!(
            !bot.log().iter().any(|l| l.contains("turning")),
            "{:?}",
            bot.log()
        );
        bot.stop();
        let pressed = fake.pressed();
        let sell = |p: &On| *p == On::Button(Button::Sell);
        assert!(pressed.iter().all(sell), "{pressed:?}");
    }

    #[test]
    fn a_dialogs_next_line_is_an_answer_even_when_the_marker_stays_put() {
        let fake = FakeGame::direct(&[
            "dialog_line_one_big_hud_960x540",
            "dialog_line_two_big_hud_960x540",
        ]);
        let bot = Bot::start_with(quick(), fake.clone());
        wait_for("the next line or a missed tap", || {
            fake.seen().clicks.len() >= 2 || bot.log().iter().any(|s| s.starts_with("No reaction"))
        });
        bot.stop();
        assert!(fake.seen().clicks.len() >= 2);
        assert_eq!(fake.pressed()[0], On::More);
    }

    /// The first press in a game showing the shop with a free crafting slot, after `way` (the
    /// second of all).
    fn first_craft_press(way: &[(Arc<Frame>, Duration)]) -> Seen {
        // Warm up the templates so their loading time can't stand in for the slide.
        coinkeeper::bot::vision::Library::get();
        // (The dialog's Sell first: `way` shows after a press.)
        let fake = FakeGame::script(&["sell_1280x673", "craft_slots_free_big_hud_960x540"]);
        *fake.0.blank.lock().unwrap() = Duration::ZERO;
        if !way.is_empty() {
            let mut ways = fake.0.on_the_way.lock().unwrap();
            ways.insert(1, way.to_vec());
        }
        let bot = Bot::start_with(
            Settings {
                mode: PlayMode::Idle,
                ..quick()
            },
            fake.clone(),
        );
        wait_for("a bar press", || fake.seen().clicks.len() >= 2);
        bot.stop();
        assert_eq!(fake.pressed()[1], On::Button(Button::Craft));
        fake.seen()
    }

    #[test]
    fn a_bottom_bar_tap_waits_until_the_bar_is_at_rest() {
        // Live, its clicks waited 400 ms: 73 in run 26's 1,163 gaps. 200 ms at rest do.
        let seen = first_craft_press(&[]);
        let waited = seen.requested[1];
        assert!(
            waited >= Duration::from_millis(200),
            "asked after {waited:?}"
        );
        // No look after those 200 ms still waits (timed by the looks, so a slow machine doesn't
        // matter: see `a_non_sale_dialog_can_be_pressed_as_soon_as_it_settles`).
        let (shown, asked) = (seen.landed[0], seen.asked[1]);
        let looks: Vec<_> = (seen.looked.iter())
            .filter(|l| l.0 > shown && l.1 < asked)
            .collect();
        assert!(looks.len() >= 2, "pressed at first sight");
        if let [_, second, .., waiting, _] = looks[..] {
            let waited = waiting.1 - second.0;
            assert!(
                waited < Duration::from_millis(300),
                "still waiting at {waited:?}"
            );
        }
    }

    #[test]
    fn a_bottom_bar_tap_waits_for_a_bar_still_sliding() {
        let shop = fixture("craft_slots_free_big_hud_960x540");
        // (Where Craft reads on `img`, in its pixels.)
        let craft = |img: &Image| {
            let c = Canvas::with_hud(img.clone(), vision::HUD_SIZES[1]);
            let (w, h) = c.size();
            let at = vision::Library::get().read(&c).button(Button::Craft)?;
            Some((at.0 * img.w / w, at.1 * img.h / h))
        };
        let rest = craft(&shop).unwrap();
        // The bar (the bottom 100 px) that much lower.
        let lower = |by: u32| {
            let mut img = shop.clone();
            let (w, top) = (img.w as usize, (img.h - 100) as usize);
            for y in (top..img.h as usize).rev() {
                let from = y.saturating_sub(by as usize).max(top);
                img.px.copy_within(from * w..(from + 1) * w, y * w);
            }
            img
        };
        let steps: Vec<_> = [15, 10, 5].map(lower).into();
        for (img, by) in steps.iter().zip([15, 10, 5]) {
            let at = craft(img).expect("Craft reads on the way");
            assert!(
                at.1.abs_diff(rest.1 + by) <= 1,
                "{at:?} {by} px under {rest:?}"
            );
        }
        let way: Vec<_> = steps
            .iter()
            .map(|i| (Arc::new(frame_of(i)), Duration::from_millis(100)))
            .collect();
        let seen = first_craft_press(&way);
        let (waited, at) = (seen.requested[1], seen.at[1].0);
        assert!(
            waited >= Duration::from_millis(200),
            "asked after {waited:?}"
        );
        assert!(
            at.0.abs_diff(rest.0) < 30 && at.1.abs_diff(rest.1) < 15,
            "{at:?}"
        );
    }

    #[test]
    fn dialogs_opened_back_to_back_each_get_their_own_lock() {
        // The new customer takes the other's place without an intervening frame of the shop.
        let fake = FakeGame::direct(&["sell_hero_960x540", "sell_1280x673"]);
        let bot = Bot::start_with(quick(), fake.clone());
        wait_for("the second Sell", || fake.seen().clicks.len() >= 2);
        bot.stop();
        assert_eq!(fake.pressed()[..2], [On::Button(Button::Sell); 2]);
        let shown = fake.seen().requested[1];
        assert!(
            shown >= Duration::from_millis(380),
            "requested after {shown:?}"
        );
    }

    #[test]
    fn waiting_for_the_game_polls_sooner_than_an_idle_shop() {
        // An unchanged frame needs only one read. Count decisions, not live-view captures.
        let fake = FakeGame::new(Frame {
            width: 480,
            height: 270,
            rgba: vec![0; 480 * 270 * 4],
        });
        let bot = Bot::start_with(
            Settings {
                tick_ms: 100,
                ..quick()
            },
            fake,
        );
        wait_for(
            "the first look",
            || matches!(bot.status(), BotStatus::Running(s) if s.contains("recognize")),
        );
        let start = Instant::now();
        let mut peak = 0.0_f32;
        while start.elapsed() < Duration::from_secs(2) && peak < 15.0 {
            std::thread::sleep(Duration::from_millis(20));
            peak = peak.max(bot.stats().fps);
        }
        bot.stop();
        assert!(
            peak >= 15.0,
            "{peak} looks per second with a 100 ms idle tick"
        );
    }

    #[test]
    fn the_first_press_has_no_previous_click_to_add_jitter_to() {
        let fake = FakeGame::showing("dialog_1280x673");
        // Magnify the random pause so that even a small draw would be obvious.
        let bot = Bot::start_with(
            Settings {
                click_jitter_ms: 1_000_000,
                ..quick()
            },
            fake.clone(),
        );
        wait_for("a dialog tap decided on", || {
            !fake.seen().clicks.is_empty()
                || matches!(bot.status(), BotStatus::Running(s) if s.contains("Reading a dialog"))
        });
        let start = Instant::now();
        while fake.seen().clicks.is_empty() && start.elapsed() < Duration::from_secs(2) {
            std::thread::sleep(Duration::from_millis(20));
        }
        bot.stop();
        assert!(
            !fake.seen().clicks.is_empty(),
            "jitter held back the first press"
        );
    }

    #[test]
    fn a_missed_customer_tap_gets_longer_when_the_game_has_been_slow() {
        let ms = Duration::from_millis;
        // What the bot did until it gave up on its press `i`.
        let until_missed = |fake: &FakeGame, i: usize| {
            let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join("missed_tap");
            let _ = std::fs::remove_dir_all(&dir);
            *fake.0.record.lock().unwrap() = Some(dir.clone());
            let s = Settings {
                mode: PlayMode::Idle,
                ..quick()
            };
            let bot = Bot::start_recording(s, fake.clone(), Some(dir));
            wait_for("the unanswered tap", || patience(&fake.seen(), i).is_some());
            bot.stop();
            let (seen, pressed) = (fake.seen(), fake.pressed());
            // (Not where it gave up on Close itself, see below: it may have pressed that again.)
            if i == 0 || patience(&seen, 0).is_none() {
                assert_eq!(pressed[i], On::Bubble);
                assert!(i == 0 || pressed[0] == On::Button(Button::Close));
            }
            seen
        };
        let seen = until_missed(&FakeGame::direct(&["shop_958x1000"]), 0);
        let (more_than, at_most) = patience(&seen, 0).unwrap();
        assert!(
            more_than < ms(400) && at_most >= ms(400),
            "customer: waited {more_than:?} to {at_most:?}"
        );

        // Closing a popup took 300 ms. Give the customer's bubble longer to answer too: twice
        // that and 100 ms more.
        let slow_close = || {
            let fake = FakeGame::direct(&["pass_popup_1280x673", "shop_958x1000", "shop_958x1000"]);
            let popup = Arc::new(frame_of(&fixture("pass_popup_1280x673")));
            fake.0
                .on_the_way
                .lock()
                .unwrap()
                .insert(1, vec![(popup, ms(300))]);
            until_missed(&fake, 1)
        };
        // (A machine that stalls for 400 ms right then has the bot give up on Close itself.)
        let seen = (0..5).map(|_| slow_close());
        let seen = seen
            .into_iter()
            .find(|s| patience(s, 0).is_none())
            .expect("Close answered in time");
        let (_, slow) = patience(&seen, 1).unwrap();
        // (The bot counts from when it noted Close as sent: before its next look.)
        let close = seen.landed[0];
        let next = seen.looked.iter().find(|l| l.0 > close).unwrap().0;
        assert!(
            slow + 2 * (next - close) >= ms(690),
            "slow customer: {slow:?}"
        );
    }

    #[test]
    fn an_unanswered_dialog_tap_gets_the_full_reaction_wait() {
        let fake = FakeGame::direct(&["dialog_1280x673"]);
        let bot = Bot::start_with(quick(), fake.clone());
        wait_for("the unanswered tap", || {
            bot.log().iter().any(|s| s.starts_with("No reaction"))
        });
        // (No upper limit: a busy machine only adds time.)
        let waited = fake.seen().landed[0].elapsed();
        bot.stop();
        assert_eq!(fake.pressed()[0], On::More);
        assert!(waited >= Duration::from_millis(700), "{waited:?}");
    }

    #[test]
    fn a_non_sale_dialog_can_be_pressed_as_soon_as_it_settles() {
        let fake = FakeGame::showing("pass_popup_1280x673");
        let bot = Bot::start_with(
            Settings {
                mode: PlayMode::Idle,
                ..quick()
            },
            fake.clone(),
        );
        wait_for("Close", || !fake.seen().clicks.is_empty());
        bot.stop();
        assert_eq!(fake.pressed()[0], On::Button(Button::Close));
        // The bot counts from its first look's picture, some time before its second look, to the
        // picture of the look that sent the press. No look after 80 ms should still wait.
        let seen = fake.seen();
        let asked = seen.asked[0];
        let looks: Vec<_> = seen.looked.iter().filter(|l| l.1 < asked).collect();
        assert!(looks.len() >= 2, "pressed at first sight");
        if let [_, second, .., waiting, _] = looks[..] {
            let waited = waiting.1 - second.0;
            assert!(
                waited < Duration::from_millis(150),
                "still settling at {waited:?}"
            );
        }
        let settled = asked - looks[0].1;
        assert!(
            settled >= Duration::from_millis(80),
            "pressed after {settled:?}"
        );
    }

    #[test]
    fn a_customer_whose_sell_shows_while_the_press_waits_is_not_refused() {
        // Out of stock, so Refuse; while that press waits for the user's mouse, the next
        // customer's dialog takes the place of this one, its Refuse in the same spot and Sell
        // on it (or a gift's Accept).
        let mut no_sell = fixture("sell_hero_960x540");
        wipe(&mut no_sell, Rect::new(520, 322, 180, 50));
        for (none, next, want) in [
            (
                fixture("sell_out_of_stock_1280x673"),
                "sell_1280x673",
                Button::Sell,
            ),
            (no_sell, "gift_960x540", Button::Accept),
        ] {
            let read = |img: &Image| Library::get().read(&Canvas::new(img.clone()));
            let (before, after) = (read(&none), read(&fixture(next)));
            assert!(!before.sellable() && after.button(want).is_some());
            let screens = [none, fixture(next), fixture("craft_running_1280x673")];
            let fake = FakeGame::script_of(screens.iter().map(frame_of).collect());
            fake.0.moves_on.store(true, Ordering::SeqCst);
            let bot = Bot::start_with(
                Settings {
                    surcharge_at_energy_pct: 0,
                    discount_below_energy_pct: 0,
                    ..quick()
                },
                fake.clone(),
            );
            wait_for("a press", || !fake.seen().at.is_empty());
            bot.stop();
            // The press that waited was for Refuse, there on both dialogs.
            let (x, y) = fake.seen().moved_on_at.expect("a press to wait");
            for (r, img) in [(&before, &screens[0]), (&after, &screens[1])] {
                let at = (x * r.size.0 / img.w, y * r.size.1 / img.h);
                assert_eq!(On::of(r, at), On::Button(Button::Refuse), "{at:?}");
            }
            assert_eq!(fake.pressed()[0], On::Button(want));
        }
    }

    #[test]
    fn a_price_press_the_game_ignores_twice_ends_in_a_plain_sale() {
        // The dialog stays just as it was after each press on Surcharge: no reaction, twice.
        let dialog = "sell_1280x673";
        let fake = FakeGame::direct(&[dialog, dialog, dialog, "craft_running_1280x673"]);
        let bot = Bot::start_with(
            Settings {
                surcharge_at_energy_pct: 10,
                ..quick()
            },
            fake.clone(),
        );
        wait_for("three presses", || fake.seen().at.len() >= 3);
        let (log, surcharged) = (bot.log(), bot.stats().surcharged);
        bot.stop();
        let want = [Button::Surcharge, Button::Surcharge, Button::Sell];
        assert_eq!(fake.pressed()[..3], want.map(On::Button), "{log:?}");
        assert_eq!(surcharged, 0);
    }

    #[test]
    fn a_craft_counts_when_only_its_yellow_message_appears() {
        let mut fake = FakeGame::direct(&[
            "craft_slots_free_big_hud_960x540",
            "craft_swords_big_hud_960x540",
            "craft_heavy_armor_big_hud_960x540",
            "craft_medicine_big_hud_960x540",
            "craft_heavy_armor_big_hud_960x540",
            "craft_heavy_armor_big_hud_960x540",
        ]);
        let screens = &mut Arc::get_mut(&mut fake.0).unwrap().screens;
        // One kind per tab. The last tab uses a copy of the armor cards, with
        // the last tab lit. Its tier-two recipe ties for best and is on screen.
        for f in &mut screens[1..] {
            for y in 465..540 {
                f.rgba[(y * 960 + 50) * 4..(y * 960 + 565) * 4].fill(0);
            }
        }
        for f in &mut screens[4..] {
            for y in 530..540 {
                f.rgba[(y * 960 + 600) * 4..(y * 960 + 960) * 4].fill(0);
                for x in 896..950 {
                    let i = (y * 960 + x) * 4;
                    f.rgba[i..i + 3].copy_from_slice(&[255, 190, 20]);
                }
            }
        }
        for y in 82..99 {
            for x in 360..600 {
                let i = (y * 960 + x) * 4;
                screens[5].rgba[i..i + 3].copy_from_slice(&[255, 220, 15]);
            }
        }
        // Let the bar settle during the two readings of its free-slot count.
        *fake.0.frame_gap.lock().unwrap() = Duration::from_millis(225);
        let bot = Bot::start_with(quick(), fake.clone());
        wait_for("Craft pressed", || !fake.seen().clicks.is_empty());
        *fake.0.frame_gap.lock().unwrap() = Duration::ZERO;
        wait_for("the crafting card", || fake.seen().clicks.len() >= 5);
        wait_for("the game's answer", || {
            bot.stats().crafts_started > 0
                || fake.seen().clicks.len() > 5
                || bot
                    .log()
                    .iter()
                    .any(|s| s.contains("No reaction to: Crafting"))
        });
        let count = bot.stats().crafts_started;
        let log = bot.log();
        bot.stop();
        let pressed = fake.pressed();
        let tabs = [2, 3, 4].map(On::CraftTab);
        assert_eq!(pressed[0], On::Button(Button::Craft));
        assert_eq!((&pressed[1..4], pressed[4]), (&tabs[..], On::Card));
        assert!(count > 0, "{log:?}");
    }

    #[test]
    fn lets_a_dialog_finish_opening_before_pressing() {
        // A dialog ignores taps while it opens: each press waits for its screen to have held
        // still a moment (the bot's own reads are far quicker than that).
        let fake = FakeGame::showing("sell_1280x673");
        let bot = Bot::start_with(quick(), fake.clone());
        wait_for("three presses", || fake.seen().since_shown.len() >= 3);
        bot.stop();
        assert_eq!(fake.pressed()[..3], [On::Button(Button::Sell); 3]);
        for shown in fake.seen().since_shown {
            // (The settle time, then the stand-in's moment before a press lands.)
            assert!(
                shown >= Duration::from_millis(340),
                "pressed after {shown:?}"
            );
        }
    }

    #[test]
    fn sells_at_the_new_price_without_waiting_for_the_greyed_price_buttons() {
        // Discount greys out both price buttons, Sell where it was: pressed from the first look
        // at that, not after another for the buttons to hold still. (Looks, not time: a busy
        // machine reads too slowly to tell 80 ms.)
        let fake = FakeGame::script(&[
            "sell_1280x673",
            "sell_discounted_1280x673",
            "craft_running_1280x673",
        ]);
        *fake.0.blank.lock().unwrap() = Duration::ZERO;
        let bot = Bot::start_with(
            Settings {
                mode: PlayMode::Idle,
                surcharge_at_energy_pct: 0,
                discount_below_energy_pct: 50,
                ..quick()
            },
            fake.clone(),
        );
        wait_for("two sales", || bot.stats().customers_served >= 2);
        // (Presses go Discount, Sell, a tap in the shop.)
        let looks = fake.seen().looks;
        assert_eq!((looks[1], looks[4]), (1, 1), "{looks:?}");
        assert!(bot.stats().discounted >= 2, "{:?}", bot.log());
        bot.stop();
        let pressed = fake.pressed();
        for customer in [&pressed[..2], &pressed[3..5]] {
            let want = [Button::Discount, Button::Sell].map(On::Button);
            assert_eq!(customer, want, "{pressed:?}");
        }
    }

    #[test]
    fn the_last_look_runs_within_the_click_delay() {
        // The look right before a press doesn't come on top of the click delay; the press
        // itself still waits for all of it.
        let fake = FakeGame::showing("sell_1280x673");
        *fake.0.still_wait.lock().unwrap() = Duration::ZERO;
        // (Pictures at a game's pace, not as fast as the bot asks: less work for the machine.)
        *fake.0.frame_gap.lock().unwrap() = Duration::from_millis(16);
        let delay = Duration::from_millis(1000);
        let bot = Bot::start_with(
            Settings {
                click_delay_ms: 1000,
                ..quick()
            },
            fake.clone(),
        );
        // (Any one of them: a busy CI machine can be late for a look now and then.)
        wait_for("a look within the delay", || {
            fake.seen()
                .since_press
                .iter()
                .any(|&(look, _)| look < delay)
        });
        bot.stop();
        for (look, press) in fake.seen().since_press {
            assert!(press >= delay, "pressed {press:?} after the last press");
            assert!(
                look + coinkeeper::bot::PRESS_LOOK >= delay,
                "looked at {look:?}"
            );
        }
    }

    #[test]
    fn the_customer_after_a_refused_sale_is_served() {
        // A customer the game won't sell to is turned away; the next one, whose dialog opens
        // right after, is sold to.
        let fake = FakeGame::script(&[
            "sell_hero_960x540",
            "missing_requirements_960x540",
            "sell_hero_960x540",
            "refuse_warning_1600x900",
            "sell_1280x673",
            "craft_running_1280x673",
        ]);
        let bot = Bot::start_with(quick(), fake.clone());
        wait_for("a sale", || bot.stats().customers_served >= 1);
        let log = bot.log();
        let turned = log.iter().position(|l| l == "Turned a customer away");
        let sold = log.iter().position(|l| l == "Sold to a customer");
        assert!(turned.is_some() && turned < sold, "{log:?}");
        assert_eq!(bot.stats().refused, 1, "{log:?}");
        bot.stop();
        let pressed = fake.pressed();
        assert_eq!(pressed[..4], REFUSED_SALE);
        assert_eq!(pressed[4], On::Button(Button::Sell));
    }

    #[test]
    fn plays_on_when_the_game_hud_is_bigger() {
        // The game's HUD Size turned up: the bot reads it at that size and serves the customers
        // instead of waiting for the setting to change back.
        let fake = FakeGame::showing("shop_big_hud_960x540");
        let bot = Bot::start_with(quick(), fake.clone());
        wait_for("a customer tapped", || !fake.seen().clicks.is_empty());
        let log = bot.log();
        assert!(
            log.iter().any(|l| l.contains("HUD is set bigger")),
            "{log:?}"
        );
        assert!(
            !matches!(bot.status(), BotStatus::Running(s) if s.contains("HUD Size")),
            "{:?}",
            bot.status()
        );
        bot.stop();
        assert_eq!(fake.pressed()[0], On::Bubble);
    }

    #[test]
    fn turns_away_a_seller_with_a_bigger_hud_from_a_cold_start() {
        // The bot starts on a customer's offer to sell to the shop, with the game's HUD turned
        // up: it finds the HUD size from the dialog alone, turns the customer away (never Buy)
        // and confirms its own warning, then carries on in the shop.
        let fake = FakeGame::script(&[
            "offer_big_hud_960x540",
            "offer_warning_big_hud_960x540",
            "shop_big_hud_960x540",
        ]);
        let bot = Bot::start_with(quick(), fake.clone());
        wait_for("the seller turned away", || bot.stats().refused >= 1);
        let log = bot.log();
        assert!(
            log.iter().any(|l| l.contains("HUD is set bigger")),
            "{log:?}"
        );
        // Refuse, Yes (and perhaps already a customer in the shop): nothing in between, no taps
        // past an unknown screen, no Buy.
        assert!(fake.seen().clicks.len() <= 3, "{log:?}");
        bot.stop();
        let want = [Button::Refuse, Button::ConfirmRefuse].map(On::Button);
        assert_eq!(fake.pressed()[..2], want);
    }

    #[test]
    fn a_refused_mode_switch_is_retried_without_clicking_in_the_old_mode() {
        let fake = FakeGame::showing("sell_1280x673");
        let mut s = Settings {
            mode: PlayMode::Background,
            ..quick()
        };
        let bot = Bot::start_with(s.clone(), fake.clone());
        wait_for("clicks", || fake.seen().clicks.len() >= 2);
        *fake.0.refuse.lock().unwrap() = Some(PlayMode::Idle);
        let before = {
            let _press = fake.0.press.lock().unwrap();
            s.mode = PlayMode::Idle;
            bot.update_settings(&s);
            fake.seen().clicks.len()
        };
        std::thread::sleep(Duration::from_secs(2));
        // An unrelated change meanwhile doesn't make the bot forget the switch either.
        s.tick_ms = 50;
        bot.update_settings(&s);
        std::thread::sleep(Duration::from_secs(2));
        assert_eq!(
            fake.seen().clicks.len(),
            before,
            "clicked in Background mode while Idle was wanted"
        );
        assert_eq!(
            bot.status(),
            BotStatus::Running("Switching to Idle mode".into())
        );

        // The window lets the bot attach again: it plays on in Idle mode.
        *fake.0.refuse.lock().unwrap() = None;
        wait_for("Idle clicks", || fake.seen().clicks.len() >= before + 2);
        let seen = fake.seen();
        assert!(
            seen.clicks[before..].iter().all(|m| *m == PlayMode::Idle),
            "{:?}",
            seen.clicks
        );
        assert_eq!(seen.attached, [PlayMode::Background, PlayMode::Idle]);
        let log = bot.log();
        let refused: Vec<_> = log
            .iter()
            .filter(|l| l.starts_with("Couldn't switch to Idle mode"))
            .collect();
        assert!(
            refused.len() == 1 && !refused[0].ends_with(')'),
            "one line for the refusals: {log:?}"
        );
        assert!(
            log.iter().any(|l| l == "Now playing in Idle mode"),
            "{log:?}"
        );
        bot.stop();
    }

    #[test]
    fn a_mode_switch_cuts_a_long_click_delay_short() {
        let fake = FakeGame::showing("sell_1280x673");
        let mut s = Settings {
            mode: PlayMode::Background,
            click_delay_ms: 600_000,
            ..quick()
        };
        let bot = Bot::start_with(s.clone(), fake.clone());
        wait_for("the first click", || !fake.seen().clicks.is_empty());
        std::thread::sleep(Duration::from_millis(500));
        // The next click waits out its 10 minutes; switching mode doesn't.
        s.mode = PlayMode::Idle;
        bot.update_settings(&s);
        let switched = Instant::now();
        wait_for("Idle mode", || {
            fake.seen().attached.contains(&PlayMode::Idle)
        });
        assert!(
            switched.elapsed() < Duration::from_secs(5),
            "{:?}",
            switched.elapsed()
        );
        assert_eq!(fake.seen().clicks, [PlayMode::Background]);
        bot.stop();
    }

    #[test]
    fn a_request_isnt_filled_once_the_settings_change_right_before_the_press() {
        // (The game can take a while to answer between the last look and the press.) Decided on
        // afresh by the new ones: closed if they rule it out, still filled if they don't.
        let next = |keep: u32| {
            let fake = FakeGame::script(&[
                "market_requests_big_hud_960x540",
                "fulfill_request_big_hud_960x540",
            ]);
            let mut s = quick();
            let bot = Bot::start_with(s.clone(), fake.clone());
            wait_for("the request's card", || !fake.seen().clicks.is_empty());
            {
                let _press = fake.0.press.lock().unwrap();
                // Filling it has passed its last look by now, and only waits to be pressed.
                std::thread::sleep(Duration::from_secs(2));
                assert_eq!(fake.seen().clicks.len(), 1);
                (s.market_keep, s.request_sell_last) = (keep, false);
                bot.update_settings(&s);
            }
            wait_for("the next press", || fake.seen().clicks.len() >= 2);
            bot.stop();
            fake.pressed()[1]
        };
        assert_eq!(next(99), On::Button(Button::Close));
        assert_eq!(next(1), On::Button(Button::FillRequest));
    }

    #[test]
    fn switches_play_mode_without_a_restart_or_a_stray_click() {
        let fake = FakeGame::showing("sell_1280x673");
        let mut s = Settings {
            mode: PlayMode::Background,
            ..quick()
        };
        let bot = Bot::start_with(s.clone(), fake.clone());
        let mut switched = vec![];
        for mode in [PlayMode::Idle, PlayMode::Background] {
            let before = fake.seen().clicks.len();
            wait_for("clicks", || fake.seen().clicks.len() >= before + 2);
            let _press = fake.0.press.lock().unwrap();
            s.mode = mode;
            bot.update_settings(&s);
            switched.push(fake.seen().clicks.len());
        }
        let after = fake.seen().clicks.len();
        wait_for("clicks after switching back", || {
            fake.seen().clicks.len() >= after + 2
        });

        let seen = fake.seen();
        let (a, b) = (switched[0], switched[1]);
        assert!(
            seen.clicks[..a].iter().all(|m| *m == PlayMode::Background)
                && seen.clicks[a..b].iter().all(|m| *m == PlayMode::Idle)
                && seen.clicks[b..].iter().all(|m| *m == PlayMode::Background),
            "a click went to a window of the old mode after a switch: {:?} (switched at {switched:?})",
            seen.clicks
        );
        assert!(b > a, "no click in Idle mode: {:?}", seen.clicks);
        assert_eq!(
            seen.attached,
            [PlayMode::Background, PlayMode::Idle, PlayMode::Background]
        );
        assert_eq!(
            (seen.found.len(), seen.launches, seen.closes),
            (1, 0, 0),
            "the game was looked for, started or closed again"
        );
        let log = bot.log();
        assert!(
            log.iter().any(|l| l == "Now playing in Idle mode"),
            "{log:?}"
        );
        assert!(!log.iter().any(|l| l.contains("Started")), "{log:?}");
        bot.stop();
    }

    #[test]
    fn idle_wait_changed_while_paused_resumes_play() {
        let fake = FakeGame::showing("sell_1280x673");
        *fake.0.user_idle.lock().unwrap() = Duration::from_secs(30);
        let mut s = Settings {
            mode: PlayMode::Idle,
            idle_after_secs: 120,
            ..quick()
        };
        let bot = Bot::start_with(s.clone(), fake.clone());
        wait_for("the pause", || bot.status() == BotStatus::PausedForUser);
        std::thread::sleep(Duration::from_millis(500));
        assert!(fake.seen().clicks.is_empty());

        s.idle_after_secs = 10;
        bot.update_settings(&s);
        wait_for("a click", || !fake.seen().clicks.is_empty());

        s.idle_after_secs = 60;
        bot.update_settings(&s);
        wait_for("the pause again", || {
            bot.status() == BotStatus::PausedForUser
        });
        bot.stop();
    }

    #[test]
    fn click_delay_changed_mid_wait_applies_at_once() {
        let fake = FakeGame::showing("sell_1280x673");
        let mut s = Settings {
            click_delay_ms: 600_000,
            ..quick()
        };
        let bot = Bot::start_with(s.clone(), fake.clone());
        wait_for("the first click", || !fake.seen().clicks.is_empty());
        std::thread::sleep(Duration::from_secs(1));
        assert_eq!(
            fake.seen().clicks.len(),
            1,
            "the 10 minute delay was ignored"
        );

        // Well within the 10 minutes the old delay still had to run.
        s.click_delay_ms = 0;
        bot.update_settings(&s);
        wait_for("the next click", || fake.seen().clicks.len() >= 2);
        bot.stop();
    }

    #[test]
    fn frozen_screen_check_follows_new_settings() {
        // A screen the bot doesn't recognize, with a faint animation.
        let fake = FakeGame::new(Frame {
            width: 960,
            height: 540,
            rgba: vec![0; 960 * 540 * 4],
        });
        fake.0.flicker.store(true, Ordering::SeqCst);
        let mut s = Settings {
            pixel_tolerance: 0,
            ..quick()
        };
        let bot = Bot::start_with(s.clone(), fake.clone());
        wait_for("the bot to watch", || {
            matches!(bot.status(), BotStatus::Running(_))
        });

        // Restart when stuck for 3 s, but the animation counts as movement...
        s.stuck_restart_secs = 3;
        bot.update_settings(&s);
        std::thread::sleep(Duration::from_millis(4500));
        assert_eq!(fake.seen().closes, 0);
        // ...until the tolerance is raised above it.
        s.pixel_tolerance = 32;
        bot.update_settings(&s);
        wait_for("a restart", || fake.seen().closes >= 1);
        bot.stop();
    }

    #[test]
    fn reconnecting_uses_the_new_game_path_and_launch_timeout() {
        let fake = FakeGame::showing("sell_1280x673");
        let mut s = quick();
        let bot = Bot::start_with(s.clone(), fake.clone());
        wait_for("a click", || !fake.seen().clicks.is_empty());

        s.game_path = Some(PathBuf::from("D:/Games/Shop Titans/ShopTitan.exe"));
        s.launch_timeout_secs = 900;
        bot.update_settings(&s);
        // The game closes and doesn't come back.
        fake.0.opens.store(false, Ordering::SeqCst);
        fake.0.open.store(false, Ordering::SeqCst);
        wait_for("a launch", || fake.seen().launches >= 1);
        assert_eq!(fake.seen().found.last(), Some(&s.game_path));

        s.launch_timeout_secs = 5;
        bot.update_settings(&s);
        wait_for(
            "giving up after 5 s",
            || matches!(bot.status(), BotStatus::Error(e) if e.contains("within 5 s")),
        );
        bot.stop();
    }

    #[test]
    fn brain_follows_new_market_settings() {
        let city = Reading {
            size: (960, 540),
            shop_level: Some(30),
            buttons: vec![(Button::Shop, (29, 507)), (Button::Market, (141, 507))],
            ..Reading::default()
        };
        let known = |b| {
            matches!(
                b,
                Button::City | Button::Market | Button::Close | Button::Shop
            )
        };
        let at = |a| match a {
            Action::Click { at, .. } => at,
            Action::Wait(why) => panic!("waited: {why}"),
        };
        let t0 = Instant::now();
        let later = t0 + Duration::from_secs(1);

        // Market off, then on.
        let off = Settings {
            use_market: false,
            market_level: 10,
            ..Settings::default()
        };
        let mut b = Brain::new(off.clone(), known);
        assert_eq!(at(b.decide(&city, t0)), (29, 507), "back to the shop");
        b.set_settings(Settings {
            use_market: true,
            ..off.clone()
        });
        assert_eq!(at(b.decide(&city, later)), (141, 507), "into the market");

        // Level 40 needed, then 10.
        let high = Settings {
            market_level: 40,
            ..Settings::default()
        };
        let mut b = Brain::new(high.clone(), known);
        assert_eq!(at(b.decide(&city, t0)), (29, 507), "back to the shop");
        b.set_settings(Settings {
            market_level: 10,
            ..high
        });
        assert_eq!(at(b.decide(&city, later)), (141, 507), "into the market");
    }

    /// The real bot on the real game: settings changed while it plays take effect without a
    /// restart, including switching to Idle mode and back. In Idle mode the bot waits for an
    /// absurdly long absence, so it only pauses and never takes the real mouse.
    #[test]
    #[ignore = "needs Shop Titans running; plays it in Background mode for about a minute"]
    fn live_game_follows_settings_changes() {
        let t0 = Instant::now();
        let mut s = Settings {
            mode: PlayMode::Background,
            surcharge_at_energy_pct: 0,
            discount_below_energy_pct: 0,
            tick_ms: 100,
            stuck_restart_secs: 0,
            ..Settings::default()
        };
        let bot = Bot::start(s.clone());
        let show = |what: &str| {
            let st = bot.stats();
            println!(
                "{:>5.1}s {what}: {:?} | fps {:.1}, frame {:.0} ms, clicks {}, sold {}, \
                 surcharged {}, discounted {}, energy {:?}",
                t0.elapsed().as_secs_f32(),
                bot.status(),
                st.fps,
                st.frame_ms,
                st.clicks,
                st.customers_served,
                st.surcharged,
                st.discounted,
                st.energy_pct,
            );
        };
        wait_for("the bot to play", || {
            matches!(bot.status(), BotStatus::Running(_))
        });
        std::thread::sleep(Duration::from_secs(10));
        show("Background, tick 100 ms, never surcharge");

        s.tick_ms = 10;
        s.surcharge_at_energy_pct = 1;
        bot.update_settings(&s);
        std::thread::sleep(Duration::from_secs(10));
        show("tick 10 ms, surcharge at 1%");

        // A 10 minute wait after each click: at most the click already under way goes out...
        s.click_delay_ms = 600_000;
        bot.update_settings(&s);
        std::thread::sleep(Duration::from_secs(2));
        let held = bot.stats().clicks;
        std::thread::sleep(Duration::from_secs(8));
        show("click delay 10 min");
        assert!(
            bot.stats().clicks <= held + 1,
            "the new click delay was ignored"
        );
        // ...and back to normal, clicking resumes at once.
        s.click_delay_ms = Settings::default().click_delay_ms;
        bot.update_settings(&s);
        std::thread::sleep(Duration::from_secs(8));
        show("click delay back to normal");

        s.mode = PlayMode::Idle;
        s.idle_after_secs = 1_000_000_000;
        bot.update_settings(&s);
        let switched = Instant::now();
        wait_for("Idle mode to pause", || {
            bot.status() == BotStatus::PausedForUser
        });
        println!("paused {:?} after switching to Idle", switched.elapsed());
        let clicks = bot.stats().clicks;
        std::thread::sleep(Duration::from_secs(3));
        show("Idle, waiting for a very long absence");
        assert_eq!(
            bot.stats().clicks,
            clicks,
            "clicked while paused in Idle mode"
        );

        s.mode = PlayMode::Background;
        bot.update_settings(&s);
        let switched = Instant::now();
        wait_for("Background mode to play again", || {
            matches!(bot.status(), BotStatus::Running(_))
        });
        println!("playing {:?} after switching back", switched.elapsed());
        std::thread::sleep(Duration::from_secs(10));
        show("Background again");

        let log = bot.log();
        for line in &log {
            println!("  log: {line}");
        }
        assert!(
            log.iter().any(|l| l == "Now playing in Idle mode"),
            "{log:?}"
        );
        assert!(
            log.iter().any(|l| l == "Now playing in Background mode"),
            "{log:?}"
        );
        assert!(
            !log.iter().any(|l| l.contains("Started Shop Titans")
                || l.contains("restarting")
                || l.contains("reconnecting")),
            "the game was restarted or reconnected: {log:?}"
        );
        assert!(matches!(bot.status(), BotStatus::Running(_)));
        bot.stop();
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

    /// Background clicks for a user whose mouse moves (without a break) until each pause, given
    /// as (its start, its length) in ms, by the steps `screen::settle` gives: when the cursor is
    /// asked for (after the 22 ms the stand-in cursor and lining up take) with the user still
    /// away from the mouse, and how long they had been by the press step.
    fn first_loan(pauses: &[(u64, u64)]) -> Option<(u64, u64)> {
        use screen::Settle;
        let ms = Duration::from_millis;
        let still = |t: u64| {
            let p = pauses
                .iter()
                .find(|&&(from, len)| (from..from + len).contains(&t));
            p.map_or(0, |&(from, _)| t - from)
        };
        let (mut t, mut looked) = (0, None);
        while t < 2000 {
            match screen::settle(Some(ms(still(t))), looked.map(|l| ms(t - l))) {
                Settle::Wait(nap) => {
                    assert!(nap > Duration::ZERO, "waits without waiting");
                    t += nap.as_millis() as u64;
                }
                Settle::Look => {
                    looked = Some(t);
                    t += 30;
                }
                Settle::Moved => looked = None,
                Settle::Press if still(t + 22) > still(t) => return Some((t + 22, still(t))),
                Settle::Press => (t, looked) = (t + 22, None),
            }
        }
        None
    }

    #[test]
    fn a_short_pause_of_the_mouse_is_enough_for_a_click() {
        // Long since still: looked, then pressed, with no wait at all.
        let away = Some(Duration::from_secs(60));
        assert_eq!(screen::settle(away, None), screen::Settle::Look);
        let looked = Some(Duration::from_millis(30));
        assert_eq!(screen::settle(away, looked), screen::Settle::Press);
        // The cursor is lent 272 ms into a pause (it was 302 ms and more, with the look after
        // the wait), and never before the mouse was still for the whole time asked for.
        for from in 0..40 {
            let (at, still) = first_loan(&[(100 + from, 295)]).expect("a 295 ms pause was missed");
            assert!(still >= 250, "lent after only {still} ms");
            assert!(at - 100 - from <= 295);
        }
        assert_eq!(first_loan(&[(100, 249), (400, 249), (700, 249)]), None);
        // A pause too short, then a longer one: the look taken in the first doesn't count.
        let (at, still) = first_loan(&[(100, 245), (350, 400)]).expect("the second pause");
        assert!(
            at >= 600 && still >= 250,
            "lent at {at}, still for {still} ms"
        );
    }

    #[test]
    fn a_click_waits_while_the_user_is_busy() {
        use screen::{Settle, settle};
        let ms = |n| Some(Duration::from_millis(n));
        // A button or modifier held, something fullscreen: no look, and no press after one.
        assert!(matches!(settle(None, None), Settle::Wait(_)));
        assert_eq!(settle(None, ms(30)), Settle::Moved);
        // Moved during the look, even if still again by the end of a very slow one.
        assert_eq!(settle(ms(10), ms(30)), Settle::Moved);
        assert_eq!(settle(ms(300), ms(500)), Settle::Moved);
        // Looked, but not yet still for long enough.
        assert_eq!(
            settle(ms(240), ms(20)),
            Settle::Wait(Duration::from_millis(10))
        );
    }

    #[test]
    fn a_click_aimed_before_the_window_moved_or_changed_size_is_not_pressed() {
        use screen::{Aim, in_place};
        let aimed = Aim {
            at: (700, 420),
            size: (1280, 673),
        };
        assert!(in_place(aimed, Some(aimed)));
        for at in [(701, 420), (700, 419), (-1220, 420)] {
            assert!(!in_place(aimed, Some(Aim { at, ..aimed })), "moved: {at:?}");
        }
        // (Resized from its bottom right corner: the spot is where it was, what shows there not.)
        for size in [(1281, 673), (1280, 640), (640, 336)] {
            let now = Aim { size, ..aimed };
            assert!(!in_place(aimed, Some(now)), "resized: {size:?}");
        }
        assert!(!in_place(aimed, None), "off the screen, or closed");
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

        /// Panics if the game still has the focus it took from the window focused at `before`
        /// (an Idle click called off must give it back), unless that window refuses to be
        /// activated from this process too: an elevated app's, like Deskflow's `DeskflowDesk`
        /// while the pointer is on another PC. That case is only noted.
        pub fn assert_focus_back(before: State) {
            use windows::Win32::System::Threading::{AttachThreadInput, GetCurrentThreadId};
            use windows::Win32::UI::WindowsAndMessaging::{
                FindWindowW, GetWindowThreadProcessId, SetForegroundWindow,
            };
            use windows::core::w;
            // SAFETY: plain window query.
            let game =
                unsafe { FindWindowW(w!("UnityWndClass"), w!("Shop Titans")) }.unwrap_or_default();
            if before.focus == game || state().focus != game {
                return;
            }
            // Try what the click tried: if it works from here, the click should have done it.
            // SAFETY: valid handles; thread input is detached again right after.
            let refocused = unsafe {
                let me = GetCurrentThreadId();
                let them = GetWindowThreadProcessId(game, None);
                let attached = them != 0 && AttachThreadInput(me, them, true).as_bool();
                let ok = SetForegroundWindow(before.focus).as_bool();
                if attached {
                    let _ = AttachThreadInput(me, them, false);
                }
                ok
            };
            assert!(!refocused, "the game kept the focus it took");
            println!(
                "note: the window focused before ({:?}) refuses activation from this process \
                 (an elevated app's?), so the game keeps focus",
                before.focus
            );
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

        pub fn assert_focus_back(_before: State) {}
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

    /// `Screen::click_checked` gives up without pressing anything: at once once its cancel check
    /// says so, and with `CLICK_STALE_ERR` when its check rejects the fresh frame it is shown
    /// right before the press. Nothing is clicked; leave the mouse alone for a moment.
    #[test]
    #[ignore = "needs Shop Titans running; waits for a pause in your mouse use, presses nothing"]
    fn click_checked_cancels_and_rechecks() {
        use std::sync::atomic::{AtomicBool, Ordering};
        let mut s = attach(PlayMode::Background);
        let (w, h) = s.client_size().unwrap();
        let state = desktop::state();
        let stop = AtomicBool::new(true);
        let mut calls = 0;
        let cancelled = s.click_checked(
            w / 2,
            h / 2,
            || stop.load(Ordering::Relaxed),
            |_| {
                calls += 1;
                true
            },
        );
        assert_eq!(cancelled, Err(screen::CLICK_CANCELLED_ERR.to_string()));
        assert_eq!(calls, 0, "a cancelled click must not even look");
        stop.store(false, Ordering::Relaxed);
        let deadline = Instant::now() + Duration::from_secs(600);
        let (stale, seen) = loop {
            let mut seen = None;
            let r = s.click_checked(
                w / 2,
                h / 2,
                || stop.load(Ordering::Relaxed),
                |f| {
                    seen = Some((f.width, f.height));
                    false
                },
            );
            if r.as_ref().err().map(String::as_str) != Some(screen::USER_BUSY_ERR) {
                break (r, seen);
            }
            assert!(Instant::now() < deadline, "you never paused the mouse");
            std::thread::sleep(Duration::from_secs(1));
        };
        println!("rejected check: {stale:?}, frame {seen:?}");
        assert_eq!(stale, Err(screen::CLICK_STALE_ERR.to_string()));
        assert_eq!(seen, Some((w, h)), "the check gets a whole fresh frame");
        desktop::assert_untouched(state, desktop::state());
        desktop::assert_pointer_home(state);
    }

    /// `Screen::click_checked` on the real click paths (Idle, then Background) can be called off
    /// right up to the press: a Stop that comes after the frame check passed, while the game is
    /// being brought forward and the cursor moved, presses nothing, and focus and pointer are
    /// put back (see `desktop::assert_focus_back` for a window that won't take focus back). The
    /// cancel check turns true 10 ms after the frame check, so it gets past the
    /// immediate re-check that follows it and only a check right before the press catches it
    /// (every path waits at least 30 ms between the two). Idle mode waits until you've left
    /// mouse and keyboard alone; nothing is clicked.
    #[test]
    #[ignore = "needs Shop Titans running; moves the real mouse once you're idle, presses nothing"]
    fn click_checked_cancels_right_before_the_press() {
        use std::cell::Cell;
        for mode in [PlayMode::Idle, PlayMode::Background] {
            let mut s = attach(mode);
            let (w, h) = s.client_size().unwrap();
            let ((x, y), _) = click_target(w, h);
            let deadline = Instant::now() + Duration::from_secs(600);
            let checked = Cell::new(None::<Instant>);
            let (r, state) = loop {
                assert!(Instant::now() < deadline, "{mode:?}: you never paused");
                let state = desktop::state();
                checked.set(None);
                let r = s.click_checked(
                    x,
                    y,
                    || {
                        checked
                            .get()
                            .is_some_and(|t| t.elapsed() >= Duration::from_millis(10))
                    },
                    |_| {
                        checked.set(Some(Instant::now()));
                        true
                    },
                );
                let waiting = [screen::USER_ACTIVE_ERR, screen::USER_BUSY_ERR];
                if !r.as_ref().is_err_and(|e| waiting.contains(&e.as_str())) {
                    break (r, state);
                }
                std::thread::sleep(Duration::from_secs(1));
            };
            println!("{mode:?}: {r:?}");
            assert_eq!(r, Err(screen::CLICK_CANCELLED_ERR.to_string()), "{mode:?}");
            assert!(checked.get().is_some(), "{mode:?}: the check passed first");
            match mode {
                // Idle brings the game forward on the way to the press: that is undone.
                PlayMode::Idle => desktop::assert_focus_back(state),
                PlayMode::Background => desktop::assert_untouched(state, desktop::state()),
            }
            desktop::assert_pointer_home(state);
        }
    }

    /// Windows: everything the user does while a Background click borrows the cursor is held
    /// back and replayed afterwards, in order, each mouse event where their pointer was at the
    /// time, keys included, and nothing of it reaches the game. Mid-click this injects, like a
    /// user would do: an absolute move (as remote desktop, tablets, VMs and Deskflow report),
    /// a click, a relative move, a second click, then F24 down and up. The clicks land on a
    /// small window of the test's own, away from the game; F24 does nothing anywhere.
    ///
    /// Set `COINKEEPER_TEST_CLICK` (and `COINKEEPER_TEST_REGION`) to a harmless game button that
    /// visibly reacts, keep the game unfocused, and leave the mouse alone: the test waits until
    /// you've been idle 30 s, then moves your cursor onto its window and back at the end.
    ///
    /// Result on Windows 11 / Shop Titans (Steam, December 2026), game unfocused on another
    /// monitor, target the shop's Inventory button (`325,840`, region the whole window):
    /// PASSES. Click took 87 ms and the game reacted (86.5% changed, control 0.6%); the first
    /// click reached our window at its absolute position, the second 86 px to the right after
    /// the relative move; F24 was held and replayed (marked); the cursor ended where the
    /// user's pointer was. (The injected absolute move came in at (120, 114) while the cursor
    /// was lent at (2246, 871): read as relative, the old code added that 2100 px gap.) Sent
    /// as one `SendInput` batch, Windows handled the batch's moves before its buttons, so the
    /// test sends each event on its own, a couple of ms apart.
    #[cfg(windows)]
    #[test]
    #[ignore = "needs Shop Titans running and a harmless target; clicks in the game and moves your cursor once you've been idle 30 s"]
    fn background_click_holds_and_replays_input() {
        use std::sync::Mutex;
        use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
        use windows::Win32::Graphics::Gdi::{
            ClientToScreen, GetMonitorInfoW, MONITOR_DEFAULTTONEAREST, MONITOR_DEFAULTTOPRIMARY,
            MONITORINFO, MonitorFromPoint, MonitorFromWindow,
        };
        use windows::Win32::System::LibraryLoader::GetModuleHandleW;
        use windows::Win32::System::SystemInformation::GetTickCount;
        use windows::Win32::System::Threading::GetCurrentThreadId;
        use windows::Win32::UI::HiDpi::{
            DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, SetThreadDpiAwarenessContext,
        };
        use windows::Win32::UI::Input::KeyboardAndMouse::{
            GetLastInputInfo, INPUT, INPUT_0, INPUT_KEYBOARD, INPUT_MOUSE, KEYBD_EVENT_FLAGS,
            KEYBDINPUT, KEYEVENTF_KEYUP, LASTINPUTINFO, MOUSE_EVENT_FLAGS, MOUSEEVENTF_ABSOLUTE,
            MOUSEEVENTF_LEFTDOWN, MOUSEEVENTF_LEFTUP, MOUSEEVENTF_MOVE, MOUSEEVENTF_VIRTUALDESK,
            MOUSEINPUT, SendInput, VK_F24,
        };
        use windows::Win32::UI::WindowsAndMessaging::{
            CallNextHookEx, CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW,
            FindWindowW, GetCursorPos, GetForegroundWindow, GetMessageW, GetSystemMetrics,
            GetWindowRect, HC_ACTION, KBDLLHOOKSTRUCT, MA_NOACTIVATE, MSG, PostThreadMessageW,
            RegisterClassW, SM_CXVIRTUALSCREEN, SM_CYVIRTUALSCREEN, SM_XVIRTUALSCREEN,
            SM_YVIRTUALSCREEN, SetCursorPos, SetWindowsHookExW, TranslateMessage,
            UnhookWindowsHookEx, WH_KEYBOARD_LL, WM_LBUTTONDOWN, WM_LBUTTONUP, WM_MOUSEACTIVATE,
            WM_QUIT, WNDCLASSW, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_POPUP,
            WS_VISIBLE,
        };
        use windows::core::w;

        /// `dwExtraInfo` the click's own hooks mark replayed input with (game.rs `OURS`).
        const REPLAYED: usize = 0x636b_6870;
        const SIZE: i32 = 240;
        /// Button messages our window got: (message, client x, client y).
        static CLICKS: Mutex<Vec<(u32, i32, i32)>> = Mutex::new(Vec::new());
        /// F24 as a low-level keyboard hook installed before the click saw it: (flags,
        /// dwExtraInfo, cursor at the time).
        static KEYS: Mutex<Vec<(u32, usize, POINT)>> = Mutex::new(Vec::new());

        unsafe extern "system" fn window(h: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
            match msg {
                WM_LBUTTONDOWN | WM_LBUTTONUP => {
                    let (x, y) = (lp.0 as i16 as i32, (lp.0 >> 16) as i16 as i32);
                    CLICKS.lock().unwrap().push((msg, x, y));
                    LRESULT(0)
                }
                WM_MOUSEACTIVATE => LRESULT(MA_NOACTIVATE as isize),
                // SAFETY: default handling of our own window's message.
                _ => unsafe { DefWindowProcW(h, msg, wp, lp) },
            }
        }
        unsafe extern "system" fn keys(code: i32, wp: WPARAM, lp: LPARAM) -> LRESULT {
            if code == HC_ACTION as i32 {
                // SAFETY: a WH_KEYBOARD_LL hook's lParam is a KBDLLHOOKSTRUCT.
                let k = unsafe { &*(lp.0 as *const KBDLLHOOKSTRUCT) };
                if k.vkCode == u32::from(VK_F24.0) {
                    let mut p = POINT::default();
                    // SAFETY: valid out-pointer.
                    let _ = unsafe { GetCursorPos(&mut p) };
                    KEYS.lock().unwrap().push((k.flags.0, k.dwExtraInfo, p));
                }
            }
            // SAFETY: passes the event on.
            unsafe { CallNextHookEx(None, code, wp, lp) }
        }
        let pmv2 = || {
            // SAFETY: changes only this thread's DPI context.
            unsafe { SetThreadDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2) };
        };
        let cursor = || {
            let mut p = POINT::default();
            // SAFETY: valid out-pointer.
            unsafe { GetCursorPos(&mut p) }.unwrap();
            p
        };
        pmv2();
        // SAFETY: plain window lookup.
        let game = unsafe { FindWindowW(w!("UnityWndClass"), w!("Shop Titans")) }.unwrap();
        let mut s = attach(PlayMode::Background);
        let (w, h) = s.client_size().unwrap();
        let ((x, y), region) = click_target(w, h);
        let mut target = POINT {
            x: x as i32,
            y: y as i32,
        };
        let mut game_rect = RECT::default();
        // SAFETY: valid window and out-pointers.
        unsafe {
            ClientToScreen(game, &mut target).unwrap();
            GetWindowRect(game, &mut game_rect).unwrap();
        }
        // Our window: a monitor corner well clear of the game.
        let spot = [
            // SAFETY: plain monitor lookups.
            unsafe { MonitorFromWindow(game, MONITOR_DEFAULTTONEAREST) },
            unsafe { MonitorFromPoint(POINT::default(), MONITOR_DEFAULTTOPRIMARY) },
        ]
        .into_iter()
        .flat_map(|m| {
            let mut mi = MONITORINFO {
                cbSize: size_of::<MONITORINFO>() as u32,
                ..Default::default()
            };
            // SAFETY: valid monitor and correctly sized out-struct.
            let _ = unsafe { GetMonitorInfoW(m, &mut mi) };
            let r = mi.rcWork;
            [
                (r.left + 40, r.top + 40),
                (r.right - 40 - SIZE, r.top + 40),
                (r.left + 40, r.bottom - 40 - SIZE),
                (r.right - 40 - SIZE, r.bottom - 40 - SIZE),
            ]
        })
        .map(|(l, t)| RECT {
            left: l,
            top: t,
            right: l + SIZE,
            bottom: t + SIZE,
        })
        .find(|r| {
            let g = game_rect;
            r.right < g.left - 50
                || r.left > g.right + 50
                || r.bottom < g.top - 50
                || r.top > g.bottom + 50
        })
        .expect("no room for the test window away from the game");
        // Only while you're away, with the game in the background.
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
        let deadline = Instant::now() + Duration::from_secs(1800);
        // SAFETY: trivial call.
        while idle_ms() < 30_000 || unsafe { GetForegroundWindow() } == game {
            assert!(
                Instant::now() < deadline,
                "never idle with the game unfocused"
            );
            std::thread::sleep(Duration::from_millis(500));
        }
        let (control, _, _) = change_over(&mut s, region, Duration::from_millis(1500), |_| {});

        // The test window, and a keyboard hook installed before the click's own.
        let (tx, rx) = std::sync::mpsc::channel();
        let ui = std::thread::spawn(move || {
            pmv2();
            // SAFETY: our own window class, window and hook, all removed before the thread
            // ends; the loop services them.
            unsafe {
                let inst = GetModuleHandleW(None).unwrap().into();
                let class = w!("coinKeeperTestTarget");
                RegisterClassW(&WNDCLASSW {
                    lpfnWndProc: Some(window),
                    hInstance: inst,
                    lpszClassName: class,
                    ..Default::default()
                });
                let hwnd = CreateWindowExW(
                    WS_EX_TOPMOST | WS_EX_NOACTIVATE | WS_EX_TOOLWINDOW,
                    class,
                    w!("coinKeeper test"),
                    WS_POPUP | WS_VISIBLE,
                    spot.left,
                    spot.top,
                    SIZE,
                    SIZE,
                    None,
                    None,
                    Some(inst),
                    None,
                )
                .unwrap();
                let hook = SetWindowsHookExW(WH_KEYBOARD_LL, Some(keys), Some(inst), 0).unwrap();
                tx.send(GetCurrentThreadId()).unwrap();
                let mut msg = MSG::default();
                while GetMessageW(&mut msg, None, 0, 0).0 > 0 {
                    let _ = TranslateMessage(&msg);
                    DispatchMessageW(&msg);
                }
                let _ = UnhookWindowsHookEx(hook);
                let _ = DestroyWindow(hwnd);
            }
        });
        let ui_thread = rx.recv().unwrap();

        let user = cursor();
        struct PutBack(POINT);
        impl Drop for PutBack {
            fn drop(&mut self) {
                // SAFETY: plain call.
                let _ = unsafe { SetCursorPos(self.0.x, self.0.y) };
            }
        }
        let _put_back = PutBack(user);
        let home = POINT {
            x: spot.left + 60,
            y: spot.top + 60,
        };
        let a = POINT {
            x: home.x + 20,
            y: home.y + 15,
        };
        // SAFETY: plain call.
        unsafe { SetCursorPos(home.x, home.y) }.unwrap();
        std::thread::sleep(Duration::from_millis(400));

        // Mid-click, as soon as the cursor is on loan: the user's input.
        let injector = std::thread::spawn(move || {
            pmv2();
            let until = Instant::now() + Duration::from_secs(10);
            while cursor() != target {
                if Instant::now() > until {
                    return false;
                }
                std::thread::sleep(Duration::from_micros(300));
            }
            std::thread::sleep(Duration::from_millis(8));
            // SAFETY: plain metric queries.
            let (vx, vy, vw, vh) = unsafe {
                (
                    GetSystemMetrics(SM_XVIRTUALSCREEN),
                    GetSystemMetrics(SM_YVIRTUALSCREEN),
                    GetSystemMetrics(SM_CXVIRTUALSCREEN),
                    GetSystemMetrics(SM_CYVIRTUALSCREEN),
                )
            };
            let norm = |v: i32, o: i32, n: i32| {
                ((i64::from(v - o) * 65536 + i64::from(n) / 2) / i64::from(n)) as i32
            };
            let mouse = |flags: MOUSE_EVENT_FLAGS, dx: i32, dy: i32| INPUT {
                r#type: INPUT_MOUSE,
                Anonymous: INPUT_0 {
                    mi: MOUSEINPUT {
                        dx,
                        dy,
                        dwFlags: flags,
                        ..Default::default()
                    },
                },
            };
            let key = |flags: KEYBD_EVENT_FLAGS| INPUT {
                r#type: INPUT_KEYBOARD,
                Anonymous: INPUT_0 {
                    ki: KEYBDINPUT {
                        wVk: VK_F24,
                        dwFlags: flags,
                        ..Default::default()
                    },
                },
            };
            let abs = MOUSEEVENTF_MOVE | MOUSEEVENTF_ABSOLUTE | MOUSEEVENTF_VIRTUALDESK;
            let inputs = [
                mouse(abs, norm(a.x, vx, vw), norm(a.y, vy, vh)),
                mouse(MOUSEEVENTF_LEFTDOWN, 0, 0),
                mouse(MOUSEEVENTF_LEFTUP, 0, 0),
                mouse(MOUSEEVENTF_MOVE, 40, 0),
                mouse(MOUSEEVENTF_LEFTDOWN, 0, 0),
                mouse(MOUSEEVENTF_LEFTUP, 0, 0),
                key(KEYBD_EVENT_FLAGS(0)),
                key(KEYEVENTF_KEYUP),
            ];
            // One at a time, a couple of ms apart like a person's input (in one batch Windows
            // handles all its moves before its buttons).
            inputs.iter().all(|input| {
                // SAFETY: a fully initialised INPUT with its correct size.
                let sent = unsafe { SendInput(&[*input], size_of::<INPUT>() as i32) };
                std::thread::sleep(Duration::from_millis(2));
                sent == 1
            })
        });

        let before = s.capture().unwrap();
        let mut checked = None;
        let t = Instant::now();
        let clicked = s.click_checked(
            x,
            y,
            || false,
            |f| {
                checked = Some((f.width, f.height));
                true
            },
        );
        let took = t.elapsed();
        let injected = injector.join().unwrap();
        let end = cursor();
        std::thread::sleep(Duration::from_millis(1500));
        let after = s.capture().unwrap();
        let reacted = changed_fraction(&before, &after, region);
        // SAFETY: posting WM_QUIT to the test's own UI thread.
        unsafe { PostThreadMessageW(ui_thread, WM_QUIT, WPARAM(0), LPARAM(0)) }.unwrap();
        ui.join().unwrap();
        save_png(&after, "holds_and_replays_after.png");

        let clicks = CLICKS.lock().unwrap().clone();
        let keys = KEYS.lock().unwrap().clone();
        let (ax, ay) = (a.x - spot.left, a.y - spot.top);
        println!(
            "click {clicked:?} in {took:?} (check saw {checked:?}); injected mid-click: \
             {injected}; game region changed {:.1}% (control {:.1}%)",
            reacted * 100.0,
            control * 100.0
        );
        println!("our window got {clicks:?} (expected two clicks, the first near ({ax}, {ay}))");
        println!("F24 seen by an earlier hook: {keys:?}; cursor ended at {end:?}");
        assert_eq!(clicked, Ok(()));
        assert_eq!(checked, Some((w, h)), "the check saw a fresh frame");
        assert!(injected, "the cursor was never lent, or injecting failed");
        assert!(
            reacted > control + 0.03,
            "the game didn't react to the click"
        );
        // Both clicks, in order, each where the pointer was when it was made.
        let [(d1, x1, y1), (u1, x2, y2), (d2, x3, y3), (u2, x4, y4)] = clicks[..] else {
            panic!("expected exactly two clicks on our window, got {clicks:?}");
        };
        assert_eq!(
            (d1, u1, d2, u2),
            (WM_LBUTTONDOWN, WM_LBUTTONUP, WM_LBUTTONDOWN, WM_LBUTTONUP)
        );
        assert!(
            (x1 - ax).abs() <= 2 && (y1 - ay).abs() <= 2 && (x1, y1) == (x2, y2),
            "first click at its absolute position"
        );
        assert!(
            x3 > x1 + 10 && (y3 - y1).abs() <= 2 && (x3, y3) == (x4, y4),
            "second click after the relative move"
        );
        assert_eq!(
            (end.x, end.y),
            (spot.left + x3, spot.top + y3),
            "the cursor ends where the user's pointer is"
        );
        // F24 was held by the click's hook and replayed (marked), never passed on raw.
        assert_eq!(keys.len(), 2, "F24 down and up");
        assert!(
            keys.iter()
                .all(|&(_, extra, at)| extra == REPLAYED && at != target),
            "keys were held during the click and replayed after it"
        );
    }

    /// Windows: if the game stalls mid-click, the cursor stays on the target until the game has
    /// handled the release (within a short grace), so a late release is never read where the
    /// user's pointer is. The stall is made by suspending the game's window thread for 250 ms
    /// the moment the cursor is lent (nothing else in the game is touched). Same setup as
    /// `background_click_holds_and_replays_input`.
    ///
    /// Result on Windows 11 / Shop Titans (December 2026), Inventory button: PASSES, the click
    /// reports it was skipped and the cursor went back 12-14 ms after the game resumed. With the
    /// v0.2.0 code it FAILS: the cursor went back at 164 ms, the game resumed at 291 ms.
    #[cfg(windows)]
    #[test]
    #[ignore = "needs Shop Titans running and a harmless target; pauses the game for 250 ms, clicks it and moves your cursor once you've been idle 30 s"]
    fn background_click_waits_out_a_stall() {
        use windows::Win32::Foundation::{CloseHandle, POINT};
        use windows::Win32::Graphics::Gdi::ClientToScreen;
        use windows::Win32::System::SystemInformation::GetTickCount;
        use windows::Win32::System::Threading::{
            OpenThread, ResumeThread, SuspendThread, THREAD_SUSPEND_RESUME,
        };
        use windows::Win32::UI::HiDpi::{
            DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, SetThreadDpiAwarenessContext,
        };
        use windows::Win32::UI::Input::KeyboardAndMouse::{GetLastInputInfo, LASTINPUTINFO};
        use windows::Win32::UI::WindowsAndMessaging::{
            FindWindowW, GetCursorPos, GetForegroundWindow, GetWindowThreadProcessId,
        };
        use windows::core::w;

        const STALL: Duration = Duration::from_millis(250);
        let pmv2 = || {
            // SAFETY: changes only this thread's DPI context.
            unsafe { SetThreadDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2) };
        };
        let cursor = || {
            let mut p = POINT::default();
            // SAFETY: valid out-pointer.
            unsafe { GetCursorPos(&mut p) }.unwrap();
            p
        };
        pmv2();
        // SAFETY: plain window lookup.
        let game = unsafe { FindWindowW(w!("UnityWndClass"), w!("Shop Titans")) }.unwrap();
        // SAFETY: valid window.
        let game_thread = unsafe { GetWindowThreadProcessId(game, None) };
        let mut s = attach(PlayMode::Background);
        let (w, h) = s.client_size().unwrap();
        let ((x, y), _) = click_target(w, h);
        let mut target = POINT {
            x: x as i32,
            y: y as i32,
        };
        // SAFETY: valid window and point.
        unsafe { ClientToScreen(game, &mut target) }.unwrap();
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
        let deadline = Instant::now() + Duration::from_secs(1800);
        // SAFETY: trivial call.
        while idle_ms() < 30_000 || unsafe { GetForegroundWindow() } == game {
            assert!(
                Instant::now() < deadline,
                "never idle with the game unfocused"
            );
            std::thread::sleep(Duration::from_millis(500));
        }
        let state = desktop::state();
        let t0 = Instant::now();
        // As soon as the cursor is lent: freeze the game, note when it runs again, and when
        // the cursor leaves the target.
        let watcher = std::thread::spawn(move || {
            pmv2();
            let until = Instant::now() + Duration::from_secs(10);
            while cursor() != target {
                if Instant::now() > until {
                    return None;
                }
                std::thread::sleep(Duration::from_micros(200));
            }
            let lent = t0.elapsed();
            let mut back = None;
            // Until `done`, or once the cursor is back if `early`.
            let mut watch = |done: Instant, early: bool| {
                while Instant::now() < done && !(early && back.is_some()) {
                    if back.is_none() && cursor() != target {
                        back = Some(t0.elapsed());
                    }
                    std::thread::sleep(Duration::from_micros(200));
                }
            };
            // SAFETY: suspends the game's window thread for STALL, then resumes it.
            let resumed = unsafe {
                let thread = OpenThread(THREAD_SUSPEND_RESUME, false, game_thread).ok()?;
                SuspendThread(thread);
                watch(Instant::now() + STALL, false);
                ResumeThread(thread);
                let _ = CloseHandle(thread);
                t0.elapsed()
            };
            watch(Instant::now() + Duration::from_secs(2), true);
            Some((lent, resumed, back?))
        });
        let clicked = s.click(x, y);
        let took = t0.elapsed();
        let (lent, resumed, back) = watcher.join().unwrap().expect("the cursor was never lent");
        println!(
            "click {clicked:?} after {took:?}: cursor lent at {lent:?}, game resumed at \
             {resumed:?}, cursor back at {back:?} ({:?} after the game resumed)",
            back.saturating_sub(resumed)
        );
        desktop::assert_pointer_home(state);
        assert!(
            back >= resumed,
            "the cursor went back to the user while the game was still frozen"
        );
    }
}

mod live_view {
    //! The dashboard's live view: the picture and the boxes the bot publishes for one frame
    //! (`bot::preview_of`).
    use coinkeeper::bot::preview_of;
    use coinkeeper::bot::vision::{Canvas, Image, Reading, Rect};

    const DARK: [u8; 3] = [20, 20, 30];
    const RED: [u8; 3] = [230, 30, 30];

    /// A work-space (960x540) frame, dark, with a red `square`.
    fn frame(square: Rect) -> Canvas {
        let (w, h) = (960, 540);
        let mut px = vec![DARK; (w * h) as usize];
        for y in square.y..square.y + square.h {
            for x in square.x..square.x + square.w {
                px[(y * w + x) as usize] = RED;
            }
        }
        Canvas::work_piece(Image { w, h, px })
    }

    fn pixel(p: &coinkeeper::types::Preview, x: u32, y: u32) -> [u8; 3] {
        let i = ((y * p.width + x) * 4) as usize;
        [p.rgba[i], p.rgba[i + 1], p.rgba[i + 2]]
    }

    #[test]
    fn boxes_sit_on_what_they_box_in_the_same_picture() {
        let square = Rect::new(301, 199, 61, 41);
        let reading = Reading {
            seen: vec![("Thing".into(), square)],
            ..Reading::default()
        };
        let p = preview_of(7, &frame(square), &reading);
        assert_eq!((p.frame_id, p.width, p.height), (7, 480, 270));
        assert_eq!(p.rgba.len(), (480 * 270 * 4) as usize);
        let [x, y, w, h] = p.boxes[0].1;
        assert_eq!(p.boxes[0].0, "Thing");
        // Half size, edges rounded: the box hugs the square to within a pixel.
        assert!(
            x.abs_diff(150) <= 1 && y.abs_diff(99) <= 1,
            "box at {x},{y}"
        );
        assert!(w.abs_diff(31) <= 1 && h.abs_diff(20) <= 1, "box {w}x{h}");
        // Red inside the box, dark just outside it: the picture under the box is the thing.
        assert_eq!(pixel(&p, x + w / 2, y + h / 2), RED);
        assert_eq!(pixel(&p, x.saturating_sub(3), y + h / 2), DARK);
        assert_eq!(pixel(&p, x + w + 2, y + h / 2), DARK);
    }

    #[test]
    fn a_captured_frame_shows_with_the_boxes_of_its_look() {
        // The game at 1920x1080; the look that found the square read it at 960x540.
        let (fw, fh) = (1920u32, 1080u32);
        let mut rgba = vec![0u8; (fw * fh * 4) as usize];
        for y in 0..fh {
            for x in 0..fw {
                let red = (602..726).contains(&x) && (398..480).contains(&y);
                let c = if red { RED } else { DARK };
                let i = ((y * fw + x) * 4) as usize;
                rgba[i..i + 4].copy_from_slice(&[c[0], c[1], c[2], 255]);
            }
        }
        let frame = coinkeeper::game::screen::Frame {
            width: fw,
            height: fh,
            rgba,
        };
        let seen = vec![("Thing".to_string(), Rect::new(301, 199, 62, 41))];
        let p = coinkeeper::bot::frame_preview(3, &frame, &seen, (960, 540));
        assert_eq!((p.frame_id, p.width, p.height), (3, 480, 270));
        let [x, y, w, h] = p.boxes[0].1;
        assert!(
            x.abs_diff(150) <= 1 && y.abs_diff(99) <= 1,
            "box at {x},{y}"
        );
        assert_eq!(pixel(&p, x + w / 2, y + h / 2), RED);
        assert_eq!(pixel(&p, x.saturating_sub(3), y + h / 2), DARK);
        assert_eq!(pixel(&p, x + w + 2, y + h / 2), DARK);
    }

    #[test]
    fn boxes_stay_inside_the_picture() {
        let reading = Reading {
            seen: vec![
                ("Corner".into(), Rect::new(930, 520, 30, 20)),
                ("Past the edge".into(), Rect::new(950, 535, 40, 30)),
            ],
            ..Reading::default()
        };
        let p = preview_of(1, &frame(Rect::new(0, 0, 1, 1)), &reading);
        for (label, [x, y, w, h]) in &p.boxes {
            assert!(*w >= 1 && *h >= 1, "{label}: empty box");
            assert!(
                x + w <= p.width && y + h <= p.height,
                "{label}: leaves the picture"
            );
        }
    }
}

mod trade {
    //! Trading on the market for profit (`bot::trade`): the limits of each mode and risk level,
    //! what is worth buying, the record of buys and the prices seen.
    use coinkeeper::bot::trade::{
        BUYS_KEPT, HISTORY_SECS, ItemKey, Ledger, Limits, Offer, PriceBook, Quote, SAME_QUOTE_SECS,
        TAX_PCT, Trader, after_tax, may_pay,
    };
    use coinkeeper::types::{Risk, Settings, TradeMode, TradeRules};

    const T0: u64 = 1_800_000_000;
    const GOLD: u64 = 10_000_000;

    fn auto(risk: Risk) -> Settings {
        Settings {
            trade_mode: TradeMode::Auto,
            trade_risk: risk,
            ..Settings::default()
        }
    }

    fn offer(value: u64, gold: Option<u64>, gems: Option<u64>) -> Offer {
        Offer {
            value,
            stock: 0,
            gold,
            gems,
        }
    }

    #[test]
    fn trading_is_off_by_default_and_never_spends_gems_unasked() {
        let s = Settings::default();
        assert_eq!(s.trade_mode, TradeMode::Off);
        assert!(!s.trade_gems && s.trade_gem_cap == 0);
        assert_eq!(Limits::of(&s), None);
        let t = Trader::default();
        let deal = offer(100_000, Some(10_000), Some(1));
        assert!(t.judge(&s, &deal, GOLD, 1_000, 0, T0).is_err());
        assert!(!may_pay(&s, false) && !may_pay(&s, true));
        let on = auto(Risk::High);
        assert!(may_pay(&on, false) && !may_pay(&on, true));
        let gems = Settings {
            trade_gems: true,
            trade_gem_cap: 5,
            ..on.clone()
        };
        assert!(may_pay(&gems, true));
        let no_market = Settings {
            use_market: false,
            ..gems
        };
        assert!(!may_pay(&no_market, false));
    }

    #[test]
    fn higher_risk_takes_thinner_margins_and_more_gold() {
        let (low, mid, high) = (
            Limits::risk(Risk::Low),
            Limits::risk(Risk::Medium),
            Limits::risk(Risk::High),
        );
        assert!(
            low.min_profit_pct > mid.min_profit_pct && mid.min_profit_pct > high.min_profit_pct
        );
        assert!(low.min_gain > mid.min_gain && mid.min_gain > high.min_gain);
        assert!(low.per_item_pct < mid.per_item_pct && mid.per_item_pct < high.per_item_pct);
        assert!(low.daily_pct < mid.daily_pct && mid.daily_pct < high.daily_pct);
        assert!(low.max_stock < mid.max_stock && mid.max_stock < high.max_stock);
        assert!(low.gold_per_gem > mid.gold_per_gem && mid.gold_per_gem > high.gold_per_gem);
        assert_eq!(Limits::of(&auto(Risk::Low)), Some(low));
        // The user's own rules, as set.
        let m = Limits::of(&Settings {
            trade_mode: TradeMode::Manual,
            trade_rules: TradeRules {
                min_profit_pct: 40,
                min_gain: 900,
                per_item_pct: 3,
                daily_pct: 12,
                max_stock: 4,
                gold_per_gem: 30_000,
                max_price: 55_000,
            },
            ..Settings::default()
        })
        .unwrap();
        assert_eq!(
            (
                m.min_profit_pct,
                m.min_gain,
                m.per_item_pct,
                m.daily_pct,
                m.max_stock
            ),
            (40, 900, 3, 12, 4)
        );
        assert_eq!((m.gold_per_gem, m.max_price), (30_000, 55_000));
    }

    #[test]
    fn buys_only_well_under_the_base_value() {
        let t = Trader::default();
        let s = auto(Risk::Medium);
        // Worth 10,000 to a customer, offered for 6,000: 66% and 4,000 gold more.
        let buy = t
            .judge(&s, &offer(10_000, Some(6_000), Some(2)), GOLD, 1_000, 0, T0)
            .unwrap();
        assert_eq!(
            (buy.key, buy.price, buy.gems, buy.gain),
            (ItemKey { value: 10_000 }, 6_000, false, 4_000)
        );
        // Too little under it, in % or in gold, or at or over it: not bought.
        for (value, price, why) in [
            (10_000, 8_000, "25%"),
            (1_000, 600, "400 gold"),
            (10_000, 10_000, "no less than its base value"),
            (10_000, 12_000, "no less than its base value"),
        ] {
            let e = t
                .judge(&s, &offer(value, Some(price), None), GOLD, 0, 0, T0)
                .unwrap_err();
            assert!(e.contains(why), "{value} for {price}: {e}");
        }
        // No gold offer, the base value unread, or the shop holding enough of it already.
        assert!(
            t.judge(&s, &offer(10_000, None, None), GOLD, 0, 0, T0)
                .unwrap_err()
                .contains("gold")
        );
        assert!(
            t.judge(&s, &offer(0, Some(1), None), GOLD, 0, 0, T0)
                .is_err()
        );
        let stocked = Offer {
            stock: 5,
            ..offer(10_000, Some(6_000), None)
        };
        assert!(
            t.judge(&s, &stocked, GOLD, 0, 0, T0)
                .unwrap_err()
                .contains("has 5")
        );
        // The user's most for one item.
        let capped = Settings {
            trade_mode: TradeMode::Manual,
            trade_rules: TradeRules {
                max_price: 5_000,
                ..TradeRules::default()
            },
            ..Settings::default()
        };
        assert!(
            t.judge(&capped, &offer(10_000, Some(6_000), None), GOLD, 0, 0, T0)
                .unwrap_err()
                .contains("limit")
        );
    }

    #[test]
    fn spends_within_the_gold_allowed_an_item_and_a_day() {
        let s = auto(Risk::Medium);
        let (per, daily) = (
            Limits::risk(Risk::Medium).per_item_pct,
            Limits::risk(Risk::Medium).daily_pct,
        );
        let deal = offer(100_000, Some(50_000), None);
        let mut t = Trader::default();
        // One item: as many as fit in its share of the gold.
        let fit = GOLD * per / 100 / 50_000;
        assert!(t.judge(&s, &deal, GOLD, 0, (fit - 1) * 50_000, T0).is_ok());
        assert!(
            t.judge(&s, &deal, GOLD, 0, fit * 50_000, T0)
                .unwrap_err()
                .contains("one item")
        );
        // What was spent on it counts, not the latest price: with 2% of 10,000 (200), one
        // bought for 190 leaves no room for another at 90.
        let manual = Settings {
            trade_mode: coinkeeper::types::TradeMode::Manual,
            trade_rules: coinkeeper::types::TradeRules {
                min_profit_pct: 10,
                min_gain: 1,
                per_item_pct: 2,
                daily_pct: 100,
                ..Default::default()
            },
            ..Settings::default()
        };
        let cheap = offer(1_000, Some(90), None);
        assert!(t.judge(&manual, &cheap, 10_000, 0, 0, T0).is_ok());
        assert!(t.judge(&manual, &cheap, 10_000, 0, 190, T0).is_err());
        // More than the gold on hand: never.
        assert!(t.judge(&s, &deal, 40_000, 0, 0, T0).is_err());
        // A day: once the day's share is spent, nothing until the next day.
        t.ledger.roll(T0, GOLD);
        for _ in 0..GOLD * daily / 100 / 50_000 {
            t.ledger
                .bought(ItemKey { value: 100_000 }, 50_000, false, T0);
        }
        assert!(
            t.judge(&s, &deal, GOLD, 0, 0, T0)
                .unwrap_err()
                .contains("today")
        );
        assert!(t.judge(&s, &deal, GOLD, 0, 0, T0 + 86_400).is_ok());
    }

    #[test]
    fn gems_buy_only_what_their_settings_allow() {
        let t = Trader::default();
        let gems = |on: bool, cap: u32| Settings {
            trade_gems: on,
            trade_gem_cap: cap,
            ..auto(Risk::High)
        };
        let per_gem = Limits::risk(Risk::High).gold_per_gem;
        // No gold offer worth it; 2 gems for an item worth 2x the least a gem must bring.
        let deal = offer(per_gem * 2, Some(per_gem * 10), Some(2));
        assert!(t.judge(&gems(false, 100), &deal, GOLD, 100, 0, T0).is_err());
        assert!(t.judge(&gems(true, 0), &deal, GOLD, 100, 0, T0).is_err());
        let buy = t.judge(&gems(true, 100), &deal, GOLD, 100, 0, T0).unwrap();
        assert_eq!((buy.gems, buy.price), (true, 2));
        // Not over the day's cap, nor the gems on hand, nor for too little a gem.
        assert!(t.judge(&gems(true, 1), &deal, GOLD, 100, 0, T0).is_err());
        assert!(t.judge(&gems(true, 100), &deal, GOLD, 1, 0, T0).is_err());
        let thin = offer(per_gem, None, Some(2));
        assert!(t.judge(&gems(true, 100), &thin, GOLD, 100, 0, T0).is_err());
        let mut spent = Trader::default();
        spent.ledger.roll(T0, GOLD);
        spent.ledger.bought(ItemKey { value: 1 }, 99, true, T0);
        assert!(
            spent
                .judge(&gems(true, 100), &deal, GOLD, 100, 0, T0)
                .is_err()
        );
        assert!(
            spent
                .judge(&gems(true, 100), &deal, GOLD, 100, 0, T0 + 86_400)
                .is_ok()
        );
        // Gold first, when gold will do.
        let both = offer(per_gem * 2, Some(per_gem / 2), Some(2));
        assert!(
            !t.judge(&gems(true, 100), &both, GOLD, 100, 0, T0)
                .unwrap()
                .gems
        );
    }

    #[test]
    fn the_ledger_counts_every_buy_and_rolls_over_daily() {
        let mut l = Ledger::default();
        l.roll(T0, GOLD);
        l.bought(ItemKey { value: 900 }, 300, false, T0);
        l.bought(ItemKey { value: 5_000 }, 2, true, T0);
        assert_eq!(
            (l.items, l.spent, l.gems_spent, l.value),
            (2, 300, 2, 5_900)
        );
        assert_eq!((l.day_spent, l.day_gems, l.day_gold), (300, 2, GOLD));
        l.roll(T0 + 60, 1);
        assert_eq!((l.day_spent, l.day_gold), (300, GOLD));
        l.roll(T0 + 86_400, 7);
        assert_eq!((l.day_spent, l.day_gems, l.day_gold), (0, 0, 7));
        assert_eq!(l.items, 2);
        // A buy sent is charged at once, and counted only once it shows; one decided on the
        // day before (sent past midnight) goes on today, never back on the day that's over.
        l.charge(5, false, T0 + 86_400, 0);
        l.charge(3, true, T0, 0);
        assert_eq!(
            (l.day, l.day_spent, l.day_gems, l.items),
            ((T0 + 86_400) / 86_400, 5, 3, 2)
        );
        l.record(ItemKey { value: 40 }, 5, false, T0 + 86_400);
        assert_eq!((l.day_spent, l.items, l.spent), (5, 3, 305));
        // A day whose first charge was in gems (its gold unknown) takes the next gold seen.
        let mut g = Ledger::default();
        g.charge(2, true, T0, 0);
        g.roll(T0 + 5, GOLD);
        assert_eq!((g.day_gold, g.day_gems), (GOLD, 2));
        for _ in 0..BUYS_KEPT + 10 {
            l.bought(ItemKey { value: 1 }, 1, false, T0);
        }
        assert_eq!(l.buys.len(), BUYS_KEPT);
        assert_eq!(l.items as usize, BUYS_KEPT + 13);
    }

    #[test]
    fn keeps_a_price_history_per_item() {
        let mut b = PriceBook::default();
        let key = ItemKey { value: 820 };
        let q = |at, gold| Quote {
            at,
            gold: Some(gold),
            gems: Some(2),
        };
        b.see(key, q(T0, 955));
        // The same price again soon isn't kept twice; a new one, or later, is.
        b.see(key, q(T0 + SAME_QUOTE_SECS - 1, 955));
        assert_eq!(b.quotes(key).len(), 1);
        b.see(key, q(T0 + 60, 900));
        b.see(key, q(T0 + SAME_QUOTE_SECS + 60, 900));
        assert_eq!(b.quotes(key).len(), 3);
        assert_eq!(b.usual_gold(key, T0 + 3_600), Some((900, 3)));
        assert_eq!(b.usual_gold(ItemKey { value: 1 }, T0), None);
        // A week on, the old ones are gone.
        b.see(key, q(T0 + HISTORY_SECS + 60, 1_000));
        assert_eq!(b.quotes(key).len(), 2);
        assert_eq!(b.len(), 1);
        assert_eq!(after_tax(1_000), 1_000 * (100 - TAX_PCT) / 100);
    }

    #[test]
    fn the_record_survives_a_restart() {
        let dir = std::env::temp_dir().join(format!("ck-trades-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        assert_eq!(Trader::load(&dir), Trader::default());
        let mut t = Trader::default();
        t.ledger.roll(T0, GOLD);
        t.ledger.bought(ItemKey { value: 90 }, 25, false, T0);
        t.book.see(
            ItemKey { value: 90 },
            Quote {
                at: T0,
                gold: Some(25),
                gems: Some(2),
            },
        );
        t.save(&dir);
        assert_eq!(Trader::load(&dir), t);
        // A broken file starts afresh rather than failing.
        std::fs::write(dir.join("trades.json"), "{not json").unwrap();
        assert_eq!(Trader::load(&dir), Trader::default());
        let _ = std::fs::remove_dir_all(&dir);
    }
}

/// The template search, on every system (each has its own way to add up a template: the
/// screenshot tests of `bot` run on Linux alone).
mod search {
    use coinkeeper::bot::vision::{Canvas, Image, Rect, Template};

    /// A picture with flat parts, slopes, hard edges and noise.
    fn scene(w: u32, h: u32) -> Image {
        let mut seed = 12345u32;
        let px = (0..w * h).map(|i| {
            let (x, y) = (i % w, i / w);
            seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            let noise = (seed >> 27) as u8;
            match (x / 40 + y / 30) % 4 {
                0 => [30, 60, 90],
                1 => [(x % 256) as u8, (y % 256) as u8, noise * 4],
                2 if (x / 5 + y / 3) % 2 == 0 => [250, 240, 200],
                2 => [20 + noise, 10, 40],
                _ => [100 + noise, 100 + noise * 2, 100],
            }
        });
        let px = px.collect();
        Image { w, h, px }
    }

    /// Every way this CPU can add up a template (AVX2, SSE2, no vectors) scores every position
    /// the same to the last bit: the bot decides the same on every machine.
    #[test]
    fn every_way_to_search_scores_the_same() {
        let img = scene(80, 40);
        let ways = Canvas::each_way(&img, 1.0);
        #[cfg(target_arch = "x86_64")]
        assert!(ways.len() >= 2, "only {}", ways[0].0);
        assert_eq!(ways.last().unwrap().0, "Plain");
        let bits = |c: &Canvas, t: &Template, area: Rect, floor: f32| {
            let (at, scores) = c.scores_in(t, area, floor).expect("room for it");
            let scores = scores.iter().map(|s| s.to_bits());
            (at, scores.collect::<Vec<_>>())
        };
        for (x, y, w, h) in [(41, 15, 15, 9), (60, 28, 8, 8)] {
            let mut look = img.crop(Rect::new(x, y, w, h));
            for (j, p) in look.px.iter_mut().enumerate() {
                p[j % 3] = p[j % 3].wrapping_add((j % 7 * 9) as u8);
            }
            let mut mask = look.clone();
            for (j, p) in mask.px.iter_mut().enumerate() {
                let (mx, my) = (j as u32 % w, j as u32 / w);
                *p = [if mx > my / 3 { 255 } else { 0 }; 3];
            }
            for (mask, gray) in [(None, false), (Some(&mask), false), (Some(&mask), true)] {
                let t = Template::new("piece", &look, mask, gray);
                // The whole picture, and widths around those of the blocks positions are taken in
                // (4 to 32), a few rows each, up against the picture's end.
                let widths = [3, 8, 17, 33, 45];
                let end = |n| Rect::new(80 - w + 1 - n, 40 - h + 1 - 5, n, 5);
                for area in widths.map(end).into_iter().chain([Rect::ALL]) {
                    // (Every score, and those a search from there on needs: a rough pass first,
                    // which many places here get through.)
                    for floor in [-1.0, 0.2] {
                        let first = bits(&ways[0].1, &t, area, floor);
                        for (way, c) in &ways[1..] {
                            assert!(
                                bits(c, &t, area, floor) == first,
                                "{way} differs from {}: {w}x{h}, gray {gray}, masked {}, \
                                 {area:?} from {floor}",
                                ways[0].0,
                                mask.is_some()
                            );
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn a_wide_search_finds_what_scoring_every_position_does() {
        let c = Canvas::new(scene(960, 540));
        let img = c.image();
        // (Under 12 pixels tall: searched at full size only, so the wide search has to agree
        // with the exact score everywhere.)
        let at = [
            (41, 33, 23, 10),
            (118, 61, 30, 9),
            (203, 90, 17, 11),
            (301, 122, 8, 8),
        ];
        for (i, (x, y, w, h)) in at.into_iter().enumerate() {
            let whole = img.crop(Rect::new(x, y, w, h));
            // The picture's own pixels, and ones off by some (a score short of 1).
            let mut off = whole.clone();
            for (j, p) in off.px.iter_mut().enumerate() {
                p[j % 3] = p[j % 3].wrapping_add((j % 7 * 9) as u8);
            }
            // Pixels left out: a template with a hole, and rows of different lengths.
            let mut mask = whole.clone();
            for (j, p) in mask.px.iter_mut().enumerate() {
                let (mx, my) = (j as u32 % w, j as u32 / w);
                let on = mx > my / 3 && !(mx == w / 2 && my % 2 == 0);
                *p = [if on { 255 } else { 0 }; 3];
            }
            for (look, mask, gray) in [
                (&whole, None, false),
                (&whole, None, true),
                (&off, None, false),
                (&off, None, true),
                (&off, Some(&mask), false),
                (&off, Some(&mask), true),
            ] {
                let t = Template::new("piece", look, mask, gray);
                for area in [Rect::ALL, Rect::new(x - 40, y - 30, 97, 71)] {
                    let area = area.clamp(960, 540);
                    let starts = Rect::new(area.x, area.y, area.w - w + 1, area.h - h + 1);
                    let best = c.best_in(&t, starts).expect("room for it");
                    for threshold in [0.4, 0.65, 0.9] {
                        let found = c.find_all(&t, area, threshold);
                        assert_eq!(
                            found.first().map(|m| m.score.to_bits()),
                            (best.score >= threshold).then(|| best.score.to_bits()),
                            "piece {i}, gray {gray}, masked {}, from {threshold}",
                            mask.is_some()
                        );
                    }
                }
                // Not only the best: in the small area, each match is where it says, and no
                // place that scores higher than those around it is left out.
                let area = Rect::new(x.saturating_sub(40), y.saturating_sub(30), 97, 71);
                let (cols, rows) = (area.w - w + 1, area.h - h + 1);
                let exact = |x: u32, y: u32| c.best_in(&t, Rect::new(x, y, 1, 1)).unwrap().score;
                let scores: Vec<f32> = (0..cols * rows)
                    .map(|i| exact(area.x + i % cols, area.y + i / cols))
                    .collect();
                let at = |x: i64, y: i64| {
                    let inside = (0..cols as i64).contains(&x) && (0..rows as i64).contains(&y);
                    inside.then(|| scores[(y * cols as i64 + x) as usize])
                };
                for threshold in [0.4, 0.65, 0.9] {
                    let found = c.find_all(&t, area, threshold);
                    for m in &found {
                        let there = exact(m.rect.x, m.rect.y);
                        assert_eq!(m.score.to_bits(), there.to_bits(), "piece {i}: {m:?}");
                    }
                    let mut peaks: Vec<(f32, Rect)> = (0..rows as i64)
                        .flat_map(|y| (0..cols as i64).map(move |x| (x, y)))
                        .filter_map(|(x, y)| {
                            let s = at(x, y).filter(|&s| s >= threshold)?;
                            let top = (-1..=1).all(|dy| {
                                (-1..=1).all(|dx| at(x + dx, y + dy).is_none_or(|n| n <= s))
                            });
                            let r = Rect::new(area.x + x as u32, area.y + y as u32, w, h);
                            top.then_some((s, r))
                        })
                        .collect();
                    // (The search follows only so many.)
                    peaks.sort_by(|a, b| b.0.total_cmp(&a.0));
                    for (s, r) in peaks.into_iter().take(12) {
                        let (cx, cy) = r.center();
                        assert!(
                            found.iter().any(|m| m.rect.contains(cx, cy)),
                            "piece {i}, gray {gray}, from {threshold}: none for {s} at {r:?}"
                        );
                    }
                }
            }
        }
    }
}
