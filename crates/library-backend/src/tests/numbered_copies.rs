//! The one-time review of `<slug>-<n>` copies an older Kitling made by mistake (D4).

use super::*;
use std::error::Error;

const IMPACT: &str = "---\nname: impact\ndescription: Impact review\n---\n\n# Impact\n";

fn write_skill(home: &Path, folder: &str, content: &str) -> Result<(), Box<dyn Error>> {
    let path = home.join(".codex/skills").join(folder);
    fs::create_dir_all(&path)?;
    fs::write(path.join("SKILL.md"), content)?;
    Ok(())
}

fn adopted_library(
    home: &Path,
    library: &Path,
) -> Result<LibraryCoordinator<SqliteLibraryBackend>, Box<dyn Error>> {
    let environment = HarnessEnvironment::for_home(home);
    let scan = discover_native_resources(&environment, &[])?;
    let coordinator = LibraryCoordinator::new(
        LibraryId::from_u128(1),
        SqliteLibraryBackend::new(library, environment),
        CoordinatorConfig::default(),
    );
    coordinator.execute(LibraryCommand::Mutate {
        generation: coordinator.current_generation()?,
        mutation: LibraryMutation::AdoptNativeResources {
            candidates: scan.candidates.into_boxed_slice(),
        },
    })?;
    Ok(coordinator)
}

fn offered(
    coordinator: &LibraryCoordinator<SqliteLibraryBackend>,
) -> Result<Vec<engine::read_models::NumberedCopy>, Box<dyn Error>> {
    match coordinator.execute(LibraryCommand::ReadNumberedCopies {
        generation: coordinator.current_generation()?,
    })? {
        CommandResult::NumberedCopies { copies } => Ok(copies),
        other => Err(format!("unexpected result {other:?}").into()),
    }
}

#[test]
fn a_fresh_library_offers_to_remove_identical_numbered_copies() -> Result<(), Box<dyn Error>> {
    let home = tempdir()?;
    let library = tempdir()?;
    for folder in ["impact", "impact-2", "impact-3"] {
        write_skill(home.path(), folder, IMPACT)?;
    }
    let coordinator = adopted_library(home.path(), library.path())?;

    let copies = offered(&coordinator)?;
    let mut paths = copies
        .iter()
        .map(|copy| copy.path.clone())
        .collect::<Vec<_>>();
    paths.sort();
    assert_eq!(
        paths,
        ["~/.codex/skills/impact-2", "~/.codex/skills/impact-3"]
    );
    assert!(copies.iter().all(|copy| copy.name == "impact"));

    let result = coordinator.execute(LibraryCommand::ResolveNumberedCopies {
        generation: coordinator.current_generation()?,
        remove: true,
    })?;
    assert!(matches!(
        result,
        CommandResult::NumberedCopiesResolved { removed: 2 }
    ));
    let skills = home.path().join(".codex/skills");
    assert!(skills.join("impact/SKILL.md").exists());
    assert!(!skills.join("impact-2").exists());
    assert!(!skills.join("impact-3").exists());
    assert!(offered(&coordinator)?.is_empty(), "the review runs once");
    // Kitling removed them, so nothing is missing: their records go with them, and the Skill
    // needs no attention.
    let paths = load_test_snapshot(library.path())?.resources[0]
        .sources
        .iter()
        .map(|source| source.logical_path.clone())
        .collect::<Vec<_>>();
    assert!(
        paths.iter().all(|path| !path.contains("impact-")),
        "{paths:?}"
    );
    let status = coordinator.read_model()?;
    assert_eq!(status.attention_count, 0);
    assert_eq!(status.attention_resource_count, 0);
    Ok(())
}

#[test]
fn a_numbered_copy_with_other_content_is_not_offered() -> Result<(), Box<dyn Error>> {
    let home = tempdir()?;
    let library = tempdir()?;
    write_skill(home.path(), "impact", IMPACT)?;
    write_skill(
        home.path(),
        "impact-2",
        "---\nname: impact\ndescription: Impact review\n---\n\n# Impact, edited by hand\n",
    )?;
    let coordinator = adopted_library(home.path(), library.path())?;

    assert_eq!(
        offered(&coordinator)?,
        [] as [engine::read_models::NumberedCopy; 0]
    );
    assert!(home.path().join(".codex/skills/impact-2/SKILL.md").exists());
    Ok(())
}
