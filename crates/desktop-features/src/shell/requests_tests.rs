//! Integration tests of decisions that live on the Resource they are about (there is no
//! Approvals page): a "Wants more tools" marker on the Resource's row and a banner with Allow and
//! Don't allow in its details, for permissions left waiting and for tools an agent's change asked
//! for; and the requests that are not about a Resource (a proposed source, a command-line trust
//! request), which arrive as a notification and stay listed in Settings until answered. The
//! whole shell runs on a temporary Library through the real supervisor, lanes and storage.

use super::*;
use crate::test_harness::{TempLibrary, open_library, open_library_with, settle_library};
use domain::identifiers::ResourceId;
use gpui::{SharedString, VisualTestContext};

type TestResult = Result<(), Box<dyn std::error::Error>>;

const SKILL: &str = "---\nname: release-tools\ndescription: Publishes releases.\nallowed-tools: Bash(git push:*)\n---\n# Release tools\n\nRun scripts/publish.sh.\n";

/// `#[gpui::test]` functions return `()`: each scenario returns a `Result` and fails here.
fn check(result: TestResult) {
    if let Err(error) = result {
        panic!("{error}");
    }
}

/// A Library holding `release-tools` (an executable script and an `allowed-tools` field),
/// installed from the command line so the field waits (the script never does), and delivered
/// to Cursor in a scratch home.
struct Scratch {
    library: TempLibrary,
    home: tempfile::TempDir,
    _folders: tempfile::TempDir,
    resource_id: ResourceId,
    /// Where Cursor reads the delivered skill.
    delivered: std::path::PathBuf,
}

impl Scratch {
    fn new() -> Result<Self, Box<dyn std::error::Error>> {
        use engine::commands::{CommandResult, LibraryCommand};
        use engine::install_preview::{InstallDecision, InstallSource, ReviewedInstall};
        use engine::mutations::{LibraryMutation, MutationOutcome};
        use std::os::unix::fs::PermissionsExt as _;
        let library = TempLibrary::new()?;
        let home = tempfile::tempdir()?;
        std::fs::create_dir_all(home.path().join(".cursor"))?;
        let folders = tempfile::tempdir()?;
        let folder = folders.path().join("release-tools");
        std::fs::create_dir_all(folder.join("scripts"))?;
        std::fs::write(folder.join("SKILL.md"), SKILL)?;
        let script = folder.join("scripts/publish.sh");
        std::fs::write(&script, "#!/bin/sh\necho publish\n")?;
        std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755))?;
        let coordinator = engine::coordinator::LibraryCoordinator::new(
            engine::ids::LibraryId::from_u128(1),
            library_backend::SqliteLibraryBackend::new(
                library.path(),
                harnesses::inventory::HarnessEnvironment::for_home(home.path()),
            ),
            engine::config::CoordinatorConfig::default(),
        );
        let CommandResult::InstallPreview { preview } =
            coordinator.execute(LibraryCommand::PreviewInstall {
                generation: coordinator.current_generation()?,
                source: InstallSource::Folder {
                    path: folder.display().to_string(),
                },
                project_id: None,
            })?
        else {
            return Err("the folder was not previewed".into());
        };
        let preview = preview.map_err(|refusal| format!("{refusal:?}"))?;
        let questions = preview
            .decisions
            .iter()
            .flat_map(InstallDecision::approvals)
            .collect::<Vec<_>>();
        assert_eq!(
            questions.len(),
            1,
            "one permissions question; the script asks nothing"
        );
        // The command line answers Don't allow, which it may not record for the user: the
        // question is left waiting.
        let CommandResult::Mutation {
            outcome: MutationOutcome::Resource { resource_id },
            ..
        } = coordinator.execute_as(
            LibraryCommand::Mutate {
                generation: coordinator.current_generation()?,
                mutation: LibraryMutation::ImportFolder {
                    path: folder.display().to_string(),
                    project_id: None,
                    reviewed: Box::new(ReviewedInstall {
                        bundle_digest: Some(preview.bundle_digest),
                        declined: questions,
                        ..ReviewedInstall::default()
                    }),
                },
            },
            engine::operation::Actor::cli("terminal")?,
        )?
        else {
            return Err("the folder was not installed".into());
        };
        let delivered = deliver_to_cursor(&coordinator, &resource_id)?;
        Ok(Self {
            library,
            home,
            _folders: folders,
            resource_id,
            delivered,
        })
    }

    /// Opens the shell on this Library, its Harnesses read from the scratch home.
    fn open<'a>(
        &self,
        cx: &'a mut gpui::TestAppContext,
    ) -> (Entity<KitlingDesktop>, &'a mut VisualTestContext) {
        let home = self.home.path().to_path_buf();
        let (view, cx) = open_library_with(cx, &self.library, move |handle| {
            handle.use_scratch_home_for_test(&home);
        });
        settle_library(cx);
        (view, cx)
    }

    fn delivered(&self, path: &str) -> std::path::PathBuf {
        self.delivered.join(path)
    }
}

