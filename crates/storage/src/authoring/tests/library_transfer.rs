//! Export Library and Import Library through a package folder.

use super::super::bundle_transaction::{CRASH_AFTER, is_simulated_crash};
use super::super::upstream::load_upstream_baseline;
use super::upstream::{file, install_input};
use super::*;
use domain::revision::ResourceRevision;
use domain::upstream::ProposedSource;
use engine::marketplace_follow::MarketplaceFollowWrite;

type ResourceHistories = Vec<(String, Vec<ResourceRevision>)>;

fn history(root: &Path) -> Result<ResourceHistories, Box<dyn std::error::Error>> {
    let mut store = LibraryStore::open(root)?;
    let snapshot = store.authoritative_snapshot()?;
    let mut ids = snapshot
        .resources
        .iter()
        .map(|resource| resource.id.to_string())
        .collect::<Vec<_>>();
    ids.sort();
    ids.into_iter()
        .map(|id| {
            let revisions = store.resource_revisions(&id, 100)?;
            Ok((id, revisions))
        })
        .collect()
}

fn heads(root: &Path) -> Result<Vec<(ResourceId, RevisionId)>, Box<dyn std::error::Error>> {
    Ok(LibraryStore::open(root)?.resource_heads()?)
}

fn library_with_history_and_a_source(root: &Path) -> Result<(), Box<dyn std::error::Error>> {
    let service = author(&["own-skill", "tx-1", "tx-2"]);
    let created = service.create_resource(root, skill_input("Own Skill", "# First\n"))?;
    service.update_resource(
        root,
        UpdateResourceInput {
            invocation_policy: domain::resource::InvocationPolicy::default(),
            id: ResourceId::try_new(created.id.clone())?,
            name: "Own Skill".to_owned(),
            description: String::new(),
            content: "# Second\n".to_owned(),
            tags: Vec::new(),
        },
        &domain::lineage::Precondition::Head(head_revision_id(root, &created.id)?),
    )?;
    author(&["followed-skill", "tx-3"]).install_from_upstream(
        root,
        install_input(vec![
            file(
                "SKILL.md",
                "---\nname: release-notes\n---\n# Notes\n",
                false,
            ),
            file("scripts/run.sh", "#!/bin/sh\n", true),
        ])?,
    )?;
    Ok(())
}

#[test]
fn an_exported_library_imported_into_an_empty_one_keeps_resources_history_heads_and_sources()
-> Result<(), Box<dyn std::error::Error>> {
    let source = tempdir()?;
    library_with_history_and_a_source(source.path())?;
    let package_parent = tempdir()?;
    let package = package_parent.path().join("package");
    export_portable_package(source.path(), &package)?;

    let target = tempdir()?;
    let imported = import_portable_package(target.path(), &package)?;

    assert_eq!(
        imported,
        LibraryImport {
            resources: 2,
            sources: 1,
            marketplaces: 0,
        }
    );
    assert_eq!(
        load_authority_snapshot(target.path())?.resources,
        load_authority_snapshot(source.path())?.resources
    );
    let before = history(source.path())?;
    assert_eq!(
        before
            .iter()
            .map(|(_, revisions)| revisions.len())
            .sum::<usize>(),
        3
    );
    assert_eq!(history(target.path())?, before);
    assert_eq!(heads(target.path())?, heads(source.path())?);
    let sources_before = LibraryStore::open(source.path())?.upstream_sources(10, 0)?;
    let sources_after = LibraryStore::open(target.path())?.upstream_sources(10, 0)?;
    assert_eq!(sources_after, sources_before);
    let member = &sources_after[0].members[0];
    let baseline = load_upstream_baseline(
        target.path(),
        sources_after[0].id.as_str(),
        member.resource_id.as_str(),
        member.baseline_digest.as_str(),
    )?;
    assert_eq!(
        baseline.len(),
        2,
        "the baseline at the Pin came with the file"
    );
    Ok(())
}

