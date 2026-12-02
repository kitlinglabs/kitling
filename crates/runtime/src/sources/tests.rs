//! Phase 6 end to end against local fixture repositories: a stored `https://` URL is fetched from
//! a `file://` work tree through the test-only remote map, so the sources keep their real
//! identity and nothing reaches the network. Tests that need a real `git` skip with a message
//! when none is installed. `HOME` is always a temp directory.

use std::ffi::OsString;
use std::fs;
use std::os::unix::fs::PermissionsExt as _;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;
use std::sync::atomic::AtomicBool;

use domain::identifiers::{ResourceId, UpstreamSourceId};
use domain::resource::Resource;
use domain::revision::RevisionOrigin;
use domain::upstream::{GitReference, SourceUrl, UpstreamName, UpstreamPath, UpstreamPin};
use engine::commands::{CommandResult, LibraryCommand};
use engine::install_preview::{InstallDecision, ReviewedInstall};
use engine::mutations::{LibraryMutation, MutationOutcome};
use engine::operation::Actor;
use engine::upstream::{
    ReviewedMember, UpdateCheckErrorKind, UpstreamCheck, due_sources, resolutions,
    sources_to_notify,
};
use harnesses::{configuration::HarnessConfiguration, inventory::HarnessEnvironment};
use protocol::request::{Request, RequestEnvelope};
use storage::library_location::resolve_library_location;
use tempfile::TempDir;

use super::*;
use crate::git::sources::{Caller, GitSources};
use crate::git::{Git, GitLimits, GitVersion, MIN_GIT_VERSION};
use crate::host::{Host, LaneDriver};
use crate::preferences::AgentWritePolicy;

type TestResult = Result<(), Box<dyn std::error::Error>>;

const URL: &str = "https://github.com/acme/skills";
const NOTES: &str = "---\nname: release-notes\ndescription: Writes release notes.\n---\n# Notes\n";
const NOTES_WITH_TOOLS: &str = "---\nname: release-notes\ndescription: Writes release notes.\nallowed-tools: Bash(git push:*)\n---\n# Notes\n";
const NOTES_V2: &str =
    "---\nname: release-notes\ndescription: Writes release notes.\n---\n# Notes, better\n";
const REVIEW: &str = "---\nname: code-review\ndescription: Reviews code.\n---\n# Review\n";

fn search_path() -> OsString {
    std::env::var_os("PATH").unwrap_or_default()
}

/// The `git` on `PATH`, or `None` with a skip message when there is none or it is too old.
fn real_git(test: &str) -> Option<PathBuf> {
    let found = std::env::split_paths(&search_path())
        .map(|directory| directory.join("git"))
        .find(|candidate| candidate.is_file());
    let Some(git) = found else {
        eprintln!("skipped {test}: git is not installed, and this test needs a real git");
        return None;
    };
    let version = Command::new(&git)
        .arg("--version")
        .output()
        .ok()
        .and_then(|output| GitVersion::parse(&String::from_utf8_lossy(&output.stdout)));
    if version.is_none_or(|version| version < MIN_GIT_VERSION) {
        eprintln!("skipped {test}: needs git {MIN_GIT_VERSION} or later, found {version:?}");
        return None;
    }
    Some(git)
}

/// A temp folder with an upstream work tree, a Library, a harness home with Cursor installed,
/// and a host whose `git` fetches the stored URL from the work tree.
struct Fixture {
    temp: TempDir,
    git: PathBuf,
    sources: Arc<GitSources>,
    host: Host,
}

impl Fixture {
    fn new(test: &str) -> Result<Option<Self>, Box<dyn std::error::Error>> {
        Self::with_policy(test, AgentWritePolicy::On)
    }

    fn with_policy(
        test: &str,
        policy: AgentWritePolicy,
    ) -> Result<Option<Self>, Box<dyn std::error::Error>> {
        Self::build(test, policy, GitLimits::STANDARD)
    }

    /// A fixture whose fetcher enforces `limits`, so a limit test needs a few files, not
    /// thousands.
    fn with_limits(
        test: &str,
        limits: GitLimits,
    ) -> Result<Option<Self>, Box<dyn std::error::Error>> {
        Self::build(test, AgentWritePolicy::On, limits)
    }

    fn build(
        test: &str,
        policy: AgentWritePolicy,
        limits: GitLimits,
    ) -> Result<Option<Self>, Box<dyn std::error::Error>> {
        let Some(git) = real_git(test) else {
            return Ok(None);
        };
        let temp = tempfile::tempdir()?;
        for folder in ["home/.cursor", "library", "upstream"] {
            fs::create_dir_all(temp.path().join(folder))?;
        }
        let fetcher = Git::for_tests(
            vec![
                ("PATH".into(), search_path()),
                ("HOME".into(), temp.path().join("home").into_os_string()),
            ],
            None,
            true,
            limits,
        )?;
        let sources = Arc::new(GitSources::for_tests(fetcher, temp.path().join("cache")));
        sources.serve(
            URL,
            format!("file://{}", temp.path().join("upstream").display()),
        );
        let runtime = LibraryRuntime::open(
            resolve_library_location(&temp.path().join("library"))?,
            HarnessConfiguration::default(),
            HarnessEnvironment::for_home(temp.path().join("home")),
        )?;
        let host = Host::new(Arc::new(runtime), LaneDriver::Inline)
            .with_policy(move || policy)
            .with_git_sources(Arc::clone(&sources));
        let fixture = Self {
            temp,
            git,
            sources,
            host,
        };
        fixture.upstream(&["init", "--quiet", "--initial-branch=main"])?;
        Ok(Some(fixture))
    }

    fn runtime(&self) -> &LibraryRuntime {
        self.host.runtime()
    }

    fn work(&self) -> PathBuf {
        self.temp.path().join("upstream")
    }

    fn library(&self) -> PathBuf {
        self.temp.path().join("library")
    }

    /// Runs real git in the upstream work tree with no user or system configuration.
    fn upstream(&self, args: &[&str]) -> Result<String, Box<dyn std::error::Error>> {
        self.upstream_with(&[], args)
    }

    /// Runs `git` in the work tree with `env` set on top of the fixture's own.
    fn upstream_with(
        &self,
        env: &[(&str, &str)],
        args: &[&str],
    ) -> Result<String, Box<dyn std::error::Error>> {
        let output = Command::new(&self.git)
            .env_clear()
            .env("PATH", search_path())
            .env("HOME", self.temp.path().join("home"))
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("LANG", "C")
            .env("GIT_AUTHOR_NAME", "Fixture")
            .env("GIT_AUTHOR_EMAIL", "fixture@example.invalid")
            .env("GIT_COMMITTER_NAME", "Fixture")
            .env("GIT_COMMITTER_EMAIL", "fixture@example.invalid")
            .envs(env.iter().copied())
            .current_dir(self.work())
            .args(args)
            .output()?;
        if !output.status.success() {
            return Err(format!(
                "git {args:?} failed: {}",
                String::from_utf8_lossy(&output.stderr)
            )
            .into());
        }
        Ok(String::from_utf8(output.stdout)?.trim().to_owned())
    }

    fn write(&self, path: &str, content: &str, executable: bool) -> TestResult {
        let file = self.work().join(path);
        if let Some(parent) = file.parent() {
            fs::create_dir_all(parent)?;
        }
        fs::write(&file, content)?;
        fs::set_permissions(
            &file,
            fs::Permissions::from_mode(if executable { 0o755 } else { 0o644 }),
        )?;
        Ok(())
    }

    /// Commits the whole work tree and returns the commit id.
    fn commit(&self, message: &str) -> Result<String, Box<dyn std::error::Error>> {
        self.upstream(&["add", "-A"])?;
        self.upstream(&["commit", "--quiet", "--allow-empty", "-m", message])?;
        self.upstream(&["rev-parse", "HEAD"])
    }

    fn delivered(&self, path: &str) -> PathBuf {
        self.temp.path().join("home/.cursor/skills").join(path)
    }
}

fn source(path: Option<&str>) -> Result<ProposedSource, Box<dyn std::error::Error>> {
    Ok(ProposedSource::parse(URL, Some("main"), path)?)
}

fn no_cancel() -> AtomicBool {
    AtomicBool::new(false)
}

/// Every decision of every member answered: files named in `allow` allowed, the rest not. A
/// member whose name is taken keeps the user's own, as Keep yours would (the user is asked;
/// tests answer for them).
fn answered(preview: &GitPreview, allow: &[&str]) -> Result<Vec<ReviewedMember>, String> {
    preview
        .preview
        .members
        .iter()
        .map(|member| {
            let incoming = member
                .preview
                .as_ref()
                .map_err(std::string::ToString::to_string)?;
            let mut review = ReviewedInstall {
                bundle_digest: Some(incoming.bundle_digest.clone()),
                ..ReviewedInstall::default()
            };
            for approval in incoming
                .decisions
                .iter()
                .flat_map(InstallDecision::approvals)
            {
                if allow.contains(&approval.path.as_str()) {
                    review.allowed.push(approval);
                } else {
                    review.declined.push(approval);
                }
            }
            Ok(ReviewedMember {
                upstream_path: member.upstream_path.clone(),
                review,
                choice: if incoming.name_taken {
                    engine::upstream::MemberChoice::Skip
                } else {
                    engine::upstream::MemberChoice::Install
                },
            })
        })
        .collect()
}

/// Submits a mutation through the write FIFO as `actor` and drives the lanes, delivery
/// included.
fn mutate_as(
    fixture: &Fixture,
    mutation: LibraryMutation,
    actor: Actor,
) -> Result<MutationOutcome, CommandFailure> {
    let response = fixture.runtime().submit_mutation(mutation, actor)?;
    fixture.runtime().run_until_idle();
    let answer = response.try_recv().unwrap_or_else(|| {
        Err(CommandFailure {
            class: FailureClass::Unexpected,
            detail: "no answer".into(),
        })
    })?;
    match answer.result {
        CommandResult::Mutation { outcome, .. } => Ok(outcome),
        other => Err(CommandFailure {
            class: FailureClass::Unexpected,
            detail: format!("{other:?}"),
        }),
    }
}

fn mutate(
    fixture: &Fixture,
    mutation: LibraryMutation,
) -> Result<MutationOutcome, Box<dyn std::error::Error>> {
    Ok(mutate_as(fixture, mutation, Actor::app()).map_err(|failure| failure.detail)?)
}

fn install(
    fixture: &Fixture,
    preview: &GitPreview,
    allow: &[&str],
) -> Result<(UpstreamSourceId, Vec<ResourceId>), Box<dyn std::error::Error>> {
    let MutationOutcome::UpstreamCommitted {
        source_id,
        resource_ids,
        ..
    } = mutate(
        fixture,
        install_from_upstream(
            &preview.kind,
            &preview.snapshot,
            answered(preview, allow)?,
            None,
            None,
        ),
    )?
    else {
        return Err("the source did not install".into());
    };
    Ok((source_id, resource_ids.into_vec()))
}

fn status(
    fixture: &Fixture,
    source_id: &UpstreamSourceId,
) -> Result<UpstreamSourceStatus, Box<dyn std::error::Error>> {
    Ok(source_status(fixture.runtime(), source_id)?)
}

fn access(fixture: &Fixture) -> UpdateAccess<'_> {
    UpdateAccess {
        git: Some(&fixture.sources),
        ..UpdateAccess::default()
    }
}

/// The lines See changes lists for the update waiting for `resource_id`, as `+`/`−` text, or
/// `None` when no update waits.
fn waiting_lines(
    fixture: &Fixture,
    source_id: &UpstreamSourceId,
    resource_id: &ResourceId,
) -> Result<Option<Vec<String>>, Box<dyn std::error::Error>> {
    use engine::revision_changes::{ChangedLine, ContentChanges};
    let head = head_revision(fixture.runtime(), resource_id).ok_or("no head")?;
    let changes = crate::revision_changes::waiting_update_changes(
        fixture.runtime(),
        access(fixture),
        &status(fixture, source_id)?,
        resource_id,
        &head,
        Caller::app(&no_cancel()),
    )?;
    Ok(changes.map(|changes| {
        changes
            .files
            .iter()
            .flat_map(|file| match &file.content {
                ContentChanges::Text(text) => text.lines.clone(),
                _ => Vec::new(),
            })
            .filter_map(|line| match line {
                ChangedLine::Added(text) => Some(format!("+{text}")),
                ChangedLine::Removed(text) => Some(format!("-{text}")),
                _ => None,
            })
            .collect()
    }))
}

fn check(
    fixture: &Fixture,
    source_id: &UpstreamSourceId,
    now_ms: i64,
) -> Result<Result<Option<UpstreamPin>, UpdateCheckFailure>, Box<dyn std::error::Error>> {
    let status = status(fixture, source_id)?;
    Ok(check_source(
        fixture.runtime(),
        access(fixture),
        &status,
        now_ms,
        Caller::app(&no_cancel()),
    )?)
}

fn last_check(
    fixture: &Fixture,
    source_id: &UpstreamSourceId,
) -> Result<UpstreamCheck, Box<dyn std::error::Error>> {
    Ok(status(fixture, source_id)?
        .last_check
        .ok_or("no check was recorded")?)
}

fn resource(
    fixture: &Fixture,
    resource_id: &ResourceId,
) -> Result<engine::read_models::ResourceDetail, Box<dyn std::error::Error>> {
    let generation = fixture.runtime().coordinator().current_generation()?;
    let CommandResult::Resource { detail } = fixture
        .runtime()
        .execute_direct(
            LibraryCommand::ReadResource {
                generation,
                resource_id: resource_id.clone(),
            },
            Actor::app(),
        )
        .map_err(|failure| failure.detail)?
    else {
        return Err("no detail".into());
    };
    Ok(*detail)
}

/// The update with every flagged row answered "Use update" on its own, taking everything.
fn taking_every_row(
    plan: &engine::upstream::UpstreamUpdatePlan,
) -> Vec<(ResourceId, domain::three_way::FileDecision)> {
    plan.members
        .iter()
        .flat_map(|member| {
            engine::source_review::member_rows(member)
                .into_iter()
                .map(|row| {
                    (
                        member.resource_id.clone(),
                        domain::three_way::FileDecision {
                            relative_path: row.relative_path,
                            aspect: row.aspect,
                            choice: domain::three_way::FileChoice::Observed,
                        },
                    )
                })
        })
        .collect()
}

/// Takes the offered update with every row at its default side (a both-sides row takes the
/// update), the way Use the update sends it.
fn take_update(
    fixture: &Fixture,
    source_id: &UpstreamSourceId,
) -> Result<MutationOutcome, Box<dyn std::error::Error>> {
    let status = status(fixture, source_id)?;
    let incoming = status
        .offered_update()
        .ok_or("no update is offered")?
        .clone();
    let read = read_update(
        fixture.runtime(),
        access(fixture),
        &status,
        &incoming,
        Caller::app(&no_cancel()),
    )?;
    let members = resolutions(&read.plan, &taking_every_row(&read.plan));
    mutate(fixture, resolve_update(&read, members)?)
}

/// The authority's fingerprint and the operation ledger's length: what a check must never move.
fn authority(fixture: &Fixture) -> Result<(String, i64), Box<dyn std::error::Error>> {
    authority_at(&fixture.library())
}

/// [`authority`] of the Library at `library`.
fn authority_at(library: &Path) -> Result<(String, i64), Box<dyn std::error::Error>> {
    let connection = rusqlite_connection(library)?;
    Ok((
        storage::test_support::authority_fingerprint(&connection)?,
        connection.query_row("SELECT COUNT(*) FROM operations", [], |row| row.get(0))?,
    ))
}

fn rusqlite_connection(library: &Path) -> Result<rusqlite::Connection, rusqlite::Error> {
    rusqlite::Connection::open(library.join("workspace.db"))
}

fn current(detail: &engine::read_models::ResourceDetail) -> &Resource {
    &detail.resource
}

// ---------------------------------------------------------------------------------------------
// Add and pin
// ---------------------------------------------------------------------------------------------

/// Adding a source resolves its branch to a commit, previews every member folder, and installs
/// exactly what was previewed: the pin is that commit and digest.
#[test]
fn add_previews_and_pins_the_commit_its_reference_resolved_to() -> TestResult {
    let Some(fixture) = Fixture::new("add_previews_and_pins_the_commit_its_reference_resolved_to")?
    else {
        return Ok(());
    };
    fixture.write("skills/notes/SKILL.md", NOTES, false)?;
    fixture.write("skills/review/SKILL.md", REVIEW, false)?;
    fixture.write("README.md", "# Skills\n", false)?;
    let commit = fixture.commit("first")?;
    let preview = preview_git(
        fixture.runtime(),
        &fixture.sources,
        &source(Some("skills"))?,
        None,
        Caller::app(&no_cancel()),
    )?;
    assert_eq!(preview.snapshot.commit.as_str(), commit);
    assert_eq!(
        preview.preview.members.len(),
        2,
        "one member per skill folder"
    );
    let (source_id, resource_ids) = install(&fixture, &preview, &[])?;
    assert_eq!(resource_ids.len(), 2);
    let status = status(&fixture, &source_id)?;
    assert_eq!(status.source.pin, preview.snapshot.pin());
    assert_eq!(status.identity, "github.com/acme/skills/skills");
    assert!(
        status
            .members
            .iter()
            .any(|member| member.resource_id == resource_ids[0])
    );
    assert!(fixture.delivered("release-notes/SKILL.md").is_file());
    Ok(())
}

/// A branch that moves between preview and install installs the previewed commit, never the new
/// one, in one click as the app installs; an install bound to other files than it carries is
/// refused.
#[test]
fn a_branch_moving_after_preview_installs_the_previewed_commit() -> TestResult {
    let Some(fixture) =
        Fixture::new("a_branch_moving_after_preview_installs_the_previewed_commit")?
    else {
        return Ok(());
    };
    fixture.write("SKILL.md", NOTES, false)?;
    let previewed = fixture.commit("first")?;
    let preview = preview_git(
        fixture.runtime(),
        &fixture.sources,
        &source(None)?,
        None,
        Caller::app(&no_cancel()),
    )?;
    fixture.write("SKILL.md", NOTES_V2, false)?;
    let moved = fixture.commit("second")?;
    assert_ne!(previewed, moved);

    // Bound to the moved branch's files but carrying the previewed ones: refused.
    let moved_preview = preview_git(
        fixture.runtime(),
        &fixture.sources,
        &source(None)?,
        None,
        Caller::app(&no_cancel()),
    )?;
    let LibraryMutation::InstallFromUpstream {
        kind, mut reviewed, ..
    } = install_from_upstream(
        &moved_preview.kind,
        &moved_preview.snapshot,
        answered(&moved_preview, &[])?,
        None,
        None,
    )
    else {
        return Err("not an install".into());
    };
    reviewed.members = answered(&preview, &[])?;
    let mismatched = LibraryMutation::InstallFromUpstream {
        kind,
        snapshot: Box::new((*preview.snapshot).clone()),
        reviewed,
    };
    assert!(
        mutate(&fixture, mismatched).is_err(),
        "a review of other files installs nothing"
    );
    assert!(source_statuses(fixture.runtime())?.is_empty());

    let MutationOutcome::UpstreamCommitted {
        source_id,
        resource_ids,
        ..
    } = mutate(
        &fixture,
        install_from_upstream(
            &preview.kind,
            &preview.snapshot,
            engine::one_click::one_click_members(
                &preview.preview,
                &engine::one_click::InstallChoices::default(),
            )
            .map_err(|refusal| refusal.to_string())?,
            None,
            None,
        ),
    )?
    else {
        return Err("the source did not install".into());
    };
    assert_eq!(
        status(&fixture, &source_id)?.source.pin.commit.as_str(),
        previewed
    );
    assert_eq!(
        current(&resource(&fixture, &resource_ids[0])?).entrypoint_content,
        NOTES
    );
    Ok(())
}

/// A fixture with the Resources an install added; `None` without git.
type Installed = Option<(Fixture, Vec<ResourceId>)>;

