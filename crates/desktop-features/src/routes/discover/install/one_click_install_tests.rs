//! One-click install: how a read failure is said, what the install submits, and a plugin
//! preview read from a real Library for the controller tests.

use super::plain_refusal;
use super::{GitInstall, plugin_address, upstream_read};
use crate::routes::discover::sources::git_sheet_preview::PluginRef;
use crate::test_harness::TempLibrary;
use domain::upstream::{
    CommitId, ProposedSource, UpstreamFile, UpstreamName, UpstreamSnapshot, UpstreamSourceKind,
};
use engine::mutations::LibraryMutation;
use std::sync::Arc;

const SKILL: &str = "---\nname: release-notes\ndescription: Writes release notes.\nallowed-tools: Bash(git push:*)\n---\n# Notes\n";

fn plugin(name: &str) -> (UpstreamSourceKind, UpstreamSnapshot) {
    plugin_with(
        name,
        &[
            ("skills/notes/SKILL.md", SKILL, false),
            (
                "skills/notes/scripts/run.sh",
                "#!/bin/sh\necho notes\n",
                true,
            ),
        ],
    )
}

pub(crate) fn plugin_with(
    name: &str,
    files: &[(&str, &str, bool)],
) -> (UpstreamSourceKind, UpstreamSnapshot) {
    let parse = |url: &str, path: Option<&str>| {
        ProposedSource::parse(url, None, path).unwrap_or_else(|error| panic!("{error}"))
    };
    let kind = UpstreamSourceKind::Marketplace {
        catalog: parse("https://github.com/acme/plugins", None),
        plugin: UpstreamName::parse(name).unwrap_or_else(|error| panic!("{error}")),
        location: parse(
            "https://github.com/acme/plugins",
            Some(&format!("plugins/{name}")),
        ),
        definition: None,
    };
    let file = |path: &str, content: &str, executable: bool| UpstreamFile {
        path: path.to_owned(),
        content: content.as_bytes().to_vec(),
        executable,
    };
    let mut all = vec![file(
        ".claude-plugin/plugin.json",
        &format!(r#"{{"name": "{name}", "version": "1.0.0"}}"#),
        false,
    )];
    all.extend(
        files
            .iter()
            .map(|(path, content, executable)| file(path, content, *executable)),
    );
    let snapshot = UpstreamSnapshot::new(
        CommitId::parse(&"a".repeat(40)).unwrap_or_else(|error| panic!("{error}")),
        all,
    )
    .unwrap_or_else(|error| panic!("{error}"));
    (kind, snapshot)
}

pub(crate) fn plugin_preview(library: &TempLibrary, name: &str) -> runtime::sources::GitPreview {
    preview_of(library, plugin(name))
}

pub(crate) fn preview_of(
    library: &TempLibrary,
    plugin: (UpstreamSourceKind, UpstreamSnapshot),
) -> runtime::sources::GitPreview {
    use engine::commands::{CommandResult, LibraryCommand};
    use engine::upstream::{UpstreamAnswer, UpstreamQuery};
    let home = tempfile::tempdir().unwrap_or_else(|error| panic!("{error}"));
    let coordinator = engine::coordinator::LibraryCoordinator::new(
        engine::ids::LibraryId::from_u128(1),
        library_backend::SqliteLibraryBackend::new(
            library.path(),
            harnesses::inventory::HarnessEnvironment::for_home(home.path()),
        ),
        engine::config::CoordinatorConfig::default(),
    );
    let (kind, snapshot) = plugin;
    let generation = coordinator
        .current_generation()
        .unwrap_or_else(|error| panic!("{error}"));
    let Ok(CommandResult::Upstream { answer }) =
        coordinator.execute(LibraryCommand::ReadUpstream {
            generation,
            query: UpstreamQuery::PreviewInstall {
                kind: kind.clone(),
                snapshot: Box::new(snapshot.clone()),
                project_id: None,
            },
        })
    else {
        panic!("the plugin was not previewed");
    };
    let UpstreamAnswer::PreviewInstall(preview) = *answer else {
        panic!("not a preview");
    };
    runtime::sources::GitPreview {
        kind,
        snapshot: Arc::new(snapshot),
        skipped: Vec::new(),
        preview,
        not_imported: Vec::new(),
        lossy: Vec::new(),
    }
}

#[test]
fn one_click_submits_the_previewed_commit_with_permissions_declined() {
    let library = TempLibrary::new().unwrap_or_else(|error| panic!("{error}"));
    let mut git = plugin_preview(&library, "release-tools");
    for member in &mut git.preview.members {
        if let Ok(preview) = &mut member.preview {
            preview.project_id = Some("project-a".into());
        }
    }
    let commit = git.snapshot.commit.clone();
    let install = GitInstall {
        git,
        request: None,
        plugin: None,
    };
    let Ok((LibraryMutation::InstallFromUpstream { reviewed, .. }, replaced)) = install
        .read_install()
        .mutation(&engine::one_click::InstallChoices::default())
    else {
        panic!("an upstream install");
    };
    assert!(replaced.is_empty(), "nothing was replaced");
    assert_eq!(reviewed.commit, commit);
    assert_eq!(reviewed.project_id.as_deref(), Some("project-a"));
    for (member, previewed) in reviewed.members.iter().zip(&install.git.preview.members) {
        let asked = previewed.preview.as_ref().map_or_default(|preview| {
            preview
                .decisions
                .iter()
                .filter_map(engine::install_preview::InstallDecision::permissions_approval)
                .collect::<Vec<_>>()
        });
        assert!(member.review.allowed.is_empty());
        assert!(!asked.is_empty(), "the skill asks for a permission");
        assert_eq!(member.review.declined, asked);
        assert_eq!(member.review.project_id.as_deref(), Some("project-a"));
    }
}

#[test]
fn comma_separated_tools_are_counted_once_each() {
    let library = TempLibrary::new().unwrap_or_else(|error| panic!("{error}"));
    let skill = |name: &str, tools: &[&str]| {
        let tools = tools
            .iter()
            .map(|tool| format!("mcp__grepika__{tool}"))
            .collect::<Vec<_>>()
            .join(", ");
        format!(
            "---\nname: {name}\ndescription: {name}.\nallowed-tools: \"{tools}\"\n---\n# {name}\n"
        )
    };
    let all = [
        "search",
        "refs",
        "outline",
        "context",
        "get",
        "toc",
        "stats",
        "index",
        "diff",
        "add_workspace",
    ];
    let files = [
        ("skills/explore/SKILL.md", skill("explore", &all)),
        (
            "skills/study/SKILL.md",
            skill("study", &["search", "refs", "outline"]),
        ),
        (
            "skills/learn/SKILL.md",
            skill("learn", &["refs", "get", "diff", "search"]),
        ),
    ];
    let git = preview_of(
        &library,
        plugin_with(
            "grepika",
            &files
                .iter()
                .map(|(path, content)| (*path, content.as_str(), false))
                .collect::<Vec<_>>(),
        ),
    );
    let install = GitInstall {
        git,
        request: None,
        plugin: None,
    }
    .read_install();
    let questions = install.questions();
    let access = crate::routes::discover::install::install_questions_presenters::ToolAccess::of(
        &questions,
        Vec::new(),
    )
    .unwrap_or_else(|| panic!("the skills ask for tools"));
    assert_eq!(
        access.tools_line().as_deref(),
        Some("10 grepika tools: search, refs, outline and 7 more")
    );
    assert_eq!(
        access.all_tools(),
        "search, refs, outline, context, get, toc, stats, index, diff and add_workspace"
    );
}

#[test]
fn the_install_notice_says_what_was_added_and_replaced() {
    use super::{Replaced, added_notice};
    let skill = |name: &str| Replaced {
        resource_id: desktop_app::test_id::<domain::identifiers::ResourceId>(name),
        name: name.to_owned(),
        before: None,
        installed: None,
    };
    assert_eq!(added_notice("grepika", &[]), "Added grepika");
    assert_eq!(
        added_notice("grepika", &[skill("study")]),
        "Added grepika, study replaced"
    );
    assert_eq!(
        added_notice("grepika", &[skill("study"), skill("notes")]),
        "Added grepika, study and notes replaced"
    );
    assert_eq!(
        added_notice("grepika", &[skill("a"), skill("b"), skill("c")]),
        "Added grepika, 3 skills replaced"
    );
}

#[test]
fn upstream_reads_map_to_plain_words() -> Result<(), Box<dyn std::error::Error>> {
    use desktop_app::catalog::ReadFailure;
    use engine::install_preview::InstallRefusal;
    use runtime::git::GitError;
    use runtime::sources::SourceError;
    let address = ProposedSource::parse("https://github.com/acme/plugins", None, None)?;
    let read = |error: SourceError| upstream_read(Err(error), &address, false, true);
    assert_eq!(
        read(SourceError::NothingToAdd),
        Ok(Err(InstallRefusal::NothingToInstall))
    );
    assert_eq!(
        read(SourceError::Moved("github.com/other/tools".into())),
        Ok(Err(InstallRefusal::Refused(
            "Moved to github.com/other/tools".into()
        )))
    );
    assert_eq!(
        read(SourceError::PluginUnavailable(
            "npm package: not imported".into()
        )),
        Ok(Err(InstallRefusal::Refused("Plugin unavailable".into())))
    );
    assert_eq!(
        read(SourceError::Git(GitError::Offline {
            excerpt: String::new()
        })),
        Err(ReadFailure::Offline)
    );
    assert_eq!(
        read(SourceError::Git(GitError::Timeout(
            std::time::Duration::from_secs(60)
        ))),
        Err(ReadFailure::Failed("Took over a minute".into())),
        "the plain line the notification shows"
    );
    assert_eq!(
        read(SourceError::Git(GitError::Missing)),
        Err(ReadFailure::NeedsGit),
        "a plugin without git says it needs git"
    );
    assert_eq!(
        plain_refusal(InstallRefusal::Refused("a link: skills/x".into())),
        InstallRefusal::Refused("Couldn't add these files".into())
    );
    Ok(())
}

#[test]
fn a_plugin_address_skips_a_private_one() -> Result<(), Box<dyn std::error::Error>> {
    use std::sync::Arc;
    let marketplace = |source: &str| -> Result<_, Box<dyn std::error::Error>> {
        Ok(Arc::new(runtime::sources::Marketplace {
            source: ProposedSource::parse("https://github.com/acme/plugins", None, None)?,
            commit: domain::upstream::CommitId::parse(&"a".repeat(40))?,
            catalog: harnesses::marketplace::catalog::parse_catalog(
                format!(
                    r#"{{"name": "acme", "plugins": [
                        {{"name": "tool", "source": {{"source": "url", "url": "{source}"}}}}]}}"#
                )
                .as_bytes(),
                "github.com/acme/plugins",
            )?,
            harness: domain::harness::HarnessId::ClaudeCode,
            anonymous: false,
        }))
    };
    let address = |source: &str| -> Result<String, Box<dyn std::error::Error>> {
        Ok(plugin_address(&PluginRef {
            marketplace: marketplace(source)?,
            plugin: domain::upstream::UpstreamName::parse("tool")?,
            flags: Vec::new(),
        })
        .url
        .web_page())
    };
    assert_eq!(
        address("https://10.0.0.5/acme/tool.git")?,
        "https://github.com/acme/plugins"
    );
    assert_eq!(
        address("https://gitlab.com/other/tool.git")?,
        "https://gitlab.com/other/tool"
    );
    Ok(())
}

