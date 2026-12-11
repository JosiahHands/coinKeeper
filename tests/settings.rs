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
