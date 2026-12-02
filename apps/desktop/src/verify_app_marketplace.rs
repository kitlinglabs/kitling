//! What [`Seed::Marketplace`] sets up before a frame: marketplace clones in the sandbox's home,
//! made with plain `git` (Kitling itself never writes git), and the Library's publications of
//! them, made through the same runtime the app publishes with.

use desktop_features::features::library_file::PanelAnswer;
use desktop_features::verify::scenario::MarketplaceSeed;
use domain::identifiers::ResourceId;
use engine::commands::{CommandResult, LibraryCommand};
use engine::mutations::LibraryMutation;
use engine::publication::{Publication, PublicationLayout, PublicationWrite};
use gpui::App;
use gpui_verify::app::HookError;
use runtime::library::LibraryRuntime;
use runtime::marketplace_publish::create;
use std::path::{Path, PathBuf};

const TEAM_PLUGINS: &str = "team-plugins";

/// Sets up `seed` for the Library at `library`, with clones under `home`.
pub(super) fn seed(
    seed: MarketplaceSeed,
    library: &Path,
    home: &Path,
    cx: &mut App,
) -> Result<(), HookError> {
    // `~/library`, the folder named for the frame's Library, in the frame's pristine home.
    let folder = home.join(
        library
            .file_name()
            .ok_or("the frame's Library has no folder name")?,
    );
    std::fs::create_dir_all(&folder)?;
    let runtime = open(library, home)?;
    match seed {
        MarketplaceSeed::Candidates => {
            let commit_message = skill(library, "Commit Message")?;
            let team = clone(&folder, TEAM_PLUGINS)?;
            create(&runtime, &commit_message, &team)?;
            let new = clone(&folder, "new-plugins")?;
            let app = clone(&folder, "app")?;
            std::fs::create_dir_all(app.join("src"))?;
            std::fs::write(app.join("src/main.rs"), "fn main() {}\n")?;
            let remote = clone(&folder, "remote-plugins")?;
            std::fs::create_dir_all(remote.join(".claude-plugin"))?;
            std::fs::write(
                remote.join(".claude-plugin/marketplace.json"),
                r#"{"name":"remote-plugins","owner":{"name":"Acme"},"plugins":[{"name":"tool","source":{"source":"github","repo":"acme/tool"}}]}"#,
            )?;
            // Older than team-plugins' publication, so they list after it.
            for (age, clone) in [new, app, remote].into_iter().enumerate() {
                known(library, &commit_message, &clone, age)?;
            }
        }
        MarketplaceSeed::Unwritable => {
            let commit_message = skill(library, "Commit Message")?;
            let team = clone(&folder, TEAM_PLUGINS)?;
            create(&runtime, &commit_message, &team)?;
            std::fs::write(
                team.join(".claude-plugin/plugin.json"),
                r#"{"name":"team-plugins","version":"next"}"#,
            )?;
        }
        MarketplaceSeed::Waiting
        | MarketplaceSeed::Published
        | MarketplaceSeed::Behind
        | MarketplaceSeed::ChangedThere
        | MarketplaceSeed::Missing => {
            let code_review = skill(library, "Code Review")?;
            let team = clone(&folder, TEAM_PLUGINS)?;
            let published = create(&runtime, &code_review, &team)?;
            let skill_folder = team.join(&published.publication.skill_path);
            if seed != MarketplaceSeed::Waiting {
                git(&team, &["add", "-A"])?;
                git(&team, &["commit", "--quiet", "-m", "Add code-review"])?;
            }
            match seed {
                MarketplaceSeed::Behind => edit(&runtime, library, &code_review)?,
                MarketplaceSeed::ChangedThere => {
                    std::fs::write(skill_folder.join("NOTES.md"), "A teammate's note.\n")?;
                }
                MarketplaceSeed::Missing => std::fs::remove_dir_all(&skill_folder)?,
                _ => {}
            }
        }
        MarketplaceSeed::EmptyFolder => {
            let empty = folder.join("new-plugins");
            std::fs::create_dir_all(&empty)?;
            cx.set_global(PanelAnswer(empty));
        }
        MarketplaceSeed::ExportCopy => {
            cx.set_global(PanelAnswer(folder.join("code-review")));
        }
        MarketplaceSeed::NewSkills => new_skills(&runtime)?,
    }
    Ok(())
}