#[test]
fn a_failed_git_read_offers_try_again_unless_nothing_or_refused()
-> Result<(), Box<dyn std::error::Error>> {
    use desktop_app::catalog::ReadFailure;
    use engine::install_preview::InstallRefusal;
    use runtime::git::GitError;
    use runtime::sources::SourceError;
    let address = ProposedSource::parse("https://github.com/acme/skills", None, None)?;
    let read = |error: SourceError| upstream_read(Err(error), &address, false, false);
    for error in [
        GitError::AuthenticationFailed {
            excerpt: String::new(),
        },
        GitError::RepositoryNotFound {
            excerpt: String::new(),
        },
        GitError::LimitExceeded(runtime::git::Limit::FetchBytes(1)),
        GitError::TooOld {
            found: "2.0.0".into(),
            minimum: runtime::git::GitVersion {
                major: 2,
                minor: 30,
                patch: 0,
            },
        },
        GitError::ReferenceNotFound {
            excerpt: String::new(),
        },
    ] {
        assert!(
            matches!(
                read(SourceError::Git(error.clone())),
                Err(ReadFailure::Failed(_))
            ),
            "{error:?} offers Try again"
        );
    }
    assert_eq!(
        read(SourceError::Git(GitError::Missing)),
        Err(ReadFailure::NeedsGit)
    );
    assert_eq!(
        read(SourceError::NothingToAdd),
        Ok(Err(InstallRefusal::NothingToInstall))
    );
    assert!(matches!(
        read(SourceError::Git(GitError::BundleRefused("a link".into()))),
        Ok(Err(InstallRefusal::Refused(_)))
    ));
    assert_eq!(
        upstream_read(
            Err(SourceError::Git(GitError::Timeout(
                std::time::Duration::from_secs(60)
            ))),
            &address,
            true,
            false,
        ),
        Err(ReadFailure::Failed("Couldn't reach github.com".into())),
        "a proposed source names its host"
    );
    Ok(())
}

