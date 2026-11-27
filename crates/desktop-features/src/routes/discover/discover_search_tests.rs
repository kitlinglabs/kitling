use super::*;
use crate::routes::discover::discover_picks::tests::{catalog, marketplace, name};
use crate::routes::library::sources_state::tests::status;
use domain::catalog::CatalogCategory;

fn names(results: &[DiscoverResult]) -> Vec<&str> {
    results.iter().map(|result| result.name.as_str()).collect()
}

fn catalogs<'a>(
    picks: Option<&'a Catalog>,
    sources: &'a [UpstreamSourceStatus],
    marketplaces: &'a [Arc<Marketplace>],
) -> LocalCatalogs<'a> {
    LocalCatalogs {
        picks,
        sources,
        marketplaces,
        directory: &[],
    }
}

/// Under Most installs the numbers read in order: a card ranked by installs shows installs, so
/// no count ever follows a card that only has stars.
#[test]
fn the_numbers_shown_follow_the_sort() {
    use crate::routes::discover::discover_presenters::{CardNumber, Stat};
    let directory = runtime::discovery::bundled_directory();
    let numbers: Vec<CardNumber> = popular_results(
        LocalCatalogs {
            picks: None,
            sources: &[],
            marketplaces: &[],
            directory: &directory,
        },
        PopularSort::MostInstalls,
    )
    .iter()
    .filter_map(|result| popular_number(result, PopularSort::MostInstalls))
    .collect();
    let first_stars = numbers
        .iter()
        .position(|number| number.stat == Stat::Stars)
        .unwrap_or(numbers.len());
    let after = &numbers[first_stars..];
    assert!(
        after.iter().all(|number| number.stat == Stat::Stars),
        "{:?}",
        &after[..after.len().min(6)]
    );
}

/// A marketplace read this session whose plugins are named for release work.
pub(crate) fn release_marketplace() -> Arc<Marketplace> {
    let catalog = r#"{"name": "acme-tools", "plugins": [
            {"name": "release-tools", "description": "Release notes and tags",
             "source": "./plugins/release-tools"},
            {"name": "lint", "description": "Lints release branches",
             "source": "./plugins/lint"},
            {"name": "remote", "description": "Release helper",
             "source": {"source": "github", "repo": "anthrop1cs/skills"}}]}"#;
    Arc::new(Marketplace {
        source: domain::upstream::ProposedSource::parse(
            "https://github.com/acme/plugins",
            None,
            None,
        )
        .unwrap_or_else(|error| panic!("{error}")),
        commit: domain::upstream::CommitId::parse(&"a".repeat(40))
            .unwrap_or_else(|error| panic!("{error}")),
        catalog: harnesses::marketplace::catalog::parse_catalog(
            catalog.as_bytes(),
            "github.com/acme/plugins",
        )
        .unwrap_or_else(|error| panic!("{error}")),
        harness: domain::harness::HarnessId::ClaudeCode,
        anonymous: false,
    })
}

/// One repository the directory lists.
pub(crate) fn repository(owner: &str, name: &str, description: &str) -> DirectoryEntry {
    DirectoryEntry {
        kind: EntryKind::Marketplace,
        name: name.into(),
        installs: None,
        stars: 1200,
        active_weeks: 14,
        skills: None,
        maker: false,
        collected: chrono::NaiveDate::from_ymd_opt(2026, 11, 7)
            .unwrap_or_else(|| panic!("a real date")),
        source: domain::upstream::ProposedSource::parse(
            &format!("https://github.com/{owner}/{name}"),
            None,
            None,
        )
        .unwrap_or_else(|error| panic!("{error}")),
        owner: owner.into(),
        repository: name.into(),
        description: description.into(),
        updated: chrono::NaiveDate::from_ymd_opt(2026, 10, 3),
        created: chrono::NaiveDate::from_ymd_opt(2021, 3, 4),
        licence: Some("MIT".into()),
    }
}

