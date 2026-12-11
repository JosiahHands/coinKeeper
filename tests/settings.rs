use coinkeeper::types::{PlayMode, Settings};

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