mod asking {
    use super::super::{GitInstall, InstallEnd, Replaced, nothing_after};
    use super::{plugin_preview, plugin_with, preview_of};
    use crate::shell::desktop_shell::KitlingDesktop;
    use crate::shell::sheet_dialogs::Sheet;
    use crate::test_harness::{
        TempLibrary, check, click, drawn, label_of, notice_count, open_library, redraw, select,
        settle_library,
    };
    use domain::identifiers::ResourceId;
    use gpui::{AppContext as _, Entity, VisualTestContext};

    const THEIRS: &str = "---\nname: review\ndescription: Theirs.\n---\n# Theirs\n";

    fn install(
        view: &Entity<KitlingDesktop>,
        git: runtime::sources::GitPreview,
        cx: &mut VisualTestContext,
    ) {
        install_then(view, git, nothing_after(), cx);
    }

    fn install_then(
        view: &Entity<KitlingDesktop>,
        git: runtime::sources::GitPreview,
        ended: super::super::Ended,
        cx: &mut VisualTestContext,
    ) {
        view.update_in(cx, |view, window, cx| {
            view.library.update(cx, |library, cx| {
                library.install().clone().update(cx, |flow, cx| {
                    flow.install_git(
                        &GitInstall {
                            git,
                            request: None,
                            plugin: None,
                        },
                        None,
                        ended,
                        window,
                        cx,
                    );
                });
            });
        });
        settle_library(cx);
    }

    fn asking(view: &Entity<KitlingDesktop>, cx: &VisualTestContext) -> bool {
        view.read_with(cx, |view, cx| {
            view.library
                .read(cx)
                .sheet_dialogs()
                .read(cx)
                .dialog(Sheet::InstallQuestions)
                .is_some()
        })
    }

    fn resources(
        library: &TempLibrary,
    ) -> Result<Vec<domain::resource::Resource>, Box<dyn std::error::Error>> {
        Ok(storage::library_store::LibraryStore::open(library.path())?
            .authoritative_snapshot()?
            .resources)
    }

    fn named(library: &TempLibrary, name: &str) -> Result<ResourceId, Box<dyn std::error::Error>> {
        resources(library)?
            .into_iter()
            .find(|resource| resource.name == name)
            .map(|resource| resource.id.clone())
            .ok_or_else(|| format!("no Resource named {name}").into())
    }

    fn waiting(view: &Entity<KitlingDesktop>, cx: &VisualTestContext) -> bool {
        view.read_with(cx, |view, cx| {
            view.library
                .read(cx)
                .requests()
                .read(cx)
                .has_waiting_files()
        })
    }

    #[gpui::test]
    fn the_dialog_that_asks_keeps_its_place_when_its_checkbox_is_clicked(
        cx: &mut gpui::TestAppContext,
    ) {
        check((|| {
            let library = TempLibrary::new()?;
            let git = plugin_preview(&library, "release-tools");
            let (view, cx) = open_library(cx, &library);
            install(&view, git, cx);
            let settled = |cx: &mut VisualTestContext| {
                redraw(cx);
                let sheet = crate::test_harness::topmost_sheet(cx)?;
                let size = cx
                    .cx
                    .update_window(sheet, |_, window, _| window.viewport_size())
                    .ok()?;
                Some((sheet, size))
            };
            let opened = settled(cx);
            assert!(opened.is_some(), "the dialog that asks is open");
            click("install-questions-allow", cx);
            assert!(asking(&view, cx), "the checkbox closed the dialog");
            assert_eq!(settled(cx), opened, "the dialog moved when clicked");
            Ok(())
        })());
    }