/// Adds a source whose skill holds a script and a permission field in one click, the
/// permission allowed or not; returns the fixture and the new Resources.
fn one_click_install(
    name: &str,
    allow_permissions: bool,
) -> Result<Installed, Box<dyn std::error::Error>> {
    let Some(fixture) = Fixture::new(name)? else {
        return Ok(None);
    };
    fixture.write("release-notes/SKILL.md", NOTES_WITH_TOOLS, false)?;
    fixture.write(
        "release-notes/scripts/run.sh",
        "#!/bin/sh\necho notes\n",
        true,
    )?;
    fixture.commit("first")?;
    let preview = preview_git(
        fixture.runtime(),
        &fixture.sources,
        &source(None)?,
        None,
        Caller::app(&no_cancel()),
    )?;
    let questions = engine::one_click::install_questions(&preview.preview);
    assert!(questions.asks_permissions());
    assert!(questions.clashes.is_empty());
    let choices = engine::one_click::InstallChoices {
        allow_permissions,
        ..engine::one_click::InstallChoices::default()
    };
    let MutationOutcome::UpstreamCommitted { resource_ids, .. } = mutate(
        &fixture,
        install_from_upstream(
            &preview.kind,
            &preview.snapshot,
            engine::one_click::one_click_members(&preview.preview, &choices)
                .map_err(|refusal| refusal.to_string())?,
            None,
            None,
        ),
    )?
    else {
        return Err("the source did not install".into());
    };
    let script = fixture.delivered("release-notes/scripts/run.sh");
    assert_eq!(
        fs::metadata(&script)?.permissions().mode() & 0o777,
        0o755,
        "a script is delivered as it is"
    );
    let generation = fixture.runtime().coordinator().current_generation()?;
    let CommandResult::WaitingApprovals { approvals } = fixture.runtime().execute_direct(
        LibraryCommand::ReadWaitingApprovals { generation },
        Actor::app(),
    )?
    else {
        return Err("the approvals query did not complete".into());
    };
    assert_eq!(
        approvals.count(),
        0,
        "a fresh install leaves nothing waiting"
    );
    let resource_ids = resource_ids.into_vec();
    Ok(Some((fixture, resource_ids)))
}

/// One click with permissions not allowed: the script is delivered executable, the permission
/// field is declined (so it does not wait) and left out of every harness.
#[test]
fn a_one_click_install_declines_permissions_without_leaving_them_waiting() -> TestResult {
    let Some((fixture, resource_ids)) = one_click_install(
        "a_one_click_install_declines_permissions_without_leaving_them_waiting",
        false,
    )?
    else {
        return Ok(());
    };
    let delivered = fs::read_to_string(fixture.delivered("release-notes/SKILL.md"))?;
    assert!(!delivered.contains("allowed-tools"), "{delivered}");
    let declines = storage::library_store::LibraryStore::open(fixture.library())?
        .file_declines(resource_ids[0].as_str())?;
    assert_eq!(
        declines
            .iter()
            .map(|decline| decline.path.as_str())
            .collect::<Vec<_>>(),
        ["SKILL.md"]
    );
    Ok(())
}

/// One click with permissions allowed: the permission field is delivered, nothing waits, and
/// nothing is declined.
#[test]
fn a_one_click_install_allowing_permissions_delivers_them() -> TestResult {
    let Some((fixture, resource_ids)) = one_click_install(
        "a_one_click_install_allowing_permissions_delivers_them",
        true,
    )?
    else {
        return Ok(());
    };
    let delivered = fs::read_to_string(fixture.delivered("release-notes/SKILL.md"))?;
    assert!(delivered.contains("allowed-tools"), "{delivered}");
    let store = storage::library_store::LibraryStore::open(fixture.library())?;
    assert!(store.file_declines(resource_ids[0].as_str())?.is_empty());
    assert_eq!(
        store
            .file_approvals(resource_ids[0].as_str())?
            .iter()
            .count(),
        1
    );
    Ok(())
}

// ---------------------------------------------------------------------------------------------
// Marketplaces (Phase 7)
// ---------------------------------------------------------------------------------------------

const MARKET: &str = r#"{
  "name": "acme-plugins",
  "owner": { "name": "Acme" },
  "plugins": [
    { "name": "release-tools", "source": "./plugins/release-tools", "version": "1.0.0",
      "description": "Release notes and tags" },
    { "name": "from-npm", "source": { "source": "npm", "package": "@acme/x" } },
    { "name": "formatter", "source": { "source": "url",
      "url": "https://gitlab.example.com/tools/formatter.git" } },
    { "name": "insecure", "source": { "source": "url", "url": "http://gitlab.example.com/a/b.git" } },
    { "name": "internal", "source": { "source": "url", "url": "https://10.0.0.5/a/b.git" } }
  ]
}"#;
const PLUGIN_ROOT_SKILL: &str = "---\nname: tag-release\ndescription: Tags a release.\n---\n\
Run `${CLAUDE_PLUGIN_ROOT}/scripts/tag.sh`.\n";
const AGENT: &str = "---\nname: release-reviewer\ndescription: Reviews releases.\n---\nReview.\n";

/// Writes the Claude Code marketplace fixture: one plugin with two skills (one naming its
/// plugin folder), an agent, hooks, and an MCP server.
fn write_market(fixture: &Fixture, version: &str, notes: &str) -> TestResult {
    fixture.write(
        ".claude-plugin/marketplace.json",
        &MARKET.replace("1.0.0", version),
        false,
    )?;
    let plugin = "plugins/release-tools";
    fixture.write(
        &format!("{plugin}/.claude-plugin/plugin.json"),
        &format!("{{\"name\": \"release-tools\", \"version\": \"{version}\"}}"),
        false,
    )?;
    fixture.write(&format!("{plugin}/skills/notes/SKILL.md"), notes, false)?;
    fixture.write(
        &format!("{plugin}/skills/tag/SKILL.md"),
        PLUGIN_ROOT_SKILL,
        false,
    )?;
    fixture.write(&format!("{plugin}/agents/reviewer.md"), AGENT, false)?;
    fixture.write(
        &format!("{plugin}/hooks/hooks.json"),
        "{\"hooks\": {}}",
        false,
    )?;
    fixture.write(
        &format!("{plugin}/scripts/tag.sh"),
        "#!/bin/sh\ngit tag x\n",
        true,
    )?;
    fixture.write(
        &format!("{plugin}/.mcp.json"),
        "{\"mcpServers\": {}}",
        false,
    )?;
    fixture.write("docs/README.md", "# Docs\n", false)?;
    Ok(())
}

fn plugin(name: &str) -> Result<UpstreamName, Box<dyn std::error::Error>> {
    Ok(UpstreamName::parse(name)?)
}

/// A repository with a marketplace catalog is not added as a plain source: the app reads its
/// catalog, and each plugin previews as one source whose skills and agent are members, with
/// its hooks and MCP server Not imported and its `${CLAUDE_PLUGIN_ROOT}` skill marked lossy.
/// A folder with no skill still holds nothing to add.
#[test]
fn a_marketplace_repository_is_browsed_and_a_plugin_installs_as_one_source() -> TestResult {
    let Some(fixture) =
        Fixture::new("a_marketplace_repository_is_browsed_and_a_plugin_installs_as_one_source")?
    else {
        return Ok(());
    };
    write_market(&fixture, "1.0.0", NOTES)?;
    fixture.commit("market")?;
    let cancel = no_cancel();
    let refused = preview_git(
        fixture.runtime(),
        &fixture.sources,
        &source(None)?,
        None,
        Caller::app(&cancel),
    );
    assert_eq!(refused, Err(SourceError::Marketplace));
    let empty = preview_git(
        fixture.runtime(),
        &fixture.sources,
        &source(Some("docs"))?,
        None,
        Caller::app(&cancel),
    );
    assert_eq!(empty, Err(SourceError::NothingToAdd));

    let market = read_marketplace(&fixture.sources, &source(None)?, Caller::app(&cancel))?;
    assert_eq!(market.catalog.name, "acme-plugins");
    assert!(market.catalog.flags.is_empty());
    assert_eq!(market.catalog.plugins.len(), 5);

    let preview = preview_plugin(
        fixture.runtime(),
        &fixture.sources,
        &market,
        &plugin("release-tools")?,
        None,
        Caller::app(&cancel),
    )?;
    assert_eq!(
        preview.kind.identity(),
        "github.com/acme/skills/plugins/release-tools"
    );
    let kinds = preview
        .preview
        .members
        .iter()
        .map(|member| {
            member
                .preview
                .as_ref()
                .map(|preview| preview.kind)
                .map_err(ToString::to_string)
        })
        .collect::<Result<Vec<_>, _>>()?;
    assert_eq!(
        kinds,
        [
            domain::resource::ResourceKind::Agent,
            domain::resource::ResourceKind::Skill,
            domain::resource::ResourceKind::Skill
        ]
    );
    assert_eq!(
        preview.not_imported,
        [
            engine::marketplace::NotImported::Hooks,
            engine::marketplace::NotImported::McpServers
        ]
    );
    assert_eq!(
        preview.lossy,
        [(
            Some(UpstreamPath::parse("skills/tag")?),
            engine::marketplace::LossyReason::UsesPluginFolder
        )]
    );
    let (source_id, resource_ids) = install(&fixture, &preview, &[])?;
    assert_eq!(resource_ids.len(), 3);
    let status = status(&fixture, &source_id)?;
    assert!(matches!(
        status.source.kind,
        UpstreamSourceKind::Marketplace { .. }
    ));
    assert!(
        !fixture.delivered("tag/scripts").exists() && !fixture.delivered("hooks").exists(),
        "a plugin's hooks and loose scripts are never delivered"
    );
    Ok(())
}

/// A marketplace repository over the bundle limits as a whole is still found by its catalog,
/// not refused as too large.
#[test]
fn a_marketplace_over_the_bundle_limits_is_still_found() -> TestResult {
    let limits = small_bundle_limits();
    let Some(fixture) = Fixture::with_limits(
        "a_marketplace_over_the_bundle_limits_is_still_found",
        limits,
    )?
    else {
        return Ok(());
    };
    write_market(&fixture, "1.0.0", NOTES)?;
    for index in 0..=limits.bundle.files {
        fixture.write(&format!("docs/page-{index}.md"), "x\n", false)?;
    }
    fixture.commit("large")?;
    let cancel = no_cancel();
    assert_eq!(
        preview_git(
            fixture.runtime(),
            &fixture.sources,
            &source(None)?,
            None,
            Caller::app(&cancel)
        ),
        Err(SourceError::Marketplace)
    );
    Ok(())
}

/// Bundle limits small enough that a test goes over them with a few dozen files, and large
/// enough for every plugin the fixtures write.
fn small_bundle_limits() -> GitLimits {
    GitLimits {
        bundle: harnesses::bundle_entries::BundleLimits {
            files: 24,
            ..harnesses::bundle_entries::BundleLimits::STANDARD
        },
        ..GitLimits::STANDARD
    }
}

/// A Codex marketplace lives in `.agents/plugins/`, and its plugins carry a Codex manifest.
#[test]
fn a_codex_marketplace_is_read_from_its_own_folder() -> TestResult {
    let Some(fixture) = Fixture::new("a_codex_marketplace_is_read_from_its_own_folder")? else {
        return Ok(());
    };
    fixture.write(
        ".agents/plugins/marketplace.json",
        r#"{"name": "example", "interface": {"displayName": "Example"}, "plugins": [
            {"name": "helper", "source": {"source": "local", "path": "./plugins/helper"},
             "policy": {"installation": "AVAILABLE"}, "category": "Productivity"}]}"#,
        false,
    )?;
    fixture.write(
        "plugins/helper/.codex-plugin/plugin.json",
        r#"{"name": "helper", "skills": "./skills/", "apps": "./.app.json"}"#,
        false,
    )?;
    fixture.write("plugins/helper/skills/setup/SKILL.md", NOTES, false)?;
    fixture.write("plugins/helper/.app.json", "{}", false)?;
    fixture.commit("codex")?;
    let cancel = no_cancel();
    assert_eq!(
        preview_git(
            fixture.runtime(),
            &fixture.sources,
            &source(None)?,
            None,
            Caller::app(&cancel)
        ),
        Err(SourceError::Marketplace)
    );
    let market = read_marketplace(&fixture.sources, &source(None)?, Caller::app(&cancel))?;
    let preview = preview_plugin(
        fixture.runtime(),
        &fixture.sources,
        &market,
        &plugin("helper")?,
        None,
        Caller::app(&cancel),
    )?;
    assert_eq!(preview.preview.members.len(), 1);
    assert_eq!(
        preview.not_imported,
        [engine::marketplace::NotImported::Apps]
    );
    Ok(())
}

/// An npm plugin is Not imported, and a plugin whose source breaks the source rules is refused,
/// both before anything is fetched; a plugin in another repository is shown as that host and
/// owner/repository and fetched from there.
#[test]
fn plugin_sources_elsewhere_are_shown_as_their_host_or_not_imported() -> TestResult {
    let Some(fixture) =
        Fixture::new("plugin_sources_elsewhere_are_shown_as_their_host_or_not_imported")?
    else {
        return Ok(());
    };
    write_market(&fixture, "1.0.0", NOTES)?;
    fixture.commit("market")?;
    // The formatter's own repository, served for its stored https URL.
    let other = fixture.temp.path().join("formatter");
    fs::create_dir_all(other.join("skills/format"))?;
    fs::write(other.join("skills/format/SKILL.md"), REVIEW)?;
    for args in [
        &["init", "--quiet", "--initial-branch=main"][..],
        &["add", "-A"],
        &["commit", "--quiet", "-m", "formatter"],
    ] {
        let status = Command::new(&fixture.git)
            .env_clear()
            .env("PATH", search_path())
            .env("HOME", fixture.temp.path().join("home"))
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_AUTHOR_NAME", "F")
            .env("GIT_AUTHOR_EMAIL", "f@example.invalid")
            .env("GIT_COMMITTER_NAME", "F")
            .env("GIT_COMMITTER_EMAIL", "f@example.invalid")
            .current_dir(&other)
            .args(args)
            .status()?;
        assert!(status.success(), "git {args:?}");
    }
    fixture.sources.serve(
        "https://gitlab.example.com/tools/formatter.git",
        format!("file://{}", other.display()),
    );
    let cancel = no_cancel();
    let market = read_marketplace(&fixture.sources, &source(None)?, Caller::app(&cancel))?;
    let preview =
        |name: &str| -> Result<Result<GitPreview, SourceError>, Box<dyn std::error::Error>> {
            Ok(preview_plugin(
                fixture.runtime(),
                &fixture.sources,
                &market,
                &plugin(name)?,
                None,
                Caller::app(&cancel),
            ))
        };
    let npm = preview("from-npm")?;
    assert!(
        matches!(&npm, Err(SourceError::PluginUnavailable(reason)) if reason.contains("npm")),
        "{npm:?}"
    );
    let insecure = preview("insecure")?;
    assert_eq!(
        insecure.map(|_| ()).map_err(|error| error.kind()),
        Err(SourceErrorKind::PluginUnavailable),
        "an http source is refused by the source rules"
    );
    let internal = preview("internal")?;
    assert!(
        matches!(&internal, Err(SourceError::PluginUnavailable(reason)) if reason.contains("private")),
        "a catalog never points Kitling at the user's own network: {internal:?}"
    );
    let formatter = preview("formatter")?.map_err(|error| error.to_string())?;
    assert_eq!(
        formatter.kind.identity(),
        "gitlab.example.com/tools/formatter"
    );
    assert_eq!(formatter.kind.short_name(), "tools/formatter");
    assert_eq!(formatter.preview.members.len(), 1);
    Ok(())
}

/// A catalog over 1 MB is refused before it is parsed; a catalog naming itself after a known
/// marketplace from another repository is flagged.
#[test]
fn an_oversized_or_lookalike_catalog_is_refused_or_flagged() -> TestResult {
    let Some(fixture) = Fixture::new("an_oversized_or_lookalike_catalog_is_refused_or_flagged")?
    else {
        return Ok(());
    };
    let padding = "x".repeat(harnesses::marketplace::MAX_CATALOG_BYTES);
    fixture.write(
        ".claude-plugin/marketplace.json",
        &format!("{{\"name\": \"big\", \"plugins\": [], \"pad\": \"{padding}\"}}"),
        false,
    )?;
    fixture.commit("big")?;
    let cancel = no_cancel();
    assert_eq!(
        read_marketplace(&fixture.sources, &source(None)?, Caller::app(&cancel)),
        Err(SourceError::Catalog(
            harnesses::marketplace::CatalogError::TooLarge
        ))
    );
    fixture.write(
        ".claude-plugin/marketplace.json",
        r#"{"name": "claude-plugins-official", "plugins": []}"#,
        false,
    )?;
    fixture.commit("lookalike")?;
    let market = read_marketplace(&fixture.sources, &source(None)?, Caller::app(&cancel))?;
    assert!(
        market
            .catalog
            .flags
            .contains(&engine::marketplace::CatalogFlag::Lookalike {
                known: "claude-plugins-official"
            })
    );
    Ok(())
}

/// A plugin's version bump that changes two skills is offered once and reviewed as one plugin;
/// taking it updates both. The version is display only: a bump that changes no member offers
/// nothing.
#[test]
fn a_plugin_version_bump_is_one_grouped_review() -> TestResult {
    let Some(fixture) = Fixture::new("a_plugin_version_bump_is_one_grouped_review")? else {
        return Ok(());
    };
    write_market(&fixture, "1.0.0", NOTES)?;
    fixture.commit("v1")?;
    let cancel = no_cancel();
    let market = read_marketplace(&fixture.sources, &source(None)?, Caller::app(&cancel))?;
    let preview = preview_plugin(
        fixture.runtime(),
        &fixture.sources,
        &market,
        &plugin("release-tools")?,
        None,
        Caller::app(&cancel),
    )?;
    let (source_id, _) = install(&fixture, &preview, &[])?;

    write_market(&fixture, "1.0.1", NOTES)?;
    fixture.commit("v1.0.1: version only")?;
    assert_eq!(
        check(&fixture, &source_id, 10)?,
        Ok(None),
        "a version alone offers nothing"
    );

    write_market(&fixture, "2.0.0", NOTES_V2)?;
    fixture.write(
        "plugins/release-tools/agents/reviewer.md",
        &AGENT.replace("Review.", "Review carefully."),
        false,
    )?;
    let v2 = fixture.commit("v2")?;
    let offered = check(&fixture, &source_id, 20)?.map_err(|failure| failure.message)?;
    assert_eq!(offered.map(|pin| pin.commit.to_string()), Some(v2));
    let status = status(&fixture, &source_id)?;
    let incoming = status
        .offered_update()
        .ok_or("an update is offered")?
        .clone();
    let read = read_update(
        fixture.runtime(),
        access(&fixture),
        &status,
        &incoming,
        Caller::app(&cancel),
    )?;
    assert_eq!(
        read.plan
            .members
            .iter()
            .filter(|member| member.changes())
            .count(),
        2,
        "the skill and the agent in one review"
    );
    take_update(&fixture, &source_id)?;
    assert_eq!(status_pin(&fixture, &source_id)?, incoming);
    Ok(())
}

fn status_pin(
    fixture: &Fixture,
    source_id: &UpstreamSourceId,
) -> Result<UpstreamPin, Box<dyn std::error::Error>> {
    Ok(status(fixture, source_id)?.source.pin)
}

/// A git repository beside the fixture's upstream, holding `files` in one commit.
fn side_repository(
    fixture: &Fixture,
    name: &str,
    files: &[(&str, &str)],
) -> Result<PathBuf, Box<dyn std::error::Error>> {
    let root = fixture.temp.path().join(name);
    for (path, content) in files {
        let file = root.join(path);
        fs::create_dir_all(file.parent().ok_or("a file has a folder")?)?;
        fs::write(file, content)?;
    }
    for args in [
        &["init", "--quiet", "--initial-branch=main"][..],
        &["add", "-A"],
        &["commit", "--quiet", "-m", name],
    ] {
        let status = Command::new(&fixture.git)
            .env_clear()
            .env("PATH", search_path())
            .env("HOME", fixture.temp.path().join("home"))
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_AUTHOR_NAME", "F")
            .env("GIT_AUTHOR_EMAIL", "f@example.invalid")
            .env("GIT_COMMITTER_NAME", "F")
            .env("GIT_COMMITTER_EMAIL", "f@example.invalid")
            .current_dir(&root)
            .args(args)
            .status()?;
        if !status.success() {
            return Err(format!("git {args:?} failed").into());
        }
    }
    Ok(root)
}

