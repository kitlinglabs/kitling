use super::*;
use tempfile::tempdir;

#[test]
fn round_trip_preserves_every_theme() -> io::Result<()> {
    let temporary = tempdir()?;
    let path = temporary.path().join("settings").join("appearance");

    for theme in ThemePreference::ALL {
        let preferences = AppearancePreferences { theme };
        write(&path, preferences)?;
        assert_eq!(load_from(&path)?, preferences);
    }
    Ok(())
}

#[test]
fn a_missing_line_loads_its_default() -> io::Result<()> {
    let temporary = tempdir()?;
    let path = temporary.path().join("appearance");
    fs::write(&path, "")?;

    assert_eq!(load_from(&path)?, AppearancePreferences::default());
    Ok(())
}

/// A file from before the avatar was retired keeps its theme; the avatar line is read past,
/// whatever it holds, and is not written back.
#[test]
fn the_retired_avatar_line_is_read_past_and_dropped() -> io::Result<()> {
    let temporary = tempdir()?;
    let path = temporary.path().join("appearance");
    for contents in ["theme=dark\navatar=3\n", "avatar=fox\ntheme=dark\n"] {
        fs::write(&path, contents)?;
        let preferences = load_from(&path)?;
        assert_eq!(preferences.theme, ThemePreference::Dark, "{contents:?}");

        write(&path, preferences)?;
        assert_eq!(fs::read_to_string(&path)?, "theme=dark\n");
    }
    Ok(())
}

#[test]
fn invalid_values_are_rejected() -> io::Result<()> {
    let temporary = tempdir()?;
    let path = temporary.path().join("appearance");

    for contents in ["theme=sepia\n", "dark\n", "accent=blue\n"] {
        fs::write(&path, contents)?;
        assert_eq!(
            load_from(&path).map_err(|error| error.kind()),
            Err(io::ErrorKind::InvalidData),
            "{contents:?}"
        );
    }
    Ok(())
}

/// A file from before the Usage page dropped its context window control keeps its theme; the
/// context window line is read past, whatever it holds, and is not written back.
#[test]
fn the_retired_context_window_line_is_read_past_and_dropped() -> io::Result<()> {
    let temporary = tempdir()?;
    let path = temporary.path().join("appearance");
    for contents in [
        "theme=light\ncontext_window=1m\n",
        "context_window=2m\ntheme=light\n",
    ] {
        fs::write(&path, contents)?;
        let preferences = load_from(&path)?;
        assert_eq!(preferences.theme, ThemePreference::Light, "{contents:?}");

        write(&path, preferences)?;
        assert_eq!(fs::read_to_string(&path)?, "theme=light\n");
    }
    Ok(())
}