/// `repositories` as the directory lists them, in order, before ranking.
fn listed(repositories: Vec<DirectoryEntry>, catalogs: LocalCatalogs<'_>) -> Vec<DiscoverResult> {
    let directory: Vec<Arc<DirectoryEntry>> = repositories.into_iter().map(Arc::new).collect();
    let known = known_owners(catalogs.sources, catalogs.picks);
    directory_candidates(
        LocalCatalogs {
            directory: &directory,
            ..catalogs
        },
        &known,
    )
    .into_iter()
    .map(|candidate| candidate.result)
    .collect()
}

/// One skill, in `path` of its repository.
fn skill(owner: &str, repo: &str, path: &str) -> DirectoryEntry {
    DirectoryEntry {
        kind: EntryKind::Skill,
        installs: Some(10),
        source: domain::upstream::ProposedSource::parse(
            &format!("https://github.com/{owner}/{repo}"),
            None,
            Some(path),
        )
        .unwrap_or_else(|error| panic!("{error}")),
        repository: repo.into(),
        ..repository(owner, path, "")
    }
}

fn git_status(url: &str, path: Option<&str>) -> UpstreamSourceStatus {
    let mut followed = status(None);
    followed.source.kind = domain::upstream::ProposedSource::parse(url, None, path)
        .unwrap_or_else(|error| panic!("{error}"))
        .kind();
    followed
}

/// Adding one skill of a repository doesn't mark its other skills as added; adding the whole
/// repository does.
#[test]
fn a_skill_is_added_only_by_its_own_folder_or_the_whole_repository() {
    let tdd = skill("acme", "skills", "skills/tdd");
    let url = "https://github.com/acme/skills";
    for (path, expected) in [
        (Some("skills/tdd"), Follows::Added),
        (None, Follows::Added),
        (Some("skills/other"), Follows::No),
    ] {
        assert_eq!(
            follows_repository(&[git_status(url, path)], None, &tdd),
            expected,
            "{path:?}"
        );
    }
}

/// A Library skill index of `(resource id, name, slug)`.
pub(crate) fn library_skills(skills: &[(&str, &str, &str)]) -> Vec<engine::upstream::LibrarySkill> {
    skills
        .iter()
        .map(|(id, name, slug)| engine::upstream::LibrarySkill {
            resource_id: ResourceId::try_new(*id).unwrap_or_else(|error| panic!("{error}")),
            name: (*name).into(),
            slug: (*slug).into(),
        })
        .collect()
}

/// A skill the Library has with no source it follows (adopted from an AI tool's folder) is
/// found by name: a single skill or a pick of that name, by its slug or its name's, is in the
/// Library; a repository of skills, or another name, is not.
#[test]
fn a_library_skill_without_a_source_is_found_by_name() {
    let id = |value: &str| ResourceId::try_new(value).unwrap_or_else(|error| panic!("{error}"));
    let sources = SourcesState::with_skills(library_skills(&[
        ("resource-find", "find-skills", "find-skills"),
        ("resource-ux", "UI/UX Pro Max", "ui-ux-pro-max"),
    ]));
    let named = |name: &str| DirectoryEntry {
        name: name.into(),
        ..skill("vercel-labs", "skills", "skills/find-skills")
    };
    assert_eq!(
        skill_in_library(&sources, &named("find-skills")),
        Some(&id("resource-find"))
    );
    assert_eq!(
        skill_in_library(&sources, &named("UI-UX pro max")),
        Some(&id("resource-ux")),
        "the same slug"
    );
    assert_eq!(skill_in_library(&sources, &named("grill-me")), None);
    assert_eq!(
        skill_in_library(&sources, &named("···")),
        None,
        "no letters"
    );
    let whole = DirectoryEntry {
        kind: EntryKind::Repository,
        ..named("find-skills")
    };
    assert_eq!(
        skill_in_library(&sources, &whole),
        None,
        "a repository holds several skills"
    );

    let pick = crate::routes::discover::discover_picks::tests::entry(
        "ui-ux-pro-max",
        "UI/UX Pro Max",
        CatalogCategory::Coding,
    );
    assert_eq!(pick_in_library(&sources, &pick), Some(&id("resource-ux")));
    assert_eq!(pick_in_library(&SourcesState::default(), &pick), None);
}