    #[gpui::test]
    fn a_source_that_asks_nothing_installs_at_once(cx: &mut gpui::TestAppContext) {
        check((|| {
            let library = TempLibrary::new()?;
            let git = preview_of(
                &library,
                plugin_with(
                    "plain",
                    &[(
                        "skills/plain/SKILL.md",
                        "---\nname: plain\ndescription: Plain.\n---\n# Plain\n",
                        false,
                    )],
                ),
            );
            let (view, cx) = open_library(cx, &library);
            install(&view, git, cx);
            assert!(!asking(&view, cx), "nothing to decide, so no dialog");
            named(&library, "plain")?;
            Ok(())
        })());
    }

    #[gpui::test]
    fn allow_delivers_the_permissions_and_nothing_waits(cx: &mut gpui::TestAppContext) {
        check((|| {
            let library = TempLibrary::new()?;
            let git = plugin_preview(&library, "release-tools");
            let (view, cx) = open_library(cx, &library);
            install(&view, git, cx);
            assert!(asking(&view, cx), "a permission asks");
            assert!(
                resources(&library)?.is_empty(),
                "nothing installs before Add"
            );
            assert_eq!(
                label_of("install-questions-subtitle", cx).as_deref(),
                Some("acme/plugins: 1 plugin, 1 item")
            );
            assert_eq!(
                label_of("install-questions-permissions-heading", cx).as_deref(),
                Some(crate::routes::discover::install::install_questions_presenters::TOOL_ACCESS)
            );
            assert_eq!(
                label_of("install-questions-tools", cx).as_deref(),
                Some("1 tool: Bash(git push:*)")
            );
            assert!(
                !drawn("install-questions-show-all", cx),
                "one tool needs no Show all"
            );
            assert_eq!(
                label_of("install-questions-allow", cx).as_deref(),
                Some("Let it run without asking"),
                "the checkbox is named by its label"
            );
            click("install-questions-allow", cx);
            settle_library(cx);
            click("install-questions-add", cx);
            settle_library(cx);
            assert!(!asking(&view, cx), "Add closes the dialog");
            let resource_id = named(&library, "release-notes")?;
            let store = storage::library_store::LibraryStore::open(library.path())?;
            assert_eq!(
                store.file_approvals(resource_id.as_str())?.iter().count(),
                1
            );
            assert!(store.file_declines(resource_id.as_str())?.is_empty());
            assert!(!waiting(&view, cx), "nothing waits");
            Ok(())
        })());
    }

    #[gpui::test]
    fn allow_off_installs_without_and_the_resource_page_allows_later(
        cx: &mut gpui::TestAppContext,
    ) {
        check((|| {
            let library = TempLibrary::new()?;
            let git = plugin_preview(&library, "release-tools");
            let (view, cx) = open_library(cx, &library);
            install(&view, git, cx);
            click("install-questions-add", cx);
            settle_library(cx);
            let resource_id = named(&library, "release-notes")?;
            let store = || storage::library_store::LibraryStore::open(library.path());
            assert_eq!(store()?.file_declines(resource_id.as_str())?.len(), 1);
            assert_eq!(
                store()?
                    .file_approvals(resource_id.as_str())?
                    .iter()
                    .count(),
                0
            );
            assert!(!waiting(&view, cx), "nothing waits");

            let collection = view.read_with(cx, crate::test_harness::collection_pane);
            collection.update(cx, |_, cx| {
                cx.emit(
                    crate::routes::library::library_collection_view::ResourceCollectionEvent::Select {
                        resource_id: resource_id.clone(),
                    },
                );
            });
            settle_library(cx);
            assert_eq!(
                label_of("resource-declined-permissions", cx).as_deref(),
                Some(crate::routes::resources::resource_presenters::ASKS_BEFORE_RUNNING)
            );
            assert_eq!(
                label_of("resource-declined-permissions-allow", cx).as_deref(),
                Some("Allow its tool permissions")
            );
            click("resource-declined-permissions-allow", cx);
            settle_library(cx);
            assert_eq!(
                store()?
                    .file_approvals(resource_id.as_str())?
                    .iter()
                    .count(),
                1
            );
            assert!(store()?.file_declines(resource_id.as_str())?.is_empty());
            assert!(!drawn("resource-declined-permissions", cx), "the line goes");
            Ok(())
        })());
    }

    #[gpui::test]
    fn cancel_installs_nothing_and_ends_the_install_as_cancelled(cx: &mut gpui::TestAppContext) {
        check((|| {
            let library = TempLibrary::new()?;
            let (view, cx) = open_library(cx, &library);
            for cancel in ["click", "escape"] {
                let git = plugin_preview(&library, "release-tools");
                let ended = std::rc::Rc::new(std::cell::RefCell::new(None));
                let heard = std::rc::Rc::clone(&ended);
                install_then(
                    &view,
                    git,
                    super::super::Ended::notify(move |_, end, _, _| {
                        *heard.borrow_mut() = Some(end.clone());
                    }),
                    cx,
                );
                assert_eq!(*ended.borrow(), None, "the install waits for an answer");
                if cancel == "click" {
                    click("install-questions-cancel", cx);
                } else {
                    cx.simulate_keystrokes("escape");
                }
                settle_library(cx);
                assert!(!asking(&view, cx), "{cancel} closes the dialog");
                assert_eq!(
                    *ended.borrow(),
                    Some(InstallEnd::Cancelled),
                    "{cancel} ends it as cancelled"
                );
                assert!(resources(&library)?.is_empty());
            }
            Ok(())
        })());
    }

