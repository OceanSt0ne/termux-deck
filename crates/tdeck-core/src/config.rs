//! Loading and saving `games/*.toml`.

use std::fs;
use std::path::{Path, PathBuf};

use crate::error::{Error, Result};
use crate::models::{validate_id, GameConfig};

/// File name for a game id: `<id>.toml`.
pub fn game_path(games_dir: &Path, id: &str) -> PathBuf {
    games_dir.join(format!("{id}.toml"))
}

/// Parse one profile, deriving the id from the file stem when it is omitted.
pub fn load_game_file(path: &Path) -> Result<GameConfig> {
    let text = fs::read_to_string(path)
        .map_err(|e| Error::io(format!("read {}", path.display()), e))?;
    let mut game: GameConfig = toml::from_str(&text).map_err(|source| Error::Toml {
        path: path.to_path_buf(),
        source,
    })?;
    if game.id.is_empty() {
        if let Some(stem) = path.file_stem().and_then(|s| s.to_str()) {
            game.id = stem.to_string();
        }
    }
    game.validate()?;
    Ok(game)
}

/// All profiles in a directory, sorted by title (case-insensitive).
///
/// Non-`.toml` entries are ignored. A broken profile aborts the load; use
/// [`load_games_report`] when a UI wants to keep going and display the error.
pub fn load_games(games_dir: &Path) -> Result<Vec<GameConfig>> {
    let (games, errors) = load_games_report(games_dir);
    if let Some((path, err)) = errors.into_iter().next() {
        return Err(Error::InvalidConfig(format!(
            "{}: {err}",
            path.display()
        )));
    }
    Ok(games)
}

/// Load every profile, returning valid games plus per-file failures.
pub fn load_games_report(games_dir: &Path) -> (Vec<GameConfig>, Vec<(PathBuf, Error)>) {
    let mut games = Vec::new();
    let mut errors = Vec::new();

    let entries = match fs::read_dir(games_dir) {
        Ok(entries) => entries,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return (games, errors),
        Err(e) => {
            errors.push((
                games_dir.to_path_buf(),
                Error::io(format!("read {}", games_dir.display()), e),
            ));
            return (games, errors);
        }
    };

    for entry in entries.flatten() {
        let path = entry.path();
        if path.extension().and_then(|e| e.to_str()) != Some("toml") {
            continue;
        }
        match load_game_file(&path) {
            Ok(game) => games.push(game),
            Err(err) => errors.push((path, err)),
        }
    }

    games.sort_by(|a, b| {
        a.title
            .to_ascii_lowercase()
            .cmp(&b.title.to_ascii_lowercase())
            .then_with(|| a.id.cmp(&b.id))
    });
    (games, errors)
}

/// Find one game by id.
pub fn find_game(games_dir: &Path, id: &str) -> Result<GameConfig> {
    validate_id(id, "game id")?;
    let path = game_path(games_dir, id);
    if !path.is_file() {
        return Err(Error::NotFound {
            kind: "game",
            name: id.to_string(),
        });
    }
    load_game_file(&path)
}

/// Write a profile atomically (temp file + rename).
pub fn save_game(games_dir: &Path, game: &GameConfig) -> Result<PathBuf> {
    game.validate()?;
    fs::create_dir_all(games_dir)
        .map_err(|e| Error::io(format!("create {}", games_dir.display()), e))?;

    let path = game_path(games_dir, &game.id);
    let text = toml::to_string_pretty(game).map_err(|source| Error::TomlSer {
        path: path.clone(),
        source,
    })?;
    let tmp = path.with_extension("toml.tmp");
    fs::write(&tmp, text).map_err(|e| Error::io(format!("write {}", tmp.display()), e))?;
    fs::rename(&tmp, &path).map_err(|e| Error::io(format!("rename {}", path.display()), e))?;
    Ok(path)
}

/// Alias of [`save_game`] used by discovery and the UI layers.
pub fn save_game_profile(games_dir: &Path, game: &GameConfig) -> Result<PathBuf> {
    save_game(games_dir, game)
}

/// Delete `games/<id>.toml`, returning the removed path.
pub fn delete_game(games_dir: &Path, id: &str) -> Result<PathBuf> {
    validate_id(id, "game id")?;
    let path = game_path(games_dir, id);
    if !path.is_file() {
        return Err(Error::NotFound {
            kind: "game",
            name: id.to_string(),
        });
    }
    fs::remove_file(&path).map_err(|e| Error::io(format!("remove {}", path.display()), e))?;
    Ok(path)
}

#[cfg(test)]
mod tests {
    use super::*;

    const SAMPLE: &str = r#"
title = "The Witcher 3"
executable = "C:/Games/Witcher3/bin/x64/witcher3.exe"
args = ["-skipIntro", "--fullscreen"]
container = "witcher"
driver = "turnip-25"
dxvk = "2.5.3"
resolution = "1280x720"
runner = "proton-ge-9-20"
arch = "win64"

[env]
BOX64_DYNAREC_BIGBLOCK = "1"
MESA_VK_WSI_PRESENT_MODE = "mailbox"
"#;