/// The Library at `library` as a runtime, its harnesses under `home`.
fn open(library: &Path, home: &Path) -> Result<LibraryRuntime, HookError> {
    let host = runtime::harness_host::HarnessHost::at_home(
        home,
        true,
        domain::harness::HarnessId::BUILT_IN,
    );
    Ok(host.open_library(engine::ids::LibraryLocation {
        id: engine::ids::LibraryId::from_u128(1),
        root: library.to_path_buf(),
    })?)
}

/// The fixture's Resource named `name`.
fn skill(library: &Path, name: &str) -> Result<ResourceId, HookError> {
    Ok(storage::library_store::LibraryStore::open(library)?
        .authoritative_snapshot()?
        .resources
        .into_iter()
        .find(|resource| resource.name == name)
        .ok_or_else(|| format!("the fixture has no {name}"))?
        .id
        .clone())
}

/// A new git repository `name` in `folder`.
fn clone(folder: &Path, name: &str) -> Result<PathBuf, HookError> {
    let clone = folder.join(name);
    std::fs::create_dir_all(&clone)?;
    git(&clone, &["init", "--quiet", "--initial-branch=main"])?;
    Ok(clone)
}

/// Runs `git` in `folder` with a fixed author and no hooks or signing.
fn git(folder: &Path, args: &[&str]) -> Result<(), HookError> {
    let status = std::process::Command::new("git")
        .args([
            "-c",
            "user.name=Kitling Verify",
            "-c",
            "user.email=verify@example.invalid",
            "-c",
            "commit.gpgsign=false",
            "-c",
            "core.hooksPath=/dev/null",
        ])
        .args(args)
        .current_dir(folder)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()?;
    if status.success() {
        Ok(())
    } else {
        Err(format!("git {args:?} failed in a seeded clone: {status}").into())
    }
}

/// Records that `skill` was published to `clone` `age` steps before now, so the Share sheet
/// offers it, whatever the folder holds.
fn known(library: &Path, skill: &ResourceId, clone: &Path, age: usize) -> Result<(), HookError> {
    let store = storage::library_store::LibraryStore::open(library)?;
    let head = store
        .resource_head(skill)?
        .ok_or("the seeded skill has no head")?
        .revision_id;
    store.record_publication(&PublicationWrite::Record(Box::new(Publication {
        resource_id: skill.clone(),
        clone_path: clone.to_path_buf(),
        remote_identity: None,
        skill_path: "skills/commit-message".to_owned(),
        layout: PublicationLayout::Bundle,
        created_by_kitling: false,
        revision_id: head,
        files_digest: domain::identifiers::BundleDigest::try_new(format!(
            "sha256:{}",
            "0".repeat(64)
        ))?,
        published_at_ms: 1_000 - i64::try_from(age)?,
    })))?;
    Ok(())
}

/// Saves a newer version of `skill`, so its publication has an older one.
fn edit(runtime: &LibraryRuntime, library: &Path, skill: &ResourceId) -> Result<(), HookError> {
    let store = storage::library_store::LibraryStore::open(library)?;
    let resource = store
        .resource(skill.as_str())?
        .ok_or("the seeded skill is not in the Library")?;
    let head = store
        .resource_head(skill)?
        .ok_or("the seeded skill has no head")?
        .revision_id;
    drop(store);
    runtime.execute(LibraryCommand::Mutate {
        generation: runtime.coordinator().current_generation()?,
        mutation: LibraryMutation::UpdateResource {
            input: domain::inputs::UpdateResourceInput {
                id: skill.clone(),
                name: resource.name.clone(),
                description: resource.description.clone(),
                content: format!(
                    "{}\n\nAlso check the error states.\n",
                    resource.entrypoint_content
                ),
                tags: resource.tags.clone(),
                invocation_policy: resource.invocation_policy,
            },
            precondition: domain::lineage::Precondition::HeadAndBundle {
                head,
                bundle_digest: resource.bundle_digest.clone(),
            },
        },
    })?;
    Ok(())
}

