//! Upstream installs and resolves through the authoring journal.

use super::super::bundle_transaction::{CRASH_AFTER, is_simulated_crash};
use super::super::folder_import::ImportedFolder;
use super::super::upstream::{
    MemberResource, UpstreamInstallInput, UpstreamInstallMember, UpstreamResolveInput,
    UpstreamResolveMember, load_upstream_baseline, upstream_baseline_capsule_id,
};
use super::*;
use crate::library_store::upstream_sources::{
    UpstreamMemberRow, UpstreamPinChange, UpstreamRowsChange,
};
use domain::identifiers::UpstreamSourceId;
use domain::lineage::Precondition;
use domain::three_way::{FileAspect, FileDecision};
use domain::upstream::{CommitId, SourceUrl, UpstreamPin, UpstreamSourceKind};

const SOURCE: &str = "source-1";
pub(super) fn file(path: &str, content: &str, executable: bool) -> AdoptedResourceFile {
    AdoptedResourceFile {
        relative_path: path.into(),
        content: content.as_bytes().to_vec(),
        executable,
        media_type: "text/markdown".into(),
    }
}

fn manifest(files: &[AdoptedResourceFile]) -> Result<Vec<ResourceFile>, AuthoringError> {
    manifest_for(
        &files
            .iter()
            .map(|file| BundleContent {
                relative_path: file.relative_path.clone(),
                content: file.content.clone(),
                executable: file.executable,
                media_type: file.media_type.clone(),
            })
            .collect::<Vec<_>>(),
    )
}

fn pin(commit: char, digest: &BundleDigest) -> Result<UpstreamPin, Box<dyn std::error::Error>> {
    Ok(UpstreamPin {
        commit: CommitId::parse(&commit.to_string().repeat(40))?,
        upstream_digest: digest.clone(),
    })
}

pub(super) fn install_input(
    files: Vec<AdoptedResourceFile>,
) -> Result<UpstreamInstallInput, Box<dyn std::error::Error>> {
    let digest = BundleDigest::of_manifest(&manifest(&files)?);
    Ok(UpstreamInstallInput {
        source_id: UpstreamSourceId::try_new(SOURCE)?,
        kind: UpstreamSourceKind::Git {
            url: SourceUrl::parse("https://github.com/acme/skills")?,
            path: None,
            reference: None,
        },
        pin: pin('a', &digest)?,
        members: vec![UpstreamInstallMember {
            upstream_path: None,
            folder: ImportedFolder {
                name: "release-notes".into(),
                description: "Writes notes".into(),
                kind: ResourceKind::Skill,
                invocation_policy: domain::resource::InvocationPolicy::default(),
                format: RepresentationFormat::AgentSkill,
                entrypoint_path: "SKILL.md".into(),
                files,
                folder_name: "release-notes".into(),
            },
            expected_digest: digest,
            allowed: Vec::new(),
            declined: Vec::new(),
            excluded_targets: Vec::new(),
            becomes: MemberResource::New,
        }],
        request_id: None,
        approved_at_ms: 0,
        project_id: None,
    })
}

fn source_count(root: &Path) -> Result<i64, Box<dyn std::error::Error>> {
    let store = LibraryStore::open(root)?;
    Ok(store.upstream_sources(10, 0)?.len().try_into()?)
}

fn capsule_dirs(root: &Path) -> Result<Vec<String>, Box<dyn std::error::Error>> {
    let capsules = root.join(NATIVE_CAPSULES_DIR);
    if !capsules.exists() {
        return Ok(Vec::new());
    }
    let mut names = fs::read_dir(capsules)?
        .map(|entry| Ok(entry?.file_name().to_string_lossy().into_owned()))
        .collect::<Result<Vec<_>, std::io::Error>>()?;
    names.sort();
    Ok(names)
}

/// Pruning follows a commit, so a leftover it can't remove waits for the next prune: the change
/// itself is never reported as failed.
#[test]
fn a_capsule_that_cannot_be_removed_never_fails_the_committed_change()
-> Result<(), Box<dyn std::error::Error>> {
    use std::os::unix::fs::PermissionsExt as _;
    let root = tempdir()?;
    let created = author(&["resource-1", "tx-1"])
        .create_resource(root.path(), skill_input("Deleted", "# Deleted\n"))?;
    let capsules = root.path().join(NATIVE_CAPSULES_DIR);
    let (stuck, leftover) = (capsules.join("a-stuck"), capsules.join("b-leftover"));
    for capsule in [&stuck, &leftover] {
        fs::create_dir_all(capsule)?;
        fs::write(capsule.join("SKILL.md"), "# Old\n")?;
    }
    fs::set_permissions(&stuck, fs::Permissions::from_mode(0o555))?;

    let removed = LibraryWriteSession::acquire(root.path())?
        .remove_canonical_resources(&[(created.id.as_str(), created.bundle_digest.as_str())]);

    fs::set_permissions(&stuck, fs::Permissions::from_mode(0o755))?;
    assert_eq!(removed?.resources.len(), 0);
    assert_eq!(load_authority_snapshot(root.path())?.resources.len(), 0);
    assert_eq!(capsule_dirs(root.path())?, ["a-stuck"], "the others go");
    Ok(())
}

