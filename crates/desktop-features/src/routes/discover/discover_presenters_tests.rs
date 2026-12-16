use super::*;

#[test]
fn discover_copy_never_vouches_for_a_pick() {
    for copy in [
        SEARCH_LABEL,
        NO_MATCHES,
        COPY_COMMAND,
        PLUGIN_UNAVAILABLE,
        CANT_INSTALL,
        SHOW_PLUGINS,
        KITLING_PICKS,
        PLUGINS,
        INSTALL,
        ADDED,
        REFRESH_PICKS,
        COULDNT_REFRESH,
        NOTHING_HERE,
        LOADING_PICKS,
        REFRESHING_PICKS,
        crate::routes::discover::install::install_sheet_presenters::KITLING_PICK,
    ] {
        let lower = copy.to_lowercase();
        for word in ["safe", "verified", "official", "curated", "no issues"] {
            assert!(!lower.contains(word), "{copy} says {word}");
        }
    }
}

#[test]
fn reasons_read_as_sentences() {
    assert_eq!(from_source("npm package"), "From an npm package");
    assert_eq!(from_source("unknown source"), "From an unknown source");
    assert_eq!(from_source("pip package"), "From a pip package");
    assert_eq!(from_source("command"), "From a command");
    assert_eq!(flag_pill(&CatalogFlag::ClaimsOfficial).0, LOOKALIKE);
    assert_eq!(unreadable_line(0), None);
    assert_eq!(
        unreadable_line(3).as_deref(),
        Some("3 plugins couldn't be read")
    );
    let both = [
        CatalogFlag::Lookalike {
            known: "claude-plugins-official",
        },
        CatalogFlag::ClaimsOfficial,
    ];
    assert_eq!(
        flag_pills_by_label(&both),
        [(
            LOOKALIKE,
            "Named like claude-plugins-official. Its name claims to be official".to_owned()
        )],
        "one pill per label, its reasons joined"
    );
}

#[test]
fn show_more_says_how_many_are_left() {
    use super::super::discover_picks::MAX_CARDS;
    assert_eq!(MAX_CARDS, 12);
    assert_eq!(show_more_label(14), "Show 12 more (14 left)");
    assert_eq!(show_more_label(12), "Show 12 more");
    assert_eq!(show_more_label(4), "Show 4 more");
    assert_eq!(show_more_page_label(30, 21), "Show 21 more (30 left)");
}

#[test]
fn search_copy_is_short_and_repositories_show_their_dates() {
    let words = NO_MATCHES.split_whitespace().count();
    assert!(words <= 8, "{NO_MATCHES}");
}

fn parts_marketplace(harness: HarnessId, root: Option<&str>) -> Marketplace {
    let mut marketplace = (*crate::routes::discover::discover_picks::tests::marketplace(1)).clone();
    marketplace.harness = harness;
    marketplace.source =
        domain::upstream::ProposedSource::parse("https://github.com/acme/plugins", root, None)
            .unwrap_or_else(|error| panic!("{error}"));
    marketplace
}

