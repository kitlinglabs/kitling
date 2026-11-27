//! Atomic Context saves.

use super::*;
use domain::content_proposal::{ContextSave, NoteChange};
use domain::library::Project;
use engine::content::ContentPageRequest;

type TestResult = Result<(), Box<dyn std::error::Error>>;

fn note(path: &str, body: &str) -> NoteChange {
    NoteChange {
        path: path.into(),
        body: body.into(),
        name: None,
    }
}

/// A store with one registered Project at a fresh folder holding `src/lib.rs`.
fn store_with_project()
-> Result<(tempfile::TempDir, tempfile::TempDir, LibraryStore), Box<dyn std::error::Error>> {
    let root = tempdir()?;
    let project = tempdir()?;
    fs::create_dir_all(project.path().join("src"))?;
    fs::write(project.path().join("src/lib.rs"), "fn lib() {}")?;
    let mut store = LibraryStore::open(root.path())?;
    let mut snapshot = store.authoritative_snapshot()?;
    snapshot.projects.push(Project {
        id: "project-saves".into(),
        name: "Saves".into(),
        path: project.path().to_string_lossy().into_owned(),
        resource_ids: Vec::new(),
    });
    store.publish_authoritative_snapshot(&snapshot, "register-saves-project")?;
    Ok((root, project, store))
}

fn saved(
    outcome: OptimisticUpdate<ContextCollection>,
) -> Result<ContextCollection, Box<dyn std::error::Error>> {
    match outcome {
        OptimisticUpdate::Updated(collection) => Ok(collection),
        OptimisticUpdate::Conflict(_) => Err("the save conflicted".into()),
    }
}

#[test]
fn a_save_creates_a_context_with_its_notes_and_files() -> TestResult {
    let (_root, _project, mut store) = store_with_project()?;
    let created = saved(store.apply_context_save(
        &ContextSave {
            title: Some("Prompts work".into()),
            description: Some("How prompts work.".into()),
            project_id: Some("project-saves".into()),
            notes: vec![note("brief.md", "Brief"), note("rules.md", "- Slugs stay")],
            files: vec!["src/lib.rs".into()],
            ..ContextSave::default()
        },
        None,
    )?)?;
    assert_eq!(created.slug, "prompts-work");
    assert_eq!(
        created
            .documents
            .iter()
            .map(|document| (document.relative_path.as_str(), document.name.as_str()))
            .collect::<Vec<_>>(),
        [("brief.md", "brief"), ("rules.md", "rules")]
    );
    assert_eq!(created.files[0].path, "src/lib.rs");
    let found = store.context_collection_page(&ContentPageRequest::new(0, 10, "slugs stay"))?;
    assert_eq!(found.total_count, 1, "saved notes are searchable");
    Ok(())
}

#[test]
fn a_save_edits_an_existing_context_in_place() -> TestResult {
    let (_root, _project, mut store) = store_with_project()?;
    let created = saved(store.apply_context_save(
        &ContextSave {
            title: Some("Work".into()),
            project_id: Some("project-saves".into()),
            notes: vec![note("brief.md", "Old brief"), note("avoid.md", "Nothing")],
            files: vec!["src/lib.rs".into()],
            ..ContextSave::default()
        },
        None,
    )?)?;
    let brief = created
        .documents
        .iter()
        .find(|document| document.relative_path == "brief.md")
        .ok_or("missing brief")?
        .clone();
    let updated = saved(store.apply_context_save(
        &ContextSave {
            context: Some("work".into()),
            notes: vec![
                note("brief.md", "New brief"),
                note("examples.md", "Example"),
            ],
            remove_notes: vec!["avoid.md".into()],
            remove_files: vec!["src/lib.rs".into()],
            ..ContextSave::default()
        },
        Some(&created.updated_at),
    )?)?;
    assert_eq!(
        updated.title, "Work",
        "an absent title keeps the current one"
    );
    assert_eq!(updated.project_id, created.project_id);
    assert!(updated.files.is_empty());
    assert_eq!(
        updated
            .documents
            .iter()
            .map(|document| document.relative_path.as_str())
            .collect::<Vec<_>>(),
        ["brief.md", "examples.md"]
    );
    let rewritten = store.read_context_document(brief.id.as_str())?;
    assert_eq!(rewritten.body, "New brief");
    assert_eq!(rewritten.name, brief.name);
    Ok(())
}

#[test]
fn a_stale_or_failing_save_changes_nothing() -> TestResult {
    let (_root, _project, mut store) = store_with_project()?;
    let created = saved(store.apply_context_save(
        &ContextSave {
            title: Some("Work".into()),
            notes: vec![note("brief.md", "Brief")],
            ..ContextSave::default()
        },
        None,
    )?)?;
    let stale = store.apply_context_save(
        &ContextSave {
            context: Some(created.id.as_str().to_owned()),
            notes: vec![note("brief.md", "Lost")],
            ..ContextSave::default()
        },
        Some("2000-01-01T00:00:00.000Z"),
    )?;
    assert!(matches!(stale, OptimisticUpdate::Conflict(_)));

    let missing_file = store.apply_context_save(
        &ContextSave {
            title: Some("Broken".into()),
            project_id: Some("project-saves".into()),
            notes: vec![note("brief.md", "Brief")],
            files: vec!["missing.rs".into()],
            ..ContextSave::default()
        },
        None,
    );
    assert!(matches!(missing_file, Err(LibraryError::NotFound(_))));
    let missing_note = store.apply_context_save(
        &ContextSave {
            context: Some("work".into()),
            remove_notes: vec!["nope.md".into()],
            ..ContextSave::default()
        },
        None,
    );
    assert!(matches!(missing_note, Err(LibraryError::NotFound(_))));
    let untitled = store.apply_context_save(&ContextSave::default(), None);
    assert!(matches!(untitled, Err(LibraryError::Validation(_))));

    let page = store.context_collection_page(&ContentPageRequest::new(0, 10, ""))?;
    assert_eq!(page.total_count, 1, "no failed save created a context");
    let current = store.read_context_collection("work")?;
    assert_eq!(current.updated_at, created.updated_at);
    let brief = store.read_context_document(current.documents[0].id.as_str())?;
    assert_eq!(brief.body, "Brief");
    Ok(())
}