/// A whole-repository row isn't added by one skill of it, only by a source holding it all;
/// its folder covers a skill inside it.
#[test]
fn a_repository_row_is_added_only_by_a_source_holding_all_of_it() {
    let url = "https://github.com/acme/skills";
    let mut root = skill("acme", "skills", "skills/tdd");
    root.kind = EntryKind::Repository;
    root.source.path = None;
    assert_eq!(
        follows_repository(&[git_status(url, Some("skills/tdd"))], None, &root),
        Follows::No
    );
    assert_eq!(
        follows_repository(&[git_status(url, None)], None, &root),
        Follows::Added
    );
    let tdd = skill("acme", "skills", "skills/tdd");
    assert_eq!(
        follows_repository(&[git_status(url, Some("skills"))], None, &tdd),
        Follows::Added
    );
}

/// Popular lists by the chosen number, and a marketplace the person opened keeps its row,
/// while a pick shows only as a pick.
#[test]
fn popular_lists_the_directory_in_the_sort_order() {
    let mut low = skill("globex", "skills", "skills/low");
    low.installs = Some(5);
    let mut high = skill("acme", "skills", "skills/high");
    high.installs = Some(50);
    let opened = marketplace(0);
    let directory = [
        Arc::new(low),
        Arc::new(high),
        Arc::new(repository("acme", "plugins", "")),
    ];
    let results = popular_results(
        LocalCatalogs {
            picks: None,
            sources: &[],
            marketplaces: std::slice::from_ref(&opened),
            directory: &directory,
        },
        PopularSort::MostInstalls,
    );
    assert_eq!(names(&results), ["skills/high", "skills/low", "plugins"]);
}

/// A pick from the same repository hides only the entry for its own folder.
#[test]
fn only_the_picks_own_folder_leaves_the_directory() {
    let mut picks = (*catalog_with_pick()).clone();
    let pick = picks
        .entries
        .first_mut()
        .unwrap_or_else(|| panic!("a pick"));
    pick.path = Some(UpstreamPath::parse("skills/tdd").unwrap_or_else(|error| panic!("{error}")));
    let directory = [
        Arc::new(skill("acme", "skills", "skills/tdd")),
        Arc::new(skill("acme", "skills", "skills/other")),
    ];
    let results = popular_results(
        LocalCatalogs {
            picks: Some(&picks),
            sources: &[],
            marketplaces: &[],
            directory: &directory,
        },
        PopularSort::MostInstalls,
    );
    assert_eq!(names(&results), ["skills/other"]);
}

/// A query finds directory repositories by their words, after every other local result,
/// and one that does not match stays out.
#[test]
fn the_directory_is_searched_after_everything_else() {
    let picks = catalog_with_pick();
    let directory = [
        Arc::new(repository("globex", "release-kit", "Writes release notes")),
        Arc::new(repository("globex", "unrelated", "Formats tables")),
    ];
    let results = local_results(
        "release",
        LocalCatalogs {
            directory: &directory,
            ..catalogs(Some(&picks), &[], &[])
        },
    );
    let names = names(&results);
    assert!(names.contains(&"release-kit"), "{names:?}");
    assert!(!names.contains(&"unrelated"), "{names:?}");
    assert_eq!(names.last(), Some(&"release-kit"), "{names:?}");
}

/// The source `marketplace`'s plugin `plugin` installs as.
fn plugin_source(marketplace: &Marketplace, plugin: &str) -> UpstreamSourceKind {
    plugin_kind(
        marketplace,
        marketplace
            .catalog
            .plugin(&name(plugin))
            .unwrap_or_else(|| panic!("listed")),
    )
    .unwrap_or_else(|| panic!("fetchable"))
}