/// Delivers `resource_id` to Cursor's user skills folder, as the app delivers an install, and
/// returns where it landed.
fn deliver_to_cursor(
    coordinator: &engine::coordinator::LibraryCoordinator<library_backend::SqliteLibraryBackend>,
    resource_id: &ResourceId,
) -> Result<std::path::PathBuf, Box<dyn std::error::Error>> {
    use engine::commands::{CommandResult, LibraryCommand};
    use engine::mutations::LibraryMutation;
    let CommandResult::Resource { detail } = coordinator.execute(LibraryCommand::ReadResource {
        generation: coordinator.current_generation()?,
        resource_id: resource_id.clone(),
    })?
    else {
        return Err("the Resource was not read".into());
    };
    let target = detail
        .targets
        .iter()
        .find(|target| {
            target.harness == domain::harness::HarnessId::Cursor
                && target.scope == domain::resource::Scope::User
        })
        .ok_or("no Cursor target in the scratch home")?;
    let CommandResult::TargetInstallPlan { plan } =
        coordinator.execute(LibraryCommand::PrepareInstallPlan {
            generation: coordinator.current_generation()?,
            resource_id: resource_id.clone(),
            target_id: target.id.to_string(),
            expected_target_root: target
                .install_root(domain::resource::ResourceKind::Skill)
                .to_string_lossy()
                .into_owned(),
            precondition: detail.precondition(),
            targets: None,
        })?
    else {
        return Err("the delivery was not planned".into());
    };
    coordinator.execute(LibraryCommand::Mutate {
        generation: coordinator.current_generation()?,
        mutation: LibraryMutation::Install {
            plan: Box::new(plan.into_plan()),
        },
    })?;
    let CommandResult::Resource { detail } = coordinator.execute(LibraryCommand::ReadResource {
        generation: coordinator.current_generation()?,
        resource_id: resource_id.clone(),
    })?
    else {
        return Err("the Resource was not read".into());
    };
    detail
        .installation_receipts
        .first()
        .map(|receipt| std::path::PathBuf::from(&receipt.artifact_root))
        .ok_or_else(|| "the skill was not delivered".into())
}

/// Whether the last frame drew an element with `id` anywhere in its path.
fn drawn(cx: &mut VisualTestContext, id: &str) -> bool {
    cx.update(|window, cx| {
        window.refresh();
        window.draw(cx).clear(cx);
        let id = gpui::ElementId::from(SharedString::from(id.to_owned()));
        gpui_base::test_support::snapshots(window)
            .iter()
            .any(|node| node.path().contains(&id))
    })
}

/// Opens `resource_id`'s page from the collection.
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

/// Draws the window and clicks the control `id`.
fn click(cx: &mut VisualTestContext, id: &SharedString) {
    let bounds = cx.update(|window, cx| {
        window.refresh();
        window.draw(cx).clear(cx);
        desktop_ui::rendered_node(window, id.clone()).bounds()
    });
    cx.simulate_click(bounds.center(), gpui::Modifiers::default());
    settle_library(cx);
}

/// The label of the element `id`, after a frame.
fn label_of(cx: &mut VisualTestContext, id: &str) -> Option<String> {
    cx.update(|window, cx| {
        window.refresh();
        window.draw(cx).clear(cx);
        desktop_ui::rendered_node(window, SharedString::from(id.to_owned()))
            .label()
            .map(str::to_owned)
    })
}

/// How many notifications the window shows.
fn notice_count(cx: &mut VisualTestContext) -> usize {
    cx.update(|window, cx| {
        gpui_component::Root::read(window, cx)
            .notification
            .read(cx)
            .notifications()
            .len()
    })
}

