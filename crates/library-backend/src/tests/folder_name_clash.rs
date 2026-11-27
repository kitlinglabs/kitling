//! A folder (or opened zip) whose skill's name the Library already has: the Install sheet asks
//! Keep both (a new Resource under the next free name) or Replace yours (a new version of the
//! Library's Resource, which Undo takes back), and the same files say so.

use super::upstream::{Fixture, fixture, own_skill_id, resource};
use super::*;
use engine::install_preview::{InstallPreview, InstallSource, ReviewedInstall};

/// "Own skill" with files other than the fixture's.
const THEIRS: &str = "---\nname: Own skill\ndescription: Theirs.\n---\n# Theirs\n";

/// A folder `name` in the fixture's home holding `skill` as its `SKILL.md`.
fn folder(fixture: &Fixture, name: &str, skill: &str) -> Result<String, Box<dyn Error>> {
    let folder = fixture.home.path().join("folders").join(name);
    fs::create_dir_all(&folder)?;
    fs::write(folder.join("SKILL.md"), skill)?;
    Ok(folder.display().to_string())
}

fn preview(fixture: &Fixture, path: &str) -> Result<InstallPreview, Box<dyn Error>> {
    let CommandResult::InstallPreview { preview } =
        fixture
            .coordinator
            .execute(LibraryCommand::PreviewInstall {
                generation: fixture.coordinator.current_generation()?,
                source: InstallSource::Folder {
                    path: path.to_owned(),
                },
                project_id: None,
            })?
    else {
        return Err("the folder was not previewed".into());
    };
    Ok(preview.map_err(|refusal| refusal.to_string())?)
}

fn mutate(fixture: &Fixture, mutation: LibraryMutation) -> Result<MutationOutcome, Box<dyn Error>> {
    let CommandResult::Mutation { outcome, .. } =
        fixture.coordinator.execute(LibraryCommand::Mutate {
            generation: fixture.coordinator.current_generation()?,
            mutation,
        })?
    else {
        return Err("the mutation answered another result".into());
    };
    Ok(outcome)
}

fn reviewed(preview: &InstallPreview) -> Box<ReviewedInstall> {
    Box::new(ReviewedInstall {
        bundle_digest: Some(preview.bundle_digest.clone()),
        ..ReviewedInstall::default()
    })
}

fn slugs(fixture: &Fixture) -> Result<Vec<String>, Box<dyn Error>> {
    let mut slugs = load_test_snapshot(fixture.library.path())?
        .resources
        .into_iter()
        .map(|resource| resource.slug.to_string())
        .collect::<Vec<_>>();
    slugs.sort();
    Ok(slugs)
}

/// The preview of a taken name with other files offers Replace on the Library's Resource.
#[test]
fn a_taken_name_with_other_files_can_be_replaced() -> Result<(), Box<dyn Error>> {
    let fixture = fixture()?;
    let own = own_skill_id(&fixture)?;
    let preview = preview(&fixture, &folder(&fixture, "theirs", THEIRS)?)?;
    assert!(preview.name_taken);
    assert!(!preview.same_files);
    assert_eq!(preview.replaceable_id(), Some(&own));
    Ok(())
}

/// Keep both installs a new Resource under the next free name; the Library's keeps its own.
#[test]
fn keep_both_installs_under_the_next_free_name() -> Result<(), Box<dyn Error>> {
    let fixture = fixture()?;
    let path = folder(&fixture, "theirs", THEIRS)?;
    let preview = preview(&fixture, &path)?;
    assert_eq!(preview.keep_both_slug.as_deref(), Some("own-skill-2"));
    let MutationOutcome::Resource { resource_id } = mutate(
        &fixture,
        LibraryMutation::ImportFolder {
            path,
            project_id: None,
            reviewed: reviewed(&preview),
        },
    )?
    else {
        return Err("Keep both did not add a Resource".into());
    };
    assert_eq!(slugs(&fixture)?, ["own-skill", "own-skill-2"]);
    assert_eq!(
        resource(&fixture, &resource_id)?.slug.as_str(),
        "own-skill-2"
    );
    Ok(())
}

/// Replace yours makes the folder the Library Resource's newest version: no new Resource, its
/// files are the folder's, and putting back the version before (Undo) restores its own.
#[test]
fn replace_yours_is_a_new_version_that_undo_takes_back() -> Result<(), Box<dyn Error>> {
    let fixture = fixture()?;
    let own = own_skill_id(&fixture)?;
    let before = resource(&fixture, &own)?.bundle_digest.clone();
    let path = folder(&fixture, "theirs", THEIRS)?;
    let preview = preview(&fixture, &path)?;
    let MutationOutcome::ResourceCommitted {
        resource_id,
        head_revision_id,
        previous_revision_id: Some(previous),
        bundle_digest,
        ..
    } = mutate(
        &fixture,
        LibraryMutation::ReplaceWithFolder {
            path,
            resource_id: own.clone(),
            reviewed: reviewed(&preview),
        },
    )?
    else {
        return Err("Replace yours did not commit a version with one before it".into());
    };
    assert_eq!(resource_id, own);
    assert_eq!(*bundle_digest, preview.bundle_digest);
    assert_eq!(slugs(&fixture)?, ["own-skill"]);
    mutate(
        &fixture,
        LibraryMutation::RestoreRevision {
            resource_id: own.clone(),
            revision_id: *previous,
            expected_head_revision_id: *head_revision_id,
        },
    )?;
    assert_eq!(resource(&fixture, &own)?.bundle_digest, before);
    Ok(())
}

/// Replace yours on a Resource the preview did not offer is refused as a changed source, and
/// nothing is written.
#[test]
fn replace_yours_of_another_resource_is_refused() -> Result<(), Box<dyn Error>> {
    let fixture = fixture()?;
    let path = folder(&fixture, "notes", super::upstream::NOTES)?;
    let preview = preview(&fixture, &path)?;
    let own = own_skill_id(&fixture)?;
    let before = resource(&fixture, &own)?.bundle_digest.clone();
    let result = fixture.coordinator.execute(LibraryCommand::Mutate {
        generation: fixture.coordinator.current_generation()?,
        mutation: LibraryMutation::ReplaceWithFolder {
            path,
            resource_id: own.clone(),
            reviewed: reviewed(&preview),
        },
    });
    assert!(
        matches!(&result, Err(error) if error.to_string().contains("Source changed")),
        "{result:?}"
    );
    assert_eq!(resource(&fixture, &own)?.bundle_digest, before);
    Ok(())
}

/// A folder holding exactly the files of the Library's Resource of its name reads as the same
/// files, so the sheet says the Library already has it.
#[test]
fn the_same_files_read_as_the_same_skill() -> Result<(), Box<dyn Error>> {
    let fixture = fixture()?;
    let path = folder(&fixture, "release-notes", super::upstream::NOTES)?;
    let first = preview(&fixture, &path)?;
    assert!(!first.name_taken);
    mutate(
        &fixture,
        LibraryMutation::ImportFolder {
            path: path.clone(),
            project_id: None,
            reviewed: reviewed(&first),
        },
    )?;
    let again = preview(&fixture, &path)?;
    assert!(again.name_taken);
    assert!(again.same_files);
    Ok(())
}
