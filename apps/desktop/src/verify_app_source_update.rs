//! What [`Seed::SourceUpdate`] sets up before a frame: Release notes installed from Kitling's
//! catalog, then an update from it resolved through the same storage path the app resolves
//! updates with, applied or held as the seed says (L5, What an update changed).

use desktop_features::verify::scenario::SourceUpdateSeed;
use domain::three_way::{FileAspect, FileChoice, FileDecision};
use domain::trust::{ApprovalKind, FileApproval};
use gpui_verify::app::HookError;
use std::path::Path;
use storage::authoring::AdoptedResourceFile;

/// Release notes' SKILL.md as the catalog first delivered it.
const FIRST: &str = "---\nname: release-notes\ndescription: Writes release notes from merged \
                     changes.\n---\n\n# Release notes\n\nList what was merged since the last \
                     release.\nName who merged it.\nLink each pull request.\n";

/// A PNG's signature and a byte that is no UTF-8: a file with no lines.
const IMAGE: &[u8] = &[0x89, b'P', b'N', b'G', 0x0d, 0x0a, 0x1a, 0x0a, 0xff, 0x01];

fn file(path: &str, content: &[u8], executable: bool, media_type: &str) -> AdoptedResourceFile {
    AdoptedResourceFile {
        relative_path: path.to_owned(),
        content: content.to_vec(),
        executable,
        media_type: media_type.to_owned(),
    }
}

fn markdown(path: &str, content: &str) -> AdoptedResourceFile {
    file(path, content.as_bytes(), false, "text/markdown")
}

/// Takes the update's side of `path`.
fn take(path: &str) -> FileDecision {
    FileDecision {
        relative_path: path.to_owned(),
        aspect: FileAspect::Content,
        choice: FileChoice::Observed,
    }
}

/// Sets up `seed` in the Library at `library`.
pub(super) fn seed(seed: SourceUpdateSeed, library: &Path) -> Result<(), HookError> {
    seed_with(seed, library, || Ok(()))
}

/// [`seed`], running `before_update` once Release notes is installed and before its update
/// resolves (a copy delivered and edited in between, say).
#[allow(clippy::too_many_lines)] // One seed per variant, read top to bottom.
pub(super) fn seed_with(
    seed: SourceUpdateSeed,
    library: &Path,
    before_update: impl FnOnce() -> Result<(), HookError>,
) -> Result<(), HookError> {
    let image = file("assets/example.png", IMAGE, false, "image/png");
    let installed = match seed {
        SourceUpdateSeed::Applied => vec![image],
        _ => Vec::new(),
    };
    super::install_release_notes_with(library, FIRST, installed)?;
    let store = storage::library_store::LibraryStore::open(library)?;
    let source = store
        .upstream_source("source-release-notes")?
        .ok_or("Release notes follows no source")?;
    let resource_id = source
        .members
        .first()
        .ok_or("Release notes' source has no member")?
        .resource_id
        .clone();
    let head = store
        .resource_head(&resource_id)?
        .ok_or("Release notes has no version")?
        .revision_id;
    let canonical_digest = store
        .resource(resource_id.as_str())?
        .ok_or("Release notes is not in the Library")?
        .bundle_digest
        .clone();
    drop(store);
    before_update()?;
    let (incoming, decisions, declined) = match seed {
        SourceUpdateSeed::Applied => {
            let skill = FIRST
                .replace(
                    "Name who merged it.\n",
                    "Name who merged it, and who reviewed it.\n",
                )
                .replace(
                    "Link each pull request.\n",
                    "Link each pull request.\nGroup the changes by area.\nPut breaking changes \
                     first.\n",
                );
            let mut changed = IMAGE.to_vec();
            changed.push(0x02);
            (
                vec![
                    markdown("SKILL.md", &skill),
                    file("assets/example.png", &changed, false, "image/png"),
                ],
                vec![take("SKILL.md"), take("assets/example.png")],
                Vec::new(),
            )
        }
        SourceUpdateSeed::Script => {
            let skill = FIRST.replace(
                "changes.\n---",
                "changes.\nallowed-tools: Bash(scripts/check.sh)\n---",
            ) + "Run scripts/check.sh before you publish.\n";
            let declined = FileApproval {
                path: "SKILL.md".to_owned(),
                digest: domain::digest::sha256_hex(skill.as_bytes()),
                kind: ApprovalKind::Permissions,
            };
            (
                vec![
                    markdown("SKILL.md", &skill),
                    file(
                        "scripts/check.sh",
                        b"#!/bin/sh\nset -e\nmake check\n",
                        true,
                        "text/x-shellscript",
                    ),
                ],
                vec![take("SKILL.md"), take("scripts/check.sh")],
                vec![declined],
            )
        }
        SourceUpdateSeed::Long => {
            let steps: String = (1..=260).fold(String::new(), |steps, step| {
                steps + &format!("{step}. Check release step {step} before you go on.\n")
            });
            (
                vec![markdown(
                    "SKILL.md",
                    &format!("{FIRST}\n## Steps\n\n{steps}"),
                )],
                vec![take("SKILL.md")],
                Vec::new(),
            )
        }
        SourceUpdateSeed::Waiting => {
            // A pause keeps the Library's copy; the update is held for Use update.
            storage::authoring::upstream::set_upstream_updates(
                library,
                &resource_id,
                engine::upstream::FollowUpdates::Paused,
            )?;
            let skill = FIRST.replace(
                "Link each pull request.\n",
                "Link each pull request.\nThank first-time contributors by name.\n",
            );
            (
                vec![markdown("SKILL.md", &skill)],
                vec![take("SKILL.md")],
                Vec::new(),
            )
        }
    };
    storage::authoring::ResourceAuthoring::default().resolve_upstream(
        library,
        storage::authoring::upstream::UpstreamResolveInput {
            source_id: source.id,
            base_pin: source.pin,
            pin: domain::upstream::UpstreamPin {
                commit: domain::upstream::CommitId::parse(&"2".repeat(40))?,
                upstream_digest: super::bundle_digest(&incoming),
            },
            members: vec![storage::authoring::upstream::UpstreamResolveMember {
                resource_id,
                precondition: domain::lineage::Precondition::HeadAndBundle {
                    head,
                    bundle_digest: canonical_digest,
                },
                decisions,
                incoming,
                allowed: Vec::new(),
                declined,
            }],
            approved_at_ms: 0,
            repoint: None,
        },
    )?;
    Ok(())
}
