//! One-click install: how a read failure is said, what the install submits, and a plugin
//! preview read from a real Library for the controller tests.

use super::plain_refusal;
use super::{GitInstall, plugin_address, upstream_read};
use crate::routes::library::git_sheet_preview::PluginRef;
use crate::test_harness::TempLibrary;
use domain::upstream::{
    CommitId, ProposedSource, UpstreamFile, UpstreamName, UpstreamSnapshot, UpstreamSourceKind,
};
use engine::mutations::LibraryMutation;
use std::sync::Arc;

const SKILL: &str = "---\nname: release-notes\ndescription: Writes release notes.\nallowed-tools: Bash(git push:*)\n---\n# Notes\n";

/// The plugin `name` of `github.com/acme/plugins`, holding one skill with a script and a
/// permission field.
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

/// The plugin `name` of `github.com/acme/plugins`, holding `files` (path, content,
/// executable) beside its manifest.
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

/// The plugin `name` previewed by `library` itself, as a fetch would hand it over.
pub(crate) fn plugin_preview(library: &TempLibrary, name: &str) -> runtime::sources::GitPreview {
    preview_of(library, plugin(name))
}

/// `plugin` previewed by `library` itself, as a fetch would hand it over.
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

/// The install submits the previewed commit into the scope the preview was read for, with every
/// permission declined by default (Allow off), so nothing waits and nothing is allowed.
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
        let asked = previewed
            .preview
            .as_ref()
            .map(|preview| {
                preview
                    .decisions
                    .iter()
                    .filter_map(engine::install_preview::InstallDecision::permissions_approval)
                    .collect::<Vec<_>>()
            })
            .unwrap_or_default();
        assert!(member.review.allowed.is_empty());
        assert!(!asked.is_empty(), "the skill asks for a permission");
        assert_eq!(member.review.declined, asked);
        assert_eq!(member.review.project_id.as_deref(), Some("project-a"));
    }
}

/// The real case: each skill of a plugin lists its tools in one comma-separated
/// `allowed-tools` string, longer than the shortened display value, and the skills overlap.
/// The dialog counts and names each distinct tool once, by its server.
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
    let access = crate::routes::library::install_questions_presenters::ToolAccess::of(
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

/// The one notification of an install says it was added and which of the person's own it
/// replaced; it never asks for an OK.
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
        "Added grepika · study replaced"
    );
    assert_eq!(
        added_notice("grepika", &[skill("study"), skill("notes")]),
        "Added grepika · study and notes replaced"
    );
    assert_eq!(
        added_notice("grepika", &[skill("a"), skill("b"), skill("c")]),
        "Added grepika · 3 skills replaced"
    );
}

/// A git source or plugin that could not be read shows plain words, never the engine's or
/// git's own text: nothing to install is the empty state, a plugin moved or unavailable is
/// refused with its reason, offline and a timeout can be read again.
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

/// A plugin's failure never names a page on the user's own network that a catalog chose: a
/// plugin at a private address is named by its marketplace instead.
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