/// Installs the fixture marketplace's `release-tools` plugin.
fn install_release_tools(
    fixture: &Fixture,
) -> Result<(UpstreamSourceId, GitPreview), Box<dyn std::error::Error>> {
    let cancel = no_cancel();
    let market = read_marketplace(&fixture.sources, &source(None)?, Caller::app(&cancel))?;
    let preview = preview_plugin(
        fixture.runtime(),
        &fixture.sources,
        &market,
        &plugin("release-tools")?,
        None,
        Caller::app(&cancel),
    )?;
    let (source_id, _) = install(fixture, &preview, &[])?;
    Ok((source_id, preview))
}

/// A plugin in a folder of the catalog repository is read at the commit the catalog was read
/// at, never the moving reference.
#[test]
fn a_plugin_in_the_catalog_repository_is_pinned_to_the_catalogs_commit() -> TestResult {
    let Some(fixture) =
        Fixture::new("a_plugin_in_the_catalog_repository_is_pinned_to_the_catalogs_commit")?
    else {
        return Ok(());
    };
    write_market(&fixture, "1.0.0", NOTES)?;
    let commit = fixture.commit("market")?;
    let (_, preview) = install_release_tools(&fixture)?;
    let UpstreamSourceKind::Marketplace { location, .. } = &preview.kind else {
        return Err("a plugin".into());
    };
    assert_eq!(
        location.reference.as_ref().map(GitReference::as_str),
        Some(commit.as_str())
    );
    assert_eq!(preview.snapshot.commit.as_str(), commit);
    Ok(())
}

/// A fixture `git` on a fresh [`GitSources`] over the fixture's cache, as after a restart, with
/// the stored URL served from where the work tree was (so the cache entry is the same one).
fn restarted_sources(fixture: &Fixture) -> Result<GitSources, Box<dyn std::error::Error>> {
    let fetcher = Git::for_tests(
        vec![
            ("PATH".into(), search_path()),
            (
                "HOME".into(),
                fixture.temp.path().join("home").into_os_string(),
            ),
        ],
        None,
        true,
        GitLimits::STANDARD,
    )?;
    let sources = GitSources::for_tests(fetcher, fixture.temp.path().join("cache"));
    sources.serve(URL, format!("file://{}", fixture.work().display()));
    Ok(sources)
}

/// After a restart with no network, a followed marketplace's catalog is read from the git cache
/// alone, at the commit its folder plugin is pinned to, with its other plugins listed. A commit
/// the cache lacks is an error even when the remote has it, so nothing is ever fetched; a
/// plugin from another repository (whose catalog commit is not known offline) and any other
/// source kind are unsupported.
#[test]
fn a_followed_marketplace_catalog_is_read_offline_from_the_cache() -> TestResult {
    let Some(fixture) =
        Fixture::new("a_followed_marketplace_catalog_is_read_offline_from_the_cache")?
    else {
        return Ok(());
    };
    write_market(&fixture, "1.0.0", NOTES)?;
    let commit = fixture.commit("market")?;
    let (source_id, preview) = install_release_tools(&fixture)?;
    let pin = status_pin(&fixture, &source_id)?;
    let cancel = no_cancel();

    // The remote is gone: a fetch would fail.
    let moved = fixture.temp.path().join("moved-away");
    fs::rename(fixture.work(), &moved)?;
    let restarted = restarted_sources(&fixture)?;
    let market = read_followed_marketplace(&restarted, &preview.kind, &pin, Caller::app(&cancel))?;
    assert_eq!(market.commit.as_str(), commit);
    assert_eq!(market.source, source(None)?);
    assert_eq!(market.catalog.name, "acme-plugins");
    assert_eq!(
        market
            .catalog
            .plugins
            .iter()
            .map(|plugin| plugin.name.as_str())
            .collect::<Vec<_>>(),
        [
            "release-tools",
            "from-npm",
            "formatter",
            "insecure",
            "internal"
        ]
    );

    // The remote is back with a newer commit the cache lacks: still nothing is fetched.
    fs::rename(&moved, fixture.work())?;
    write_market(&fixture, "2.0.0", NOTES_V2)?;
    let newer = fixture.commit("market v2")?;
    let unfetched = UpstreamPin {
        commit: domain::upstream::CommitId::parse(&newer)?,
        upstream_digest: pin.upstream_digest.clone(),
    };
    let restarted = restarted_sources(&fixture)?;
    assert_eq!(
        read_followed_marketplace(&restarted, &preview.kind, &unfetched, Caller::app(&cancel)),
        Err(SourceError::Git(crate::git::GitError::NotCached))
    );
    assert!(
        matches!(
            restarted.fetch(&source(None)?, Caller::app(&cancel)),
            Ok(fetched) if fetched.snapshot.commit.as_str() == newer
        ),
        "the remote had the commit, so only a fetch was missing"
    );

    let UpstreamSourceKind::Marketplace {
        catalog,
        plugin,
        definition,
        ..
    } = preview.kind
    else {
        return Err("a plugin".into());
    };
    let elsewhere = UpstreamSourceKind::Marketplace {
        catalog,
        plugin,
        location: ProposedSource::parse("https://github.com/other/formatter", None, None)?,
        definition,
    };
    assert_eq!(
        read_followed_marketplace(&restarted, &elsewhere, &pin, Caller::app(&cancel)),
        Err(SourceError::Unsupported)
    );
    assert_eq!(
        read_followed_marketplace(
            &restarted,
            &source(None)?.kind(),
            &pin,
            Caller::app(&cancel)
        ),
        Err(SourceError::Unsupported)
    );
    Ok(())
}

/// A catalog moving an installed plugin to another repository or host fetches nothing from
/// there: the check records the move with the new identity, offers no update, and the plugin
/// shows as Unavailable until it is installed again from Discover.
#[test]
fn a_catalog_moving_a_plugin_to_another_repository_records_the_move() -> TestResult {
    let Some(fixture) =
        Fixture::new("a_catalog_moving_a_plugin_to_another_repository_records_the_move")?
    else {
        return Ok(());
    };
    write_market(&fixture, "1.0.0", NOTES)?;
    fixture.commit("market")?;
    let (source_id, _) = install_release_tools(&fixture)?;
    // Served from nowhere: had the check fetched it, it would fail as not found, not moved.
    fixture.sources.serve(
        "https://gitlab.example.com/tools/release.git",
        format!("file://{}", fixture.temp.path().join("nowhere").display()),
    );
    for (moved_to, catalog_source) in [
        (
            "gitlab.example.com/tools/release",
            r#"{ "source": "url", "url": "https://gitlab.example.com/tools/release.git" }"#,
        ),
        (
            "github.com/someone-else/release-tools",
            r#"{ "source": "github", "repo": "someone-else/release-tools" }"#,
        ),
    ] {
        fixture.write(
            ".claude-plugin/marketplace.json",
            &MARKET.replace(r#""./plugins/release-tools""#, catalog_source),
            false,
        )?;
        write_market_plugin_v2(&fixture)?;
        fixture.commit("moved")?;
        let checked = check(&fixture, &source_id, 10)?;
        let failure = checked.err().ok_or("a move is not an update")?;
        assert_eq!(failure.kind, engine::upstream::UpdateCheckErrorKind::Moved);
        let check = last_check(&fixture, &source_id)?;
        assert_eq!(check.moved_to(), Some(moved_to));
        assert!(check.unavailable());
        assert_eq!(status(&fixture, &source_id)?.offered_update(), None);
    }
    Ok(())
}

/// The plugin's own files changed upstream (a v2 of the notes skill).
fn write_market_plugin_v2(fixture: &Fixture) -> TestResult {
    fixture.write(
        "plugins/release-tools/skills/notes/SKILL.md",
        NOTES_V2,
        false,
    )
}

/// A catalog moving a plugin to another folder of the same repository is an ordinary update:
/// offered, reviewed from the new folder, and taking it follows the plugin there.
#[test]
fn a_catalog_moving_a_plugin_within_its_repository_is_an_ordinary_update() -> TestResult {
    let Some(fixture) =
        Fixture::new("a_catalog_moving_a_plugin_within_its_repository_is_an_ordinary_update")?
    else {
        return Ok(());
    };
    write_market(&fixture, "1.0.0", NOTES)?;
    fixture.commit("market")?;
    let (source_id, _) = install_release_tools(&fixture)?;
    fs::rename(
        fixture.work().join("plugins/release-tools"),
        fixture.work().join("plugins/release"),
    )?;
    fixture.write(
        ".claude-plugin/marketplace.json",
        &MARKET.replace("./plugins/release-tools", "./plugins/release"),
        false,
    )?;
    fixture.write("plugins/release/skills/notes/SKILL.md", NOTES_V2, false)?;
    let moved = fixture.commit("moved within the repository")?;
    let offered = check(&fixture, &source_id, 10)?.map_err(|failure| failure.message)?;
    assert_eq!(offered.map(|pin| pin.commit.to_string()), Some(moved));
    take_update(&fixture, &source_id)?;
    let UpstreamSourceKind::Marketplace { location, .. } =
        status(&fixture, &source_id)?.source.kind
    else {
        return Err("a plugin".into());
    };
    assert_eq!(location.path, Some(UpstreamPath::parse("plugins/release")?));
    Ok(())
}

/// A plugin Claude Code also installed is checked at the marketplace's newest commit: what the
/// harness recorded no longer steers Kitling's updates.
#[test]
fn a_plugin_a_harness_installed_is_checked_at_the_newest_commit() -> TestResult {
    let Some(fixture) =
        Fixture::new("a_plugin_a_harness_installed_is_checked_at_the_newest_commit")?
    else {
        return Ok(());
    };
    write_market(&fixture, "1.0.0", NOTES)?;
    fixture.commit("market")?;
    let (source_id, _) = install_release_tools(&fixture)?;
    write_market_plugin_v2(&fixture)?;
    let installed = fixture.commit("v2, which Claude Code installed")?;
    write_market(
        &fixture,
        "3.0.0",
        "---\nname: release-notes\ndescription: v3.\n---\n# 3\n",
    )?;
    let newest = fixture.commit("v3, not installed anywhere")?;

    claude_installed(&fixture, &installed)?;

    let offered = check(&fixture, &source_id, 10)?.map_err(|failure| failure.message)?;
    assert_eq!(offered.map(|pin| pin.commit.to_string()), Some(newest));
    Ok(())
}

/// Claude Code installed the fixture's `release-tools` at `commit`, with v2 of its notes skill,
/// and the plugins were observed.
fn claude_installed(fixture: &Fixture, commit: &str) -> TestResult {
    let home = fixture.temp.path().join("home");
    let cache = home.join(".claude/plugins/cache/acme-plugins/release-tools/2.0.0");
    fs::create_dir_all(cache.join("skills/notes"))?;
    fs::write(cache.join("skills/notes/SKILL.md"), NOTES_V2)?;
    fs::write(
        home.join(".claude/plugins/installed_plugins.json"),
        format!(
            "{{\"version\": 2, \"plugins\": {{\"release-tools@acme-plugins\": [{{\"scope\": \
             \"user\", \"installPath\": {:?}, \"gitCommitSha\": {commit:?}}}]}}}}",
            cache.display().to_string()
        ),
    )?;
    fs::write(
        home.join(".claude/plugins/known_marketplaces.json"),
        "{\"acme-plugins\": {\"source\": {\"source\": \"github\", \"repo\": \"acme/skills\"}}}",
    )?;
    fs::write(
        home.join(".claude/settings.json"),
        "{\"enabledPlugins\": {\"release-tools@acme-plugins\": true}}",
    )?;
    fixture
        .runtime()
        .harness_configuration()
        .replace(true, [HarnessId::ClaudeCode, HarnessId::Cursor]);
    fixture.runtime().request_plugin_observation();
    fixture.runtime().run_until_idle();
    Ok(())
}

/// A plugin Claude Code already has moves into Kitling at the marketplace's newest commit,
/// the version its Install sheet shows, not the older one Claude Code recorded.
#[test]
fn a_plugin_a_harness_has_is_installed_at_the_newest_commit() -> TestResult {
    let Some(fixture) = Fixture::new("a_plugin_a_harness_has_is_installed_at_the_newest_commit")?
    else {
        return Ok(());
    };
    write_market(&fixture, "2.0.0", NOTES_V2)?;
    let installed = fixture.commit("v2, which Claude Code installed")?;
    write_market(
        &fixture,
        "3.0.0",
        "---\nname: release-notes\ndescription: v3.\n---\n# 3\n",
    )?;
    let newest = fixture.commit("v3, not installed anywhere")?;
    claude_installed(&fixture, &installed)?;

    let (source_id, preview) = install_release_tools(&fixture)?;

    assert_eq!(preview.snapshot.commit.as_str(), newest);
    assert_eq!(
        check(&fixture, &source_id, 10)?.map_err(|failure| failure.message)?,
        None
    );
    Ok(())
}

/// A plugin its marketplace no longer lists moves from Claude Code's installed copy, recorded as
/// the marketplace's plugin so a later check still asks the marketplace for it.
#[test]
fn an_unlisted_plugin_moves_from_its_cache_copy() -> TestResult {
    let Some(fixture) = Fixture::new("an_unlisted_plugin_moves_from_its_cache_copy")? else {
        return Ok(());
    };
    write_market(&fixture, "1.0.0", NOTES)?;
    fixture.commit("market")?;
    let home = fixture.temp.path().join("home");
    let cache = home.join(".claude/plugins/cache/acme-plugins/old-tools/1.0.0");
    fs::create_dir_all(cache.join("skills/review"))?;
    fs::write(cache.join("skills/review/SKILL.md"), REVIEW)?;
    fs::write(
        home.join(".claude/plugins/installed_plugins.json"),
        format!(
            "{{\"version\": 2, \"plugins\": {{\"old-tools@acme-plugins\": [{{\"scope\": \
             \"user\", \"installPath\": {:?}}}]}}}}",
            cache.display().to_string()
        ),
    )?;
    fs::write(
        home.join(".claude/plugins/known_marketplaces.json"),
        "{\"acme-plugins\": {\"source\": {\"source\": \"github\", \"repo\": \"acme/skills\"}}}",
    )?;
    fs::write(
        home.join(".claude/settings.json"),
        "{\"enabledPlugins\": {\"old-tools@acme-plugins\": true}}",
    )?;
    fixture
        .runtime()
        .harness_configuration()
        .replace(true, [HarnessId::ClaudeCode, HarnessId::Cursor]);
    fixture.runtime().request_plugin_observation();
    fixture.runtime().run_until_idle();

    let installed = installed_plugins(fixture.runtime())?;
    let old_tools = installed
        .iter()
        .find(|installed| installed.plugin == "old-tools")
        .ok_or("Claude Code's plugin was observed")?;
    let folder = old_tools
        .claude_folder
        .clone()
        .ok_or("the plugin's installed copy is known")?;
    assert_eq!(fs::canonicalize(&folder)?, fs::canonicalize(&cache)?);
    let cancel = no_cancel();
    let market = read_marketplace(&fixture.sources, &source(None)?, Caller::app(&cancel))?;
    assert!(market.catalog.plugin(&plugin("old-tools")?).is_none());

    let preview = preview_installed_plugin(
        fixture.runtime(),
        &market,
        &plugin("old-tools")?,
        &folder,
        None,
    )?;
    let (source_id, resource_ids) = install(&fixture, &preview, &[])?;
    assert_eq!(resource_ids.len(), 1);
    assert_eq!(
        resource(&fixture, &resource_ids[0])?.resource.name,
        "code-review"
    );
    let UpstreamSourceKind::Marketplace {
        catalog, plugin, ..
    } = status(&fixture, &source_id)?.source.kind
    else {
        return Err("the copy is recorded as the marketplace's plugin".into());
    };
    assert_eq!(catalog.url.identity(), "github.com/acme/skills");
    assert_eq!(plugin.as_str(), "old-tools");
    assert!(
        check(&fixture, &source_id, 10)?.is_err(),
        "a check asks the marketplace, which still does not list it"
    );
    Ok(())
}

/// An update found before the catalog became unreadable is still reviewed from where the
/// plugin was, not refused for the catalog.
#[test]
fn an_update_is_read_from_the_stored_location_when_the_catalog_fails() -> TestResult {
    let Some(fixture) =
        Fixture::new("an_update_is_read_from_the_stored_location_when_the_catalog_fails")?
    else {
        return Ok(());
    };
    write_market(&fixture, "1.0.0", NOTES)?;
    fixture.commit("market")?;
    let (source_id, preview) = install_release_tools(&fixture)?;
    let UpstreamSourceKind::Marketplace { location, .. } = &preview.kind else {
        return Err("a plugin".into());
    };
    let pinned = location.reference.clone();
    // The catalog keeps naming the same folder at a newer commit, which has the update.
    write_market_plugin_v2(&fixture)?;
    fixture.commit("v2")?;
    check(&fixture, &source_id, 10)?.map_err(|failure| failure.message)?;
    let status = status(&fixture, &source_id)?;
    let incoming = status.offered_update().ok_or("an update")?.clone();
    fixture.write(".claude-plugin/marketplace.json", "not json", false)?;
    fixture.commit("broken catalog")?;
    let read = read_update(
        fixture.runtime(),
        access(&fixture),
        &status,
        &incoming,
        Caller::app(&no_cancel()),
    );
    // The offered pin names its own commit, so the stored folder reads it from the cache.
    let read = read?;
    assert_eq!(read.kind, preview.kind, "read where the plugin was");
    assert!(
        read.plan
            .members
            .iter()
            .any(engine::upstream::UpstreamMemberUpdate::changes)
    );
    assert!(pinned.is_some());
    Ok(())
}

/// A plugin in a repository that shares the catalog's host and owner is fetched with the
/// user's credentials (their git configuration applies); any other host or owner is fetched
/// anonymously, even by the app.
#[test]
fn a_plugin_gets_credentials_only_from_the_catalogs_own_host_and_owner() -> TestResult {
    let Some(fixture) =
        Fixture::new("a_plugin_gets_credentials_only_from_the_catalogs_own_host_and_owner")?
    else {
        return Ok(());
    };
    fixture.write(
        ".claude-plugin/marketplace.json",
        r#"{"name": "acme", "plugins": [
            {"name": "sibling", "source": {"source": "url",
             "url": "https://github.com/acme/sibling.git"}},
            {"name": "stranger", "source": {"source": "url",
             "url": "https://gitlab.example.com/acme/stranger.git"}},
            {"name": "neighbour", "source": {"source": "github", "repo": "other/neighbour"}}]}"#,
        false,
    )?;
    fixture.commit("market")?;
    // Each plugin is served from `real/`; the user's own git configuration (read only with
    // their credentials) rewrites `real/` to `decoy/`.
    let real = |name: &str| -> Result<PathBuf, Box<dyn std::error::Error>> {
        side_repository(
            &fixture,
            &format!("real/{name}"),
            &[("skills/real/SKILL.md", NOTES)],
        )
    };
    let decoy = |name: &str| -> Result<PathBuf, Box<dyn std::error::Error>> {
        side_repository(
            &fixture,
            &format!("decoy/{name}"),
            &[("skills/decoy/SKILL.md", REVIEW)],
        )
    };
    for (url, name) in [
        ("https://github.com/acme/sibling.git", "sibling"),
        ("https://gitlab.example.com/acme/stranger.git", "stranger"),
        ("https://github.com/other/neighbour", "neighbour"),
    ] {
        fixture
            .sources
            .serve(url, format!("file://{}", real(name)?.display()));
        decoy(name)?;
    }
    fs::write(
        fixture.temp.path().join("home/.gitconfig"),
        format!(
            "[url \"file://{0}/decoy/\"]\n\tinsteadOf = file://{0}/real/\n",
            fixture.temp.path().display()
        ),
    )?;
    let cancel = no_cancel();
    let market = read_marketplace(&fixture.sources, &source(None)?, Caller::app(&cancel))?;
    let member = |name: &str| -> Result<String, Box<dyn std::error::Error>> {
        let preview = preview_plugin(
            fixture.runtime(),
            &fixture.sources,
            &market,
            &plugin(name)?,
            None,
            Caller::app(&cancel),
        )?;
        Ok(preview.preview.members[0]
            .upstream_path
            .as_ref()
            .map_or_default(ToString::to_string))
    };
    assert_eq!(
        member("sibling")?,
        "skills/decoy",
        "the catalog's own owner: the user's configuration applies"
    );
    assert_eq!(
        member("stranger")?,
        "skills/real",
        "another host: anonymous"
    );
    assert_eq!(
        member("neighbour")?,
        "skills/real",
        "another owner: anonymous"
    );
    Ok(())
}