/// Source members, a read marketplace, and its plugins rank together by text relevance over
/// the fixture catalogs, after the matching picks: a name match first, then identifier,
/// then description; a plugin the Library has is left out, and nothing matches an empty
/// query.
#[test]
fn local_results_rank_by_text_relevance_over_fixture_catalogs() {
    let picks = catalog(&[
        ("release-notes", "Release notes", CatalogCategory::Writing),
        ("sql", "SQL helper", CatalogCategory::Data),
        ("drafts", "Email drafts", CatalogCategory::Writing),
    ]);
    let mut member = status(None);
    member.members[0].name = "changelog".into();
    let marketplace = release_marketplace();
    let mut installed = status(None);
    installed.members[0].name = "lint".into();
    installed.source.kind = plugin_source(&marketplace, "lint");
    let sources = [member, installed];
    let marketplaces = [Arc::clone(&marketplace)];
    let catalogs = catalogs(Some(&picks), &sources, &marketplaces);
    let found = local_results("release", catalogs);
    assert_eq!(
        names(&found),
        ["Release notes", "release-tools", "remote"],
        "names outrank descriptions; the installed lint plugin is left out"
    );
    assert!(matches!(found[0].kind, ResultKind::Pick(_)));
    assert_eq!(names(&local_results("CHANGELOG", catalogs)), ["changelog"]);
    assert!(matches!(
        local_results("changelog", catalogs)[0].kind,
        ResultKind::Member
    ));
    let marketplaces = local_results("acme-tools", catalogs);
    assert_eq!(
        names(&marketplaces),
        ["acme-tools"],
        "a read marketplace, by its name"
    );
    assert_eq!(
        marketplaces[0].identity, "acme/plugins",
        "its repository under it"
    );
    assert!(matches!(marketplaces[0].kind, ResultKind::Marketplace(_)));
    assert!(local_results("  ", catalogs).is_empty());
    assert!(local_results("nothing-like-this", catalogs).is_empty());
}

/// A source member's result shows what it says it does, and is found by those words.
#[test]
fn a_source_member_result_shows_its_description() {
    let mut member = status(None);
    member.members[0].name = "changelog".into();
    member.members[0].description = "Drafts release notes from merged changes".into();
    let sources = [member];
    let catalogs = catalogs(None, &sources, &[]);
    let found = local_results("changelog", catalogs);
    assert_eq!(
        found[0].description,
        "Drafts release notes from merged changes"
    );
    assert_eq!(names(&local_results("merged", catalogs)), ["changelog"]);
}

/// Matching Kitling picks always lead, ranked among themselves, even when another result
/// matches better (a plugin named for the query against a pick that only describes it);
/// everything else follows by relevance. A pick's row shows no source line (its marker
/// does).
#[test]
fn matching_picks_always_lead() {
    let mut picks = (*catalog(&[
        ("summaries", "Summaries", CatalogCategory::Writing),
        ("release-notes", "Release notes", CatalogCategory::Writing),
    ]))
    .clone();
    picks.entries[0].summary = "Mentions release once.".into();
    let marketplace = release_marketplace();
    let found = local_results(
        "release",
        catalogs(Some(&picks), &[], &[Arc::clone(&marketplace)]),
    );
    assert_eq!(
        names(&found),
        [
            "Release notes",
            "Summaries",
            "release-tools",
            "lint",
            "remote"
        ],
        "both picks lead, the name match first; then the plugins by relevance"
    );
    assert!(
        found[..2]
            .iter()
            .all(|result| matches!(result.kind, ResultKind::Pick(_)) && result.identity.is_empty())
    );
}