    #[gpui::test]
    fn many_questions_keep_add_and_cancel_in_view(cx: &mut gpui::TestAppContext) {
        check((|| {
            let library = TempLibrary::new()?;
            let names = (0..20)
                .map(|index| format!("review-{index}"))
                .collect::<Vec<_>>();
            for name in &names {
                library.create_skill(name, "# Mine\n")?;
            }
            let skills = names
                .iter()
                .map(|name| {
                    (
                        format!("skills/{name}/SKILL.md"),
                        format!(
                            "---\nname: {name}\ndescription: Theirs.\nallowed-tools: Read, Grep, Glob, Edit, Write, Bash({name}:*)\n---\n# Theirs\n"
                        ),
                    )
                })
                .collect::<Vec<_>>();
            let files = skills
                .iter()
                .map(|(path, content)| (path.as_str(), content.as_str(), false))
                .collect::<Vec<_>>();
            let git = preview_of(&library, plugin_with("review-kit", &files));
            let (view, cx) = open_library(cx, &library);
            let viewport = gpui::size(gpui::px(720.), gpui::px(642.));
            cx.simulate_resize(viewport);
            install(&view, git, cx);
            assert!(asking(&view, cx), "the taken names ask");
            let sheet =
                crate::test_harness::topmost_sheet(cx).ok_or("the dialog that asks is painted")?;
            redraw(cx);
            let sheet_size = cx
                .cx
                .update_window(sheet, |_, window, _| window.viewport_size())
                .map_err(|error| format!("sheet viewport: {error}"))?;
            assert!(
                sheet_size.height <= viewport.height && sheet_size.width <= viewport.width,
                "the sheet fits the window: {sheet_size:?} in {viewport:?}"
            );
            for id in ["install-questions-add", "install-questions-cancel"] {
                let button = cx
                    .cx
                    .update_window(sheet, |_, window, _| {
                        desktop_ui::rendered_node(window, id).bounds()
                    })
                    .map_err(|error| format!("sheet button {id}: {error}"))?;
                assert!(
                    button.origin.y >= gpui::px(0.) && button.bottom() <= sheet_size.height,
                    "{id} is inside the sheet: {button:?} in {sheet_size:?}"
                );
                assert!(
                    button.right() <= sheet_size.width,
                    "{id} fits horizontally in the sheet: {button:?} in {sheet_size:?}"
                );
            }
            click("install-questions-add", cx);
            settle_library(cx);
            assert!(
                !asking(&view, cx),
                "Add, in view, is pressed and closes the dialog"
            );
            Ok(())
        })());
    }

    fn clashing(
        library: &TempLibrary,
    ) -> Result<(ResourceId, runtime::sources::GitPreview), Box<dyn std::error::Error>> {
        let mine = library.create_skill("review", "# Mine\n")?;
        let git = preview_of(
            library,
            plugin_with("review-kit", &[("skills/review/SKILL.md", THEIRS, false)]),
        );
        Ok((mine, git))
    }

    #[gpui::test]
    fn replace_replaces_the_skill_with_the_incoming_files(cx: &mut gpui::TestAppContext) {
        check((|| {
            let library = TempLibrary::new()?;
            let (mine, git) = clashing(&library)?;
            let (view, cx) = open_library(cx, &library);
            install(&view, git, cx);
            assert!(asking(&view, cx), "a taken name asks");
            assert_eq!(
                label_of("install-questions-names-heading", cx).as_deref(),
                Some("You already have a skill with this name")
            );
            assert_eq!(
                label_of(("install-questions-clash", 0usize), cx).as_deref(),
                Some("review"),
                "the Keep yours and Replace pair is named by the skill"
            );
            assert_eq!(
                label_of("install-questions-replace-note", cx).as_deref(),
                Some("Replace keeps your version in the skill's history, so you can go back.")
            );
            click(("install-questions-clash-option", 2usize), cx);
            settle_library(cx);
            click("install-questions-add", cx);
            settle_library(cx);
            let all = resources(&library)?;
            assert_eq!(
                all.len(),
                1,
                "{:?}",
                all.iter().map(|r| &r.name).collect::<Vec<_>>()
            );
            assert_eq!(all[0].name, "review");
            assert_eq!(
                all[0].id, mine,
                "the Library's own skill is replaced, not deleted"
            );
            assert!(all[0].entrypoint_content.contains("Theirs"));
            assert!(!waiting(&view, cx));
            assert_eq!(notice_count(cx), 1, "one notification");
            Ok(())
        })());
    }

    fn replace_mine(
        view: &Entity<KitlingDesktop>,
        git: runtime::sources::GitPreview,
        cx: &mut VisualTestContext,
    ) -> Result<Vec<Replaced>, Box<dyn std::error::Error>> {
        let heard = std::rc::Rc::new(std::cell::RefCell::new(None));
        let ends = std::rc::Rc::clone(&heard);
        install_then(
            view,
            git,
            super::super::Ended::inline(move |_, end, _, _| {
                *ends.borrow_mut() = Some(end.clone());
            }),
            cx,
        );
        click(("install-questions-clash-option", 2usize), cx);
        settle_library(cx);
        click("install-questions-add", cx);
        settle_library(cx);
        match heard.borrow_mut().take() {
            Some(InstallEnd::Installed { replaced, .. }) => Ok(replaced),
            other => Err(format!("the install ended as {other:?}").into()),
        }
    }

    fn undo(
        view: &Entity<KitlingDesktop>,
        replaced: Vec<Replaced>,
        cx: &mut VisualTestContext,
    ) -> Option<Result<(), super::super::UndoLeft>> {
        let undone = std::rc::Rc::new(std::cell::RefCell::new(None));
        let result = std::rc::Rc::clone(&undone);
        view.update_in(cx, |view, window, cx| {
            view.library.update(cx, |library, cx| {
                library.install().clone().update(cx, |flow, cx| {
                    flow.undo_replace(
                        replaced,
                        Box::new(move |_, done, _, _| *result.borrow_mut() = Some(done)),
                        window,
                        cx,
                    );
                });
            });
        });
        settle_library(cx);
        undone.borrow_mut().take()
    }

