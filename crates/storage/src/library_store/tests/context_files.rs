//! Context slugs, Projects, ranked search, token counts, file references, and the slugs Kitling
//! reserves in the shared MCP prompt namespace.

use super::*;
use domain::library::Project;
use domain::prompt_context::{ContentFormat, ContextFileStatus};
use engine::content::ContentPageRequest;
use engine::contexts::ProjectChange;

type TestResult = Result<(), Box<dyn std::error::Error>>;

fn register_project(store: &mut LibraryStore, path: &Path) -> Result<String, LibraryError> {
    let mut snapshot = store.authoritative_snapshot()?;
    snapshot.projects.push(Project {
        id: "project-context".into(),
        name: "Context project".into(),
        path: path.to_string_lossy().into_owned(),
        resource_ids: Vec::new(),
    });
    store.publish_authoritative_snapshot(&snapshot, "register-context-project")?;
    Ok("project-context".into())
}

fn titles(page: &engine::contexts::ContextCollectionPage) -> Vec<&str> {
    page.entries
        .iter()
        .map(|entry| entry.title.as_str())
        .collect()
}

#[test]
fn context_slugs_are_stable_unique_and_an_address() -> TestResult {
    let root = tempdir()?;
    let mut store = LibraryStore::open(root.path())?;
    let first = store.create_context_collection("Prompts work".into(), String::new(), None)?;
    let second = store.create_context_collection("Prompts work".into(), String::new(), None)?;
    let symbols = store.create_context_collection("✨".into(), String::new(), None)?;
    assert_eq!(first.slug, "prompts-work");
    assert_eq!(second.slug, "prompts-work-2");
    assert_eq!(symbols.slug, "context");

    let OptimisticUpdate::Updated(renamed) = store.update_context_collection_if(
        first.id.as_str(),
        "Prompt plumbing".into(),
        String::new(),
        ProjectChange::Keep,
        &first.updated_at,
    )?
    else {
        return Err("rename conflicted".into());
    };
    assert_eq!(renamed.slug, "prompts-work");
    assert_eq!(store.read_context_collection("prompts-work")?.id, first.id);
    assert_eq!(
        store.read_context_collection(first.id.as_str())?.title,
        "Prompt plumbing"
    );
    assert!(matches!(
        store.read_context_collection("no-such-context"),
        Err(LibraryError::NotFound(_))
    ));
    Ok(())
}

#[test]
fn context_search_ranks_own_fields_first_and_matches_words_in_any_order() -> TestResult {
    let root = tempdir()?;
    let mut store = LibraryStore::open(root.path())?;
    let notes_only = store.create_context_collection("Alpha".into(), String::new(), None)?;
    store.create_context_document(
        notes_only.id.as_str(),
        "notes.md".into(),
        "Notes".into(),
        String::new(),
        ContentFormat::Markdown,
        "How release notes are written".into(),
    )?;
    store.create_context_collection("Zulu release notes".into(), "Writing them".into(), None)?;
    store.create_context_collection("Unrelated".into(), String::new(), None)?;

    let page = store.context_collection_page(&ContentPageRequest::new(0, 10, "notes release"))?;
    assert_eq!(titles(&page), ["Zulu release notes", "Alpha"]);
    assert_eq!(page.total_count, 2);
    let short = store.context_collection_page(&ContentPageRequest::new(0, 10, "zu"))?;
    assert_eq!(titles(&short), ["Zulu release notes"]);
    let syntax = store.context_collection_page(&ContentPageRequest::new(0, 10, "\"notes OR"))?;
    assert_eq!(syntax.total_count, 0);
    Ok(())
}