const SHIP_IT: &str =
    "---\nname: ship-it\ndescription: Checks a branch is ready to merge.\n---\n# Ship it\n";

/// Follows `acme/team-plugins` (installing Ship It from a snapshot, with nothing fetched), then
/// records a check that found two skills there the Library does not follow yet.
fn new_skills(runtime: &LibraryRuntime) -> Result<(), HookError> {
    use domain::upstream::{
        CommitId, GitReference, SourceUrl, UpstreamFile, UpstreamPath, UpstreamSnapshot,
        UpstreamSourceKind,
    };
    use engine::install_preview::ReviewedInstall;
    use engine::upstream::{
        FoundUpdate, MemberChoice, ReviewedMember, ReviewedUpstream, UpdateCheckWrite,
        UpstreamAnswer, UpstreamQuery,
    };
    let kind = UpstreamSourceKind::Git {
        url: SourceUrl::parse("https://github.com/acme/team-plugins")?,
        path: Some(UpstreamPath::parse("skills")?),
        reference: Some(GitReference::parse("main")?),
    };
    let snapshot = UpstreamSnapshot::new(
        CommitId::parse(&"a".repeat(40))?,
        vec![UpstreamFile {
            path: "ship-it/SKILL.md".to_owned(),
            content: SHIP_IT.as_bytes().to_vec(),
            executable: false,
        }],
    )?;
    let CommandResult::Upstream { answer } = runtime.execute(LibraryCommand::ReadUpstream {
        generation: runtime.coordinator().current_generation()?,
        query: UpstreamQuery::PreviewInstall {
            kind: kind.clone(),
            snapshot: Box::new(snapshot.clone()),
            project_id: None,
        },
    })?
    else {
        return Err("previewing the seeded source returned another result".into());
    };
    let UpstreamAnswer::PreviewInstall(preview) = *answer else {
        return Err("previewing the seeded source answered another read".into());
    };
    let members = preview
        .members
        .into_iter()
        .map(|member| {
            let preview = member.preview.map_err(|refusal| refusal.to_string())?;
            Ok(ReviewedMember {
                upstream_path: member.upstream_path,
                review: ReviewedInstall {
                    bundle_digest: Some(preview.bundle_digest.clone()),
                    project_id: preview.project_id,
                    ..ReviewedInstall::default()
                },
                choice: MemberChoice::Install,
            })
        })
        .collect::<Result<Vec<_>, String>>()?;
    let result = runtime.execute(LibraryCommand::Mutate {
        generation: runtime.coordinator().current_generation()?,
        mutation: LibraryMutation::InstallFromUpstream {
            kind: kind.clone(),
            snapshot: Box::new(snapshot.clone()),
            reviewed: Box::new(ReviewedUpstream {
                kind: kind.clone(),
                base_pin: None,
                commit: snapshot.commit.clone(),
                upstream_digest: snapshot.upstream_digest,
                members,
                request_id: None,
                project_id: None,
                origin: engine::upstream::InstallOrigin::Reviewed,
            }),
        },
    })?;
    let CommandResult::Mutation {
        outcome: engine::mutations::MutationOutcome::UpstreamCommitted { source_id, .. },
        ..
    } = result
    else {
        return Err("following the seeded source did not commit".into());
    };
    let status = runtime::sources::source_status(runtime, &source_id)?;
    runtime::sources::record_update_check(
        runtime,
        &source_id,
        UpdateCheckWrite::Checked {
            checked_at_ms: chrono::Utc::now().timestamp_millis(),
            base_pin: status.source.pin.clone(),
            kind,
            outcome: Ok(Some(FoundUpdate {
                pin: status.source.pin,
                changed_members: Vec::new(),
                new_members: vec![
                    Some(UpstreamPath::parse("skills/triage")?),
                    Some(UpstreamPath::parse("skills/release-check")?),
                ],
            })),
        },
    )?;
    Ok(())
}