/// A git source that could not be read offers Try again for every failure but nothing to add
/// and refused files, and says when git is missing. A proposed source that cannot be reached
/// names its host.
#[test]
fn git_reads_keep_try_again() -> Result<(), Box<dyn std::error::Error>> {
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

/// Adding a source: the dialog that asks, driven through the whole shell on a real Library.
mod asking {
    use super::super::{GitInstall, InstallEnd, Replaced, nothing_after};
    use super::{plugin_preview, plugin_with, preview_of};
    use crate::routes::library::sheet_dialogs::Sheet;
    use crate::shell::desktop_shell::KitlingDesktop;
    use crate::test_harness::{TempLibrary, open_library, settle_library};
    use domain::identifiers::ResourceId;
    use gpui::{ElementId, Entity, VisualTestContext};

    type TestResult = Result<(), Box<dyn std::error::Error>>;

    fn check(result: TestResult) {
        if let Err(error) = result {
            panic!("{error}");
        }
    }

    /// The skill `review` a plugin brings, with other files than the Library's own.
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
                library.install_git(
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
        settle_library(cx);
    }

    /// Whether the dialog that asks is open.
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

    fn label(cx: &mut VisualTestContext, id: impl Into<ElementId>) -> Option<String> {
        let id = id.into();
        cx.update(|window, cx| {
            window.refresh();
            window.draw(cx).clear(cx);
            desktop_ui::rendered_node(window, id)
                .label()
                .map(str::to_owned)
        })
    }

    fn drawn(cx: &mut VisualTestContext, id: &str) -> bool {
        cx.update(|window, cx| {
            window.refresh();
            window.draw(cx).clear(cx);
            let id = ElementId::from(gpui::SharedString::from(id.to_owned()));
            gpui_base::test_support::snapshots(window)
                .iter()
                .any(|node| node.path().contains(&id))
        })
    }

    fn click(cx: &mut VisualTestContext, id: impl Into<ElementId>) {
        let id = id.into();
        let bounds = cx.update(|window, cx| {
            window.refresh();
            window.draw(cx).clear(cx);
            desktop_ui::rendered_node(window, id).bounds()
        });
        cx.simulate_click(bounds.center(), gpui::Modifiers::default());
        settle_library(cx);
    }

    /// How many notifications the window shows.
    fn notices(cx: &mut VisualTestContext) -> usize {
        cx.update(|window, cx| {
            gpui_component::Root::read(window, cx)
                .notification
                .read(cx)
                .notifications()
                .len()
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

    /// Whether any Resource's permissions wait on it after the install.
    fn waiting(view: &Entity<KitlingDesktop>, cx: &VisualTestContext) -> bool {
        view.read_with(cx, |view, cx| {
            view.library
                .read(cx)
                .requests()
                .read(cx)
                .has_waiting_files()
        })
    }

    /// The dialog that asks stands still once it is open. Its entrance animation runs on real
    /// time, and a test window redraws between a click's press and release, so a dialog still
    /// sliding moves out from under the click on a busy machine and the click is lost.
    #[gpui::test]
    fn the_dialog_that_asks_stands_still_while_it_is_clicked(cx: &mut gpui::TestAppContext) {
        check((|| {
            let library = TempLibrary::new()?;
            let git = plugin_preview(&library, "release-tools");
            let (view, cx) = open_library(cx, &library);
            install(&view, git, cx);
            let surface = |cx: &mut VisualTestContext| {
                cx.update(|window, cx| {
                    window.refresh();
                    window.draw(cx).clear(cx);
                });
                cx.debug_bounds("dialog-0")
            };
            let opened = surface(cx);
            assert!(opened.is_some(), "the dialog that asks is open");
            std::thread::sleep(std::time::Duration::from_millis(100));
            assert_eq!(surface(cx), opened, "the dialog moved while open");
            Ok(())
        })());
    }

    /// A source with no permission and no taken name installs in one click: no dialog.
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

    /// Allow on: the permission field is delivered, and nothing waits on the skill.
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
                label(cx, "install-questions-subtitle").as_deref(),
                Some("acme/plugins · 1 plugin · 1 item")
            );
            assert_eq!(
                label(cx, "install-questions-permissions-heading").as_deref(),
                Some("Tool access")
            );
            assert_eq!(
                label(cx, "install-questions-tools").as_deref(),
                Some("1 tool: Bash(git push:*)")
            );
            assert!(
                !drawn(cx, "install-questions-show-all"),
                "one tool needs no Show all"
            );
            assert_eq!(
                label(cx, "install-questions-allow").as_deref(),
                Some("Let it run without asking"),
                "the checkbox is named by its label"
            );
            click(cx, "install-questions-allow");
            click(cx, "install-questions-add");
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

    /// Allow off: the skill installs without its permissions and nothing waits; its page offers
    /// Allow, which delivers them, and the line goes.
    #[gpui::test]
    fn allow_off_installs_without_and_the_resource_page_allows_later(
        cx: &mut gpui::TestAppContext,
    ) {
        check((|| {
            let library = TempLibrary::new()?;
            let git = plugin_preview(&library, "release-tools");
            let (view, cx) = open_library(cx, &library);
            install(&view, git, cx);
            click(cx, "install-questions-add");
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
                label(cx, "resource-declined-permissions").as_deref(),
                Some("Runs without its tool permissions")
            );
            assert_eq!(
                label(cx, "resource-declined-permissions-allow").as_deref(),
                Some("Allow its tool permissions")
            );
            click(cx, "resource-declined-permissions-allow");
            assert_eq!(
                store()?
                    .file_approvals(resource_id.as_str())?
                    .iter()
                    .count(),
                1
            );
            assert!(store()?.file_declines(resource_id.as_str())?.is_empty());
            assert!(!drawn(cx, "resource-declined-permissions"), "the line goes");
            Ok(())
        })());
    }

    /// Cancel and Escape install nothing, and the install ends as cancelled, so a queue of
    /// installs (Setup's plugins) moves on to the next.
    #[gpui::test]
    fn cancel_installs_nothing(cx: &mut gpui::TestAppContext) {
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
                    click(cx, "install-questions-cancel");
                } else {
                    cx.simulate_keystrokes("escape");
                    settle_library(cx);
                }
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

    /// A dialog with many taken names and tools, taller than a small window, keeps Add and
    /// Cancel in view: they sit in the dialog's footer, inside the window and the dialog, while
    /// the questions scroll.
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
            let bounds = |cx: &mut VisualTestContext, id: &'static str| {
                cx.update(|window, cx| {
                    window.refresh();
                    window.draw(cx).clear(cx);
                    desktop_ui::rendered_node(window, id).bounds()
                })
            };
            let dialog = cx
                .debug_bounds("dialog-0")
                .ok_or("the dialog that asks is painted")?;
            assert!(
                dialog.bottom() <= viewport.height,
                "the dialog fits the window: {dialog:?}"
            );
            for id in ["install-questions-add", "install-questions-cancel"] {
                let button = bounds(cx, id);
                assert!(
                    button.origin.y >= dialog.origin.y && button.bottom() <= dialog.bottom(),
                    "{id} is inside the dialog: {button:?} in {dialog:?}"
                );
                assert!(
                    button.bottom() <= viewport.height && button.right() <= viewport.width,
                    "{id} is inside the window: {button:?}"
                );
            }
            click(cx, "install-questions-add");
            assert!(
                !asking(&view, cx),
                "Add, in view, is pressed and closes the dialog"
            );
            Ok(())
        })());
    }

    /// A Library with its own `review`, and a plugin bringing another `review`.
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

    /// Replace replaces the Library's own: the same Resource keeps the name and now holds the
    /// incoming files as its newest version, and no clash is left. The notification says what
    /// was replaced.
    #[gpui::test]
    fn replace_replaces_the_skill_with_the_incoming_files(cx: &mut gpui::TestAppContext) {
        check((|| {
            let library = TempLibrary::new()?;
            let (mine, git) = clashing(&library)?;
            let (view, cx) = open_library(cx, &library);
            install(&view, git, cx);
            assert!(asking(&view, cx), "a taken name asks");
            assert_eq!(
                label(cx, "install-questions-names-heading").as_deref(),
                Some("You already have a skill with this name")
            );
            assert_eq!(
                label(cx, ("install-questions-clash", 0usize)).as_deref(),
                Some("review"),
                "the Keep yours and Replace pair is named by the skill"
            );
            assert_eq!(
                label(cx, "install-questions-replace-note").as_deref(),
                Some("Replace keeps your version in the skill's history, so you can go back.")
            );
            click(cx, ("install-questions-clash-option", 1usize));
            click(cx, "install-questions-add");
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
            assert_eq!(notices(cx), 1, "one notification");
            Ok(())
        })());
    }

    /// Installs `git` over the Library's own `review`, answering Replace, and returns who it
    /// replaced.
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
        click(cx, ("install-questions-clash-option", 1usize));
        click(cx, "install-questions-add");
        match heard.borrow_mut().take() {
            Some(InstallEnd::Installed { replaced, .. }) => Ok(replaced),
            other => Err(format!("the install ended as {other:?}").into()),
        }
    }

    /// Runs Undo replace on `replaced` and returns how it ended.
    fn undo(
        view: &Entity<KitlingDesktop>,
        replaced: Vec<Replaced>,
        cx: &mut VisualTestContext,
    ) -> Option<Result<(), super::super::UndoRefused>> {
        let undone = std::rc::Rc::new(std::cell::RefCell::new(None));
        let result = std::rc::Rc::clone(&undone);
        view.update_in(cx, |view, window, cx| {
            view.library.update(cx, |library, cx| {
                library.undo_replace(
                    replaced,
                    Box::new(move |_, done, _, _| *result.borrow_mut() = Some(done)),
                    window,
                    cx,
                );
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

    /// Opens `resource_id`'s details.
    fn select(view: &Entity<KitlingDesktop>, resource_id: &ResourceId, cx: &mut VisualTestContext) {
        let collection = view.read_with(cx, crate::test_harness::collection_pane);
        collection.update(cx, |_, cx| {
            cx.emit(
                crate::routes::library::library_collection_view::ResourceCollectionEvent::Select {
                    resource_id: resource_id.clone(),
                },
            );
        });
        settle_library(cx);
    }

    /// How `resource_id` takes its source's updates, as the window last read its sources.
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

    /// Shows `resource_id` as taking its source's updates as `updates`, over the real read.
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

    /// Whether the shown Resource's name heading holds keyboard focus.
    fn heading_focused(cx: &mut VisualTestContext) -> bool {
        cx.update(|window, cx| {
            window.refresh();
            window.draw(cx).clear(cx);
            desktop_ui::rendered_node(window, "resource-name").focused() == Some(true)
        })
    }

    /// Replace says the version it replaced and the one it made, both read inside the install;
    /// Undo replace puts back exactly that version, and only while the install's version is
    /// still current: a later change stays, and Undo says the skill changed since.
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
                undo(&view, replaced, cx),
                Some(Err(super::super::UndoRefused::ChangedSince(mine.clone())))
            );
            let now = content(&library, &mine)?;
            assert!(now.contains("Later"), "the later change stays: {now}");
            Ok(())
        })());
    }

    /// "review updated from acme/plugins" offers Undo, which puts back the version captured
    /// when the update applied and pauses the skill's updates.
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
                label(cx, "change-notice-undo").as_deref(),
                Some("Undo: review updated from acme/plugins")
            );
            click(cx, "change-notice-undo");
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
                label(cx, "restore-resume-updates").as_deref(),
                Some("Resume updates")
            );
            Ok(())
        })());
    }

    /// The banner's Resume updates resumes the skill's updates: the banner goes and focus moves
    /// to the details heading.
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
            click(cx, "resource-follow-banner-resume");
            assert_eq!(
                updates_of(&view, &mine, cx),
                Some(engine::upstream::FollowState::Following)
            );
            assert!(!drawn(cx, "resource-follow-banner"));
            assert!(heading_focused(cx), "focus moves to the details heading");
            Ok(())
        })());
    }

    /// The banner's Use update takes the source's version over the person's edit: the banner
    /// goes and focus moves to the details heading.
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
            click(cx, "resource-follow-banner-use-update");
            assert!(content(&library, &mine)?.contains("Theirs"));
            assert_eq!(
                updates_of(&view, &mine, cx),
                Some(engine::upstream::FollowState::Following)
            );
            assert!(!drawn(cx, "resource-follow-banner"));
            assert!(heading_focused(cx), "focus moves to the details heading");
            Ok(())
        })());
    }

    /// Setup's installs say how they ended on the source's row: no notification (one would
    /// lead out of Setup). Replace ends as installed with the skill it replaced, and Undo
    /// replace puts the person's own version back.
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
                    library.install_setup_repository(
                        git,
                        &source,
                        desktop_app::supervisor::sources::FetchAuthority::User,
                        Box::new(move |end, _| *ends.borrow_mut() = Some(end)),
                        window,
                        cx,
                    );
                });
            });
            settle_library(cx);
            click(cx, ("install-questions-clash-option", 1usize));
            click(cx, "install-questions-add");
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
            assert_eq!(notices(cx), 0, "nothing leads out of Setup");

            let undone = std::rc::Rc::new(std::cell::RefCell::new(None));
            let result = std::rc::Rc::clone(&undone);
            view.update_in(cx, |view, window, cx| {
                view.library.update(cx, |library, cx| {
                    library.undo_replace(
                        replaced,
                        Box::new(move |_, done, _, _| *result.borrow_mut() = Some(done)),
                        window,
                        cx,
                    );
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
            assert_eq!(notices(cx), 0);
            Ok(())
        })());
    }

    /// Closing the questions during Setup ends as cancelled, with no notification.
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
                    library.install_setup_repository(
                        git,
                        &source,
                        desktop_app::supervisor::sources::FetchAuthority::User,
                        Box::new(move |end, _| *ends.borrow_mut() = Some(end)),
                        window,
                        cx,
                    );
                });
            });
            settle_library(cx);
            click(cx, "install-questions-cancel");
            assert_eq!(heard.borrow_mut().take(), Some(vec![InstallEnd::Cancelled]));
            assert_eq!(notices(cx), 0);
            Ok(())
        })());
    }

    /// An install given no answer for a taken name never answers it for the person: their own
    /// skill stays as it was, and nothing installs under another name.
    #[gpui::test]
    fn a_name_nobody_was_asked_about_is_never_answered(cx: &mut gpui::TestAppContext) {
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
                    library.install_with_choices(
                        install,
                        &engine::one_click::InstallChoices::default(),
                        None,
                        nothing_after(),
                        window,
                        cx,
                    );
                });
            });
            settle_library(cx);
            let all = resources(&library)?;
            assert_eq!(all.len(), 1, "nothing installs under another name");
            assert_eq!(all[0].id, mine);
            assert!(
                all[0].entrypoint_content.contains("Mine"),
                "theirs never replaces it"
            );
            Ok(())
        })());
    }

    /// Keep yours (the default): the Library's own stays as it was, nothing installs under a
    /// derived name, and with nothing else to add nothing is added.
    #[gpui::test]
    fn keep_yours_leaves_the_library_as_it_was(cx: &mut gpui::TestAppContext) {
        check((|| {
            let library = TempLibrary::new()?;
            let (mine, git) = clashing(&library)?;
            let (view, cx) = open_library(cx, &library);
            install(&view, git, cx);
            click(cx, "install-questions-add");
            let all = resources(&library)?;
            assert_eq!(all.len(), 1);
            assert_eq!(all[0].id, mine);
            assert!(all[0].entrypoint_content.contains("Mine"));
            assert!(!waiting(&view, cx));
            Ok(())
        })());
    }
}

/// A name taken over without asking (the person's own already holds the same content) is
/// replaced by the install but never reported as replaced: nothing of theirs changed, so the
/// notice offers no Undo replace. A name the person answered Replace is reported.
#[test]
fn a_takeover_is_not_reported_as_replaced() {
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