    fn content(
        library: &TempLibrary,
        resource_id: &ResourceId,
    ) -> Result<String, Box<dyn std::error::Error>> {
        resources(library)?
            .into_iter()
            .find(|resource| resource.id == *resource_id)
            .map(|resource| resource.entrypoint_content.clone())
            .ok_or_else(|| "no such Resource".into())
    }

    fn updates_of(
        view: &Entity<KitlingDesktop>,
        resource_id: &ResourceId,
        cx: &VisualTestContext,
    ) -> Option<engine::upstream::FollowState> {
        view.read_with(cx, |view, cx| {
            view.library
                .read(cx)
                .sources()
                .read(cx)
                .for_resource(resource_id)
                .and_then(|status| status.updates_of(resource_id))
        })
    }

    fn show_updates(
        view: &Entity<KitlingDesktop>,
        resource_id: &ResourceId,
        updates: engine::upstream::FollowState,
        cx: &mut VisualTestContext,
    ) {
        let sources = view.read_with(cx, |view, cx| view.library.read(cx).sources().clone());
        sources.update(cx, |sources, cx| {
            let mut statuses = sources.statuses().to_vec();
            for status in &mut statuses {
                for member in &mut status.members {
                    if member.resource_id == *resource_id {
                        member.updates = updates;
                    }
                }
            }
            sources.receive(Ok(statuses), cx);
        });
        cx.run_until_parked();
    }

    fn heading_focused(cx: &mut VisualTestContext) -> bool {
        redraw(cx);
        cx.update(|window, _| {
            desktop_ui::rendered_node(window, "resource-name").focused() == Some(true)
        })
    }

    #[gpui::test]
    fn undo_replace_puts_back_every_skill_that_still_can_go_back(cx: &mut gpui::TestAppContext) {
        check((|| {
            let library = TempLibrary::new()?;
            let mut replaced = Vec::new();
            for name in ["first", "second", "third"] {
                let resource_id = library.create_skill(name, "# Mine\n")?;
                let before = library.head(&resource_id)?;
                library.update_skill(&resource_id, name, "# Theirs\n", &before)?;
                replaced.push(Replaced {
                    installed: Some(library.head(&resource_id)?),
                    before: Some(before),
                    name: name.to_owned(),
                    resource_id,
                });
            }
            let changed = replaced[1].clone();
            library.update_skill(
                &changed.resource_id,
                "second",
                "# Later\n",
                &library.head(&changed.resource_id)?,
            )?;
            let (view, cx) = open_library(cx, &library);

            assert_eq!(
                undo(&view, replaced.clone(), cx),
                Some(Err(super::super::UndoLeft {
                    refused: super::super::UndoRefused::ChangedSince(changed.resource_id.clone()),
                    replaced: vec![changed.clone()],
                }))
            );
            assert!(content(&library, &replaced[0].resource_id)?.contains("Mine"));
            assert!(content(&library, &changed.resource_id)?.contains("Later"));
            assert!(content(&library, &replaced[2].resource_id)?.contains("Mine"));
            Ok(())
        })());
    }

    #[gpui::test]
    fn undo_replace_after_a_later_change_leaves_it(cx: &mut gpui::TestAppContext) {
        check((|| {
            let library = TempLibrary::new()?;
            let (mine, git) = clashing(&library)?;
            let mine_head = library.head(&mine)?;
            let (view, cx) = open_library(cx, &library);
            let replaced = replace_mine(&view, git, cx)?;
            let installed = library.head(&mine)?;
            assert_eq!(
                replaced
                    .iter()
                    .map(|skill| (skill.before.clone(), skill.installed.clone()))
                    .collect::<Vec<_>>(),
                vec![(Some(mine_head), Some(installed.clone()))],
                "the versions are read inside the install"
            );
            library.update_skill(&mine, "review", "# Later\n", &installed)?;
            settle_library(cx);
            assert_eq!(
                undo(&view, replaced.clone(), cx),
                Some(Err(super::super::UndoLeft {
                    refused: super::super::UndoRefused::ChangedSince(mine.clone()),
                    replaced,
                }))
            );
            let now = content(&library, &mine)?;
            assert!(now.contains("Later"), "the later change stays: {now}");
            Ok(())
        })());
    }

    #[gpui::test]
    fn undo_of_an_automatic_update_restores_the_captured_version_and_pauses(
        cx: &mut gpui::TestAppContext,
    ) {
        check((|| {
            let library = TempLibrary::new()?;
            let (mine, git) = clashing(&library)?;
            let (view, cx) = open_library(cx, &library);
            replace_mine(&view, git, cx)?;
            let previous = library.head(&mine)?;
            library.update_skill(&mine, "review", "# Theirs, newer\n", &previous)?;
            let updated = library.head(&mine)?;
            settle_library(cx);
            let changes = view.read_with(cx, |view, cx| view.library.read(cx).changes().clone());
            changes.update(cx, |_, cx| {
                crate::routes::library::library_changes::LibraryChanges::receive_applied_updates(
                    &[desktop_app::supervisor::sources::AppliedUpdate {
                        source: crate::routes::library::library_changes::tests::source_named(
                            "acme/plugins",
                        ),
                        member: runtime::sources::UpdatedMember {
                            resource_id: mine.clone(),
                            name: "review".to_owned(),
                            previous_revision_id: previous,
                            revision_id: updated,
                        },
                    }],
                    cx,
                );
            });
            settle_library(cx);
            assert_eq!(
                label_of("change-notice-undo", cx).as_deref(),
                Some("Undo: review updated from acme/plugins")
            );
            click("change-notice-undo", cx);
            settle_library(cx);
            assert!(content(&library, &mine)?.contains("Theirs"));
            assert!(!content(&library, &mine)?.contains("newer"));
            assert_eq!(
                updates_of(&view, &mine, cx),
                Some(engine::upstream::FollowState::Paused(
                    engine::upstream::PauseReason::WentBack
                )),
                "going back pauses the skill's updates"
            );
            assert_eq!(
                label_of("restore-resume-updates", cx).as_deref(),
                Some(crate::routes::discover::sources::source_presenters::RESUME_UPDATES)
            );
            Ok(())
        })());
    }