/// An owner spelled like one the user already follows, or a harness maker's, is flagged
/// with the owner it imitates (confusables, `rn` for `m`, a maker's name with a suffix),
/// and a repository named for a maker it is not from is flagged too; the user's own owner
/// and unrelated owners are not.
#[test]
fn a_lookalike_owner_is_flagged() {
    let sources = [status(None)];
    let found = vec![
        repository("anthrop1cs", "skills", "Official skills"),
        repository("acrne", "skills", "rn for m"),
        repository("acme", "tools", "The real one"),
        repository("globex", "tools", "Unrelated"),
        repository("ACME", "more", "Same owner, other case"),
        repository("openai-labs", "helpers", "A maker's name and a suffix"),
        repository(
            "evil",
            "anthropics-skills",
            "A maker's name in the repository",
        ),
    ];
    let results = listed(found, catalogs(None, &sources, &[]));
    let flags: Vec<Vec<CatalogFlag>> = results.iter().map(|result| result.flags.clone()).collect();
    let owner = |known: &str| {
        vec![CatalogFlag::LookalikeOwner {
            known: known.to_owned(),
        }]
    };
    assert_eq!(
        flags,
        [
            owner("anthropics"),
            owner("acme"),
            Vec::new(),
            Vec::new(),
            Vec::new(),
            owner("openai"),
            vec![CatalogFlag::Lookalike {
                known: "anthropics"
            }],
        ]
    );
    let local = local_results(
        "release",
        catalogs(None, &sources, &[release_marketplace()]),
    );
    let remote = local
        .iter()
        .find(|result| result.name == "remote")
        .unwrap_or_else(|| panic!("the remote plugin"));
    assert_eq!(remote.identity, "anthrop1cs/skills");
    assert_eq!(remote.flags, owner("anthropics"));
}

/// The runtime of a scratch Library with no harnesses.
fn scratch_runtime(
    root: &std::path::Path,
    home: &std::path::Path,
) -> runtime::library::LibraryRuntime {
    let location = storage::library_location::resolve_library_location(root)
        .unwrap_or_else(|error| panic!("library location: {error}"));
    runtime::library::LibraryRuntime::open(
        location,
        harnesses::configuration::HarnessConfiguration::new(true, std::iter::empty()),
        harnesses::inventory::HarnessEnvironment::for_home(home),
    )
    .unwrap_or_else(|error| panic!("runtime: {error}"))
}

/// Installs `kind` from a one-skill fixture through the reviewed path (preview, then
/// `InstallFromUpstream`), as the app does once the user confirms.
fn install_fixture(
    runtime: &runtime::library::LibraryRuntime,
    kind: &UpstreamSourceKind,
    skill: &str,
) {
    let snapshot = domain::upstream::UpstreamSnapshot::new(
        domain::upstream::CommitId::parse(&"b".repeat(40))
            .unwrap_or_else(|error| panic!("{error}")),
        vec![domain::upstream::UpstreamFile {
            path: "SKILL.md".into(),
            content: format!("---\nname: {skill}\ndescription: Notes\n---\n# Notes\n").into_bytes(),
            executable: false,
        }],
    )
    .unwrap_or_else(|error| panic!("{error}"));
    let preview = runtime::sources::preview_install(runtime, kind, &snapshot, None)
        .unwrap_or_else(|error| panic!("preview: {error:?}"));
    let members = preview
        .members
        .iter()
        .map(|member| {
            let incoming = member
                .preview
                .as_ref()
                .unwrap_or_else(|error| panic!("member: {error}"));
            engine::upstream::ReviewedMember {
                upstream_path: member.upstream_path.clone(),
                review: engine::install_preview::ReviewedInstall {
                    bundle_digest: Some(incoming.bundle_digest.clone()),
                    ..engine::install_preview::ReviewedInstall::default()
                },
                choice: engine::upstream::MemberChoice::Install,
            }
        })
        .collect();
    let response = runtime
        .submit_mutation(
            runtime::sources::install_from_upstream(kind, &snapshot, members, None, None),
            engine::operation::Actor::app(),
        )
        .unwrap_or_else(|error| panic!("submit: {error:?}"));
    runtime.run_until_idle();
    let answer = response
        .try_recv()
        .unwrap_or_else(|| panic!("no answer"))
        .unwrap_or_else(|error| panic!("install: {error:?}"));
    assert!(
        matches!(
            answer.result,
            engine::commands::CommandResult::Mutation {
                outcome: engine::mutations::MutationOutcome::UpstreamCommitted { .. },
                ..
            }
        ),
        "{:?}",
        answer.result
    );
}