fn check_an_install_interrupted_after(phase: Checkpoint) -> Result<(), Box<dyn std::error::Error>> {
    let root = tempdir()?;
    author(&["resource-0", "tx-0"]).create_resource(root.path(), skill_input("Own", "# Own\n"))?;
    let input = install_input(vec![
        file(
            "SKILL.md",
            "---\nname: release-notes\n---\n# Notes\n",
            false,
        ),
        file("scripts/run.sh", "#!/bin/sh\n", true),
    ])?;
    CRASH_AFTER.with(|crash| crash.set(Some(phase)));
    let crashed = author(&["resource-1", "tx-1"]).install_from_upstream(root.path(), input);
    CRASH_AFTER.with(|crash| crash.set(None));
    assert!(
        matches!(&crashed, Err(error) if is_simulated_crash(error)),
        "{phase:?}: {crashed:?}"
    );
    assert!(root.path().join(JOURNAL_FILE).exists(), "{phase:?}");

    recover_authoring(root.path())?;
    assert!(!root.path().join(JOURNAL_FILE).exists(), "{phase:?}");
    let snapshot = load_authority_snapshot(root.path())?;
    let committed = phase == Checkpoint::AuthorityCommitted;
    assert_eq!(
        snapshot
            .resources
            .iter()
            .any(|resource| resource.id == "resource-1"),
        committed,
        "{phase:?}"
    );
    assert_eq!(
        source_count(root.path())?,
        i64::from(committed),
        "{phase:?}"
    );
    assert_eq!(
        root.path()
            .join(RESOURCES_DIR)
            .join("resource-1")
            .join(CANONICAL_DIR)
            .exists(),
        committed,
        "{phase:?}"
    );
    if committed {
        let baseline = load_upstream_baseline(
            root.path(),
            SOURCE,
            "resource-1",
            snapshot
                .resources
                .iter()
                .find(|resource| resource.id == "resource-1")
                .map(|resource| resource.bundle_digest.as_str())
                .ok_or("installed")?,
        )?;
        assert!(
            baseline.iter().any(|file| file.executable),
            "modes are kept"
        );
    } else {
        assert!(capsule_dirs(root.path())?.is_empty(), "{phase:?}");
    }
    Ok(())
}