#[test]
fn deleting_a_context_removes_it_from_search() -> TestResult {
    let root = tempdir()?;
    let mut store = LibraryStore::open(root.path())?;
    let collection = store.create_context_collection("Needle".into(), String::new(), None)?;
    store.create_context_document(
        collection.id.as_str(),
        "a.md".into(),
        "A".into(),
        String::new(),
        ContentFormat::Markdown,
        "haystack".into(),
    )?;
    let current = store.read_context_collection(collection.id.as_str())?;
    store.delete_context_collection_if(collection.id.as_str(), &current.updated_at)?;
    for query in ["needle", "haystack"] {
        let page = store.context_collection_page(&ContentPageRequest::new(0, 10, query))?;
        assert_eq!(page.total_count, 0, "query {query}");
    }
    let rows = store.connection.query_row(
        "SELECT (SELECT COUNT(*) FROM context_search)
              + (SELECT COUNT(*) FROM context_collection_search)",
        [],
        |row| row.get::<_, i64>(0),
    )?;
    assert_eq!(rows, 0);
    Ok(())
}

fn assert_search_follows_tables(store: &LibraryStore) -> TestResult {
    for table in [
        "prompt_search",
        "context_search",
        "context_collection_search",
    ] {
        store.connection.execute(
            &format!("INSERT INTO {table} ({table}, rank) VALUES ('integrity-check', 1)"),
            [],
        )?;
    }
    Ok(())
}

#[test]
fn search_indexes_follow_prompts_and_contexts_through_every_write() -> TestResult {
    let root = tempdir()?;
    let mut store = LibraryStore::open(root.path())?;
    let prompt = store.create_prompt(CreatePromptInput {
        name: "Release prompt".into(),
        description: "Writing notes".into(),
        content: "Summarize the release.".into(),
        content_format: ContentFormat::Markdown,
    })?;
    let collection = store.create_context_collection("Needle".into(), String::new(), None)?;
    let document = store.create_context_document(
        collection.id.as_str(),
        "a.md".into(),
        "A".into(),
        String::new(),
        ContentFormat::Markdown,
        "haystack".into(),
    )?;
    assert_search_follows_tables(&store)?;

    let OptimisticUpdate::Updated(prompt) = store.update_prompt_if(
        UpdatePromptInput {
            id: prompt.id.clone(),
            name: "Renamed prompt".into(),
            description: String::new(),
            content: "Other words.".into(),
            content_format: ContentFormat::Markdown,
        },
        &prompt.digest,
        &prompt.updated_at,
    )?
    else {
        return Err("prompt update conflicted".into());
    };
    store.update_context_collection_if(
        collection.id.as_str(),
        "Pin".into(),
        "Sharp".into(),
        ProjectChange::Keep,
        &store
            .read_context_collection(collection.id.as_str())?
            .updated_at,
    )?;
    store.update_context_document_if(
        document.id.as_str(),
        "b.md".into(),
        "B".into(),
        "Renamed".into(),
        ContentFormat::Markdown,
        "straw".into(),
        &document.digest,
        &document.updated_at,
    )?;
    assert_search_follows_tables(&store)?;
    for (query, expected) in [("haystack", 0), ("straw", 1), ("sharp", 1)] {
        let page = store.context_collection_page(&ContentPageRequest::new(0, 10, query))?;
        assert_eq!(page.total_count, expected, "query {query}");
    }

    store.delete_prompt_if(&prompt.id, &prompt.digest, &prompt.updated_at)?;
    let current = store.read_context_collection(collection.id.as_str())?;
    store.delete_context_collection_if(collection.id.as_str(), &current.updated_at)?;
    assert_search_follows_tables(&store)?;
    Ok(())
}

