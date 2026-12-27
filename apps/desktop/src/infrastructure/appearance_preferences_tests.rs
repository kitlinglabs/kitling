use super::*;
use tempfile::tempdir;

#[test]
fn round_trip_preserves_every_theme_and_library_layout() -> io::Result<()> {
    let temporary = tempdir()?;
    let path = temporary.path().join("settings").join("appearance");

    for theme in ThemePreference::ALL {
        for library_layout in LibraryLayout::ALL {
            let preferences = AppearancePreferences {
                theme,
                library_layout,
                editor: None,
            };
            write(&path, preferences)?;
            assert_eq!(load_from(&path)?, preferences);
        }
    }
    Ok(())
}

#[test]
fn the_chosen_editor_is_saved_and_an_unknown_one_is_automatic() -> io::Result<()> {
    let temporary = tempdir()?;
    let path = temporary.path().join("appearance");
    for editor in Editor::ALL {
        let preferences = AppearancePreferences {
            theme: ThemePreference::Dark,
            editor: Some(editor),
            ..AppearancePreferences::default()
        };
        write(&path, preferences)?;
        assert_eq!(load_from(&path)?, preferences);
    }

    fs::write(&path, "theme=dark\neditor=emacs\n")?;
    let preferences = load_from(&path)?;
    assert_eq!(preferences.theme, ThemePreference::Dark);
    assert_eq!(preferences.editor, None);
    Ok(())
}

#[test]
fn saving_replaces_the_file_instead_of_rewriting_it_in_place() -> io::Result<()> {
    let temporary = tempdir()?;
    let path = temporary.path().join("appearance");
    let dark = AppearancePreferences {
        theme: ThemePreference::Dark,
        ..AppearancePreferences::default()
    };
    write(&path, dark)?;
    let still_open = temporary.path().join("previous");
    fs::hard_link(&path, &still_open)?;

    write(&path, AppearancePreferences::default())?;

    assert_eq!(load_from(&still_open)?, dark, "the old bytes stay whole");
    assert_eq!(load_from(&path)?, AppearancePreferences::default());
    Ok(())
}

#[test]
fn a_file_from_before_the_layout_setting_loads_the_list_layout() -> io::Result<()> {
    let temporary = tempdir()?;
    let path = temporary.path().join("appearance");
    fs::write(&path, "theme=dark\n")?;

    let preferences = load_from(&path)?;
    assert_eq!(preferences.theme, ThemePreference::Dark);
    assert_eq!(preferences.library_layout, LibraryLayout::List);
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

#[test]
fn the_retired_avatar_line_is_read_past_and_dropped() -> io::Result<()> {
    let temporary = tempdir()?;
    let path = temporary.path().join("appearance");
    for contents in ["theme=dark\navatar=3\n", "avatar=fox\ntheme=dark\n"] {
        fs::write(&path, contents)?;
        let preferences = load_from(&path)?;
        assert_eq!(preferences.theme, ThemePreference::Dark, "{contents:?}");

        write(&path, preferences)?;
        assert_eq!(
            fs::read_to_string(&path)?,
            "theme=dark\nlibrary_layout=list\n"
        );
    }
    Ok(())
}

#[test]
fn invalid_values_are_rejected() -> io::Result<()> {
    let temporary = tempdir()?;
    let path = temporary.path().join("appearance");

    for contents in [
        "theme=sepia\n",
        "dark\n",
        "accent=blue\n",
        "library_layout=table\n",
    ] {
        fs::write(&path, contents)?;
        assert_eq!(
            load_from(&path).map_err(|error| error.kind()),
            Err(io::ErrorKind::InvalidData),
            "{contents:?}"
        );
    }
    Ok(())
}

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
        assert_eq!(
            fs::read_to_string(&path)?,
            "theme=light\nlibrary_layout=list\n"
        );
    }
    Ok(())
}