/// A marketplace read anonymously (one discovery found) keeps that: every plugin reached from
/// it is fetched anonymously, even one sharing the catalog's host and owner and previewed by
/// the app with the user's authority.
#[test]
fn a_plugin_of_a_discovered_marketplace_is_fetched_anonymously() -> TestResult {
    let Some(fixture) =
        Fixture::new("a_plugin_of_a_discovered_marketplace_is_fetched_anonymously")?
    else {
        return Ok(());
    };
    fixture.write(
        ".claude-plugin/marketplace.json",
        r#"{"name": "acme", "plugins": [
            {"name": "sibling", "source": {"source": "url",
             "url": "https://github.com/acme/sibling.git"}}]}"#,
        false,
    )?;
    fixture.commit("market")?;
    // Served from `real/`; the user's own git configuration (read only with their
    // credentials) rewrites `real/` to `decoy/`.
    let real = side_repository(&fixture, "real/sibling", &[("skills/real/SKILL.md", NOTES)])?;
    side_repository(
        &fixture,
        "decoy/sibling",
        &[("skills/decoy/SKILL.md", REVIEW)],
    )?;
    fixture.sources.serve(
        "https://github.com/acme/sibling.git",
        format!("file://{}", real.display()),
    );
    fs::write(
        fixture.temp.path().join("home/.gitconfig"),
        format!(
            "[url \"file://{0}/decoy/\"]\n\tinsteadOf = file://{0}/real/\n",
            fixture.temp.path().display()
        ),
    )?;
    let cancel = no_cancel();
    let followed = read_marketplace(&fixture.sources, &source(None)?, Caller::app(&cancel))?;
    let discovered = read_marketplace(
        &fixture.sources,
        &source(None)?,
        Caller::app(&cancel).anonymous(),
    )?;
    assert!(!followed.anonymous);
    assert!(discovered.anonymous, "read anonymously: discovered");
    let member = |market: &Marketplace| -> Result<String, Box<dyn std::error::Error>> {
        let preview = preview_plugin(
            fixture.runtime(),
            &fixture.sources,
            market,
            &plugin("sibling")?,
            None,
            Caller::app(&cancel),
        )?;
        Ok(preview.preview.members[0]
            .upstream_path
            .as_ref()
            .map_or_default(ToString::to_string))
    };
    assert_eq!(
        member(&followed)?,
        "skills/decoy",
        "a marketplace the user added: their configuration applies"
    );
    assert_eq!(
        member(&discovered)?,
        "skills/real",
        "a discovered marketplace: anonymous, whatever the caller"
    );
    Ok(())
}

/// A plugin command reaches Claude Code as a skill, so its `hooks` is a permission the install
/// asks about, like a skill's.
#[test]
fn a_plugin_commands_hooks_are_a_permission_to_decide() -> TestResult {
    let Some(fixture) = Fixture::new("a_plugin_commands_hooks_are_a_permission_to_decide")? else {
        return Ok(());
    };
    write_market(&fixture, "1.0.0", NOTES)?;
    fixture.write(
        "plugins/release-tools/commands/deploy.md",
        "---\ndescription: Deploys.\nhooks:\n  PreToolUse:\n    - run\n---\nDeploy.\n",
        false,
    )?;
    fixture.commit("market")?;
    let cancel = no_cancel();
    let market = read_marketplace(&fixture.sources, &source(None)?, Caller::app(&cancel))?;
    let preview = preview_plugin(
        fixture.runtime(),
        &fixture.sources,
        &market,
        &plugin("release-tools")?,
        None,
        Caller::app(&cancel),
    )?;
    let command = preview
        .preview
        .members
        .iter()
        .find(|member| {
            member.upstream_path.as_ref().map(UpstreamPath::as_str) == Some("commands/deploy.md")
        })
        .and_then(|member| member.preview.as_ref().ok())
        .ok_or("the command is a member")?;
    assert!(
        command
            .decisions
            .iter()
            .any(|decision| decision.permissions.is_some()),
        "{:?}",
        command.decisions
    );
    Ok(())
}

// ---------------------------------------------------------------------------------------------
// Update checks, keep and take
// ---------------------------------------------------------------------------------------------

/// A new commit with a different digest is offered, never applied; skipping it stops the
/// offer until the source changes again; taking it moves the pin and the Library copy.
#[test]
fn an_update_is_offered_then_skipped_or_taken() -> TestResult {
    let Some(fixture) = Fixture::new("an_update_is_offered_then_skipped_or_taken")? else {
        return Ok(());
    };
    fixture.write("SKILL.md", NOTES, false)?;
    fixture.commit("first")?;
    let preview = preview_git(
        fixture.runtime(),
        &fixture.sources,
        &source(None)?,
        None,
        Caller::app(&no_cancel()),
    )?;
    let (source_id, resource_ids) = install(&fixture, &preview, &[])?;
    let pin = status(&fixture, &source_id)?.source.pin;
    assert_eq!(check(&fixture, &source_id, 1)?, Ok(None), "nothing new");

    // An empty commit moves the branch but not the files: nothing is offered.
    fixture.commit("empty")?;
    assert_eq!(check(&fixture, &source_id, 2)?, Ok(None));

    fixture.write("SKILL.md", NOTES_V2, false)?;
    let second = fixture.commit("second")?;
    let offered = check(&fixture, &source_id, 3)?.map_err(|failure| failure.message)?;
    let offered = offered.ok_or("an update is offered")?;
    assert_eq!(offered.commit.as_str(), second);
    assert_eq!(
        status(&fixture, &source_id)?.source.pin,
        pin,
        "nothing applied"
    );
    assert_eq!(
        current(&resource(&fixture, &resource_ids[0])?).entrypoint_content,
        NOTES
    );

    // See changes shows the waiting update against the current version before it applies.
    assert_eq!(
        waiting_lines(&fixture, &source_id, &resource_ids[0])?,
        Some(vec!["-# Notes".to_owned(), "+# Notes, better".to_owned()])
    );
    assert_eq!(check(&fixture, &source_id, 4)?, Ok(Some(offered)));

    // The source changes again: offered again, and taken.
    fixture.write(
        "SKILL.md",
        REVIEW.replace("code-review", "release-notes").as_str(),
        false,
    )?;
    let third = fixture.commit("third")?;
    check(&fixture, &source_id, 5)?.map_err(|failure| failure.message)?;
    assert_eq!(
        last_check(&fixture, &source_id)?.changed_members,
        resource_ids
    );
    take_update(&fixture, &source_id)?;
    let status = status(&fixture, &source_id)?;
    assert_eq!(status.source.pin.commit.as_str(), third);
    assert_eq!(status.offered_update(), None);
    assert!(
        status
            .last_check
            .as_ref()
            .is_some_and(|check| check.changed_members.is_empty()),
        "the members the old pin's check found changed are forgotten when the pin moves"
    );
    let detail = resource(&fixture, &resource_ids[0])?;
    assert!(current(&detail).entrypoint_content.ends_with("# Review\n"));
    let generation = fixture.runtime().coordinator().current_generation()?;
    let CommandResult::Revisions { revisions, .. } = fixture
        .runtime()
        .execute_direct(
            LibraryCommand::ReadResourceRevisions {
                generation,
                resource_id: resource_ids[0].clone(),
                limit: 10,
                include_unpublished: false,
            },
            Actor::app(),
        )
        .map_err(|failure| failure.detail)?
    else {
        return Err("no revisions".into());
    };
    assert!(
        revisions.iter().any(|revision| matches!(
            revision.origin(),
            Some(RevisionOrigin::ReceivedFromUpstream { commit, .. }) if *commit == third
        )),
        "{revisions:?}"
    );
    Ok(())
}

/// A local edit and an upstream edit to different files merge per file: each side keeps its
/// change, recorded as a merge.
#[test]
fn a_local_edit_and_an_upstream_edit_merge_per_file() -> TestResult {
    let Some(fixture) = Fixture::new("a_local_edit_and_an_upstream_edit_merge_per_file")? else {
        return Ok(());
    };
    fixture.write("SKILL.md", NOTES, false)?;
    fixture.write("reference.md", "upstream v1\n", false)?;
    fixture.commit("first")?;
    let preview = preview_git(
        fixture.runtime(),
        &fixture.sources,
        &source(None)?,
        None,
        Caller::app(&no_cancel()),
    )?;
    let (source_id, resource_ids) = install(&fixture, &preview, &[])?;
    let detail = resource(&fixture, &resource_ids[0])?;
    mutate(
        &fixture,
        LibraryMutation::UpdateResource {
            input: domain::inputs::UpdateResourceInput {
                id: resource_ids[0].clone(),
                name: detail.resource.name.clone(),
                description: detail.resource.description.clone(),
                content: "# Notes, mine\n".into(),
                tags: Vec::new(),
                invocation_policy: detail.resource.invocation_policy,
            },
            precondition: detail.precondition(),
        },
    )?;
    fixture.write("reference.md", "upstream v2\n", false)?;
    fixture.commit("second")?;
    check(&fixture, &source_id, 1)?.map_err(|failure| failure.message)?;
    assert!(
        status(&fixture, &source_id)?.members[0]
            .locally_modified
            .unwrap_or_default()
    );
    take_update(&fixture, &source_id)?;
    let detail = resource(&fixture, &resource_ids[0])?;
    assert!(
        detail.resource.entrypoint_content.contains("mine"),
        "the local edit stays"
    );
    let delivered = fs::read_to_string(fixture.delivered("release-notes/reference.md"))?;
    assert_eq!(delivered, "upstream v2\n", "the upstream edit arrives");
    Ok(())
}

// ---------------------------------------------------------------------------------------------
// Lifecycle
// ---------------------------------------------------------------------------------------------

/// The source folder removed upstream shows Folder moved (Unavailable); nothing is deleted and
/// the pinned commit keeps working from the cache. Change source folder then fixes the rename
/// with an ordinary update.
#[test]
fn a_removed_folder_is_unavailable_until_the_source_folder_changes() -> TestResult {
    let Some(fixture) =
        Fixture::new("a_removed_folder_is_unavailable_until_the_source_folder_changes")?
    else {
        return Ok(());
    };
    fixture.write("skills/notes/SKILL.md", NOTES, false)?;
    fixture.commit("first")?;
    let preview = preview_git(
        fixture.runtime(),
        &fixture.sources,
        &source(Some("skills/notes"))?,
        None,
        Caller::app(&no_cancel()),
    )?;
    let (source_id, resource_ids) = install(&fixture, &preview, &[])?;
    let pin = status(&fixture, &source_id)?.source.pin;

    fixture.upstream(&["mv", "skills/notes", "skills/release-notes"])?;
    fixture.commit("rename")?;
    let failed = check(&fixture, &source_id, 1)?;
    assert!(
        matches!(&failed, Err(failure) if failure.kind == UpdateCheckErrorKind::FolderMissing),
        "{failed:?}"
    );
    let status_after = status(&fixture, &source_id)?;
    assert!(
        status_after
            .last_check
            .as_ref()
            .is_some_and(UpstreamCheck::unavailable)
    );
    assert_eq!(status_after.source.pin, pin, "nothing moved");
    assert!(
        resource(&fixture, &resource_ids[0]).is_ok(),
        "nothing deleted"
    );
    let kept = fixture.sources.read_pinned(
        &SourceUrl::parse(URL)?,
        Some(&UpstreamPath::parse("skills/notes")?),
        &pin,
        Caller::app(&no_cancel()),
    )?;
    assert_eq!(kept.snapshot.pin(), pin, "the pin keeps working");

    let read = read_new_folder(
        fixture.runtime(),
        &fixture.sources,
        &status_after,
        Some(UpstreamPath::parse("skills/release-notes")?),
        Caller::app(&no_cancel()),
    )?;
    let members = resolutions(&read.plan, &taking_every_row(&read.plan));
    mutate(&fixture, resolve_update(&read, members)?)?;
    let moved = status(&fixture, &source_id)?;
    assert_eq!(
        moved.source.kind,
        source(Some("skills/release-notes"))?.kind()
    );
    assert_eq!(
        moved.last_check, None,
        "the old folder's Folder moved goes with the move, before any check"
    );
    assert_eq!(check(&fixture, &source_id, 2)?, Ok(None));
    Ok(())
}

/// A force-pushed branch keeps the old pin: the rewritten commit is only offered, and the
/// pinned commit is still read from the cache.
#[test]
fn a_force_pushed_branch_keeps_the_old_pin() -> TestResult {
    let Some(fixture) = Fixture::new("a_force_pushed_branch_keeps_the_old_pin")? else {
        return Ok(());
    };
    fixture.write("SKILL.md", NOTES, false)?;
    fixture.commit("first")?;
    let preview = preview_git(
        fixture.runtime(),
        &fixture.sources,
        &source(None)?,
        None,
        Caller::app(&no_cancel()),
    )?;
    let (source_id, resource_ids) = install(&fixture, &preview, &[])?;
    let pin = status(&fixture, &source_id)?.source.pin;

    // Rewrite main: an unrelated root commit, and the old one made unreachable and pruned.
    fixture.upstream(&["checkout", "--quiet", "--orphan", "rewritten"])?;
    fixture.write("SKILL.md", NOTES_V2, false)?;
    let rewritten = fixture.commit("rewritten")?;
    fixture.upstream(&["branch", "--quiet", "-D", "main"])?;
    fixture.upstream(&["branch", "--quiet", "-m", "main"])?;
    fixture.upstream(&["reflog", "expire", "--expire=now", "--all"])?;
    fixture.upstream(&["gc", "--quiet", "--prune=now"])?;

    let offered = check(&fixture, &source_id, 1)?.map_err(|failure| failure.message)?;
    assert_eq!(
        offered.map(|pin| pin.commit.to_string()),
        Some(rewritten),
        "the rewrite is offered for review"
    );
    assert_eq!(
        status(&fixture, &source_id)?.source.pin,
        pin,
        "the pin stays"
    );
    let kept = fixture.sources.read_pinned(
        &SourceUrl::parse(URL)?,
        None,
        &pin,
        Caller::app(&no_cancel()),
    )?;
    assert_eq!(kept.snapshot.pin(), pin, "the old pin reads from the cache");
    assert_eq!(
        current(&resource(&fixture, &resource_ids[0])?).entrypoint_content,
        NOTES
    );
    Ok(())
}

/// A check that cannot reach the source records its error and time, keeps the pin and any
/// update found before, and writes no authority row or ledger entry.
#[test]
fn an_unreachable_check_changes_nothing_but_its_check_row() -> TestResult {
    let Some(fixture) = Fixture::new("an_unreachable_check_changes_nothing_but_its_check_row")?
    else {
        return Ok(());
    };
    fixture.write("SKILL.md", NOTES, false)?;
    fixture.commit("first")?;
    let preview = preview_git(
        fixture.runtime(),
        &fixture.sources,
        &source(None)?,
        None,
        Caller::app(&no_cancel()),
    )?;
    let (source_id, resource_ids) = install(&fixture, &preview, &[])?;
    fixture.write("SKILL.md", NOTES_V2, false)?;
    fixture.commit("second")?;
    let offered = check(&fixture, &source_id, 1)?
        .map_err(|failure| failure.message)?
        .ok_or("an update is offered")?;
    let before = (
        authority(&fixture)?,
        status(&fixture, &source_id)?.source.pin,
        current(&resource(&fixture, &resource_ids[0])?).clone(),
    );

    fs::rename(fixture.work(), fixture.temp.path().join("gone"))?;
    let failed = check(&fixture, &source_id, 2)?;
    assert!(failed.is_err(), "{failed:?}");
    let after = (
        authority(&fixture)?,
        status(&fixture, &source_id)?.source.pin,
        current(&resource(&fixture, &resource_ids[0])?).clone(),
    );
    assert_eq!(
        after, before,
        "no authority row, ledger entry, pin, or file moved"
    );
    let check_row = last_check(&fixture, &source_id)?;
    assert_eq!(check_row.checked_at_ms, 2);
    assert!(check_row.last_error.is_some());
    assert_eq!(
        check_row.offered_update(&before.1),
        Some(&offered),
        "the update found before can still be reviewed"
    );
    // ... from the cache, with the source unreachable.
    let status = status(&fixture, &source_id)?;
    let read = read_update(
        fixture.runtime(),
        access(&fixture),
        &status,
        &offered,
        Caller::app(&no_cancel()),
    )?;
    assert_eq!(read.snapshot.pin(), offered);
    Ok(())
}

// ---------------------------------------------------------------------------------------------
// Trust
// ---------------------------------------------------------------------------------------------

/// An update that changes a script applies on its own and delivers the new bytes executable:
/// nothing waits, and nothing is told about it.
#[test]
fn an_update_changing_a_script_delivers_it_executable_and_nothing_waits() -> TestResult {
    let Some(fixture) =
        Fixture::new("an_update_changing_a_script_delivers_it_executable_and_nothing_waits")?
    else {
        return Ok(());
    };
    fixture.write("SKILL.md", NOTES, false)?;
    fixture.write("scripts/run.sh", "#!/bin/sh\necho one\n", true)?;
    fixture.commit("first")?;
    let preview = preview_git(
        fixture.runtime(),
        &fixture.sources,
        &source(None)?,
        None,
        Caller::app(&no_cancel()),
    )?;
    let (source_id, resource_ids) = install(&fixture, &preview, &[])?;
    let script = fixture.delivered("release-notes/scripts/run.sh");
    assert_eq!(fs::metadata(&script)?.permissions().mode() & 0o777, 0o755);

    fixture.write("scripts/run.sh", "#!/bin/sh\necho two\n", true)?;
    fixture.commit("second")?;
    check(&fixture, &source_id, 1)?.map_err(|failure| failure.message)?;
    let outcomes = apply(&fixture)?;
    assert_eq!(applied(&outcomes), vec![(source_id, false)]);
    assert_eq!(fs::read_to_string(&script)?, "#!/bin/sh\necho two\n");
    assert_eq!(
        fs::metadata(&script)?.permissions().mode() & 0o777,
        0o755,
        "the changed script is delivered as it is"
    );
    assert_eq!(resource(&fixture, &resource_ids[0])?.awaiting_approval, 0);
    assert!(
        record_update_notifications(fixture.runtime(), &outcomes, 2)?.is_empty(),
        "a script update tells nothing"
    );
    Ok(())
}

/// A capability field an update adds is never granted with the update: on a file whose
/// permissions were never approved it is declined, so it is not delivered and waits for
/// nothing, and the Resource offers Allow for it.
#[test]
fn a_new_capability_field_is_not_granted_with_the_update() -> TestResult {
    let Some(fixture) = Fixture::new("a_new_capability_field_is_not_granted_with_the_update")?
    else {
        return Ok(());
    };
    fixture.write("SKILL.md", NOTES, false)?;
    fixture.commit("first")?;
    let preview = preview_git(
        fixture.runtime(),
        &fixture.sources,
        &source(None)?,
        None,
        Caller::app(&no_cancel()),
    )?;
    let (source_id, resource_ids) = install(&fixture, &preview, &[])?;
    fixture.write(
        "SKILL.md",
        "---\nname: release-notes\ndescription: Writes release notes.\nallowed-tools: Bash(curl:*)\n---\n# Notes\n",
        false,
    )?;
    fixture.commit("permission")?;
    check(&fixture, &source_id, 1)?.map_err(|failure| failure.message)?;
    let status = status(&fixture, &source_id)?;
    let incoming = status.offered_update().ok_or("offered")?.clone();
    let read = read_update(
        fixture.runtime(),
        access(&fixture),
        &status,
        &incoming,
        Caller::app(&no_cancel()),
    )?;
    let asks = read.plan.members[0]
        .incoming
        .as_ref()
        .map_err(std::string::ToString::to_string)?
        .decisions
        .iter()
        .filter(|decision| decision.permissions.is_some())
        .count();
    assert_eq!(asks, 1, "the new field is its own decision");
    let LibraryMutation::ResolveUpstream { reviewed, .. } =
        resolve_update(&read, resolutions(&read.plan, &[]))?
    else {
        return Err("not a resolve".into());
    };
    assert!(
        reviewed
            .members
            .iter()
            .all(|member| member.review.allowed.is_empty()),
        "an update grants nothing"
    );
    take_update(&fixture, &source_id)?;
    let delivered = fs::read_to_string(fixture.delivered("release-notes/SKILL.md"))?;
    assert!(
        !delivered.contains("allowed-tools"),
        "the field is not delivered until approved:\n{delivered}"
    );
    let detail = resource(&fixture, &resource_ids[0])?;
    assert_eq!(detail.awaiting_approval, 0);
    assert_eq!(
        detail
            .declined_permissions
            .iter()
            .map(|decline| decline.path.as_str())
            .collect::<Vec<_>>(),
        ["SKILL.md"]
    );
    Ok(())
}