    fn write_game(dir: &Path, name: &str, body: &str) -> PathBuf {
        let path = dir.join(name);
        std::fs::write(&path, body).unwrap();
        path
    }

    #[test]
    fn parses_full_profile_and_derives_id() {
        let tmp = tempfile::tempdir().unwrap();
        let path = write_game(tmp.path(), "witcher3.toml", SAMPLE);
        let game = load_game_file(&path).unwrap();
        assert_eq!(game.id, "witcher3");
        assert_eq!(game.title, "The Witcher 3");
        assert_eq!(game.container, "witcher");
        assert_eq!(game.args, vec!["-skipIntro", "--fullscreen"]);
        assert_eq!(game.env.get("BOX64_DYNAREC_BIGBLOCK").unwrap(), "1");
        assert_eq!(game.arch, crate::models::WineArch::Win64);
    }

    #[test]
    fn applies_defaults() {
        let tmp = tempfile::tempdir().unwrap();
        let path = write_game(
            tmp.path(),
            "portal.toml",
            r#"
title = "Portal"
executable = "Portal/portal.exe"
driver = "swrast"
"#,
        );
        let game = load_game_file(&path).unwrap();
        assert_eq!(game.container, "default");
        assert_eq!(game.resolution, "1280x720");
        assert_eq!(game.runner, "wine");
        assert!(game.dxvk.is_none());
        assert!(game.env.is_empty());
    }

    #[test]
    fn round_trips_through_save() {
        let tmp = tempfile::tempdir().unwrap();
        let path = write_game(tmp.path(), "witcher3.toml", SAMPLE);
        let mut game = load_game_file(&path).unwrap();
        game.title = "The Witcher 3: Wild Hunt".into();
        save_game(tmp.path(), &game).unwrap();
        let loaded = load_game_file(&path).unwrap();
        assert_eq!(loaded, game);
    }

    #[test]
    fn rejects_broken_toml_with_path() {
        let tmp = tempfile::tempdir().unwrap();
        let path = write_game(tmp.path(), "broken.toml", "title = 42");
        let err = load_game_file(&path).unwrap_err();
        match err {
            Error::Toml { path: p, .. } => assert_eq!(p, path),
            other => panic!("unexpected error: {other}"),
        }
    }

    #[test]
    fn loads_sorted_and_reports_bad_files() {
        let tmp = tempfile::tempdir().unwrap();
        write_game(
            tmp.path(),
            "b.toml",
            "title = \"Beta\"\nexecutable = \"b.exe\"\ndriver = \"turnip\"\n",
        );
        write_game(
            tmp.path(),
            "a.toml",
            "title = \"alpha\"\nexecutable = \"a.exe\"\ndriver = \"turnip\"\n",
        );
        write_game(tmp.path(), "bad.toml", "nope = true");
        write_game(tmp.path(), "notes.txt", "ignored");

        let (games, errors) = load_games_report(tmp.path());
        assert_eq!(games.len(), 2);
        assert_eq!(games[0].id, "a");
        assert_eq!(games[0].title, "alpha");
        assert_eq!(errors.len(), 1);
        assert!(load_games(tmp.path()).is_err());
    }

    #[test]
    fn missing_game_is_not_found() {
        let tmp = tempfile::tempdir().unwrap();
        match find_game(tmp.path(), "nope").unwrap_err() {
            Error::NotFound { kind, name } => {
                assert_eq!(kind, "game");
                assert_eq!(name, "nope");
            }
            other => panic!("unexpected error: {other}"),
        }
    }

    #[test]
    fn save_game_profile_alias_writes_the_profile() {
        let tmp = tempfile::tempdir().unwrap();
        let game = GameConfig::sample("demo");
        let path = save_game_profile(tmp.path(), &game).unwrap();
        assert_eq!(path, tmp.path().join("demo.toml"));
        assert!(path.is_file());
        assert_eq!(find_game(tmp.path(), "demo").unwrap(), game);
    }

    #[test]
    fn delete_game_removes_the_profile() {
        let tmp = tempfile::tempdir().unwrap();
        let game = GameConfig::sample("demo");
        save_game(tmp.path(), &game).unwrap();
        let removed = delete_game(tmp.path(), "demo").unwrap();
        assert_eq!(removed, tmp.path().join("demo.toml"));
        assert!(!removed.exists());
        match delete_game(tmp.path(), "demo").unwrap_err() {
            Error::NotFound { kind, .. } => assert_eq!(kind, "game"),
            other => panic!("unexpected error: {other}"),
        }
    }

    #[test]
    fn delete_game_rejects_unsafe_ids() {
        let tmp = tempfile::tempdir().unwrap();
        assert!(matches!(
            delete_game(tmp.path(), "../escape").unwrap_err(),
            Error::InvalidConfig(_)
        ));
    }
}