fn check_a_resolve_interrupted_after(phase: Checkpoint) -> Result<(), Box<dyn std::error::Error>> {
    let root = tempdir()?;
    let old = vec![file("SKILL.md", "---\nname: notes\n---\n# Old\n", false)];
    let input = install_input(old)?;
    let old_pin = input.pin.clone();
    author(&["resource-1", "tx-1"]).install_from_upstream(root.path(), input)?;
    let installed = load_authority_snapshot(root.path())?.resources[0].clone();
    let head = LibraryStore::open(root.path())?
        .resource_head(&ResourceId::try_new("resource-1")?)?
        .ok_or("head")?;
    let new = vec![file("SKILL.md", "---\nname: notes\n---\n# New\n", false)];
    let new_digest = BundleDigest::of_manifest(&manifest(&new)?);
    let resolve = UpstreamResolveInput {
        source_id: UpstreamSourceId::try_new(SOURCE)?,
        base_pin: old_pin.clone(),
        deleted: Vec::new(),
        pin: pin('b', &new_digest)?,
        members: vec![UpstreamResolveMember {
            resource_id: ResourceId::try_new("resource-1")?,
            precondition: Precondition::HeadAndBundle {
                head: head.revision_id,
                bundle_digest: BundleDigest::try_new(installed.bundle_digest.clone())?,
            },
            decisions: vec![FileDecision {
                relative_path: "SKILL.md".into(),
                aspect: FileAspect::Content,
                choice: FileChoice::Observed,
            }],
            incoming: new,
            allowed: Vec::new(),
            declined: Vec::new(),
        }],
        approved_at_ms: 0,
        repoint: None,
    };
    CRASH_AFTER.with(|crash| crash.set(Some(phase)));
    let crashed = author(&["tx-2"]).resolve_upstream(root.path(), resolve);
    CRASH_AFTER.with(|crash| crash.set(None));
    assert!(
        matches!(&crashed, Err(error) if is_simulated_crash(error)),
        "{phase:?}: {crashed:?}"
    );
    recover_authoring(root.path())?;

    let committed = phase == Checkpoint::AuthorityCommitted;
    let resource = load_authority_snapshot(root.path())?.resources[0].clone();
    let stored = LibraryStore::open(root.path())?
        .upstream_source(SOURCE)?
        .ok_or("source")?;
    let (content, pin, baseline) = if committed {
        (
            "---\nname: notes\n---\n# New\n",
            pin('b', &new_digest)?,
            new_digest.clone(),
        )
    } else {
        (
            "---\nname: notes\n---\n# Old\n",
            old_pin,
            BundleDigest::try_new(installed.bundle_digest.clone())?,
        )
    };
    assert_eq!(resource.entrypoint_content, content, "{phase:?}");
    assert_eq!(stored.pin, pin, "{phase:?}");
    assert_eq!(stored.members[0].baseline_digest, baseline, "{phase:?}");
    load_upstream_baseline(root.path(), SOURCE, "resource-1", baseline.as_str())?;
    let expected_capsules = if committed {
        // The resolve adds the new baseline; pruning the old one runs after the commit, which
        // the crash cut off, so the next write prunes it.
        vec![
            upstream_baseline_capsule_id(SOURCE, "resource-1", baseline.as_str()),
            upstream_baseline_capsule_id(SOURCE, "resource-1", &installed.bundle_digest),
        ]
    } else {
        vec![upstream_baseline_capsule_id(
            SOURCE,
            "resource-1",
            &installed.bundle_digest,
        )]
    };
    let mut expected_capsules = expected_capsules;
    expected_capsules.sort();
    assert_eq!(capsule_dirs(root.path())?, expected_capsules, "{phase:?}");
    Ok(())
}

/// Interrupts an install and a resolve after each checkpoint their transaction passes before its
/// files are finalized, one test each.
macro_rules! interrupted_after {
    ($($name:ident: $phase:ident,)+; not interrupted: $($rest:ident)|+) => {
        mod an_interrupted_install_recovers_to_all_or_nothing_after {
            use super::Checkpoint;
            $(
                #[test]
                fn $name() -> Result<(), Box<dyn std::error::Error>> {
                    super::check_an_install_interrupted_after(Checkpoint::$phase)
                }
            )+
        }

        mod an_interrupted_resolve_recovers_to_all_or_nothing_after {
            use super::Checkpoint;
            $(
                #[test]
                fn $name() -> Result<(), Box<dyn std::error::Error>> {
                    super::check_a_resolve_interrupted_after(Checkpoint::$phase)
                }
            )+
        }

        /// A new checkpoint does not compile until it is listed.
        const _: fn(Checkpoint) = |phase| match phase {
            $(Checkpoint::$phase)|+ | $(Checkpoint::$rest)|+ => {}
        };
    };
}

interrupted_after! {
    preparing: Preparing,
    staged: Staged,
    capsules_swapped: CapsulesSwapped,
    backed_up: BackedUp,
    bundle_swapped: BundleSwapped,
    revisions_pinned: RevisionsPinned,
    authority_committed: AuthorityCommitted,
    ; not interrupted: FinalizingCommitted
}