#[test]
fn off_travels_with_the_library_and_makes_no_revision() -> Result<(), Box<dyn std::error::Error>> {
    let source = tempdir()?;
    library_with_history_and_a_source(source.path())?;
    let own = load_authority_snapshot(source.path())?
        .resources
        .into_iter()
        .find(|resource| resource.name == "Own Skill")
        .ok_or("the own skill")?;
    let own_id = ResourceId::try_new(own.id.clone())?;
    let history_before = history(source.path())?;
    let authority_before = load_authority_snapshot(source.path())?;
    for turned_off in LibraryStore::open(source.path())?.turn_off(std::slice::from_ref(&own_id))? {
        turned_off?;
    }
    assert_eq!(history(source.path())?, history_before, "no revision");
    assert_eq!(load_authority_snapshot(source.path())?, authority_before);

    let package_parent = tempdir()?;
    let package = package_parent.path().join("package");
    export_portable_package(source.path(), &package)?;
    let target = tempdir()?;
    import_portable_package(target.path(), &package)?;
    let store = LibraryStore::open(target.path())?;
    assert_eq!(store.off_resources()?, vec![own_id]);

    let instruction = author(&["instruction", "tx-9"]).create_resource(source.path(), {
        let mut input = skill_input("House Rules", "# Rules\n");
        input.kind = domain::resource::ResourceKind::Instruction;
        input
    })?;
    let refused = LibraryStore::open(source.path())?
        .turn_off(&[ResourceId::try_new(instruction.id.clone())?])?
        .remove(0);
    assert!(
        matches!(&refused, Err(crate::LibraryError::Validation(error))
            if error.downcast_ref::<engine::mutations::InstructionStaysOn>().is_some()),
        "{refused:?}"
    );
    Ok(())
}

#[test]
fn an_import_interrupted_after_its_commit_keeps_what_was_off_and_followed()
-> Result<(), Box<dyn std::error::Error>> {
    let source = tempdir()?;
    library_with_history_and_a_source(source.path())?;
    let own_id = load_authority_snapshot(source.path())?
        .resources
        .into_iter()
        .find(|resource| resource.name == "Own Skill")
        .ok_or("the own skill")?
        .id
        .clone();
    let mut store = LibraryStore::open(source.path())?;
    for turned_off in store.turn_off(std::slice::from_ref(&own_id))? {
        turned_off?;
    }
    store.record_marketplace_follow(&MarketplaceFollowWrite::Follow {
        catalog: ProposedSource::parse("https://github.com/acme/skills", None, None)?,
        at_ms: 7,
        read: None,
    })?;
    let followed = store.followed_marketplaces()?;
    let package_parent = tempdir()?;
    let package = package_parent.path().join("package");
    export_portable_package(source.path(), &package)?;
    let target = tempdir()?;

    CRASH_AFTER.with(|crash| crash.set(Some(Checkpoint::AuthorityCommitted)));
    let interrupted = import_portable_package(target.path(), &package);
    CRASH_AFTER.with(|crash| crash.set(None));

    assert!(
        matches!(&interrupted, Err(error) if is_simulated_crash(error)),
        "{interrupted:?}"
    );
    recover_authoring(target.path())?;
    let store = LibraryStore::open(target.path())?;
    assert_eq!(heads(target.path())?.len(), 2);
    assert_eq!(store.off_resources()?, [own_id]);
    assert_eq!(store.followed_marketplaces()?, followed);
    Ok(())
}