/// Permissions left waiting (the command line answered Don't allow for the user) show on the
/// Resource: "Wants more tools" on its row, and a banner in its details naming what waits. Allow
/// delivers the field; the marker and the banner go.
#[gpui::test]
fn waiting_permissions_show_on_the_resource_and_allow_delivers_them(cx: &mut gpui::TestAppContext) {
    check((|| {
        let scratch = Scratch::new()?;
        let (view, cx) = scratch.open(cx);
        let resource_id = scratch.resource_id.clone();
        assert_eq!(
            label_of(cx, "resource-request-marker").as_deref(),
            Some("Wants more tools")
        );
        select(&view, &resource_id, cx);
        assert_eq!(
            label_of(cx, "resource-request-title").as_deref(),
            Some("release-tools wants to do more without asking")
        );
        assert_eq!(
            label_of(cx, "resource-request-asks").as_deref(),
            Some("SKILL.md · Runs Bash(git push:*) without asking")
        );
        assert!(
            !drawn(cx, "resource-awaiting-approval"),
            "no line pointing elsewhere"
        );
        click(cx, &SharedString::from("resource-request-allow"));

        let approvals = storage::library_store::LibraryStore::open(scratch.library.path())?
            .file_approvals(resource_id.as_str())?;
        assert_eq!(approvals.iter().count(), 1, "{approvals:?}");
        assert!(
            std::fs::read_to_string(scratch.delivered("SKILL.md"))?
                .contains("allowed-tools: Bash(git push:*)"),
            "the permission field is delivered"
        );
        assert!(!drawn(cx, "resource-request-banner"), "the banner goes");
        assert!(!drawn(cx, "resource-request-marker"), "the marker goes");
        Ok(())
    })());
}

/// Don't allow records a decline: the field stays out and the banner goes.
#[gpui::test]
fn dont_allow_on_waiting_permissions_records_a_decline(cx: &mut gpui::TestAppContext) {
    check((|| {
        let scratch = Scratch::new()?;
        let (view, cx) = scratch.open(cx);
        let resource_id = scratch.resource_id.clone();
        select(&view, &resource_id, cx);
        click(cx, &SharedString::from("resource-request-dont-allow"));

        assert!(!drawn(cx, "resource-request-banner"));
        assert!(!std::fs::read_to_string(scratch.delivered("SKILL.md"))?.contains("allowed-tools"));
        let declines = storage::library_store::LibraryStore::open(scratch.library.path())?
            .file_declines(resource_id.as_str())?;
        assert_eq!(declines.len(), 1, "{declines:?}");
        Ok(())
    })());
}

const RELEASE_NOTES: &str = "---\nname: release-notes\ndescription: Writes release notes.\n---\n# Release notes\n\nBe brief.\n";
const RELEASE_NOTES_WITH_TOOLS: &str = "---\nname: release-notes\ndescription: Writes release notes.\nallowed-tools: Bash(git push:*), WebFetch\n---\n# Release notes\n\nBe brief, then push.\n";

/// A Library with `release-notes`, which Claude changed adding two tools: the rest of the change
/// applied, the tools wait as a request on the skill.
fn agent_widened() -> Result<(TempLibrary, ResourceId), Box<dyn std::error::Error>> {
    use engine::commands::{CommandResult, LibraryCommand};
    use engine::mutations::LibraryMutation;
    let library = TempLibrary::new()?;
    let resource_id = library.create_skill("release-notes", RELEASE_NOTES)?;
    let home = tempfile::tempdir()?;
    let coordinator = engine::coordinator::LibraryCoordinator::new(
        engine::ids::LibraryId::from_u128(1),
        library_backend::SqliteLibraryBackend::new(
            library.path(),
            harnesses::inventory::HarnessEnvironment::for_home(home.path()),
        ),
        engine::config::CoordinatorConfig::default(),
    );
    let CommandResult::Resource { detail } = coordinator.execute(LibraryCommand::ReadResource {
        generation: coordinator.current_generation()?,
        resource_id: resource_id.clone(),
    })?
    else {
        return Err("the skill was not read".into());
    };
    coordinator.execute_as(
        LibraryCommand::Mutate {
            generation: coordinator.current_generation()?,
            mutation: LibraryMutation::UpdateResource {
                input: domain::inputs::UpdateResourceInput {
                    id: resource_id.clone(),
                    name: detail.resource.name.clone(),
                    description: detail.resource.description.clone(),
                    content: RELEASE_NOTES_WITH_TOOLS.to_owned(),
                    tags: detail.resource.tags.clone(),
                    invocation_policy: detail.resource.invocation_policy,
                },
                precondition: detail.precondition(),
            },
        },
        engine::operation::Actor::agent("claude-code")?,
    )?;
    Ok((library, resource_id))
}