#[test]
fn a_native_resource_cannot_join_a_source_and_a_member_keeps_its_upstream_files()
-> Result<(), Box<dyn std::error::Error>> {
    let root = tempdir()?;
    let adopted = author(&["resource-native", "tx-1"]).adopt_native_resource(
        root.path(),
        adopted_input("Native", "# Native\n", "cursor-native"),
    )?;
    let digest = BundleDigest::try_new(adopted.bundle_digest.clone())?;
    let joined = LibraryStore::open(root.path())?.apply_upstream_rows(&UpstreamRowsChange {
        source_id: UpstreamSourceId::try_new(SOURCE)?,
        pin: pin('a', &digest)?,
        change: UpstreamPinChange::Insert {
            replaces: Vec::new(),
            kind: UpstreamSourceKind::KitlingCatalog {
                entry: domain::upstream::UpstreamName::parse("acme/native")?,
            },
            added_at: "2026-10-10T00:00:00Z".into(),
            request_id: None,
            switches: Vec::new(),
        },
        members: vec![UpstreamMemberRow {
            resource_id: ResourceId::try_new(adopted.id.to_string())?,
            upstream_path: None,
            baseline_digest: digest,
            follow: crate::library_store::upstream_sources::MemberFollow::default(),
        }],
        approvals: Vec::new(),
        declines: Vec::new(),
        excluded_targets: Vec::new(),
        approved_at_ms: 0,
    });
    assert!(
        matches!(&joined, Err(LibraryError::Conflict(message)) if message.contains("detach")),
        "{joined:?}"
    );
    assert_eq!(source_count(root.path())?, 0, "nothing was recorded");

    // The reverse: a native skill named like an upstream member joins it as the person's own
    // copy, never renamed, and the member's files stay the upstream ones.
    author(&["resource-up", "tx-2"]).install_from_upstream(
        root.path(),
        install_input(vec![file("SKILL.md", "# Notes\n", false)])?,
    )?;
    let copy = author(&["resource-copy", "tx-3"]).adopt_native_resource(
        root.path(),
        adopted_input("release-notes", "# Their notes\n", "cursor-copy"),
    )?;
    assert_eq!(copy.id, "resource-up");
    assert_eq!(copy.slug, "release-notes");
    let member = load_authority_snapshot(root.path())?
        .resources
        .into_iter()
        .find(|resource| resource.id == "resource-up")
        .ok_or("member")?;
    let [source] = member.sources.as_slice() else {
        return Err("the member took the copy as its own copy".into());
    };
    assert!(domain::bundle_digest::bundle_digest_matches(
        &source.adopted_digest,
        &member.files
    ));
    assert_eq!(member.entrypoint_content, "# Notes\n");
    Ok(())
}

#[test]
fn a_source_change_enforces_the_member_rules() -> Result<(), Box<dyn std::error::Error>> {
    type Built<T> = Result<T, Box<dyn std::error::Error>>;
    let root = tempdir()?;
    author(&["resource-0", "tx-0"]).create_resource(root.path(), skill_input("Own", "# Own\n"))?;
    let digest = BundleDigest::try_new(format!("sha256:{}", "c".repeat(64)))?;
    let member = |index: usize, path: &str| -> Built<UpstreamMemberRow> {
        Ok(UpstreamMemberRow {
            resource_id: ResourceId::try_new(format!("member-{index}"))?,
            upstream_path: Some(domain::upstream::UpstreamPath::parse(path)?),
            baseline_digest: digest.clone(),
            follow: crate::library_store::upstream_sources::MemberFollow::default(),
        })
    };
    let change = |members: Vec<UpstreamMemberRow>| -> Built<UpstreamRowsChange> {
        Ok(UpstreamRowsChange {
            source_id: UpstreamSourceId::try_new(SOURCE)?,
            pin: pin('a', &digest)?,
            change: UpstreamPinChange::Insert {
                replaces: Vec::new(),
                kind: UpstreamSourceKind::KitlingCatalog {
                    entry: domain::upstream::UpstreamName::parse("acme/skills")?,
                },
                added_at: "2026-10-10T00:00:00Z".into(),
                request_id: None,
                switches: Vec::new(),
            },
            members,
            approvals: Vec::new(),
            declines: Vec::new(),
            excluded_targets: Vec::new(),
            approved_at_ms: 0,
        })
    };
    let too_many = (0..=domain::upstream::MAX_UPSTREAM_MEMBERS)
        .map(|index| member(index, &format!("skill-{index}")))
        .collect::<Result<Vec<_>, _>>()?;
    for members in [
        Vec::new(),
        too_many,
        vec![member(0, "a")?, member(1, "a/b")?],
    ] {
        let refused = LibraryStore::open(root.path())?.apply_upstream_rows(&change(members)?);
        assert!(
            matches!(refused, Err(LibraryError::Validation(_))),
            "{refused:?}"
        );
    }
    assert_eq!(source_count(root.path())?, 0);
    Ok(())
}

fn second_source(linked: &str) -> Result<UpstreamInstallInput, Box<dyn std::error::Error>> {
    let mut input = install_input(vec![file("SKILL.md", "# Other notes\n", false)])?;
    input.source_id = UpstreamSourceId::try_new("source-2")?;
    input.kind = UpstreamSourceKind::Git {
        url: SourceUrl::parse("https://github.com/other/skills")?,
        path: None,
        reference: None,
    };
    input.members[0].becomes = MemberResource::Link(ResourceId::try_new(linked)?);
    Ok(input)
}

