//! Run settings an earlier Kitling misread from a Skill's files.

use super::*;
use domain::resource::{InvocationPolicy, Resource};

const DENIED: &str = "---\nname: deploy\ndescription: Deploy the app\n\
                      disable-model-invocation: true # deploys to prod\n---\n\n# Deploy\n";

/// A Library that took `deploy` in while Kitling still read its policy as "allowed".
fn misread_library(
    home: &Path,
    library: &Path,
) -> Result<(LibraryCoordinator<SqliteLibraryBackend>, Resource), Box<dyn Error>> {
    write_skill(&home.join(".claude/skills"), "deploy", DENIED)?;
    let environment = installed_home_environment(home);
    let mut candidates = discover_native_resources(&environment, &[])?.candidates;
    for candidate in &mut candidates {
        candidate.invocation_policy.allow_model_invocation = true;
    }
    let coordinator = test_coordinator(SqliteLibraryBackend::new(library, environment));
    coordinator.mutate(LibraryMutation::AdoptNativeResources {
        candidates: candidates.into_boxed_slice(),
    })?;
    let adopted = load_test_snapshot(library)?.resources[0].clone();
    assert!(adopted.invocation_policy.allow_model_invocation);
    Ok((coordinator, adopted))
}

fn save_policy(
    coordinator: &LibraryCoordinator<SqliteLibraryBackend>,
    library: &Path,
    allow_model_invocation: bool,
) -> Result<(), Box<dyn Error>> {
    let current = load_test_snapshot(library)?.resources[0].clone();
    coordinator.mutate(LibraryMutation::UpdateResource {
        input: UpdateResourceInput {
            invocation_policy: InvocationPolicy {
                allow_model_invocation,
                ..current.invocation_policy
            },
            ..UpdateResourceInput::of(&current, current.entrypoint_content.clone())
        },
        precondition: current_precondition(coordinator, &current.id)?,
    })?;
    Ok(())
}

#[test]
fn a_policy_misread_from_a_skills_files_is_read_again_once() -> Result<(), Box<dyn Error>> {
    let (home, library) = (tempdir()?, tempdir()?);
    let (coordinator, adopted) = misread_library(home.path(), library.path())?;

    coordinator.observe_sources()?;

    let corrected = load_test_snapshot(library.path())?.resources[0].clone();
    assert!(!corrected.invocation_policy.allow_model_invocation);
    assert_eq!(corrected.bundle_digest, adopted.bundle_digest);

    save_policy(&coordinator, library.path(), true)?;
    coordinator.observe_sources()?;
    let chosen = load_test_snapshot(library.path())?.resources[0].clone();
    assert!(chosen.invocation_policy.allow_model_invocation);
    Ok(())
}

#[test]
fn a_policy_chosen_in_kitling_is_kept() -> Result<(), Box<dyn Error>> {
    let (home, library) = (tempdir()?, tempdir()?);
    let (coordinator, _) = misread_library(home.path(), library.path())?;
    save_policy(&coordinator, library.path(), false)?;
    save_policy(&coordinator, library.path(), true)?;

    coordinator.observe_sources()?;

    let kept = load_test_snapshot(library.path())?.resources[0].clone();
    assert!(kept.invocation_policy.allow_model_invocation);
    Ok(())
}