fn content(
    library: &TempLibrary,
    resource_id: &ResourceId,
) -> Result<String, Box<dyn std::error::Error>> {
    Ok(storage::library_store::LibraryStore::open(library.path())?
        .resource(resource_id.as_str())?
        .ok_or("the skill is gone")?
        .entrypoint_content
        .clone())
}

/// The requests waiting in `library`, as the app reads them.
fn requests(
    library: &TempLibrary,
) -> Result<Vec<domain::content_proposal::ContentProposal>, Box<dyn std::error::Error>> {
    use engine::contexts::ContextApplication as _;
    let mut backend = library_backend::SqliteLibraryBackend::new(
        library.path().to_path_buf(),
        harnesses::inventory::HarnessEnvironment::for_home(library.path().join("home")),
    );
    Ok(backend.read_content_proposals(50)?)
}

fn permission_requests(library: &TempLibrary) -> Result<usize, Box<dyn std::error::Error>> {
    Ok(requests(library)?
        .into_iter()
        .filter(|proposal| {
            matches!(
                proposal.change,
                domain::content_proposal::ProposedChange::Permissions(_)
            )
        })
        .count())
}

/// Tools an agent added wait on the skill: "Wants more tools" on its row and a banner naming the
/// agent and the tools, saying the rest of its change already applied. Allow makes the tools
/// part of the skill; the request goes.
#[gpui::test]
fn tools_an_agent_added_wait_on_the_skill_and_allow_applies_them(cx: &mut gpui::TestAppContext) {
    check((|| {
        let (library, resource_id) = agent_widened()?;
        assert!(!content(&library, &resource_id)?.contains("allowed-tools"));
        let (view, cx) = open_library(cx, &library);
        assert_eq!(
            label_of(cx, "resource-request-marker").as_deref(),
            Some("Wants more tools")
        );
        select(&view, &resource_id, cx);
        assert_eq!(
            label_of(cx, "resource-request-title").as_deref(),
            Some("Claude wants release-notes to run 2 tools without asking")
        );
        assert_eq!(
            label_of(cx, "resource-request-asks").as_deref(),
            Some("Bash(git push:*), WebFetch")
        );
        assert_eq!(
            label_of(cx, "resource-request-note").as_deref(),
            Some(
                "Only these tools wait for you. Anything else Claude changed is already applied, and Version history can undo it."
            )
        );
        click(cx, &SharedString::from("resource-request-allow"));
        assert!(
            content(&library, &resource_id)?.contains("allowed-tools: Bash(git push:*), WebFetch")
        );
        assert_eq!(permission_requests(&library)?, 0);
        assert!(!drawn(cx, "resource-request-banner"));
        assert!(!drawn(cx, "resource-request-marker"));
        assert!(heading_focused(cx), "focus moves to the details heading");
        Ok(())
    })());
}

/// Whether the shown Resource's name heading holds keyboard focus, where a banner's button
/// hands it once the banner goes.
fn heading_focused(cx: &mut VisualTestContext) -> bool {
    cx.update(|window, cx| {
        window.refresh();
        window.draw(cx).clear(cx);
        desktop_ui::rendered_node(window, "resource-name").focused() == Some(true)
    })
}

/// Don't allow drops the request; the agent's other changes stay.
#[gpui::test]
fn dont_allow_drops_the_tools_an_agent_added(cx: &mut gpui::TestAppContext) {
    check((|| {
        let (library, resource_id) = agent_widened()?;
        let (view, cx) = open_library(cx, &library);
        select(&view, &resource_id, cx);
        click(cx, &SharedString::from("resource-request-dont-allow"));
        assert_eq!(permission_requests(&library)?, 0);
        let kept = content(&library, &resource_id)?;
        assert!(kept.contains("then push."), "{kept}");
        assert!(!kept.contains("allowed-tools"), "{kept}");
        assert!(!drawn(cx, "resource-request-banner"));
        assert!(!drawn(cx, "resource-request-marker"));
        assert!(heading_focused(cx), "focus moves to the details heading");
        Ok(())
    })());
}