#[test]
fn an_install_linking_a_followed_resource_is_refused_under_the_lock()
-> Result<(), Box<dyn std::error::Error>> {
    let root = tempdir()?;
    author(&["resource-1", "tx-1"]).install_from_upstream(
        root.path(),
        install_input(vec![file("SKILL.md", "# Notes\n", false)])?,
    )?;
    let refused = author(&["resource-2", "tx-2"])
        .install_from_upstream(root.path(), second_source("resource-1")?);
    assert!(
        matches!(&refused, Err(AuthoringError::Conflict(_))),
        "{refused:?}"
    );
    assert_eq!(source_count(root.path())?, 1, "nothing was installed");
    Ok(())
}

fn resolve_to(
    root: &Path,
    base_pin: UpstreamPin,
    commit: char,
    incoming: Vec<AdoptedResourceFile>,
) -> Result<UpstreamResolveInput, Box<dyn std::error::Error>> {
    let bundle_digest = load_authority_snapshot(root)?.resources[0]
        .bundle_digest
        .clone();
    let head = LibraryStore::open(root)?
        .resource_head(&ResourceId::try_new("resource-1")?)?
        .ok_or("head")?;
    let digest = BundleDigest::of_manifest(&manifest(&incoming)?);
    Ok(UpstreamResolveInput {
        source_id: UpstreamSourceId::try_new(SOURCE)?,
        base_pin,
        deleted: Vec::new(),
        pin: pin(commit, &digest)?,
        members: vec![UpstreamResolveMember {
            resource_id: ResourceId::try_new("resource-1")?,
            precondition: Precondition::HeadAndBundle {
                head: head.revision_id,
                bundle_digest: BundleDigest::try_new(bundle_digest)?,
            },
            decisions: vec![FileDecision {
                relative_path: "SKILL.md".into(),
                aspect: FileAspect::Content,
                choice: FileChoice::Observed,
            }],
            incoming,
            allowed: Vec::new(),
            declined: Vec::new(),
        }],
        approved_at_ms: 0,
        repoint: None,
    })
}

#[test]
fn a_revert_reuses_a_matching_orphaned_baseline_and_refuses_a_changed_one()
-> Result<(), Box<dyn std::error::Error>> {
    for tampered in [false, true] {
        let root = tempdir()?;
        let old = vec![file("SKILL.md", "---\nname: notes\n---\n# Old\n", false)];
        let input = install_input(old.clone())?;
        let old_pin = input.pin.clone();
        author(&["resource-1", "tx-1"]).install_from_upstream(root.path(), input)?;
        let old_digest = BundleDigest::of_manifest(&manifest(&old)?);
        let new = vec![file("SKILL.md", "---\nname: notes\n---\n# New\n", false)];
        let to_new = resolve_to(root.path(), old_pin, 'b', new)?;
        let new_pin = to_new.pin.clone();
        CRASH_AFTER.with(|crash| crash.set(Some(Checkpoint::AuthorityCommitted)));
        let crashed = author(&["tx-2"]).resolve_upstream(root.path(), to_new);
        CRASH_AFTER.with(|crash| crash.set(None));
        assert!(
            matches!(&crashed, Err(error) if is_simulated_crash(error)),
            "{crashed:?}"
        );
        recover_authoring(root.path())?;
        let orphan = root
            .path()
            .join(NATIVE_CAPSULES_DIR)
            .join(upstream_baseline_capsule_id(
                SOURCE,
                "resource-1",
                old_digest.as_str(),
            ));
        assert!(orphan.exists(), "the crash left A's baseline");
        if tampered {
            let file = orphan.join(NATIVE_CAPSULE_FILES_DIR).join("SKILL.md");
            let mut permissions = fs::metadata(&file)?.permissions();
            #[allow(clippy::permissions_set_readonly_false)]
            permissions.set_readonly(false);
            fs::set_permissions(&file, permissions)?;
            fs::write(&file, "---\nname: notes\n---\n# Tampered\n")?;
        }

        let back = resolve_to(root.path(), new_pin, 'c', old)?;
        let reverted = author(&["tx-3"]).resolve_upstream(root.path(), back);
        if tampered {
            let refused = format!(
                "unexpected baseline capsule transaction destination at {}",
                orphan.display()
            );
            assert!(
                matches!(&reverted, Err(AuthoringError::RecoveryRequired(message)) if *message == refused),
                "a differing capsule is refused: {reverted:?}"
            );
            assert!(orphan.exists(), "a differing capsule is left untouched");
            continue;
        }
        reverted?;
        let stored = LibraryStore::open(root.path())?
            .upstream_source(SOURCE)?
            .ok_or("source")?;
        assert_eq!(stored.members[0].baseline_digest, old_digest);
        load_upstream_baseline(root.path(), SOURCE, "resource-1", old_digest.as_str())?;
        assert!(!root.path().join(JOURNAL_FILE).exists());
    }
    Ok(())
}