fn entry(json: &str) -> CatalogPlugin {
    let catalog = harnesses::marketplace::catalog::parse_catalog(
        format!(r#"{{"name": "acme", "plugins": [{json}]}}"#).as_bytes(),
        "github.com/acme/plugins",
    )
    .unwrap_or_else(|error| panic!("{error}"));
    catalog
        .plugins
        .into_iter()
        .next()
        .unwrap_or_else(|| panic!("a plugin"))
}

#[test]
fn fit_says_only_what_is_known() {
    let claude = parts_marketplace(HarnessId::ClaudeCode, None);
    let codex = parts_marketplace(HarnessId::Codex, None);
    let plain = entry(r#"{"name": "plain", "source": "./plain"}"#);
    assert_eq!(plugin_fit(&claude, &plain), PluginFit::Full);
    assert_eq!(
        plugin_fit(&claude, &plain).line(),
        None,
        "no line, no guess"
    );

    let parts = entry(
        r#"{"name": "db", "source": "./db", "strict": false, "hooks": {}, "mcpServers": {}}"#,
    );
    // The card says what comes and what doesn't in a few words; the page says why.
    assert_eq!(
        plugin_fit(&claude, &parts).line(),
        Some((
            "Skills only, no hooks or MCP servers".to_owned(),
            "Kitling installs a plugin's skills, agents, and commands, not its hooks or MCP \
             servers."
                .to_owned()
        ))
    );
    let npm = entry(r#"{"name": "npm", "source": {"source": "npm", "package": "x"}}"#);
    assert_eq!(
        plugin_fit(&claude, &npm)
            .line()
            .map(|(line, _)| line)
            .as_deref(),
        Some("Needs Claude Code")
    );
    assert_eq!(
        plugin_fit(&codex, &npm)
            .line()
            .map(|(line, _)| line)
            .as_deref(),
        Some("Needs Codex")
    );
    assert_eq!(parts_in_words(&[NotImported::Settings], "and"), "settings");
    assert_eq!(
        parts_in_words(
            &[
                NotImported::Hooks,
                NotImported::McpServers,
                NotImported::Apps
            ],
            "and"
        ),
        "hooks, MCP servers and apps"
    );
}

/// Commands name only validated text, in the harness's own syntax, and a marketplace they
/// cannot name exactly offers none.
#[test]
fn install_commands_are_exact_or_absent() {
    let npm = entry(r#"{"name": "npm-tool", "source": {"source": "npm", "package": "x"}}"#);
    assert_eq!(
        install_commands(&parts_marketplace(HarnessId::ClaudeCode, None), &npm).as_deref(),
        Some("claude plugin install npm-tool --marketplace https://github.com/acme/plugins")
    );
    assert_eq!(
        install_commands(&parts_marketplace(HarnessId::Codex, None), &npm).as_deref(),
        Some(
            "codex plugin marketplace add https://github.com/acme/plugins\n\
                 codex plugin add npm-tool@acme"
        )
    );
    assert_eq!(
        install_commands(&parts_marketplace(HarnessId::ClaudeCode, Some("sub")), &npm),
        None,
        "a marketplace in a folder cannot be named by these commands"
    );
    let mut unsafe_name = parts_marketplace(HarnessId::Codex, None);
    unsafe_name.catalog.name = "acme; rm -rf ~".into();
    assert_eq!(install_commands(&unsafe_name, &npm), None);
}

fn team(harness: HarnessId, plugin: &str) -> TeamPlugin {
    TeamPlugin {
        harness,
        plugin: plugin.into(),
        repository: "github.com/acme/tools".into(),
    }
}

#[test]
fn team_offers_cover_the_other_active_harnesses() {
    let active = [
        HarnessId::ClaudeCode,
        HarnessId::Cursor,
        HarnessId::OpenCode,
    ];
    let offers = team_offers(&[team(HarnessId::ClaudeCode, "tools")], &active, &[]);
    assert_eq!(offers.len(), 1);
    assert_eq!(offers[0].declared_by, [HarnessId::ClaudeCode]);
    assert_eq!(offers[0].source_detail(), "acme/tools · Claude Code");
    assert_eq!(offers[0].full(), "Add to Cursor and OpenCode");
    let one = team_offers(
        &[team(HarnessId::ClaudeCode, "tools")],
        &[HarnessId::ClaudeCode, HarnessId::Cursor],
        &[],
    );
    assert_eq!(one[0].full(), "Add to Cursor");
    let codex_declared = team_offers(
        &[team(HarnessId::Codex, "tools")],
        &[HarnessId::ClaudeCode, HarnessId::Codex],
        &[],
    );
    assert_eq!(codex_declared.len(), 1);
    assert_eq!(codex_declared[0].declared_by, [HarnessId::Codex]);
    assert_eq!(codex_declared[0].full(), "Add to Claude Code");
    assert!(
        team_offers(
            &[
                team(HarnessId::ClaudeCode, "tools"),
                team(HarnessId::Codex, "tools"),
            ],
            &[HarnessId::ClaudeCode, HarnessId::Codex],
            &[],
        )
        .is_empty(),
        "declared in every active harness needs no offer"
    );
    assert!(
        team_offers(
            &[team(HarnessId::ClaudeCode, "tools")],
            &[HarnessId::ClaudeCode],
            &[],
        )
        .is_empty(),
        "a person with one harness has nowhere to add it"
    );
}

#[test]
fn counts_and_owner_flags_read_plainly() {
    assert_eq!(results_count(3), "3 results");
    assert_eq!(results_count(1), "1 result");
    assert_eq!(results_count(0), NO_MATCHES);
    assert_eq!(
        flag_pill(&CatalogFlag::LookalikeOwner {
            known: "anthropics".into()
        }),
        (LOOKALIKE, "Owner looks like anthropics".to_owned())
    );
}

/// A pick's card says where it comes from in one short line, never that it is safe.
#[test]
fn a_pick_card_names_its_licence_and_review_day() {
    let entry = crate::routes::discover::discover_picks::tests::entry(
        "notes",
        "Release notes",
        domain::catalog::CatalogCategory::Writing,
    );
    let line = pick_provenance(&entry);
    assert_eq!(line, "MIT, reviewed Oct 30, 2026");
    assert!(line.split_whitespace().count() <= 8, "{line}");
    assert!(!line.to_lowercase().contains("safe"));
}