#[test]
fn a_version_5_package_imports_with_a_new_history_and_no_sources()
-> Result<(), Box<dyn std::error::Error>> {
    let source = tempdir()?;
    library_with_history_and_a_source(source.path())?;
    let package_parent = tempdir()?;
    let package = package_parent.path().join("package");
    export_portable_package(source.path(), &package)?;
    let state_path = package.join(crate::STATE_FILE);
    let mut state: Value = serde_json::from_slice(&fs::read(&state_path)?)?;
    let object = state.as_object_mut().ok_or("state is an object")?;
    for key in ["revisions", "heads", "sources", "followedMarketplaces"] {
        object.remove(key);
    }
    object.insert("schemaVersion".into(), 5.into());
    fs::write(&state_path, serde_json::to_vec(&state)?)?;
    fs::remove_dir_all(package.join("revisions"))?;
    fs::remove_dir_all(package.join("baselines"))?;

    let target = tempdir()?;
    let imported = import_portable_package(target.path(), &package)?;

    assert_eq!(imported.resources, 2);
    assert_eq!(imported.sources, 0);
    assert_eq!(
        load_authority_snapshot(target.path())?.resources,
        load_authority_snapshot(source.path())?.resources
    );
    for (resource, revisions) in history(target.path())? {
        assert_eq!(revisions.len(), 1, "{resource} starts its history");
    }
    assert!(
        LibraryStore::open(target.path())?
            .upstream_sources(10, 0)?
            .is_empty()
    );
    Ok(())
}

#[test]
fn a_package_from_a_newer_kitling_is_refused_with_nothing_written()
-> Result<(), Box<dyn std::error::Error>> {
    let source = tempdir()?;
    library_with_history_and_a_source(source.path())?;
    let package_parent = tempdir()?;
    let package = package_parent.path().join("package");
    export_portable_package(source.path(), &package)?;
    let state_path = package.join(crate::STATE_FILE);
    let mut state: Value = serde_json::from_slice(&fs::read(&state_path)?)?;
    state["schemaVersion"] = (domain::library::CURRENT_PORTABLE_PACKAGE_VERSION + 1).into();
    fs::write(&state_path, serde_json::to_vec(&state)?)?;

    let target = tempdir()?;
    let refused = import_portable_package(target.path(), &package);

    assert!(
        matches!(refused, Err(AuthoringError::PackageTooNew { version }) if version == 7),
        "{refused:?}"
    );
    assert_eq!(
        refused.map_err(|error| error.to_string()).err().as_deref(),
        Some(
            "This Library file was made by a newer version of Kitling. Update Kitling, then \
             import it again."
        )
    );
    assert_eq!(
        fs::read_dir(target.path())?.count(),
        0,
        "nothing was written"
    );
    Ok(())
}

#[test]
fn importing_into_a_library_that_has_resources_is_refused() -> Result<(), Box<dyn std::error::Error>>
{
    let source = tempdir()?;
    library_with_history_and_a_source(source.path())?;
    let package_parent = tempdir()?;
    let package = package_parent.path().join("package");
    export_portable_package(source.path(), &package)?;
    let target = tempdir()?;
    author(&["existing", "tx-9"])
        .create_resource(target.path(), skill_input("Mine", "# Mine\n"))?;
    let before = load_authority_snapshot(target.path())?;

    let refused = import_portable_package(target.path(), &package);

    assert!(
        matches!(refused, Err(AuthoringError::LibraryNotEmpty)),
        "{refused:?}"
    );
    assert_eq!(load_authority_snapshot(target.path())?, before);
    assert!(
        LibraryStore::open(target.path())?
            .upstream_sources(10, 0)?
            .is_empty()
    );
    Ok(())
}

#[test]
fn a_package_whose_revision_bytes_were_changed_is_refused_with_nothing_written()
-> Result<(), Box<dyn std::error::Error>> {
    let source = tempdir()?;
    library_with_history_and_a_source(source.path())?;
    let package_parent = tempdir()?;
    let package = package_parent.path().join("package");
    export_portable_package(source.path(), &package)?;
    let own = package.join("revisions").join("own-skill");
    let first = fs::read_dir(&own)?
        .next()
        .ok_or("a revision folder")??
        .path();
    fs::write(first.join("SKILL.md"), "# Forged\n")?;

    let target = tempdir()?;
    let refused = import_portable_package(target.path(), &package);

    assert!(
        matches!(
            refused,
            Err(AuthoringError::Library(LibraryError::DigestMismatch { .. }))
        ),
        "{refused:?}"
    );
    assert_eq!(
        fs::read_dir(target.path())?.count(),
        0,
        "nothing was written"
    );
    Ok(())
}