/// Installing a result records the right source: a repository as a git source at its
/// root (no branch or folder), a plugin as that marketplace plugin, each driven through a
/// real install of a fixture into a scratch Library and read back from what storage
/// recorded; a marketplace or member installs nothing of its own.
#[test]
fn installing_a_result_records_the_right_source() {
    let root = tempfile::tempdir().unwrap_or_else(|error| panic!("{error}"));
    let home = tempfile::tempdir().unwrap_or_else(|error| panic!("{error}"));
    let runtime = scratch_runtime(root.path(), home.path());
    let marketplace = release_marketplace();
    let local = local_results("release", catalogs(None, &[], &[Arc::clone(&marketplace)]));
    let plugin = local
        .iter()
        .find(|result| result.name == "release-tools")
        .unwrap_or_else(|| panic!("the plugin"));
    let found = listed(
        vec![repository("acme", "agent-skills", "Skills")],
        catalogs(None, &[], &[]),
    );
    let mut expected = Vec::new();
    for (result, skill) in [(&found[0], "agent-notes"), (plugin, "release-tools")] {
        let kind = result.source_kind().unwrap_or_else(|| panic!("a kind"));
        install_fixture(&runtime, &kind, skill);
        expected.push(kind);
    }
    let recorded: Vec<UpstreamSourceKind> = runtime::sources::source_statuses(&runtime)
        .unwrap_or_else(|error| panic!("{error:?}"))
        .into_iter()
        .map(|status| status.source.kind)
        .collect();
    assert_eq!(recorded.len(), 2, "{recorded:?}");
    for kind in &expected {
        assert!(recorded.contains(kind), "{kind:?} not in {recorded:?}");
    }
    let Some(UpstreamSourceKind::Git {
        url,
        path: None,
        reference: None,
    }) = recorded
        .iter()
        .find(|kind| matches!(kind, UpstreamSourceKind::Git { .. }))
    else {
        panic!("a git source at the repository root: {recorded:?}");
    };
    assert_eq!(url.as_str(), "https://github.com/acme/agent-skills");
    let Some(UpstreamSourceKind::Marketplace {
        catalog,
        plugin: plugin_name,
        location,
        ..
    }) = recorded
        .iter()
        .find(|kind| matches!(kind, UpstreamSourceKind::Marketplace { .. }))
    else {
        panic!("a marketplace plugin: {recorded:?}");
    };
    assert_eq!(catalog.url.identity(), "github.com/acme/plugins");
    assert_eq!(plugin_name.as_str(), "release-tools");
    assert_eq!(
        location.path.as_ref().map(ToString::to_string).as_deref(),
        Some("plugins/release-tools")
    );
    let market = local_results("acme-tools", catalogs(None, &[], &[marketplace]));
    let market = market
        .iter()
        .find(|result| matches!(result.kind, ResultKind::Marketplace(_)));
    assert!(market.is_some_and(|market| market.source_kind().is_none()));
    let picks = catalog_with_pick();
    let pick = &local_results("release", catalogs(Some(&picks), &[], &[]))[0];
    assert_eq!(
        pick.source_kind(),
        Some(UpstreamSourceKind::KitlingCatalog {
            entry: name("release-notes")
        })
    );
}

fn catalog_with_pick() -> Arc<Catalog> {
    catalog(&[("release-notes", "Release notes", CatalogCategory::Writing)])
}