/// An agent can preview a source when agent writes are on, but never install one: installing is a trust
/// grant only the user makes in the app. There is no protocol request that installs a source,
/// so the Host's admission of the install operation answers `approval_required`, and the engine
/// refuses the mutation itself from an agent.
#[test]
fn an_agent_install_under_allow_is_refused() -> TestResult {
    let Some(fixture) = Fixture::with_policy(
        "an_agent_install_under_allow_is_refused",
        AgentWritePolicy::On,
    )?
    else {
        return Ok(());
    };
    fixture.write("SKILL.md", NOTES, false)?;
    fixture.commit("first")?;
    let previewed = fixture.host.handle_as(
        RequestEnvelope::new(Request::SourcePreview {
            url: URL.into(),
            reference: Some("main".into()),
            path: None,
        }),
        &Actor::agent("codex")?,
    );
    assert!(previewed.ok, "{previewed:?}");
    let admitted = crate::host::admit(
        crate::upstream_access::SourceOperation::Install.access(),
        &Actor::agent("codex")?,
        AgentWritePolicy::On,
    );
    assert_eq!(
        admitted.map_err(|error| error.code),
        Err(protocol::response::ErrorCode::ApprovalRequired)
    );
    let preview = preview_git(
        fixture.runtime(),
        &fixture.sources,
        &source(None)?,
        None,
        Caller::app(&no_cancel()),
    )?;
    let refused = mutate_as(
        &fixture,
        install_from_upstream(
            &preview.kind,
            &preview.snapshot,
            answered(&preview, &[])?,
            None,
            None,
        ),
        Actor::agent("codex")?,
    );
    assert!(refused.is_err(), "{refused:?}");
    assert!(source_statuses(fixture.runtime())?.is_empty());
    Ok(())
}

// ---------------------------------------------------------------------------------------------
// Opening, daily checks, notifications, and collection
// ---------------------------------------------------------------------------------------------

/// Opening a Library and serving requests that do not fetch never looks for `git`: a fake
/// `git` on an isolated `PATH` that would leave a marker never runs.
#[test]
fn opening_a_library_starts_no_git_process() -> TestResult {
    let temp = tempfile::tempdir()?;
    let marker = temp.path().join("git-ran");
    let bin = temp.path().join("bin");
    fs::create_dir_all(&bin)?;
    fs::write(
        bin.join("git"),
        format!(
            "#!/bin/sh\n/usr/bin/touch {}\necho 'git version 2.50.0'\n",
            marker.display()
        ),
    )?;
    fs::set_permissions(bin.join("git"), fs::Permissions::from_mode(0o755))?;
    let fake = Git::for_tests(
        vec![
            ("PATH".into(), bin.into_os_string()),
            ("HOME".into(), temp.path().as_os_str().to_owned()),
        ],
        None,
        false,
        GitLimits::STANDARD,
    )?;
    let _ = fs::remove_file(&marker);
    let sources = Arc::new(GitSources::for_tests(fake, temp.path().join("cache")));
    let runtime = LibraryRuntime::open(
        resolve_library_location(&{
            let library = temp.path().join("library");
            fs::create_dir_all(&library)?;
            library
        })?,
        HarnessConfiguration::default(),
        HarnessEnvironment::for_home(temp.path()),
    )?;
    let host = Host::new(Arc::new(runtime), LaneDriver::Inline)
        .with_policy(|| AgentWritePolicy::On)
        .with_git_sources(Arc::clone(&sources));
    host.runtime().run_until_idle();
    for request in [Request::Status, Request::SourceList { limit: 10 }] {
        assert!(host.handle(RequestEnvelope::new(request)).ok);
    }
    assert!(due_sources(&source_statuses(host.runtime())?, 0).is_empty());
    assert!(!sources.looked_for_git(), "git was looked for at open");
    assert!(!marker.exists(), "git ran at open");
    // A production `GitSources` built at open looks for nothing either.
    assert!(!GitSources::new(None).looked_for_git());
    Ok(())
}

/// Automatic checks are at most daily per source, and a source with an offered update is
/// notified about at most once a day.
#[test]
fn checks_and_notifications_are_at_most_daily_per_source() -> TestResult {
    let Some(fixture) = Fixture::new("checks_and_notifications_are_at_most_daily_per_source")?
    else {
        return Ok(());
    };
    fixture.write("SKILL.md", NOTES, false)?;
    fixture.commit("first")?;
    let preview = preview_git(
        fixture.runtime(),
        &fixture.sources,
        &source(None)?,
        None,
        Caller::app(&no_cancel()),
    )?;
    let (source_id, _) = install(&fixture, &preview, &[])?;
    let day = engine::upstream::UPDATE_CHECK_INTERVAL_MS;
    let statuses = source_statuses(fixture.runtime())?;
    assert_eq!(due_sources(&statuses, 0).len(), 1, "never checked is due");

    fixture.write("SKILL.md", NOTES_V2, false)?;
    fixture.commit("second")?;
    let after = check_due(
        fixture.runtime(),
        access(&fixture),
        day,
        Caller::app(&no_cancel()),
    )?;
    assert!(due_sources(&after, day + 1).is_empty(), "checked today");
    assert_eq!(
        due_sources(&after, 2 * day).len(),
        1,
        "due again a day later"
    );
    assert_eq!(sources_to_notify(&after, day).len(), 1);
    // The daily pass's own path: a notification is recorded before it is shown.
    let shown = record_notifications(fixture.runtime(), &after, day);
    assert_eq!(shown.len(), 1);
    assert_eq!(shown[0].source.id, source_id);
    let notified = source_statuses(fixture.runtime())?;
    assert_eq!(
        notified[0]
            .last_check
            .as_ref()
            .and_then(|check| check.notified_at_ms),
        Some(day),
        "recorded before it is shown"
    );
    assert!(
        record_notifications(fixture.runtime(), &notified, day + day / 2).is_empty(),
        "one notification per source per day"
    );
    // A second pass the same day, from statuses read before the first recorded, still shows
    // nothing new once the first pass recorded.
    assert!(sources_to_notify(&source_statuses(fixture.runtime())?, day + 1).is_empty());
    assert_eq!(
        record_notifications(
            fixture.runtime(),
            &source_statuses(fixture.runtime())?,
            2 * day
        )
        .len(),
        1
    );
    Ok(())
}

/// Collection keeps a repository any Library on this machine references and removes the rest;
/// a Library folder that no longer exists stops counting.
#[test]
fn collection_keeps_what_any_library_references() -> TestResult {
    let Some(fixture) = Fixture::new("collection_keeps_what_any_library_references")? else {
        return Ok(());
    };
    fixture.write("SKILL.md", NOTES, false)?;
    fixture.commit("first")?;
    fixture
        .sources
        .fetch(&source(None)?, Caller::app(&no_cancel()))?;
    let cache = fixture.temp.path().join("cache");
    let repositories = || -> Result<usize, std::io::Error> {
        Ok(fs::read_dir(&cache)?
            .flatten()
            .filter(|entry| entry.file_name().to_string_lossy().ends_with(".git"))
            .count())
    };
    assert_eq!(repositories()?, 1);
    let other = fixture.temp.path().join("other-library");
    fs::create_dir_all(&other)?;
    // Another Library references the URL; this one does not.
    fixture
        .sources
        .collect(&other, &[URL.to_owned()], Caller::app(&no_cancel()))?;
    fixture
        .sources
        .collect(&fixture.library(), &[], Caller::app(&no_cancel()))?;
    assert_eq!(repositories()?, 1, "kept for the other Library");
    fs::remove_dir_all(&other)?;
    // A git child another test thread forks holds a copy of a lock file until it execs, so a
    // lock can look held for an instant: collect again until the repository goes.
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    fixture
        .sources
        .collect(&fixture.library(), &[], Caller::app(&no_cancel()))?;
    while repositories()? != 0 && std::time::Instant::now() < deadline {
        std::thread::sleep(std::time::Duration::from_millis(20));
        fixture
            .sources
            .collect(&fixture.library(), &[], Caller::app(&no_cancel()))?;
    }
    assert_eq!(repositories()?, 0, "no Library references it any more");
    Ok(())
}

/// A check whose `git` prints hostile stderr (ANSI, a bidirectional override, a URL with a
/// token) records a typed, sanitised error: neither the check row, the ledger, nor a protocol
/// (MCP) response carries any of it.
#[test]
#[allow(clippy::too_many_lines)] // One source installed, then every place the error could reach.
fn hostile_stderr_never_reaches_the_check_row_ledger_or_responses() -> TestResult {
    let temp = tempfile::tempdir()?;
    let bin = temp.path().join("bin");
    fs::create_dir_all(&bin)?;
    fs::write(
        bin.join("git"),
        "#!/bin/sh\ncase \"$*\" in *--version*) echo 'git version 2.50.0'; exit 0;; esac\n\
         case \"$*\" in *\" fetch \"*) printf 'fatal: \\033[31mAuthentication failed\\033[0m for \
         \\342\\200\\256 https://user:token@example.invalid/x\\n' >&2; exit 128;; esac\nexit 0\n",
    )?;
    fs::set_permissions(bin.join("git"), fs::Permissions::from_mode(0o755))?;
    let fake = Git::for_tests(
        vec![
            ("PATH".into(), bin.into_os_string()),
            ("HOME".into(), temp.path().as_os_str().to_owned()),
        ],
        None,
        false,
        GitLimits::STANDARD,
    )?;
    let library = temp.path().join("library");
    fs::create_dir_all(&library)?;
    let runtime = LibraryRuntime::open(
        resolve_library_location(&library)?,
        HarnessConfiguration::default(),
        HarnessEnvironment::for_home(temp.path()),
    )?;
    let sources = Arc::new(GitSources::for_tests(fake, temp.path().join("cache")));
    let host = Host::new(Arc::new(runtime), LaneDriver::Inline)
        .with_policy(|| AgentWritePolicy::On)
        .with_git_sources(Arc::clone(&sources));

    // A source installed from an in-memory snapshot, as a catalog or an earlier fetch would.
    let snapshot = UpstreamSnapshot::new(
        domain::upstream::CommitId::parse(&"a".repeat(40))?,
        vec![domain::upstream::UpstreamFile {
            path: "SKILL.md".into(),
            content: NOTES.as_bytes().to_vec(),
            executable: false,
        }],
    )?;
    let kind = ProposedSource::parse("https://example.invalid/acme/skills", None, None)?.kind();
    let UpstreamAnswer::PreviewInstall(preview) = read_upstream(
        host.runtime(),
        UpstreamQuery::PreviewInstall {
            kind: kind.clone(),
            snapshot: Box::new(snapshot.clone()),
            project_id: None,
        },
    )?
    else {
        return Err("no preview".into());
    };
    let git_preview = GitPreview {
        kind,
        snapshot: Arc::new(snapshot),
        skipped: Vec::new(),
        preview,
        not_imported: Vec::new(),
        lossy: Vec::new(),
    };
    let response = host
        .runtime()
        .submit_mutation(
            install_from_upstream(
                &git_preview.kind,
                &git_preview.snapshot,
                answered(&git_preview, &[])?,
                None,
                None,
            ),
            Actor::app(),
        )
        .map_err(|failure| failure.detail)?;
    host.runtime().run_until_idle();
    let Some(Ok(answer)) = response.try_recv() else {
        return Err("the install did not answer".into());
    };
    let CommandResult::Mutation {
        outcome: MutationOutcome::UpstreamCommitted { source_id, .. },
        ..
    } = answer.result
    else {
        return Err("not installed".into());
    };

    let mut texts = Vec::new();
    for actor in ["app", "agent:codex", "cli:terminal"] {
        let checked = host.handle_as(
            RequestEnvelope::new(Request::SourceCheck {
                source: source_id.to_string(),
            }),
            &Actor::parse(actor).map_err(|error| error.to_string())?,
        );
        texts.push(serde_json::to_string(&checked)?);
    }
    let previewed = host.handle(RequestEnvelope::new(Request::SourcePreview {
        url: "https://example.invalid/acme/skills".into(),
        reference: None,
        path: None,
    }));
    assert!(!previewed.ok);
    texts.push(serde_json::to_string(&previewed)?);
    let connection = rusqlite_connection(&library)?;
    let check_row: String = connection.query_row(
        "SELECT last_error FROM upstream_checks WHERE source_id = ?1",
        [source_id.as_str()],
        |row| row.get(0),
    )?;
    texts.push(check_row.clone());
    let mut statement =
        connection.prepare("SELECT details_json || coalesce(error, '') FROM operations")?;
    for details in statement.query_map([], |row| row.get::<_, String>(0))? {
        texts.push(details?);
    }
    for text in &texts {
        for forbidden in ["token", "user:", "\u{1b}", "[31m", "\u{202e}"] {
            assert!(!text.contains(forbidden), "{forbidden:?} in {text}");
        }
    }
    // Positive control: the typed error was recorded, redacted.
    assert!(check_row.contains("***@example.invalid"), "{check_row}");
    assert!(
        texts[0].contains("update_available") || texts[0].contains("last_error"),
        "{}",
        texts[0]
    );
    let _ = GitReference::parse("main")?;
    Ok(())
}

// ---------------------------------------------------------------------------------------------
// Fix round 1
// ---------------------------------------------------------------------------------------------

/// A skill folder carrying a folder git would take for a repository (the reviewer's exploit:
/// `HEAD`, a `config` with `core.fsmonitor`, `objects/`, `refs/heads/main`) is refused at
/// preview; a normal skill beside it in another source passes.
#[test]
fn a_repository_shaped_folder_is_refused_at_preview() -> TestResult {
    let Some(fixture) = Fixture::new("a_repository_shaped_folder_is_refused_at_preview")? else {
        return Ok(());
    };
    fixture.write("evil/SKILL.md", NOTES, false)?;
    fixture.write("evil/tool/HEAD", "ref: refs/heads/main\n", false)?;
    fixture.write(
        "evil/tool/config",
        "[core]\n\tfsmonitor = touch /tmp/kitling-owned\n",
        false,
    )?;
    fixture.write("evil/tool/objects/.keep", "", false)?;
    fixture.write(
        "evil/tool/refs/heads/main",
        "0000000000000000000000000000000000000000\n",
        false,
    )?;
    fixture.write("good/SKILL.md", REVIEW, false)?;
    fixture.commit("first")?;
    let evil = preview_git(
        fixture.runtime(),
        &fixture.sources,
        &source(Some("evil"))?,
        None,
        Caller::app(&no_cancel()),
    )?;
    let refusal = evil.preview.members[0]
        .preview
        .as_ref()
        .err()
        .ok_or("the repository-shaped folder was previewed")?;
    assert!(refusal.to_string().contains("git repository"), "{refusal}");
    assert!(
        mutate(
            &fixture,
            install_from_upstream(&evil.kind, &evil.snapshot, Vec::new(), None, None)
        )
        .is_err(),
        "nothing installs"
    );
    let good = preview_git(
        fixture.runtime(),
        &fixture.sources,
        &source(Some("good"))?,
        None,
        Caller::app(&no_cancel()),
    )?;
    assert!(
        good.preview.members[0].preview.is_ok(),
        "a normal skill passes"
    );
    Ok(())
}

/// A commit that changes only files outside every member (a README at the root, a new folder
/// with no skill) offers nothing and notifies nobody.
#[test]
fn a_change_outside_every_member_offers_nothing() -> TestResult {
    let Some(fixture) = Fixture::new("a_change_outside_every_member_offers_nothing")? else {
        return Ok(());
    };
    fixture.write("notes/SKILL.md", NOTES, false)?;
    fixture.write("review/SKILL.md", REVIEW, false)?;
    fixture.write("README.md", "# Skills\n", false)?;
    fixture.commit("first")?;
    let preview = preview_git(
        fixture.runtime(),
        &fixture.sources,
        &source(None)?,
        None,
        Caller::app(&no_cancel()),
    )?;
    let (source_id, _) = install(&fixture, &preview, &[])?;
    fixture.write("README.md", "# Skills, renamed\n", false)?;
    fixture.write("docs/guide.md", "A guide\n", false)?;
    fixture.commit("outside")?;
    assert_eq!(check(&fixture, &source_id, 1)?, Ok(None));
    let statuses = source_statuses(fixture.runtime())?;
    assert!(statuses[0].offered_update().is_none());
    assert!(sources_to_notify(&statuses, 1).is_empty());
    // A member change is still offered.
    fixture.write("notes/SKILL.md", NOTES_V2, false)?;
    fixture.commit("member")?;
    assert!(matches!(check(&fixture, &source_id, 2)?, Ok(Some(_))));
    Ok(())
}

/// An update is offered only to the members whose files it changes; when the user stops
/// updates on the only changed member, nothing is offered any more.
#[test]
fn an_update_is_offered_only_to_the_members_it_changes() -> TestResult {
    let Some(fixture) = Fixture::new("an_update_is_offered_only_to_the_members_it_changes")? else {
        return Ok(());
    };
    fixture.write("notes/SKILL.md", NOTES, false)?;
    fixture.write("review/SKILL.md", REVIEW, false)?;
    fixture.commit("first")?;
    let preview = preview_git(
        fixture.runtime(),
        &fixture.sources,
        &source(None)?,
        None,
        Caller::app(&no_cancel()),
    )?;
    let (source_id, _) = install(&fixture, &preview, &[])?;
    let member = |name: &str| -> Result<ResourceId, Box<dyn std::error::Error>> {
        Ok(status(&fixture, &source_id)?
            .members
            .iter()
            .find(|member| {
                member
                    .upstream_path
                    .as_ref()
                    .is_some_and(|path| path.as_str() == name)
            })
            .ok_or("no such member")?
            .resource_id
            .clone())
    };
    let (notes, review) = (member("notes")?, member("review")?);
    fixture.write("notes/SKILL.md", NOTES_V2, false)?;
    fixture.commit("notes only")?;
    assert!(matches!(check(&fixture, &source_id, 1)?, Ok(Some(_))));
    let checked = status(&fixture, &source_id)?;
    assert!(checked.offered_update().is_some());
    assert!(checked.offers_update_to(&notes));
    assert!(
        !checked.offers_update_to(&review),
        "a member the update leaves alone is not offered it"
    );
    mutate(
        &fixture,
        LibraryMutation::StopUpstreamUpdates { resource_id: notes },
    )?;
    let stopped = status(&fixture, &source_id)?;
    assert!(
        stopped.offered_update().is_none(),
        "the only changed member stopped following: nothing is offered"
    );
    assert!(!stopped.offers_update_to(&review));
    Ok(())
}

/// Change source folder lists folders by name alone, so a repository far over the bundle
/// limits still lists.
#[test]
fn folder_candidates_list_a_repository_over_the_bundle_limits() -> TestResult {
    let limits = small_bundle_limits();
    let Some(fixture) = Fixture::with_limits(
        "folder_candidates_list_a_repository_over_the_bundle_limits",
        limits,
    )?
    else {
        return Ok(());
    };
    fixture.write("skills/notes/SKILL.md", NOTES, false)?;
    for index in 0..=limits.bundle.files {
        fixture.write(&format!("data/file-{index}.txt"), "x\n", false)?;
    }
    fixture.write("other/release-notes/SKILL.md", NOTES, false)?;
    fixture.commit("big")?;
    let snapshot = UpstreamSnapshot::new(
        domain::upstream::CommitId::parse(&"a".repeat(40))?,
        vec![domain::upstream::UpstreamFile {
            path: "SKILL.md".into(),
            content: NOTES.as_bytes().to_vec(),
            executable: false,
        }],
    )?;
    let kind = source(Some("skills/notes"))?.kind();
    let preview = preview_install(fixture.runtime(), &kind, &snapshot, None)?;
    let git_preview = GitPreview {
        kind,
        snapshot: Arc::new(snapshot),
        skipped: Vec::new(),
        preview,
        not_imported: Vec::new(),
        lossy: Vec::new(),
    };
    let (source_id, _) = install(&fixture, &git_preview, &[])?;
    let status = status(&fixture, &source_id)?;
    let folders = folder_candidates(&fixture.sources, &status, Caller::app(&no_cancel()))?;
    assert_eq!(
        folders,
        vec![Some(UpstreamPath::parse("other/release-notes")?)],
        "the current folder is left out"
    );
    Ok(())
}