    #[gpui::test]
    fn resume_updates_on_the_banner_resumes_them(cx: &mut gpui::TestAppContext) {
        check((|| {
            let library = TempLibrary::new()?;
            let (mine, git) = clashing(&library)?;
            let (view, cx) = open_library(cx, &library);
            let replaced = replace_mine(&view, git, cx)?;
            assert_eq!(undo(&view, replaced, cx), Some(Ok(())));
            select(&view, &mine, cx);
            assert_eq!(
                updates_of(&view, &mine, cx),
                Some(engine::upstream::FollowState::Paused(
                    engine::upstream::PauseReason::WentBack
                ))
            );
            click("resource-follow-banner-resume", cx);
            settle_library(cx);
            assert_eq!(
                updates_of(&view, &mine, cx),
                Some(engine::upstream::FollowState::Following)
            );
            assert!(!drawn("resource-follow-banner", cx));
            assert!(heading_focused(cx), "focus moves to the details heading");
            Ok(())
        })());
    }

    #[gpui::test]
    fn use_update_on_the_banner_takes_the_source_version(cx: &mut gpui::TestAppContext) {
        check((|| {
            let library = TempLibrary::new()?;
            let (mine, git) = clashing(&library)?;
            let (view, cx) = open_library(cx, &library);
            replace_mine(&view, git, cx)?;
            let head = library.head(&mine)?;
            library.update_skill(&mine, "review", "# Edited\n", &head)?;
            settle_library(cx);
            select(&view, &mine, cx);
            show_updates(
                &view,
                &mine,
                engine::upstream::FollowState::UpdateWaiting(
                    engine::upstream::WaitingBecause::Edited,
                ),
                cx,
            );
            click("resource-follow-banner-use-update", cx);
            settle_library(cx);
            assert!(content(&library, &mine)?.contains("Theirs"));
            assert_eq!(
                updates_of(&view, &mine, cx),
                Some(engine::upstream::FollowState::Following)
            );
            assert!(!drawn("resource-follow-banner", cx));
            assert!(heading_focused(cx), "focus moves to the details heading");
            Ok(())
        })());
    }

    #[gpui::test]
    fn setup_installs_end_in_place_and_undo_replace_puts_yours_back(cx: &mut gpui::TestAppContext) {
        check((|| {
            let library = TempLibrary::new()?;
            let (mine, git) = clashing(&library)?;
            let mine_head = library.head(&mine)?;
            let (view, cx) = open_library(cx, &library);
            let source = domain::upstream::ProposedSource::parse(
                "https://github.com/acme/plugins",
                None,
                None,
            )?;
            let heard = std::rc::Rc::new(std::cell::RefCell::new(None));
            let ends = std::rc::Rc::clone(&heard);
            view.update_in(cx, |view, window, cx| {
                view.library.update(cx, |library, cx| {
                    library.discover().clone().update(cx, |flow, cx| {
                        flow.install_setup_repository(
                            git,
                            &source,
                            desktop_app::supervisor::sources::FetchAuthority::User,
                            Box::new(move |end, _| *ends.borrow_mut() = Some(end)),
                            window,
                            cx,
                        );
                    });
                });
            });
            settle_library(cx);
            click(("install-questions-clash-option", 2usize), cx);
            settle_library(cx);
            click("install-questions-add", cx);
            settle_library(cx);
            let replaced = vec![Replaced {
                resource_id: mine.clone(),
                name: "review".to_owned(),
                before: Some(mine_head),
                installed: Some(library.head(&mine)?),
            }];
            assert_eq!(
                heard.borrow_mut().take(),
                Some(vec![InstallEnd::Installed {
                    whole: true,
                    items: 1,
                    replaced: replaced.clone(),
                }])
            );
            assert_eq!(notice_count(cx), 0, "nothing leads out of Setup");

            let undone = std::rc::Rc::new(std::cell::RefCell::new(None));
            let result = std::rc::Rc::clone(&undone);
            view.update_in(cx, |view, window, cx| {
                view.library.update(cx, |library, cx| {
                    library.install().clone().update(cx, |flow, cx| {
                        flow.undo_replace(
                            replaced,
                            Box::new(move |_, done, _, _| *result.borrow_mut() = Some(done)),
                            window,
                            cx,
                        );
                    });
                });
            });
            settle_library(cx);
            assert_eq!(undone.borrow_mut().take(), Some(Ok(())));
            let all = resources(&library)?;
            assert_eq!(all.len(), 1);
            assert_eq!(all[0].id, mine);
            assert!(
                all[0].entrypoint_content.contains("Mine"),
                "{}",
                all[0].entrypoint_content
            );
            assert_eq!(notice_count(cx), 0);
            Ok(())
        })());
    }

