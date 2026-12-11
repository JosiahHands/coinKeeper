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