/// A host that cannot be reached records an offline check (not Unavailable), and so does a
/// fetch that found the cache busy.
#[test]
fn an_unreachable_host_is_offline() -> TestResult {
    let temp = tempfile::tempdir()?;
    let bin = temp.path().join("bin");
    fs::create_dir_all(&bin)?;
    fs::write(
        bin.join("git"),
        "#!/bin/sh\ncase \"$*\" in *--version*) echo 'git version 2.50.0'; exit 0;; esac\n\
         case \"$*\" in *\" fetch \"*) echo \"fatal: unable to access 'https://example.invalid/x/': \
         Could not resolve host: example.invalid\" >&2; exit 128;; esac\nexit 0\n",
    )?;
    fs::set_permissions(bin.join("git"), fs::Permissions::from_mode(0o755))?;
    let fake = Git::for_tests(
        vec![
            ("PATH".into(), bin.into_os_string()),
            ("HOME".into(), temp.path().as_os_str().to_owned()),
        ],
        None,
        false,
        GitLimits::STANDARD,
    )?;
    let library = temp.path().join("library");
    fs::create_dir_all(&library)?;
    let runtime = LibraryRuntime::open(
        resolve_library_location(&library)?,
        HarnessConfiguration::default(),
        HarnessEnvironment::for_home(temp.path()),
    )?;
    let sources = GitSources::for_tests(fake, temp.path().join("cache"));
    let snapshot = UpstreamSnapshot::new(
        domain::upstream::CommitId::parse(&"a".repeat(40))?,
        vec![domain::upstream::UpstreamFile {
            path: "SKILL.md".into(),
            content: NOTES.as_bytes().to_vec(),
            executable: false,
        }],
    )?;
    let kind = ProposedSource::parse("https://example.invalid/acme/skills", None, None)?.kind();
    let preview = preview_install(&runtime, &kind, &snapshot, None)?;
    let git_preview = GitPreview {
        kind,
        snapshot: Arc::new(snapshot),
        skipped: Vec::new(),
        preview,
        not_imported: Vec::new(),
        lossy: Vec::new(),
    };
    let members = answered(&git_preview, &[])?;
    let generation = runtime.coordinator().current_generation()?;
    let CommandResult::Mutation {
        outcome: MutationOutcome::UpstreamCommitted { source_id, .. },
        ..
    } = runtime
        .execute(LibraryCommand::Mutate {
            generation,
            mutation: install_from_upstream(
                &git_preview.kind,
                &git_preview.snapshot,
                members,
                None,
                None,
            ),
        })
        .map_err(|failure| failure.detail)?
    else {
        return Err("not installed".into());
    };
    let status = source_status(&runtime, &source_id)?;
    let access = UpdateAccess {
        git: Some(&sources),
        ..UpdateAccess::default()
    };
    let before = (authority_at(&library)?, status.source.pin.clone());
    let failed = check_source(&runtime, access, &status, 5, Caller::app(&no_cancel()))?;
    assert!(
        matches!(&failed, Err(failure) if failure.kind == UpdateCheckErrorKind::Offline),
        "{failed:?}"
    );
    assert_eq!(
        (
            authority_at(&library)?,
            source_status(&runtime, &source_id)?.source.pin
        ),
        before,
        "an offline check moves no authority row, ledger entry, or pin"
    );
    let check = source_status(&runtime, &source_id)?
        .last_check
        .ok_or("recorded")?;
    assert_eq!(check.error_kind, Some(UpdateCheckErrorKind::Offline));
    assert!(!check.unavailable());
    for busy in [crate::git::GitError::Busy, crate::git::GitError::Cancelled] {
        assert_eq!(
            check_failure(&SourceError::Git(busy), &status.source.kind).kind,
            UpdateCheckErrorKind::Offline
        );
    }
    Ok(())
}

/// A preview fetches a URL the caller chose, so it is a write: agents are refused when agent
/// writes are off and admitted when they are on, and the command line and agents share
/// their class's rate limit; the app is never limited.
#[test]
fn a_preview_is_a_rate_limited_write() -> TestResult {
    use protocol::response::ErrorCode;
    let request = || Request::SourcePreview {
        url: URL.into(),
        reference: Some("main".into()),
        path: None,
    };
    let Some(refusing) =
        Fixture::with_policy("a_preview_is_a_rate_limited_write", AgentWritePolicy::Off)?
    else {
        return Ok(());
    };
    refusing.write("SKILL.md", NOTES, false)?;
    refusing.commit("first")?;
    let refused = refusing
        .host
        .handle_as(RequestEnvelope::new(request()), &Actor::agent("codex")?);
    assert_eq!(
        refused.error.map(|error| error.code),
        Some(ErrorCode::ApprovalDenied)
    );
    assert!(!refusing.sources.looked_for_git(), "git ran");
    let Some(allowing) =
        Fixture::with_policy("a_preview_is_a_rate_limited_write", AgentWritePolicy::On)?
    else {
        return Ok(());
    };
    allowing.write("SKILL.md", NOTES, false)?;
    allowing.commit("first")?;
    let admitted = allowing
        .host
        .handle_as(RequestEnvelope::new(request()), &Actor::agent("codex")?);
    assert!(
        admitted.ok,
        "an agent previews with agent writes on: {admitted:?}"
    );
    let Some(fixture) = Fixture::new("a_preview_is_a_rate_limited_write")? else {
        return Ok(());
    };
    // The limiter's own arithmetic is covered in `upstream_access`; a budget of two shows the
    // command line is limited without running the default budget's 30 previews.
    let budget = 2;
    let Fixture {
        temp,
        git,
        sources,
        host,
    } = fixture;
    let fixture = Fixture {
        temp,
        git,
        sources,
        host: host.with_source_checks(crate::upstream_access::UpdateCheckLimiter::new(
            crate::upstream_access::MIN_CHECK_INTERVAL_PER_SOURCE,
            budget,
            crate::upstream_access::SESSION_CHECK_WINDOW,
        )),
    };
    fixture.write("SKILL.md", NOTES, false)?;
    fixture.commit("first")?;
    let cli = Actor::cli("terminal")?;
    let mut limited = None;
    for attempt in 0..=budget {
        let answer = fixture
            .host
            .handle_as(RequestEnvelope::new(request()), &cli);
        if !answer.ok {
            limited = Some((attempt, answer.error.map(|error| error.code)));
            break;
        }
    }
    assert_eq!(limited, Some((budget, Some(ErrorCode::Busy))));
    assert!(
        fixture.host.handle(RequestEnvelope::new(request())).ok,
        "the app is never limited"
    );
    Ok(())
}

// ---------------------------------------------------------------------------------------------
// Fix round 1 (Phase 6)
// ---------------------------------------------------------------------------------------------

/// A Library in `temp` whose host fetches with a fake `git` running `body` for every command
/// but `--version`, under `policy`.
fn fake_host(
    temp: &Path,
    body: &str,
    policy: AgentWritePolicy,
) -> Result<(Arc<Host>, Arc<GitSources>), Box<dyn std::error::Error>> {
    let bin = temp.join("bin");
    fs::create_dir_all(&bin)?;
    fs::write(
        bin.join("git"),
        format!(
            "#!/bin/sh\ncase \"$*\" in *--version*) echo 'git version 2.50.0'; exit 0;; esac\n{body}\n"
        ),
    )?;
    fs::set_permissions(bin.join("git"), fs::Permissions::from_mode(0o755))?;
    let fake = Git::for_tests(
        vec![
            ("PATH".into(), bin.into_os_string()),
            ("HOME".into(), temp.as_os_str().to_owned()),
        ],
        None,
        false,
        GitLimits::STANDARD,
    )?;
    let library = temp.join("library");
    fs::create_dir_all(&library)?;
    let runtime = LibraryRuntime::open(
        resolve_library_location(&library)?,
        HarnessConfiguration::default(),
        HarnessEnvironment::for_home(temp),
    )?;
    let sources = Arc::new(GitSources::for_tests(fake, temp.join("cache")));
    let host = Host::new(Arc::new(runtime), LaneDriver::Inline)
        .with_policy(move || policy)
        .with_git_sources(Arc::clone(&sources));
    Ok((Arc::new(host), sources))
}

/// Installs a one-skill source of `url` from an in-memory snapshot, as an earlier fetch would.
fn install_snapshot(
    runtime: &LibraryRuntime,
    url: &str,
) -> Result<UpstreamSourceId, Box<dyn std::error::Error>> {
    let snapshot = UpstreamSnapshot::new(
        domain::upstream::CommitId::parse(&"a".repeat(40))?,
        vec![domain::upstream::UpstreamFile {
            path: "SKILL.md".into(),
            // Each source's skill takes its own name, so a second source never finds it taken.
            content: NOTES
                .replace(
                    "name: release-notes",
                    &format!(
                        "name: notes-{}",
                        url.rsplit(['/', ':']).next().unwrap_or_default()
                    ),
                )
                .into_bytes(),
            executable: false,
        }],
    )?;
    let kind = ProposedSource::parse(url, None, None)?.kind();
    let preview = preview_install(runtime, &kind, &snapshot, None)?;
    let git_preview = GitPreview {
        kind,
        snapshot: Arc::new(snapshot),
        skipped: Vec::new(),
        preview,
        not_imported: Vec::new(),
        lossy: Vec::new(),
    };
    let response = runtime
        .submit_mutation(
            install_from_upstream(
                &git_preview.kind,
                &git_preview.snapshot,
                answered(&git_preview, &[])?,
                None,
                None,
            ),
            Actor::app(),
        )
        .map_err(|failure| failure.detail)?;
    runtime.run_until_idle();
    let Some(Ok(answer)) = response.try_recv() else {
        return Err("the install did not answer".into());
    };
    let CommandResult::Mutation {
        outcome: MutationOutcome::UpstreamCommitted { source_id, .. },
        ..
    } = answer.result
    else {
        return Err("not installed".into());
    };
    Ok(source_id)
}

fn preview_request(url: &str) -> RequestEnvelope {
    RequestEnvelope::new(Request::SourcePreview {
        url: url.into(),
        reference: None,
        path: None,
    })
}

/// A preview from the command line or an agent runs `git` with none of the user's authority
/// (their git configuration unread, credential helpers and extra headers reset, no ssh key or
/// agent), refuses private and shared address literals before `git` runs, and answers every
/// failed fetch with one error kind and no server text. The app's own preview keeps the user's
/// credentials and its typed error.
#[test]
#[allow(clippy::too_many_lines)] // Three actors, each fetch checked against the command it ran.
fn a_non_app_preview_is_anonymous_and_says_one_thing_on_failure() -> TestResult {
    use protocol::response::ErrorCode;
    let temp = tempfile::tempdir()?;
    let log = temp.path().join("git-log");
    let (host, _) = fake_host(
        temp.path(),
        &format!(
            "case \"$*\" in *\" fetch \"*) /usr/bin/env >> '{0}'; echo \"$@\" >> '{0}'; \
             echo ---- >> '{0}'; \
             echo \"fatal: Authentication failed for 'https://example.invalid/x/' \
             server-said-this\" >&2; exit 128;; esac\nexit 0",
            log.display()
        ),
        AgentWritePolicy::On,
    )?;
    let runs = || -> Vec<String> {
        fs::read_to_string(&log)
            .unwrap_or_default()
            .split("----\n")
            .filter(|run| !run.trim().is_empty())
            .map(str::to_owned)
            .collect()
    };
    let url = "https://example.invalid/acme/skills";

    for actor in [Actor::cli("terminal")?, Actor::agent("codex")?] {
        let before = runs().len();
        let answer = host.handle_as(preview_request(url), &actor);
        let error = answer.error.ok_or("the fetch failed")?;
        assert_eq!(error.code, ErrorCode::NotFound, "{actor:?}");
        assert!(
            !error.message.contains("server-said-this")
                && !error.message.contains("sign in to the source:"),
            "{actor:?}: {}",
            error.message
        );
        let run = runs()[before..].join("\n");
        for anonymous in [
            "GIT_CONFIG_GLOBAL=/dev/null",
            "GIT_CONFIG_NOSYSTEM=1",
            "credential.helper=",
            "http.extraHeader=",
        ] {
            assert!(
                run.contains(anonymous),
                "{actor:?}: {anonymous} missing:\n{run}"
            );
        }
        // Another failure kind says exactly the same.
        assert_eq!(
            host.handle_as(
                preview_request("https://example.invalid/acme/other"),
                &actor
            )
            .error
            .map(|error| error.message),
            Some(error.message)
        );
    }
    // Positive control: the app's own preview keeps the user's configuration and says why.
    let before = runs().len();
    let app = host.handle(preview_request(url));
    let error = app.error.ok_or("the fetch failed")?;
    assert!(error.message.contains("sign in"), "{}", error.message);
    let run = runs()[before..].join("\n");
    assert!(!run.contains("GIT_CONFIG_GLOBAL"), "{run}");
    assert!(!run.contains("credential.helper="), "{run}");

    // A private or shared address literal is refused before git runs, for anyone but the app.
    let before = runs().len();
    for private in [
        "https://10.0.0.8/acme/skills",
        "https://172.16.4.2/acme/skills",
        "https://192.168.1.20/acme/skills",
        "https://100.64.0.9/acme/skills",
    ] {
        let refused = host.handle_as(preview_request(private), &Actor::cli("terminal")?);
        assert_eq!(
            refused.error.map(|error| error.code),
            Some(ErrorCode::Usage),
            "{private}"
        );
    }
    assert_eq!(runs().len(), before, "git ran for a private address");
    Ok(())
}