/// A source an agent proposed arrives as a notification ("Claude wants to add acme/skills as a
/// source", with Review) and stays listed in Settings › Sources with Review and Dismiss until
/// answered. Dismiss removes it.
#[gpui::test]
fn a_proposed_source_is_announced_and_listed_in_settings(cx: &mut gpui::TestAppContext) {
    check((|| {
        let library = TempLibrary::new()?;
        library.mutate_context(
            &engine::contexts::ContextMutation::ProposeSource {
                source: domain::upstream::ProposedSource::parse(
                    "https://github.com/acme/skills",
                    None,
                    None,
                )?,
            },
            &engine::operation::Actor::agent("claude-code")?,
        )?;
        let (view, cx) = open_library(cx, &library);
        assert_eq!(notice_count(cx), 1, "one notice");
        assert_eq!(
            label_of(cx, "request-notice-review").as_deref(),
            Some("Review acme/skills"),
            "the notice offers Review"
        );
        view.update_in(cx, |view, window, cx| {
            view.open_settings_page(crate::shell::navigation::SettingsPage::Sources, window, cx);
        });
        settle_library(cx);
        assert_eq!(
            label_of(cx, "source-request-0").as_deref(),
            Some("Claude wants to add acme/skills as a source")
        );
        assert_eq!(
            label_of(cx, "source-request-review-0").as_deref(),
            Some("Review acme/skills")
        );
        click(cx, &SharedString::from("source-request-dismiss-0"));
        assert!(
            requests(&library)?.is_empty(),
            "Dismiss removes the request"
        );
        assert!(!drawn(cx, "source-request-0"));
        Ok(())
    })());
}

/// A trust request from the command line stays listed in Settings › Agents with Review and
/// Don't allow until answered.
#[gpui::test]
fn a_trust_request_is_listed_in_agent_settings(cx: &mut gpui::TestAppContext) {
    let library = TempLibrary::new().unwrap_or_else(|error| panic!("library: {error}"));
    let (view, cx) = open_library(cx, &library);
    let requests = view.read_with(cx, |view, cx| view.library.read(cx).requests().clone());
    requests.update(cx, |requests, cx| {
        requests.receive_test_proposals(
            vec![domain::content_proposal::ContentProposal {
                id: "trust".into(),
                target_id: None,
                base_etag: None,
                title: "release-tools".into(),
                actor: "cli:terminal".into(),
                change: domain::content_proposal::ProposedChange::Trust(
                    domain::content_proposal::ProposedTrust {
                        request: "{}".into(),
                    },
                ),
                created_at: "2026-10-07T00:00:00Z".into(),
                updated_at: "2026-10-07T00:00:00Z".into(),
            }],
            cx,
        );
    });
    view.update_in(cx, |view, window, cx| {
        view.open_settings_page(crate::shell::navigation::SettingsPage::Agents, window, cx);
    });
    settle_library(cx);
    assert_eq!(
        label_of(cx, "trust-request-0").as_deref(),
        Some("Terminal asks to trust release-tools")
    );
    assert_eq!(
        label_of(cx, "trust-request-review-0").as_deref(),
        Some("Review release-tools")
    );
    assert_eq!(
        label_of(cx, "trust-request-dismiss-0").as_deref(),
        Some("Don't allow release-tools")
    );
}

/// Opens `link` as the app does for a `kitling://approval/…` URL, and lets it resolve.
fn open_link(
    view: &Entity<KitlingDesktop>,
    link: domain::approval_link::ApprovalLink,
    cx: &mut VisualTestContext,
) {
    view.update_in(cx, |view, window, cx| {
        view.open_approval_link(link, window, cx);
    });
    settle_library(cx);
}

/// Where the window is: its route, Settings page, and shown Resource.
fn location(
    view: &Entity<KitlingDesktop>,
    cx: &VisualTestContext,
) -> crate::shell::navigation::NavigationLocation {
    view.read_with(cx, KitlingDesktop::navigation_location)
}

/// A link to tools an agent asked for opens that skill's details, where its banner asks; the
/// link itself answers nothing.
#[gpui::test]
fn an_approval_link_opens_the_skill_whose_tools_wait(cx: &mut gpui::TestAppContext) {
    check((|| {
        let (library, resource_id) = agent_widened()?;
        let request = requests(&library)?
            .into_iter()
            .next()
            .ok_or("the tools wait as a request")?;
        let (view, cx) = open_library(cx, &library);
        view.update_in(cx, |view, window, cx| {
            view.open_settings_page(crate::shell::navigation::SettingsPage::General, window, cx);
        });
        settle_library(cx);
        open_link(
            &view,
            domain::approval_link::ApprovalLink::Permissions(request.id),
            cx,
        );
        let shown = location(&view, cx);
        assert_eq!(shown.route, desktop_app::navigation::Route::Resources);
        assert_eq!(shown.resource_id.as_ref(), Some(&resource_id));
        assert_eq!(
            label_of(cx, "resource-request-title").as_deref(),
            Some("Claude wants release-notes to run 2 tools without asking")
        );
        assert!(drawn(cx, "resource-request-allow"));
        assert_eq!(
            permission_requests(&library)?,
            1,
            "the link decides nothing"
        );
        assert!(!content(&library, &resource_id)?.contains("allowed-tools"));
        assert_eq!(notice_count(cx), 0);
        Ok(())
    })());
}