#[test]
fn summaries_total_note_and_file_tokens() -> TestResult {
    let root = tempdir()?;
    let project = tempdir()?;
    fs::write(project.path().join("guide.md"), "abcd efgh ijkl")?;
    let mut store = LibraryStore::open(root.path())?;
    let project_id = register_project(&mut store, project.path())?;
    let collection =
        store.create_context_collection("Sized".into(), String::new(), Some(project_id))?;
    store.create_context_document(
        collection.id.as_str(),
        "brief.md".into(),
        "Brief".into(),
        String::new(),
        ContentFormat::Markdown,
        "abcd efgh".into(),
    )?;
    let collection = store.add_context_file(collection.id.as_str(), "guide.md".into())?;
    assert_eq!(collection.documents[0].token_count, 2);
    assert_eq!(collection.files[0].token_count, 3);
    assert_eq!(collection.token_count(), 5);
    let page = store.context_collection_page(&ContentPageRequest::new(0, 10, ""))?;
    assert_eq!(page.entries[0].token_count, 5);
    assert_eq!(page.entries[0].document_count, 1);
    assert_eq!(page.entries[0].file_count, 1);
    Ok(())
}

#[test]
fn a_context_project_must_be_registered() -> TestResult {
    let root = tempdir()?;
    let project = tempdir()?;
    let mut store = LibraryStore::open(root.path())?;
    assert!(matches!(
        store.create_context_collection("Orphan".into(), String::new(), Some("nope".into())),
        Err(LibraryError::NotFound(_))
    ));
    let project_id = register_project(&mut store, project.path())?;
    for key in [
        "Context project".to_owned(),
        project.path().to_string_lossy().into_owned(),
    ] {
        let by_name_or_path =
            store.create_context_collection("Found".into(), String::new(), Some(key))?;
        assert_eq!(
            by_name_or_path
                .project_id
                .as_ref()
                .map(domain::identifiers::ProjectId::as_str),
            Some("project-context")
        );
    }
    let collection =
        store.create_context_collection("Scoped".into(), String::new(), Some(project_id))?;
    assert_eq!(
        collection
            .project_id
            .as_ref()
            .map(domain::identifiers::ProjectId::as_str),
        Some("project-context")
    );
    let OptimisticUpdate::Updated(renamed) = store.update_context_collection_if(
        collection.id.as_str(),
        "Renamed".into(),
        String::new(),
        ProjectChange::Keep,
        &collection.updated_at,
    )?
    else {
        return Err("renaming conflicted".into());
    };
    assert_eq!(
        renamed.project_id, collection.project_id,
        "a rename keeps the project"
    );
    let OptimisticUpdate::Updated(cleared) = store.update_context_collection_if(
        collection.id.as_str(),
        "Scoped".into(),
        String::new(),
        ProjectChange::Clear,
        &renamed.updated_at,
    )?
    else {
        return Err("clearing the project conflicted".into());
    };
    assert_eq!(cleared.project_id, None);
    Ok(())
}