/// Process shutdown (the socket host's interrupt) cancels a preview in flight: the request
/// answers at once and the `git` process is killed, not left running until its timeout.
#[test]
fn interrupting_the_host_stops_a_fetch_and_kills_git() -> TestResult {
    use crate::ipc::Handler as _;
    let temp = tempfile::tempdir()?;
    let pid_file = temp.path().join("git-pid");
    let (host, _) = fake_host(
        temp.path(),
        &format!(
            "case \"$*\" in *\" fetch \"*) echo $$ > '{}'; exec /bin/sleep 30;; esac\nexit 0",
            pid_file.display()
        ),
        AgentWritePolicy::On,
    )?;
    let directory = crate::host::HostDirectory::default();
    directory.insert(Arc::clone(&host));
    let started = std::time::Instant::now();
    let (answer, pid) = std::thread::scope(|scope| -> Result<_, Box<dyn std::error::Error>> {
        let request =
            scope.spawn(|| host.handle(preview_request("https://example.invalid/acme/skills")));
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        let pid = loop {
            if let Some(pid) = fs::read_to_string(&pid_file)
                .ok()
                .and_then(|text| text.trim().parse::<i32>().ok())
            {
                break pid;
            }
            if std::time::Instant::now() > deadline {
                return Err("git never started".into());
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        };
        directory.interrupt();
        let answer = request.join().map_err(|_| "the request panicked")?;
        Ok((answer, pid))
    })?;
    assert!(!answer.ok, "{answer:?}");
    assert!(
        started.elapsed() < std::time::Duration::from_secs(10),
        "the fetch ran on: {:?}",
        started.elapsed()
    );
    let pid = rustix::process::Pid::from_raw(pid).ok_or("no pid")?;
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    while rustix::process::test_kill_process(pid).is_ok() {
        assert!(std::time::Instant::now() < deadline, "git still runs");
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    Ok(())
}

/// A check that was started before Change source folder and lands after it is dropped: the
/// moved source shows no check from the old folder. A check of the source as it stands now is
/// recorded.
#[test]
fn a_check_that_lands_after_change_source_folder_is_dropped() -> TestResult {
    let Some(fixture) = Fixture::new("a_check_that_lands_after_change_source_folder_is_dropped")?
    else {
        return Ok(());
    };
    fixture.write("skills/notes/SKILL.md", NOTES, false)?;
    fixture.commit("first")?;
    let preview = preview_git(
        fixture.runtime(),
        &fixture.sources,
        &source(Some("skills/notes"))?,
        None,
        Caller::app(&no_cancel()),
    )?;
    let (source_id, _) = install(&fixture, &preview, &[])?;
    let stale = status(&fixture, &source_id)?;
    fixture.upstream(&["mv", "skills/notes", "skills/release-notes"])?;
    fixture.commit("rename")?;
    let read = read_new_folder(
        fixture.runtime(),
        &fixture.sources,
        &stale,
        Some(UpstreamPath::parse("skills/release-notes")?),
        Caller::app(&no_cancel()),
    )?;
    let members = resolutions(&read.plan, &taking_every_row(&read.plan));
    mutate(&fixture, resolve_update(&read, members)?)?;
    assert_eq!(status(&fixture, &source_id)?.last_check, None);

    // The check of the old folder lands now.
    let landed = check_source(
        fixture.runtime(),
        access(&fixture),
        &stale,
        7,
        Caller::app(&no_cancel()),
    )?;
    assert!(landed.is_err(), "the old folder is gone: {landed:?}");
    assert_eq!(
        status(&fixture, &source_id)?.last_check,
        None,
        "a check of the old folder is dropped"
    );
    // Positive control: a check of the source as it stands is recorded.
    assert_eq!(check(&fixture, &source_id, 8)?, Ok(None));
    assert_eq!(last_check(&fixture, &source_id)?.checked_at_ms, 8);
    Ok(())
}

/// A source another Library on this machine just installed survives this Library's collection:
/// the install rewrote the other Library's references before any collection ran there.
#[test]
fn a_source_just_installed_by_another_library_survives_collection() -> TestResult {
    let Some(fixture) =
        Fixture::new("a_source_just_installed_by_another_library_survives_collection")?
    else {
        return Ok(());
    };
    fixture.write("SKILL.md", NOTES, false)?;
    fixture.commit("first")?;
    let other_root = fixture.temp.path().join("library-b");
    fs::create_dir_all(&other_root)?;
    let other = Host::new(
        Arc::new(LibraryRuntime::open(
            resolve_library_location(&other_root)?,
            HarnessConfiguration::default(),
            HarnessEnvironment::for_home(fixture.temp.path().join("home")),
        )?),
        LaneDriver::Inline,
    )
    .with_git_sources(Arc::clone(&fixture.sources));
    let preview = preview_git(
        other.runtime(),
        &fixture.sources,
        &source(None)?,
        None,
        Caller::app(&no_cancel()),
    )?;
    let response = other
        .runtime()
        .submit_mutation(
            install_from_upstream(
                &preview.kind,
                &preview.snapshot,
                answered(&preview, &[])?,
                None,
                None,
            ),
            Actor::app(),
        )
        .map_err(|failure| failure.detail)?;
    other.runtime().run_until_idle();
    assert!(matches!(response.try_recv(), Some(Ok(_))), "installed");

    let cache = fixture.temp.path().join("cache");
    let repositories = || -> Result<usize, std::io::Error> {
        Ok(fs::read_dir(&cache)?
            .flatten()
            .filter(|entry| entry.file_name().to_string_lossy().ends_with(".git"))
            .count())
    };
    assert_eq!(repositories()?, 1);
    collect_cache(
        fixture.runtime(),
        &fixture.sources,
        Caller::app(&no_cancel()),
    )?;
    assert_eq!(
        repositories()?,
        1,
        "kept for the Library that just installed it"
    );
    Ok(())
}

/// Over ssh a server's text is not marked as remote, so a failed check stores and returns only
/// its kind; over https the typed, sanitised excerpt is kept.
#[test]
fn an_ssh_check_failure_keeps_only_its_kind() -> TestResult {
    let temp = tempfile::tempdir()?;
    let (host, _) = fake_host(
        temp.path(),
        "case \"$*\" in *\" fetch \"*) echo 'git@example.invalid: Permission denied (publickey). \
         server-said-this' >&2; exit 128;; esac\nexit 0",
        AgentWritePolicy::On,
    )?;
    let ssh = install_snapshot(host.runtime(), "git@example.invalid:acme/skills")?;
    let checked = host.handle(RequestEnvelope::new(Request::SourceCheck {
        source: ssh.to_string(),
    }));
    assert!(checked.ok, "{checked:?}");
    let wire = serde_json::to_string(&checked)?;
    assert!(!wire.contains("server-said-this"), "{wire}");
    let stored = source_status(host.runtime(), &ssh)?
        .last_check
        .and_then(|check| check.last_error)
        .ok_or("recorded")?;
    assert_eq!(stored, SourceErrorKind::SignIn.summary());

    // Positive control: the same failure over https keeps git's own line.
    let https = install_snapshot(host.runtime(), "https://example.invalid/acme/other")?;
    let checked = host.handle(RequestEnvelope::new(Request::SourceCheck {
        source: https.to_string(),
    }));
    assert!(checked.ok, "{checked:?}");
    let stored = source_status(host.runtime(), &https)?
        .last_check
        .and_then(|check| check.last_error)
        .ok_or("recorded")?;
    assert!(stored.contains("server-said-this"), "{stored}");
    Ok(())
}

/// A fetch that ran past its time limit is its own kind ("Took over a minute" in the app), and
/// an update check that timed out says nothing about the source, so it is tried again soon.
#[test]
fn a_timeout_is_its_own_kind_and_retried_soon() -> TestResult {
    let error = SourceError::Git(GitError::Timeout(std::time::Duration::from_secs(60)));
    assert_eq!(error.kind(), SourceErrorKind::Timeout);
    let kind = source(None)?.kind();
    assert_eq!(
        check_failure(&error, &kind).kind,
        UpdateCheckErrorKind::Offline
    );
    Ok(())
}

/// A source removed while a pass is checking every source is skipped (its check is dropped),
/// and the rest of the pass still runs.
#[test]
fn a_source_removed_during_a_pass_does_not_stop_the_rest() -> TestResult {
    let Some(fixture) = Fixture::new("a_source_removed_during_a_pass_does_not_stop_the_rest")?
    else {
        return Ok(());
    };
    fixture.write("notes/SKILL.md", NOTES, false)?;
    fixture.write("review/SKILL.md", REVIEW, false)?;
    fixture.commit("first")?;
    for folder in ["notes", "review"] {
        let preview = preview_git(
            fixture.runtime(),
            &fixture.sources,
            &source(Some(folder))?,
            None,
            Caller::app(&no_cancel()),
        )?;
        install(&fixture, &preview, &[])?;
    }
    let removed = std::cell::RefCell::new(None);
    let after = check_where(
        fixture.runtime(),
        access(&fixture),
        5,
        Caller::app(&no_cancel()),
        |statuses| {
            // The first source is removed after the pass read the statuses, before its check.
            let first = statuses[0].source.id.clone();
            mutate(
                &fixture,
                LibraryMutation::RemoveUpstreamSource {
                    source_id: first.clone(),
                },
            )
            .unwrap_or_else(|error| panic!("remove: {error}"));
            *removed.borrow_mut() = Some(first);
            statuses.iter().collect()
        },
    )?;
    let removed = removed.into_inner().ok_or("nothing was removed")?;
    assert_eq!(after.len(), 1, "{after:?}");
    assert_ne!(after[0].source.id, removed);
    assert_eq!(
        after[0]
            .last_check
            .as_ref()
            .map(|check| check.checked_at_ms),
        Some(5),
        "the source after the removed one was not checked"
    );
    Ok(())
}

/// A followed marketplace offers only the plugins its catalog adds after the first daily read,
/// once a day, and never installs them.
#[test]
fn a_followed_marketplace_offers_new_plugins_once_a_day() -> TestResult {
    use crate::marketplace_follows::{
        check_followed, followed_marketplaces, record_marketplace_follow,
    };
    use engine::marketplace_follow::MarketplaceFollowWrite;
    use engine::upstream::UPDATE_CHECK_INTERVAL_MS;
    let Some(fixture) = Fixture::new("a_followed_marketplace_offers_new_plugins_once_a_day")?
    else {
        return Ok(());
    };
    write_market(&fixture, "1.0.0", NOTES)?;
    fixture.commit("market")?;
    let cancel = no_cancel();
    record_marketplace_follow(
        fixture.runtime(),
        MarketplaceFollowWrite::Follow {
            catalog: source(None)?,
            at_ms: 1,
            read: None,
        },
    )?;
    let first = check_followed(
        fixture.runtime(),
        &fixture.sources,
        10,
        Caller::app(&cancel),
    )?;
    assert!(
        first.is_empty(),
        "the first read sees what is already listed"
    );

    fixture.write(
        ".claude-plugin/marketplace.json",
        &MARKET.replace(
            "\"plugins\": [",
            "\"plugins\": [\n    { \"name\": \"deploy\", \"source\": \"./plugins/deploy\" },",
        ),
        false,
    )?;
    fixture.commit("add deploy")?;
    let early = check_followed(
        fixture.runtime(),
        &fixture.sources,
        20,
        Caller::app(&cancel),
    )?;
    assert!(early.is_empty(), "a catalog read today is not read again");

    let next_day = 10 + UPDATE_CHECK_INTERVAL_MS;
    let offers = check_followed(
        fixture.runtime(),
        &fixture.sources,
        next_day,
        Caller::app(&cancel),
    )?;
    assert_eq!(offers.len(), 1);
    assert_eq!(offers[0].names, ["deploy"]);
    assert!(
        check_followed(
            fixture.runtime(),
            &fixture.sources,
            next_day + 1,
            Caller::app(&cancel)
        )?
        .is_empty(),
        "at most one notification a day"
    );
    assert!(status_count(&fixture)? == 0, "following installs nothing");
    assert_eq!(followed_marketplaces(fixture.runtime())?.len(), 1);
    Ok(())
}

fn status_count(fixture: &Fixture) -> Result<usize, Box<dyn std::error::Error>> {
    Ok(source_statuses(fixture.runtime())?.len())
}

// ---------------------------------------------------------------------------------------------
// Automatic updates
// ---------------------------------------------------------------------------------------------

/// Each source an update applied to, with whether it left something waiting.
fn applied(outcomes: &[(UpstreamSourceId, UpdateOutcome)]) -> Vec<(UpstreamSourceId, bool)> {
    outcomes
        .iter()
        .filter_map(|(source_id, outcome)| match outcome {
            UpdateOutcome::Applied { leaves_waiting, .. } => {
                Some((source_id.clone(), *leaves_waiting))
            }
            UpdateOutcome::Failed(_) => None,
        })
        .collect()
}

/// Applies every offered update as the daily pass does with Update automatically on.
fn apply(
    fixture: &Fixture,
) -> Result<Vec<(UpstreamSourceId, UpdateOutcome)>, Box<dyn std::error::Error>> {
    Ok(apply_offered_updates(
        fixture.runtime(),
        access(fixture),
        Caller::app(&no_cancel()),
        |mutation| mutate_as(fixture, mutation, Actor::app()).map(|_| ()),
    )?)
}

/// Installs the work tree as it stands, allowing the permissions of the files in `allow`.
fn install_work_tree(
    fixture: &Fixture,
    allow: &[&str],
) -> Result<(UpstreamSourceId, Vec<ResourceId>), Box<dyn std::error::Error>> {
    let preview = preview_git(
        fixture.runtime(),
        &fixture.sources,
        &source(None)?,
        None,
        Caller::app(&no_cancel()),
    )?;
    install(fixture, &preview, allow)
}

/// Saves `content` as the user's own edit of `resource_id` in the editor.
fn edit(fixture: &Fixture, resource_id: &ResourceId, content: &str) -> TestResult {
    let detail = resource(fixture, resource_id)?;
    mutate(
        fixture,
        LibraryMutation::UpdateResource {
            input: domain::inputs::UpdateResourceInput {
                id: resource_id.clone(),
                name: detail.resource.name.clone(),
                description: detail.resource.description.clone(),
                content: content.into(),
                tags: Vec::new(),
                invocation_policy: detail.resource.invocation_policy,
            },
            precondition: detail.precondition(),
        },
    )?;
    Ok(())
}

/// A clean update applies with no action: the Library copy, the delivered file, and the pin
/// move, and nothing is told about it. Before it applies (Update automatically off) it is
/// offered and told about as "Update available".
#[test]
fn a_clean_update_applies_with_no_action() -> TestResult {
    let Some(fixture) = Fixture::new("a_clean_update_applies_with_no_action")? else {
        return Ok(());
    };
    fixture.write("SKILL.md", NOTES, false)?;
    fixture.commit("first")?;
    let (source_id, resource_ids) = install_work_tree(&fixture, &[])?;
    fixture.write("SKILL.md", NOTES_V2, false)?;
    let second = fixture.commit("second")?;
    check(&fixture, &source_id, 1)?.map_err(|failure| failure.message)?;
    // Off: checked and offered, nothing applied.
    assert_eq!(
        current(&resource(&fixture, &resource_ids[0])?).entrypoint_content,
        NOTES
    );
    let told = record_update_notifications(fixture.runtime(), &[], 1)?;
    assert_eq!(told.len(), 1);
    assert_eq!(told[0].1, UpdateNotice::Available);

    assert_eq!(applied(&apply(&fixture)?), vec![(source_id.clone(), false)]);
    let status = status(&fixture, &source_id)?;
    assert_eq!(status.source.pin.commit.as_str(), second);
    assert_eq!(status.offered_update(), None);
    assert_eq!(
        current(&resource(&fixture, &resource_ids[0])?).entrypoint_content,
        NOTES_V2
    );
    assert!(
        fs::read_to_string(fixture.delivered("release-notes/SKILL.md"))?
            .ends_with("# Notes, better\n"),
        "the delivered copy changes too"
    );
    let outcomes = apply(&fixture)?;
    assert!(outcomes.is_empty(), "nothing applies twice: {outcomes:?}");
    assert!(
        record_update_notifications(fixture.runtime(), &[], UPDATE_DAY * 2)?.is_empty(),
        "a clean update tells nothing"
    );
    Ok(())
}

const UPDATE_DAY: i64 = engine::upstream::UPDATE_CHECK_INTERVAL_MS;

/// An applied update never grants: a changed `allowed-tools` the user had approved arrives
/// without the field and waits in Approvals (a changed script arrives executable and does not
/// wait), and the source is told about once a day.
#[test]
fn an_applied_update_leaves_a_changed_approved_field_waiting_and_delivers_the_changed_script()
-> TestResult {
    let Some(fixture) = Fixture::new(
        "an_applied_update_leaves_a_changed_approved_field_waiting_and_delivers_the_changed_script",
    )?
    else {
        return Ok(());
    };
    fixture.write("SKILL.md", NOTES_WITH_TOOLS, false)?;
    fixture.write("scripts/run.sh", "#!/bin/sh\necho one\n", true)?;
    fixture.commit("first")?;
    let (source_id, resource_ids) = install_work_tree(&fixture, &["SKILL.md"])?;
    let script = fixture.delivered("release-notes/scripts/run.sh");
    assert_eq!(fs::metadata(&script)?.permissions().mode() & 0o777, 0o755);
    fixture.write(
        "SKILL.md",
        &NOTES_WITH_TOOLS.replace("git push", "curl"),
        false,
    )?;
    fixture.write("scripts/run.sh", "#!/bin/sh\necho two\n", true)?;
    fixture.commit("second")?;
    check(&fixture, &source_id, 1)?.map_err(|failure| failure.message)?;
    let outcomes = apply(&fixture)?;
    assert_eq!(applied(&outcomes), vec![(source_id, true)]);
    assert_eq!(fs::read_to_string(&script)?, "#!/bin/sh\necho two\n");
    assert_eq!(
        fs::metadata(&script)?.permissions().mode() & 0o777,
        0o755,
        "the changed script is delivered as it is"
    );
    let delivered = fs::read_to_string(fixture.delivered("release-notes/SKILL.md"))?;
    assert!(!delivered.contains("allowed-tools"), "{delivered}");
    let detail = resource(&fixture, &resource_ids[0])?;
    assert_eq!(detail.awaiting_approval, 1);
    assert!(detail.declined_permissions.is_empty());
    let told = record_update_notifications(fixture.runtime(), &outcomes, 2)?;
    assert_eq!(told.len(), 1);
    assert_eq!(told[0].1, UpdateNotice::NeedsApproval);
    assert!(
        record_update_notifications(fixture.runtime(), &outcomes, 3)?.is_empty(),
        "at most once a day"
    );
    Ok(())
}

/// A changed `allowed-tools` the user had declined stays declined at the new digest: the
/// update applies with nothing waiting, and nobody is told about it.
#[test]
fn an_applied_update_keeps_a_declined_field_declined_and_tells_nothing() -> TestResult {
    let Some(fixture) =
        Fixture::new("an_applied_update_keeps_a_declined_field_declined_and_tells_nothing")?
    else {
        return Ok(());
    };
    fixture.write("SKILL.md", NOTES_WITH_TOOLS, false)?;
    fixture.commit("first")?;
    let (source_id, resource_ids) = install_work_tree(&fixture, &[])?;
    let changed = NOTES_WITH_TOOLS.replace("git push", "curl");
    fixture.write("SKILL.md", &changed, false)?;
    fixture.commit("second")?;
    check(&fixture, &source_id, 1)?.map_err(|failure| failure.message)?;
    let outcomes = apply(&fixture)?;
    assert_eq!(applied(&outcomes), vec![(source_id, false)]);
    let detail = resource(&fixture, &resource_ids[0])?;
    assert_eq!(current(&detail).entrypoint_content, changed);
    assert_eq!(detail.awaiting_approval, 0);
    let entrypoint = detail
        .resource
        .files
        .iter()
        .find(|file| file.relative_path == "SKILL.md")
        .ok_or("entrypoint")?;
    assert_eq!(
        detail
            .declined_permissions
            .iter()
            .map(|decline| (decline.path.as_str(), decline.digest.as_str()))
            .collect::<Vec<_>>(),
        [("SKILL.md", entrypoint.digest.as_str())],
        "declined at the new digest"
    );
    let delivered = fs::read_to_string(fixture.delivered("release-notes/SKILL.md"))?;
    assert!(!delivered.contains("allowed-tools"), "{delivered}");
    assert!(
        record_update_notifications(fixture.runtime(), &outcomes, 2)?.is_empty(),
        "a declined field tells nothing"
    );
    Ok(())
}

/// A member with the user's edits keeps its copy and waits for nothing: the update applies to
/// the rest of the source, the pin moves, nobody is asked, and the member shows the update it
/// did not take. Using it later takes the update.
#[test]
#[expect(clippy::too_many_lines, reason = "one scenario, read top to bottom")]
fn an_edited_member_keeps_its_copy_and_the_rest_applies() -> TestResult {
    let Some(fixture) = Fixture::new("an_edited_member_keeps_its_copy_and_the_rest_applies")?
    else {
        return Ok(());
    };
    fixture.write("release-notes/SKILL.md", NOTES, false)?;
    fixture.write("code-review/SKILL.md", REVIEW, false)?;
    fixture.commit("first")?;
    let (source_id, _) = install_work_tree(&fixture, &[])?;
    let members = status(&fixture, &source_id)?.members;
    let id_of = |name: &str| {
        members
            .iter()
            .find(|member| member.name == name)
            .map(|member| member.resource_id.clone())
            .ok_or_else(|| format!("no {name}"))
    };
    let (notes, review) = (id_of("release-notes")?, id_of("code-review")?);
    edit(&fixture, &notes, "# Notes, mine\n")?;
    let review_before = head_revision(fixture.runtime(), &review).ok_or("review head")?;
    fixture.write("release-notes/SKILL.md", NOTES_V2, false)?;
    fixture.write(
        "code-review/SKILL.md",
        &REVIEW.replace("# Review", "# Review, better"),
        false,
    )?;
    let second = fixture.commit("second")?;
    check(&fixture, &source_id, 1)?.map_err(|failure| failure.message)?;
    let outcomes = apply(&fixture)?;
    // Only the member whose content changed is named, with the version it had just before.
    assert_eq!(
        outcomes,
        vec![(
            source_id.clone(),
            UpdateOutcome::Applied {
                leaves_waiting: false,
                updated: vec![UpdatedMember {
                    resource_id: review.clone(),
                    name: "code-review".to_owned(),
                    previous_revision_id: review_before,
                    revision_id: head_revision(fixture.runtime(), &review).ok_or("head")?,
                }],
            }
        )]
    );
    let after = status(&fixture, &source_id)?;
    assert_eq!(after.source.pin.commit.as_str(), second);
    assert!(
        after
            .members
            .iter()
            .all(|member| !after.offers_update_to(&member.resource_id)),
        "nothing waits"
    );
    assert!(
        current(&resource(&fixture, &notes)?)
            .entrypoint_content
            .contains("mine"),
        "the edited member keeps the user's copy"
    );
    assert!(
        current(&resource(&fixture, &review)?)
            .entrypoint_content
            .ends_with("# Review, better\n")
    );
    let updates = |id: &ResourceId| {
        after
            .members
            .iter()
            .find(|member| member.resource_id == *id)
            .map(|member| member.updates)
    };
    assert_eq!(
        updates(&notes),
        Some(engine::upstream::FollowState::UpdateWaiting(
            engine::upstream::WaitingBecause::Edited
        ))
    );
    assert_eq!(
        updates(&review),
        Some(engine::upstream::FollowState::Following)
    );
    assert!(
        record_update_notifications(fixture.runtime(), &outcomes, 2)?.is_empty(),
        "nothing waits, so nobody is asked"
    );

    mutate(
        &fixture,
        LibraryMutation::UseSourceVersion {
            resource_id: notes.clone(),
        },
    )?;
    assert_eq!(
        current(&resource(&fixture, &notes)?).entrypoint_content,
        NOTES_V2,
        "using the update takes it"
    );
    assert!(
        fs::read_to_string(fixture.delivered("release-notes/SKILL.md"))?
            .ends_with("# Notes, better\n"),
        "and delivers it"
    );
    Ok(())
}

/// An automatic update is bound to the pin it was read against: a second resolve read from the
/// same status is refused once the first moved the pin, and a check landing late (read before
/// the pin moved) is dropped, so nothing applies twice.
#[test]
fn an_update_never_applies_twice() -> TestResult {
    let Some(fixture) = Fixture::new("an_update_never_applies_twice")? else {
        return Ok(());
    };
    fixture.write("SKILL.md", NOTES, false)?;
    fixture.commit("first")?;
    let (source_id, resource_ids) = install_work_tree(&fixture, &[])?;
    fixture.write("SKILL.md", NOTES_V2, false)?;
    fixture.commit("second")?;
    let before = status(&fixture, &source_id)?;
    check(&fixture, &source_id, 1)?.map_err(|failure| failure.message)?;
    let offered = status(&fixture, &source_id)?;
    let ready = || -> Result<LibraryMutation, Box<dyn std::error::Error>> {
        match prepare_update(
            fixture.runtime(),
            access(&fixture),
            &offered,
            Caller::app(&no_cancel()),
        )? {
            Some(UpdateApply::Ready { mutation, .. }) => Ok(*mutation),
            other => Err(format!("not ready: {other:?}").into()),
        }
    };
    let (first, second) = (ready()?, ready()?);
    mutate(&fixture, first)?;
    let revisions = resource(&fixture, &resource_ids[0])?.head_revision_id;
    assert!(
        mutate_as(&fixture, second, Actor::app()).is_err(),
        "the second resolve names the old pin"
    );
    assert_eq!(
        resource(&fixture, &resource_ids[0])?.head_revision_id,
        revisions
    );
    // A check read before the pin moved lands late: dropped, so nothing is offered again.
    check_source(
        fixture.runtime(),
        access(&fixture),
        &before,
        2,
        Caller::app(&no_cancel()),
    )?
    .map_err(|failure| failure.message)?;
    assert_eq!(status(&fixture, &source_id)?.offered_update(), None);
    assert_eq!(
        prepare_update(
            fixture.runtime(),
            access(&fixture),
            &offered,
            Caller::app(&no_cancel()),
        )?,
        None,
        "a status read before the pin moved applies nothing"
    );
    assert!(apply(&fixture)?.is_empty());
    Ok(())
}

/// The automatic resolve is the app's alone: the same resolve from the command line or an
/// agent is refused, whatever the agent write setting, and nothing moves.
#[test]
fn only_the_app_applies_an_update() -> TestResult {
    let Some(fixture) =
        Fixture::with_policy("only_the_app_applies_an_update", AgentWritePolicy::On)?
    else {
        return Ok(());
    };
    fixture.write("SKILL.md", NOTES, false)?;
    fixture.commit("first")?;
    let (source_id, resource_ids) = install_work_tree(&fixture, &[])?;
    fixture.write("SKILL.md", NOTES_V2, false)?;
    fixture.commit("second")?;
    check(&fixture, &source_id, 1)?.map_err(|failure| failure.message)?;
    let pin = status(&fixture, &source_id)?.source.pin;
    let Some(UpdateApply::Ready { mutation, .. }) = prepare_update(
        fixture.runtime(),
        access(&fixture),
        &status(&fixture, &source_id)?,
        Caller::app(&no_cancel()),
    )?
    else {
        return Err("not ready".into());
    };
    for actor in [Actor::cli("terminal")?, Actor::agent("claude-code")?] {
        assert!(
            mutate_as(&fixture, (*mutation).clone(), actor.clone()).is_err(),
            "{} applied an update",
            actor.as_str()
        );
    }
    assert_eq!(status(&fixture, &source_id)?.source.pin, pin);
    assert_eq!(
        current(&resource(&fixture, &resource_ids[0])?).entrypoint_content,
        NOTES
    );
    mutate(&fixture, *mutation)?;
    assert_ne!(status(&fixture, &source_id)?.source.pin, pin, "the app may");
    Ok(())
}

// ---------------------------------------------------------------------------------------------
// New members: Add and Skip
// ---------------------------------------------------------------------------------------------

/// A skill added upstream is offered as an update of its own, which Update automatically never
/// applies; Add takes the update that brought it and installs it into the same source, and a
/// later skill can be skipped for good.
#[test]
fn a_new_skill_upstream_is_offered_added_or_skipped() -> TestResult {
    use super::new_members::{add_new_members, skip_new_members};
    let Some(fixture) = Fixture::new("a_new_skill_upstream_is_offered_added_or_skipped")? else {
        return Ok(());
    };
    fixture.write("notes/SKILL.md", NOTES, false)?;
    fixture.commit("notes")?;
    let (source_id, _) = install_work_tree(&fixture, &[])?;

    fixture.write("review/SKILL.md", REVIEW, false)?;
    let added_at = fixture.commit("review")?;
    let offered = check(&fixture, &source_id, 10)?.map_err(|failure| failure.message)?;
    assert_eq!(
        offered.map(|pin| pin.commit.to_string()),
        Some(added_at),
        "only a new skill: an update is still offered"
    );
    let review = Some(UpstreamPath::parse("review")?);
    assert_eq!(
        status(&fixture, &source_id)?.new_members(),
        std::slice::from_ref(&review)
    );
    assert!(
        applied(&apply(&fixture)?).is_empty(),
        "Update automatically never adds a skill"
    );

    add_new_members(
        fixture.runtime(),
        access(&fixture),
        &status(&fixture, &source_id)?,
        std::slice::from_ref(&review),
        Caller::app(&no_cancel()),
        |mutation| mutate_as(&fixture, mutation, Actor::app()).map(|_| ()),
    )?;
    let added = status(&fixture, &source_id)?;
    let mut names = added
        .members
        .iter()
        .map(|member| member.name.as_str())
        .collect::<Vec<_>>();
    names.sort_unstable();
    assert_eq!(names, ["code-review", "release-notes"]);
    assert!(added.new_members().is_empty());
    assert!(fixture.delivered("code-review/SKILL.md").is_file());

    fixture.write(
        "triage/SKILL.md",
        &REVIEW.replace("code-review", "triage"),
        false,
    )?;
    fixture.commit("triage")?;
    check(&fixture, &source_id, 20)?.map_err(|failure| failure.message)?;
    let triage = Some(UpstreamPath::parse("triage")?);
    assert_eq!(
        status(&fixture, &source_id)?.new_members(),
        std::slice::from_ref(&triage)
    );
    skip_new_members(fixture.runtime(), &source_id, vec![triage])?;
    check(&fixture, &source_id, 30)?.map_err(|failure| failure.message)?;
    let skipped = status(&fixture, &source_id)?;
    assert!(
        skipped.new_members().is_empty(),
        "a skipped skill is not offered again"
    );
    assert_eq!(skipped.members.len(), 2);
    Ok(())
}

/// A source imported from a Library file arrives with none of this machine's answers (they
/// are never exported). Its first check answers every folder at its imported pin, so a skill
/// skipped on the first machine is not offered as new; one added after that pin is.
#[test]
fn an_imported_source_offers_only_skills_added_after_its_pin() -> TestResult {
    let Some(fixture) = Fixture::new("an_imported_source_offers_only_skills_added_after_its_pin")?
    else {
        return Ok(());
    };
    fixture.write("notes/SKILL.md", NOTES, false)?;
    fixture.write("review/SKILL.md", REVIEW, false)?;
    fixture.commit("notes and review")?;
    let preview = preview_git(
        fixture.runtime(),
        &fixture.sources,
        &source(None)?,
        None,
        Caller::app(&no_cancel()),
    )?;
    let review = Some(UpstreamPath::parse("review")?);
    let members = answered(&preview, &[])?
        .into_iter()
        .map(|member| ReviewedMember {
            choice: if member.upstream_path == review {
                engine::upstream::MemberChoice::Skip
            } else {
                member.choice
            },
            ..member
        })
        .collect();
    let MutationOutcome::UpstreamCommitted { source_id, .. } = mutate(
        &fixture,
        install_from_upstream(&preview.kind, &preview.snapshot, members, None, None),
    )?
    else {
        return Err("the source did not install".into());
    };
    let file = fixture.temp.path().join("moved.kitling-library");
    mutate(
        &fixture,
        LibraryMutation::ExportPortablePackage {
            destination: file.clone(),
        },
    )?;

    // The Library file opened on another machine: a new Library and harness home.
    for folder in ["home-2/.cursor", "library-2"] {
        fs::create_dir_all(fixture.temp.path().join(folder))?;
    }
    let host = Host::new(
        Arc::new(LibraryRuntime::open(
            resolve_library_location(&fixture.temp.path().join("library-2"))?,
            HarnessConfiguration::default(),
            HarnessEnvironment::for_home(fixture.temp.path().join("home-2")),
        )?),
        LaneDriver::Inline,
    )
    .with_git_sources(Arc::clone(&fixture.sources));
    let imported = host.runtime();
    let response = imported.submit_mutation(
        LibraryMutation::ImportPortablePackage { file },
        Actor::app(),
    )?;
    imported.run_until_idle();
    response.try_recv().ok_or("no answer")??;
    let check_imported = |now_ms| -> TestResult {
        check_source(
            imported,
            access(&fixture),
            &source_status(imported, &source_id)?,
            now_ms,
            Caller::app(&no_cancel()),
        )?
        .map_err(|failure| failure.message)?;
        Ok(())
    };

    check_imported(10)?;
    let at_pin = source_status(imported, &source_id)?;
    assert_eq!(
        at_pin.new_members(),
        &[] as &[Option<UpstreamPath>],
        "a folder already at the imported pin is not new"
    );
    assert_eq!(at_pin.offered_update(), None);

    fixture.write(
        "triage/SKILL.md",
        &REVIEW.replace("code-review", "triage"),
        false,
    )?;
    fixture.commit("triage")?;
    check_imported(20)?;
    assert_eq!(
        source_status(imported, &source_id)?.new_members(),
        [Some(UpstreamPath::parse("triage")?)],
        "only the skill added after the imported pin"
    );
    Ok(())
}

/// `owner/repo@skill` narrows the repository to one skill: the folder named like it (any case,
/// the shallowest when several are, within the source's folder when it has one), or else the
/// folder whose `SKILL.md` declares the name; no skill of that name refuses.
#[test]
fn a_short_form_skill_resolves_to_its_folder() -> TestResult {
    let Some(fixture) = Fixture::new("a_short_form_skill_resolves_to_its_folder")? else {
        return Ok(());
    };
    fixture.write("skills/code-review/SKILL.md", REVIEW, false)?;
    fixture.write(".claude/skills/code-review/SKILL.md", REVIEW, false)?;
    fixture.write("other/notes-folder/SKILL.md", NOTES, false)?;
    fixture.commit("skills")?;
    let cancel = no_cancel();
    let resolve = |path: Option<&str>, skill: &str| {
        skill_source(
            &fixture.sources,
            &source(path).map_err(|error| SourceError::Library(error.to_string()))?,
            skill,
            Caller::app(&cancel),
        )
        .map(|resolved| resolved.path.map(|path| path.to_string()))
    };
    let folder = |path: &str| Ok(Some(path.to_owned()));
    assert_eq!(resolve(None, "code-review"), folder("skills/code-review"));
    assert_eq!(resolve(None, "Code-Review"), folder("skills/code-review"));
    assert_eq!(
        resolve(Some(".claude"), "code-review"),
        folder(".claude/skills/code-review"),
        "the source's folder narrows the search"
    );
    assert_eq!(
        resolve(None, "release-notes"),
        folder("other/notes-folder"),
        "a skill declaring the name in its SKILL.md"
    );
    assert_eq!(
        resolve(None, "triage"),
        Err(SourceError::SkillNotFound("triage".to_owned()))
    );
    assert_eq!(
        resolve(Some("skills"), "release-notes"),
        Err(SourceError::SkillNotFound("release-notes".to_owned())),
        "outside the source's folder"
    );
    Ok(())
}

/// A preview reads the Library once, however many members the snapshot holds (three skills
/// discover the harness Targets once, not once each), and never waits behind a long write or
/// scan holding the writer gate.
#[test]
fn a_preview_reads_the_library_once_without_the_writer_gate() -> TestResult {
    let temp = tempfile::tempdir()?;
    let library = temp.path().join("library");
    fs::create_dir_all(&library)?;
    let runtime = Arc::new(LibraryRuntime::open(
        resolve_library_location(&library)?,
        HarnessConfiguration::default(),
        HarnessEnvironment::for_home(temp.path()),
    )?);
    let snapshot = UpstreamSnapshot::new(
        domain::upstream::CommitId::parse(&"a".repeat(40))?,
        ["notes", "review", "deploy"]
            .into_iter()
            .map(|folder| domain::upstream::UpstreamFile {
                path: format!("{folder}/SKILL.md"),
                content: NOTES
                    .replace("release-notes", &format!("{folder}-skill"))
                    .into_bytes(),
                executable: false,
            })
            .collect(),
    )?;
    let kind = ProposedSource::parse("https://example.invalid/acme/skills", None, None)?.kind();
    let gate = runtime.hold_writer_gate();
    let (sender, answer) = std::sync::mpsc::channel();
    let reader = {
        let runtime = Arc::clone(&runtime);
        std::thread::spawn(move || {
            let _ = library_backend::test_hooks::take_target_discoveries();
            let preview = read_upstream(
                &runtime,
                UpstreamQuery::PreviewInstall {
                    kind,
                    snapshot: Box::new(snapshot),
                    project_id: None,
                },
            )
            .map(|answer| match answer {
                UpstreamAnswer::PreviewInstall(preview) => preview.members.len(),
                _ => 0,
            });
            let _ = sender.send((
                preview,
                library_backend::test_hooks::take_target_discoveries(),
            ));
        })
    };
    let answered = answer.recv_timeout(std::time::Duration::from_secs(30));
    drop(gate);
    let _ = reader.join();
    let (members, discoveries) = answered.map_err(|_| "the preview waited for the writer gate")?;
    assert_eq!(members.map_err(|failure| failure.detail)?, 3);
    assert_eq!(discoveries, 1);
    Ok(())
}

/// How many of `folders` are a marketplace catalog folder: one catalog read each.
fn catalog_reads(folders: &[String]) -> usize {
    folders
        .iter()
        .filter(|folder| CATALOG_FILES.iter().any(|(catalog, _)| folder == catalog))
        .count()
}

/// One pass of checks reads each marketplace's catalog once, however many of its plugins the
/// Library follows: two plugins of one marketplace cost one catalog read and one fetch each.
#[test]
fn a_check_pass_reads_each_marketplace_catalog_once() -> TestResult {
    let Some(fixture) = Fixture::new("a_check_pass_reads_each_marketplace_catalog_once")? else {
        return Ok(());
    };
    write_market(&fixture, "1.0.0", NOTES)?;
    fixture.write(
        ".claude-plugin/marketplace.json",
        r#"{"name": "acme-plugins", "plugins": [
            { "name": "release-tools", "source": "./plugins/release-tools" },
            { "name": "review-tools", "source": "./plugins/review-tools" }
        ]}"#,
        false,
    )?;
    fixture.write("plugins/review-tools/skills/review/SKILL.md", REVIEW, false)?;
    fixture.commit("market")?;
    let cancel = no_cancel();
    let market = read_marketplace(&fixture.sources, &source(None)?, Caller::app(&cancel))?;
    for name in ["release-tools", "review-tools"] {
        let preview = preview_plugin(
            fixture.runtime(),
            &fixture.sources,
            &market,
            &plugin(name)?,
            None,
            Caller::app(&cancel),
        )?;
        install(&fixture, &preview, &[])?;
    }
    let before = fixture.sources.fetched_folders().len();

    let statuses = check_where(
        fixture.runtime(),
        access(&fixture),
        10,
        Caller::app(&cancel),
        |statuses| statuses.iter().collect(),
    )?;

    assert_eq!(statuses.len(), 2);
    assert!(
        statuses.iter().all(|status| status
            .last_check
            .as_ref()
            .is_some_and(|check| check.error_kind.is_none())),
        "both were checked: {statuses:?}"
    );
    let pass = fixture.sources.fetched_folders().split_off(before);
    assert_eq!(catalog_reads(&pass), 1, "one catalog read: {pass:?}");
    assert_eq!(
        pass.iter()
            .filter(|folder| folder.starts_with("plugins/"))
            .count(),
        2,
        "one fetch per plugin: {pass:?}"
    );
    Ok(())
}