/// A link to a request that was answered (or never existed) leaves the window where it is and
/// says nothing waits; no dialog opens.
#[gpui::test]
fn an_approval_link_to_an_answered_request_says_nothing_waits(cx: &mut gpui::TestAppContext) {
    check((|| {
        let (library, _) = agent_widened()?;
        let (view, cx) = open_library(cx, &library);
        let before = location(&view, cx);
        open_link(
            &view,
            domain::approval_link::ApprovalLink::Permissions("proposal-answered".to_owned()),
            cx,
        );
        assert_eq!(location(&view, cx), before);
        assert_eq!(notice_count(cx), 1, "one notice says nothing waits");
        assert_eq!(crate::test_harness::dialog_layers(cx), 0);
        assert_eq!(permission_requests(&library)?, 1);
        Ok(())
    })());
}

/// A link to a request this window saw answered opens the skill it was about, with a notice
/// that it was already decided, rather than leaving the person where they were.
#[gpui::test]
fn an_approval_link_to_a_request_answered_here_opens_its_skill(cx: &mut gpui::TestAppContext) {
    check((|| {
        let (library, resource_id) = agent_widened()?;
        let request = requests(&library)?
            .into_iter()
            .next()
            .ok_or("the tools wait as a request")?;
        let (view, cx) = open_library(cx, &library);
        let link = domain::approval_link::ApprovalLink::Permissions(request.id);
        open_link(&view, link.clone(), cx);
        click(cx, &SharedString::from("resource-request-allow"));
        settle_library(cx);
        assert_eq!(permission_requests(&library)?, 0);
        view.update_in(cx, |view, window, cx| {
            view.open_settings_page(crate::shell::navigation::SettingsPage::General, window, cx);
        });
        settle_library(cx);
        let before = notice_count(cx);
        open_link(&view, link, cx);
        let shown = location(&view, cx);
        assert_eq!(shown.route, desktop_app::navigation::Route::Resources);
        assert_eq!(shown.resource_id.as_ref(), Some(&resource_id));
        assert_eq!(
            notice_count(cx),
            before + 1,
            "one notice says it was decided"
        );
        Ok(())
    })());
}

/// A link to a skill the model won't use on its own opens the skill, whose menu allows it; once
/// allowed, the same link says nothing waits.
#[gpui::test]
fn a_model_invocation_link_opens_the_skill_until_it_is_allowed(cx: &mut gpui::TestAppContext) {
    check((|| {
        let library = TempLibrary::new()?;
        let resource_id = library.create_skill("release-notes", RELEASE_NOTES)?;
        let (view, cx) = open_library(cx, &library);
        open_link(
            &view,
            domain::approval_link::ApprovalLink::ModelInvocation(resource_id.clone()),
            cx,
        );
        let shown = location(&view, cx);
        assert_eq!(shown.route, desktop_app::navigation::Route::Resources);
        assert_eq!(shown.resource_id.as_ref(), Some(&resource_id));
        assert_eq!(notice_count(cx), 0);

        open_link(
            &view,
            domain::approval_link::ApprovalLink::ModelInvocation(ResourceId::try_new(
                "deleted-skill",
            )?),
            cx,
        );
        assert_eq!(location(&view, cx), shown, "a gone skill opens nothing");
        assert_eq!(notice_count(cx), 1);
        Ok(())
    })());
}

/// A link to an eval run over the budget opens Settings › Agent access, where the budget is.
#[gpui::test]
fn the_eval_budget_link_opens_agent_settings(cx: &mut gpui::TestAppContext) {
    let library = TempLibrary::new().unwrap_or_else(|error| panic!("library: {error}"));
    let (view, cx) = open_library(cx, &library);
    open_link(&view, domain::approval_link::ApprovalLink::EvalBudget, cx);
    let shown = location(&view, cx);
    assert_eq!(shown.route, desktop_app::navigation::Route::Settings);
    assert_eq!(
        shown.settings_page,
        crate::shell::navigation::SettingsPage::Agents
    );
    assert_eq!(notice_count(cx), 0);
}