/// A repository the page shows another way is found once: a marketplace read this session
/// or followed shows as that marketplace, and a pick's repository as the pick.
#[test]
fn a_shown_marketplace_or_pick_is_not_repeated_from_the_directory() {
    let picks = catalog_with_pick();
    let found = listed(
        vec![
            repository("acme", "plugins", "x"),
            repository("ACME", "Skills", "the picks' repository"),
            repository("acme", "other", "y"),
        ],
        catalogs(Some(&picks), &[], &[marketplace(1)]),
    );
    assert_eq!(names(&found), ["other"]);
}

/// A repository the Library already follows shows "Added" (a git source, a pick
/// from it, a plugin whose files live there); a marketplace it follows one plugin from
/// offers Open; anything else offers Install.
#[test]
fn a_followed_repository_shows_added_or_open() {
    let picks = catalog_with_pick();
    let mut git = status(None);
    git.source.kind = domain::upstream::ProposedSource::parse(
        "https://github.com/acme/agent-skills",
        None,
        Some("skills"),
    )
    .unwrap_or_else(|error| panic!("{error}"))
    .kind();
    let mut pick = status(None);
    pick.source.kind = UpstreamSourceKind::KitlingCatalog {
        entry: name("release-notes"),
    };
    let marketplace = release_marketplace();
    let mut plugin = status(None);
    plugin.source.kind = plugin_source(&marketplace, "lint");
    let mut remote = status(None);
    remote.source.kind = plugin_source(&marketplace, "remote");
    let follows = |sources: &[UpstreamSourceStatus], owner: &str, name: &str| {
        follows_repository(sources, Some(&picks), &repository(owner, name, ""))
    };
    assert_eq!(follows(&[git], "ACME", "agent-skills"), Follows::Added);
    assert_eq!(follows(&[pick.clone()], "acme", "skills"), Follows::Added);
    assert_eq!(
        follows_repository(&[pick], None, &repository("acme", "skills", "")),
        Follows::No,
        "a pick resolves through the catalog"
    );
    assert_eq!(
        follows(&[plugin], "acme", "plugins"),
        Follows::Marketplace,
        "a marketplace the Library follows a plugin from"
    );
    assert_eq!(
        follows(&[remote.clone()], "anthrop1cs", "skills"),
        Follows::Added
    );
    assert_eq!(follows(&[remote], "acme", "other"), Follows::No);
}

/// A plugin whose catalog names the catalog's own repository by another spelling (the
/// host's case, a trailing `.git`) lives in the marketplace's repository: Open, not
/// "Added". A plugin source whose catalog moved it away follows neither repository, as
/// in the marketplace's own list.
#[test]
fn a_followed_repository_compares_locations_and_skips_moved_plugins() {
    let catalog = r#"{"name": "acme-tools", "plugins": [
            {"name": "self", "source": {"source": "url",
             "url": "https://GitHub.com/acme/plugins.git"}},
            {"name": "remote", "source": {"source": "github", "repo": "other/tools"}}]}"#;
    let marketplace = Marketplace {
        catalog: harnesses::marketplace::catalog::parse_catalog(
            catalog.as_bytes(),
            "github.com/acme/plugins",
        )
        .unwrap_or_else(|error| panic!("{error}")),
        ..(*release_marketplace()).clone()
    };
    let mut own = status(None);
    own.source.kind = plugin_source(&marketplace, "self");
    assert_eq!(
        follows_repository(&[own], None, &repository("ACME", "Plugins", "")),
        Follows::Marketplace,
        "the same repository, spelled another way"
    );
    let mut moved = status(Some(crate::routes::library::sources_state::tests::check(
        None,
        Some(engine::upstream::UpdateCheckErrorKind::Moved),
    )));
    moved.source.kind = plugin_source(&marketplace, "remote");
    let sources = [moved];
    assert_eq!(
        follows_repository(&sources, None, &repository("other", "tools", "")),
        Follows::No,
        "a moved plugin's old location is not followed"
    );
    assert_eq!(
        follows_repository(&sources, None, &repository("acme", "plugins", "")),
        Follows::No,
        "nor is its marketplace, through it"
    );
}