#[test]
fn file_references_record_their_digest_and_report_changes() -> TestResult {
    let root = tempdir()?;
    let project = tempdir()?;
    fs::create_dir_all(project.path().join("src"))?;
    fs::write(project.path().join("src/lib.rs"), "fn first() {}")?;
    fs::write(project.path().join("logo.png"), [0_u8, 159, 146, 150])?;
    fs::write(project.path().join("gone.md"), "soon")?;
    let mut store = LibraryStore::open(root.path())?;
    let project_id = register_project(&mut store, project.path())?;
    let collection =
        store.create_context_collection("Files".into(), String::new(), Some(project_id))?;
    let id = collection.id.as_str().to_owned();
    for path in ["src/lib.rs", "logo.png", "gone.md"] {
        store.add_context_file(&id, path.into())?;
    }
    let statuses =
        |store: &LibraryStore| -> Result<Vec<(String, ContextFileStatus)>, LibraryError> {
            Ok(store
                .render_context_collection(&id)?
                .files
                .into_iter()
                .map(|file| (file.path, file.status))
                .collect())
        };
    assert_eq!(
        statuses(&store)?,
        [
            ("gone.md".to_owned(), ContextFileStatus::Current),
            ("logo.png".to_owned(), ContextFileStatus::NotText),
            ("src/lib.rs".to_owned(), ContextFileStatus::Current),
        ]
    );

    fs::write(project.path().join("src/lib.rs"), "fn second() {}")?;
    fs::remove_file(project.path().join("gone.md"))?;
    assert_eq!(
        statuses(&store)?,
        [
            ("gone.md".to_owned(), ContextFileStatus::Missing),
            ("logo.png".to_owned(), ContextFileStatus::NotText),
            ("src/lib.rs".to_owned(), ContextFileStatus::Changed),
        ]
    );
    let rendered = store.render_context_collection("files")?;
    assert!(rendered.text.contains("fn second() {}"));

    let source = store
        .read_context_collection(&id)?
        .files
        .into_iter()
        .find(|file| file.path == "src/lib.rs")
        .ok_or("missing reference")?;
    let refreshed = store.mark_context_file_current(source.id.as_str())?;
    assert_ne!(refreshed.updated_at, collection.updated_at);
    assert_eq!(statuses(&store)?[2].1, ContextFileStatus::Current);
    let gone = refreshed
        .files
        .iter()
        .find(|file| file.path == "gone.md")
        .ok_or("missing reference")?;
    assert!(matches!(
        store.mark_context_file_current(gone.id.as_str()),
        Err(LibraryError::NotFound(_))
    ));
    let removed = store.remove_context_file(gone.id.as_str())?;
    assert_eq!(removed.files.len(), 2);
    Ok(())
}

#[test]
fn file_references_stay_inside_an_existing_project_folder() -> TestResult {
    let root = tempdir()?;
    let outer = tempdir()?;
    let project = outer.path().join("project");
    fs::create_dir_all(&project)?;
    fs::write(outer.path().join("secret.txt"), "secret")?;
    fs::write(project.join("a.md"), "a")?;
    let mut store = LibraryStore::open(root.path())?;
    let unscoped = store.create_context_collection("Notes only".into(), String::new(), None)?;
    assert!(matches!(
        store.add_context_file(unscoped.id.as_str(), "a.md".into()),
        Err(LibraryError::Invalid(_))
    ));
    let project_id = register_project(&mut store, &project)?;
    let scoped =
        store.create_context_collection("Scoped".into(), String::new(), Some(project_id))?;
    for path in ["../secret.txt", "/etc/hosts"] {
        let added = store.add_context_file(scoped.id.as_str(), path.into());
        assert!(
            validation_error(&added).is_some_and(|error| error.field == "relativePath"
                && error.message == "Canonical relative path is unsafe"),
            "{path} must be refused: {added:?}"
        );
    }
    let missing = store.add_context_file(scoped.id.as_str(), "missing.md".into());
    assert!(
        matches!(&missing, Err(LibraryError::NotFound(message))
            if message == "missing.md was not found in the project folder."),
        "{missing:?}"
    );
    store.add_context_file(scoped.id.as_str(), "a.md".into())?;
    assert!(matches!(
        store.add_context_file(scoped.id.as_str(), "a.md".into()),
        Err(LibraryError::Invalid(_))
    ));
    Ok(())
}

#[test]
fn prompts_never_take_a_reserved_slug() -> TestResult {
    let root = tempdir()?;
    let mut store = LibraryStore::open(root.path())?;
    let mut slug = |name: &str| -> Result<String, LibraryError> {
        Ok(store
            .create_prompt(CreatePromptInput {
                name: name.into(),
                description: String::new(),
                content: "Body".into(),
                content_format: ContentFormat::Markdown,
            })?
            .slug
            .into_string())
    };
    assert_eq!(slug("Save context")?, "save-context-2");
    assert_eq!(slug("save prompt")?, "save-prompt-2");
    assert_eq!(slug("ctx review")?, "prompt-ctx-review");
    assert_eq!(slug("ctx review")?, "prompt-ctx-review-2");
    assert_eq!(slug("Review")?, "review");
    Ok(())
}
