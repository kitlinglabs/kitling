//! A Library file's history names no machine: revisions written before provenance was portable
//! are sealed again with their paths in portable form, and their descendants and heads follow.

use super::*;
use crate::library_store::portable_history::{ExportedRevision, without_machine_paths};
use domain::identifiers::RevisionId;
use domain::lineage::RevisionSource;
use domain::revision::{ResourceRevision, RevisionOrigin};

const HOME: &str = "/Users/someone";

#[test]
fn an_absolute_provenance_path_is_made_portable_and_its_descendants_and_head_follow()
-> Result<(), Box<dyn std::error::Error>> {
    let root = tempdir()?;
    create_test_resource(root.path(), skill_input("Moved", "# Moved\n"))?;
    let (mut stored, _) = LibraryStore::open(root.path())?.exported_history(&[])?;
    let base = stored.pop().ok_or("one revision")?;
    let resource_id = ResourceId::try_new(base.revision.resource_id.as_str().to_owned())?;

    // An adopted revision from before portable provenance, and an edit on top of it.
    let mut adopted = base.revision.content().clone();
    adopted.provenance.sources = vec![RevisionSource {
        source_id: "source-1".into(),
        harness: HarnessId::ClaudeCode,
        scope: Scope::User,
        project_id: None,
        logical_path: format!("{HOME}/.claude/skills/moved"),
        format: RepresentationFormat::AgentSkill,
        adopted_digest: adopted.bundle_digest.to_string(),
    }];
    let adopted =
        ResourceRevision::seal(adopted)?.with_origin(Some(RevisionOrigin::AdoptedFromSource {
            path: format!("{HOME}/.claude/skills/moved/SKILL.md"),
        }));
    let mut edited = base.revision.content().clone();
    edited.parents = RevisionParents::ordinary(adopted.revision_id().clone());
    let edited = ResourceRevision::seal(edited)?.with_origin(Some(RevisionOrigin::Restored {
        from_revision_id: adopted.revision_id().clone(),
    }));
    let history = vec![
        ExportedRevision {
            revision: adopted.clone(),
            files: base.files.clone(),
        },
        ExportedRevision {
            revision: edited.clone(),
            files: base.files,
        },
    ];
    let heads = vec![(resource_id.clone(), edited.revision_id().clone())];

    let (portable, heads) =
        without_machine_paths(history, heads, &PortablePaths::new(Some(HOME.into()), &[]))?;

    let [first, second] = portable.as_slice() else {
        return Err("two revisions".into());
    };
    assert_eq!(
        first.revision.provenance.sources[0].logical_path,
        "~/.claude/skills/moved"
    );
    assert_eq!(
        first.revision.origin(),
        Some(&RevisionOrigin::AdoptedFromSource {
            path: "~/.claude/skills/moved/SKILL.md".into()
        })
    );
    assert_ne!(first.revision.revision_id(), adopted.revision_id());
    let first_id: &RevisionId = first.revision.revision_id();
    assert_eq!(
        second.revision.parents.as_slice(),
        std::slice::from_ref(first_id)
    );
    assert_ne!(second.revision.revision_id(), edited.revision_id());
    assert_eq!(
        second.revision.origin(),
        Some(&RevisionOrigin::Restored {
            from_revision_id: first_id.clone()
        })
    );
    assert_eq!(
        heads,
        [(resource_id, second.revision.revision_id().clone())]
    );
    for exported in &portable {
        let wire = serde_json::to_string(&exported.revision)?;
        assert!(!wire.contains(HOME), "{wire}");
        // Each identity is the one its content seals to, so an import verifies it.
        ResourceRevision::verify(
            exported.revision.revision_id().clone(),
            exported.revision.content().clone(),
        )?;
    }
    Ok(())
}
