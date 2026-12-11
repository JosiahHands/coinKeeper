use coinkeeper::gui::describe_status;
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
    assert_eq!(describe_status(&BotStatus::GameNotFound(msg.into())), msg);
    assert_eq!(describe_status(&BotStatus::Stopped), "Stopped");
}

/// Talks to the real GitHub API: `cargo test -- --ignored`.
#[test]
#[ignore]
fn live_check_against_github() {
    let result = update::check();
    println!("{result:?}");
    assert!(result.is_ok());
}