    #[gpui::test]
    fn a_setup_install_closed_is_said_in_place(cx: &mut gpui::TestAppContext) {
        check((|| {
            let library = TempLibrary::new()?;
            let git = plugin_preview(&library, "release-tools");
            let (view, cx) = open_library(cx, &library);
            let source = domain::upstream::ProposedSource::parse(
                "https://github.com/acme/plugins",
                None,
                None,
            )?;
            let heard = std::rc::Rc::new(std::cell::RefCell::new(None));
            let ends = std::rc::Rc::clone(&heard);
            view.update_in(cx, |view, window, cx| {
                view.library.update(cx, |library, cx| {
                    library.discover().clone().update(cx, |flow, cx| {
                        flow.install_setup_repository(
                            git,
                            &source,
                            desktop_app::supervisor::sources::FetchAuthority::User,
                            Box::new(move |end, _| *ends.borrow_mut() = Some(end)),
                            window,
                            cx,
                        );
                    });
                });
            });
            settle_library(cx);
            click("install-questions-cancel", cx);
            settle_library(cx);
            assert_eq!(heard.borrow_mut().take(), Some(vec![InstallEnd::Cancelled]));
            assert_eq!(notice_count(cx), 0);
            Ok(())
        })());
    }

    #[gpui::test]
    fn a_name_nobody_was_asked_about_is_added_under_a_longer_one(cx: &mut gpui::TestAppContext) {
        check((|| {
            let library = TempLibrary::new()?;
            let (mine, git) = clashing(&library)?;
            let (view, cx) = open_library(cx, &library);
            view.update_in(cx, |view, window, cx| {
                view.library.update(cx, |library, cx| {
                    let install = GitInstall {
                        git,
                        request: None,
                        plugin: None,
                    }
                    .read_install();
                    library.install().clone().update(cx, |flow, cx| {
                        flow.install_with_choices(
                            install,
                            &engine::one_click::InstallChoices::default(),
                            None,
                            nothing_after(),
                            window,
                            cx,
                        );
                    });
                });
            });
            settle_library(cx);
            let all = resources(&library)?;
            assert_eq!(all.len(), 2);
            let kept = all
                .iter()
                .find(|resource| resource.id == mine)
                .ok_or("the person's own item stays")?;
            assert!(
                kept.entrypoint_content.contains("Mine"),
                "theirs never replaces it"
            );
            Ok(())
        })());
    }

    #[gpui::test]
    fn keep_yours_leaves_the_library_as_it_was(cx: &mut gpui::TestAppContext) {
        check((|| {
            let library = TempLibrary::new()?;
            let (mine, git) = clashing(&library)?;
            let (view, cx) = open_library(cx, &library);
            install(&view, git, cx);
            click(("install-questions-clash-option", 1usize), cx);
            settle_library(cx);
            click("install-questions-add", cx);
            settle_library(cx);
            let all = resources(&library)?;
            assert_eq!(all.len(), 1);
            assert_eq!(all[0].id, mine);
            assert!(all[0].entrypoint_content.contains("Mine"));
            assert!(!waiting(&view, cx));
            Ok(())
        })());
    }
}

#[test]
fn only_a_name_answered_replace_is_reported_as_replaced() {
    let library = TempLibrary::new().unwrap_or_else(|error| panic!("{error}"));
    let mut git = plugin_preview(&library, "release-tools");
    let mine = domain::identifiers::ResourceId::try_new("resource-mine")
        .unwrap_or_else(|error| panic!("{error}"));
    for member in &mut git.preview.members {
        if let Ok(preview) = &mut member.preview {
            preview.name_taken = true;
            preview.same_files = true;
            preview.linkable = None;
            preview.replaceable = Some(Ok(mine.clone()));
        }
    }
    let path = git.preview.members[0].upstream_path.clone();
    let install = GitInstall {
        git,
        request: None,
        plugin: None,
    };
    let read = install.read_install();
    let Ok((LibraryMutation::InstallFromUpstream { reviewed, .. }, replaced)) =
        read.mutation(&engine::one_click::InstallChoices::default())
    else {
        panic!("an upstream install");
    };
    assert_eq!(
        reviewed.members[0].choice,
        engine::upstream::MemberChoice::Replace(mine.clone()),
        "it is taken over"
    );
    assert!(
        replaced.is_empty(),
        "nothing of theirs is reported replaced"
    );

    let answered = engine::one_click::InstallChoices {
        names: [(path, engine::one_click::NameAnswer::Replace)].into(),
        ..engine::one_click::InstallChoices::default()
    };
    let Ok((_, replaced)) = read.mutation(&answered) else {
        panic!("an upstream install");
    };
    assert_eq!(
        replaced
            .iter()
            .map(|replaced| replaced.resource_id.clone())
            .collect::<Vec<_>>(),
        [mine],
        "an answered Replace is reported"
    );
}

#[gpui::test]
fn try_again_can_start_the_install_again_through_the_library(cx: &mut gpui::TestAppContext) {
    use crate::test_harness::{open_library, settle};
    use std::cell::Cell;
    use std::rc::Rc;
    let library = TempLibrary::new().unwrap_or_else(|error| panic!("{error}"));
    let (view, cx) = open_library(cx, &library);
    let controller = view.read_with(cx, |view, _| view.library.clone());
    let install = controller.read_with(cx, |controller, _| controller.install().clone());
    let retried = Rc::new(Cell::new(0));
    let retry: super::Retry = {
        let controller = controller.downgrade();
        let retried = Rc::clone(&retried);
        Rc::new(move |_, cx| {
            let _ = controller.update(cx, |controller, cx| {
                controller
                    .install()
                    .update(cx, |_, _| retried.set(retried.get() + 1));
            });
        })
    };
    cx.update(|window, cx| {
        install.update(cx, |_, cx| {
            super::InstallFlow::install_failed(
                "acme",
                "Could not install".to_owned(),
                Some(retry),
                window,
                cx,
            );
        });
    });
    settle(cx);
    let center = cx.update(|window, _| {
        let again = desktop_ui::rendered_node(window, "install-try-again");
        assert_eq!(again.role(), Some(gpui::Role::Button));
        again.bounds().center()
    });
    cx.simulate_click(center, gpui::Modifiers::none());
    settle(cx);
    assert_eq!(retried.get(), 1, "the retry ran once");
}