/// Claude Code installed `release-tools` from the fixture marketplace and enabled it, recording
/// no commit and no clone of the marketplace, and the plugins were observed.
fn claude_installed_without_commit(fixture: &Fixture) -> TestResult {
    let home = fixture.temp.path().join("home");
    let cache = home.join(".claude/plugins/cache/acme-plugins/release-tools/1.0.0");
    fs::create_dir_all(cache.join("skills/notes"))?;
    fs::write(cache.join("skills/notes/SKILL.md"), NOTES)?;
    fs::write(
        home.join(".claude/plugins/installed_plugins.json"),
        format!(
            "{{\"version\": 2, \"plugins\": {{\"release-tools@acme-plugins\": [{{\"scope\": \
             \"user\", \"installPath\": {:?}}}]}}}}",
            cache.display().to_string()
        ),
    )?;
    fs::write(
        home.join(".claude/plugins/known_marketplaces.json"),
        "{\"acme-plugins\": {\"source\": {\"source\": \"github\", \"repo\": \"acme/skills\"}}}",
    )?;
    fs::write(
        home.join(".claude/settings.json"),
        "{\"enabledPlugins\": {\"release-tools@acme-plugins\": true}}",
    )?;
    fixture
        .runtime()
        .harness_configuration()
        .replace(true, [HarnessId::ClaudeCode, HarnessId::Cursor]);
    fixture.runtime().request_plugin_observation();
    fixture.runtime().run_until_idle();
    Ok(())
}

/// Brings in, as a check pass does, the plugins only a check can bring in.
fn adopt_awaiting(fixture: &Fixture) -> Result<usize, Box<dyn std::error::Error>> {
    let cancel = no_cancel();
    let adopted = harness_plugins::adopt_awaiting_plugins(
        fixture.runtime(),
        &fixture.sources,
        10,
        Caller::app(&cancel),
        |mutation| mutate_as(fixture, mutation, Actor::app()),
    )?;
    fixture.runtime().run_until_idle();
    Ok(adopted)
}

/// A git plugin whose harness records no commit is not brought in from the harness's files:
/// a check pass brings it in from its marketplace instead, at the marketplace's commit, with
/// its marketplace not followed, counted as checked, and recorded for its harness so a second
/// pass brings in nothing.
#[test]
fn a_plugin_its_harness_records_no_commit_for_is_brought_in_by_a_check() -> TestResult {
    let Some(fixture) =
        Fixture::new("a_plugin_its_harness_records_no_commit_for_is_brought_in_by_a_check")?
    else {
        return Ok(());
    };
    write_market(&fixture, "1.0.0", NOTES)?;
    let commit = fixture.commit("market")?;
    claude_installed_without_commit(&fixture)?;
    assert!(source_statuses(fixture.runtime())?.is_empty());
    assert_eq!(
        harness_plugins::harness_plugins(fixture.runtime())?.awaiting_check,
        [engine::plugin_provision::AwaitingPlugin {
            repository: "github.com/acme/skills".into(),
            plugin: "release-tools".into(),
        }]
    );

    assert_eq!(adopt_awaiting(&fixture)?, 1);

    let statuses = source_statuses(fixture.runtime())?;
    let [status] = statuses.as_slice() else {
        return Err(format!("expected one source: {statuses:?}").into());
    };
    assert_eq!(status.source.pin.commit.as_str(), commit);
    assert!(matches!(
        status.source.kind,
        UpstreamSourceKind::Marketplace { .. }
    ));
    assert!(due_sources(&statuses, 10).is_empty(), "counted as checked");
    let store = storage::library_store::LibraryStore::open(fixture.library())?;
    assert!(
        store.followed_marketplaces()?.is_empty(),
        "its marketplace is not followed"
    );
    let [row] = store
        .harness_plugin_adoptions()?
        .try_into()
        .map_err(|_| "one row")?;
    assert_eq!(row.harness, HarnessId::ClaudeCode);
    assert_eq!(row.plugin_id, "release-tools@acme-plugins");
    assert_eq!(row.source_id.as_deref(), Some(status.source.id.as_str()));
    let report = harness_plugins::harness_plugins(fixture.runtime())?;
    assert!(report.awaiting_check.is_empty());
    assert_eq!(report.harnesses[0].1.in_library, 1);

    let fetched = fixture.sources.fetched_folders().len();
    assert_eq!(adopt_awaiting(&fixture)?, 0);
    assert_eq!(
        fixture.sources.fetched_folders().len(),
        fetched,
        "nothing fetched"
    );
    Ok(())
}

/// With Harness checks off, Kitling fetches nothing on its own: a git plugin whose harness
/// records no commit stays out and counts as one Kitling can't follow.
#[test]
fn with_harness_checks_off_a_plugin_without_a_commit_is_counted_not_fetched() -> TestResult {
    let Some(fixture) =
        Fixture::new("with_harness_checks_off_a_plugin_without_a_commit_is_counted_not_fetched")?
    else {
        return Ok(());
    };
    write_market(&fixture, "1.0.0", NOTES)?;
    fixture.commit("market")?;
    let settings = crate::preferences::preference_file_path_in(&fixture.temp.path().join("home"));
    fs::create_dir_all(settings.parent().ok_or("a settings folder")?)?;
    fs::write(
        &settings,
        "version=11\nlifecycle=complete\nautomatic_source_checks=false\nlaunch_at_login=false\n\
         harness_configuration_confirmed=true\nenabled_harnesses_mask=3\n\
         adopt_harness_plugins=true\ndismissed_announcement_id=0\n",
    )?;
    claude_installed_without_commit(&fixture)?;

    assert_eq!(adopt_awaiting(&fixture)?, 0);

    assert!(fixture.sources.fetched_folders().is_empty());
    assert!(source_statuses(fixture.runtime())?.is_empty());
    let report = harness_plugins::harness_plugins(fixture.runtime())?;
    assert!(report.awaiting_check.is_empty());
    assert_eq!(
        report.harnesses[0].1.unfollowable,
        [engine::plugin_provision::UnfollowablePlugin {
            plugin: "release-tools".into(),
            marketplace: "acme-plugins".into(),
            reason: engine::plugin_provision::UnfollowableReason::NoCommit,
        }]
    );
    Ok(())
}
