//! Context collections, documents, and native prompts.

use super::*;

#[test]
fn context_collections_and_documents_round_trip_with_index_maintenance()
-> Result<(), Box<dyn std::error::Error>> {
    let root = tempdir()?;
    let mut store = LibraryStore::open(root.path())?;
    let collection = store.create_context_collection(
        "Engineering standards".to_owned(),
        "Reusable review guidance.".to_owned(),
        None,
    )?;
    let document = store.create_context_document(
        &collection.id,
        "review.md".to_owned(),
        "Review".to_owned(),
        "Review rules.".to_owned(),
        ContentFormat::Markdown,
        "# Review\n\nUse /review-skill.\n".to_owned(),
    )?;
    let loaded = store.read_context_document(&document.id)?;
    assert_eq!(loaded.body, "# Review\n\nUse /review-skill.\n");
    assert_eq!(loaded.content_format, ContentFormat::Markdown);
    assert_eq!(
        store
            .read_context_collection(&collection.id)?
            .documents
            .len(),
        1
    );

    let OptimisticUpdate::Updated(updated) = store.update_context_document_if(
        &document.id,
        "review.xml".to_owned(),
        "Review XML".to_owned(),
        "Updated rules.".to_owned(),
        ContentFormat::Xml,
        "<review>Use /review-skill.</review>".to_owned(),
        &document.digest,
        &document.updated_at,
    )?
    else {
        return Err("unchanged Context document update conflicted".into());
    };
    assert_eq!(updated.content_format, ContentFormat::Xml);
    assert_eq!(updated.relative_path, "review.xml");
    assert!(matches!(
        store.delete_context_document_if(&updated.id, &updated.digest, &updated.updated_at)?,
        crate::library_store::OptimisticDelete::Deleted
    ));
    assert!(
        store
            .read_context_collection(&collection.id)?
            .documents
            .is_empty()
    );
    drop(store);

    let reopened = LibraryStore::open(root.path())?;
    assert_eq!(
        reopened
            .context_collection_page(&engine::content::ContentPageRequest::new(
                0,
                10,
                "engineering",
            ))?
            .total_count,
        1
    );
    Ok(())
}

#[test]
fn context_collection_page_does_not_hydrate_unbounded_document_summaries()
-> Result<(), Box<dyn std::error::Error>> {
    let root = tempdir()?;
    let mut store = LibraryStore::open(root.path())?;
    let collection = store.create_context_collection(
        "Large context".to_owned(),
        "Collection with many documents.".to_owned(),
        None,
    )?;

    for index in 0..256 {
        let id = format!("document-{index}");
        let relative_path = format!("document-{index}.md");
        store.connection.execute(
            "INSERT INTO context_documents
                    (id, collection_id, relative_path, name, description, content_format,
                     body, digest, created_at_ms, updated_at_ms)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)",
            params![
                id,
                collection.id.as_str(),
                relative_path,
                format!("Document {index}"),
                "Document metadata.",
                encode_content_format(ContentFormat::Markdown)?,
                "# Document",
                format!("digest-{index}"),
                1_785_542_400_000_i64,
                1_785_542_400_000_i64,
            ],
        )?;
    }

    let request = engine::content::ContentPageRequest::new(0, 1, "");
    let page = store.context_collection_page(&request)?;
    assert_eq!(page.entries.len(), 1);
    assert_eq!(page.entries[0].document_count, 256);
    assert!(
        serde_json::to_vec(&page.entries)?.len() < 4_096,
        "a one-collection page payload grew with child metadata"
    );

    let oversized_request = engine::content::ContentPageRequest {
        offset: 0,
        limit: usize::MAX,
        query: String::new(),
    };
    let bounded_page = store.context_collection_page(&oversized_request)?;
    assert_eq!(
        bounded_page.limit,
        engine::content::ContentPageRequest::MAX_LIMIT
    );
    assert!(bounded_page.entries.len() <= bounded_page.limit);
    let oversized_document_request = engine::contexts::ContextDocumentPageRequest {
        collection_id: collection.id.to_string(),
        offset: 0,
        limit: usize::MAX,
        query: String::new(),
    };
    let bounded_document_page = store.context_document_page(&oversized_document_request)?;
    assert_eq!(
        bounded_document_page.limit,
        engine::content::ContentPageRequest::MAX_LIMIT
    );
    assert!(bounded_document_page.entries.len() <= bounded_document_page.limit);

    // A detail read remains the authoritative path for the complete collection aggregate.
    assert_eq!(
        store
            .read_context_collection(&collection.id)?
            .documents
            .len(),
        256
    );
    Ok(())
}

#[test]
fn context_collection_page_searches_document_metadata_without_loading_every_collection()
-> Result<(), Box<dyn std::error::Error>> {
    let root = tempdir()?;
    let mut store = LibraryStore::open(root.path())?;
    let collection = store.create_context_collection(
        "Searchable context".to_owned(),
        "Collection metadata does not contain the term.".to_owned(),
        None,
    )?;
    let other_collection = store.create_context_collection(
        "Other context".to_owned(),
        "No matching document here.".to_owned(),
        None,
    )?;

    for (collection_id, name) in [
        (&collection.id, "Needle document"),
        (&other_collection.id, "Unrelated document"),
    ] {
        store.create_context_document(
            collection_id,
            format!("{}.md", name.to_ascii_lowercase().replace(' ', "-")),
            name.into(),
            "Document metadata.".into(),
            ContentFormat::Markdown,
            "# Document".into(),
        )?;
    }

    let page =
        store.context_collection_page(&engine::content::ContentPageRequest::new(0, 1, "needle"))?;
    assert_eq!(page.total_count, 1);
    assert_eq!(page.entries[0].id, collection.id);
    Ok(())
}

/// A note's description is searchable through the trigram index (long words) and the substring
/// fallback (short words), like its name and path.
#[test]
fn context_collection_page_searches_note_descriptions() -> Result<(), Box<dyn std::error::Error>> {
    let root = tempdir()?;
    let mut store = LibraryStore::open(root.path())?;
    let collection = store.create_context_collection("Work".to_owned(), String::new(), None)?;
    store.create_context_collection("Play".to_owned(), String::new(), None)?;
    store.create_context_document(
        &collection.id,
        "brief.md".into(),
        "Brief".into(),
        "Quarterly zq planning".into(),
        ContentFormat::Markdown,
        "# Brief".into(),
    )?;

    for query in ["zq", "quarterly"] {
        let page = store
            .context_collection_page(&engine::content::ContentPageRequest::new(0, 10, query))?;
        assert_eq!(page.total_count, 1, "{query}");
        assert_eq!(page.entries[0].id, collection.id);
    }
    Ok(())
}

#[test]
fn context_first_library_keeps_resource_reads_and_reopen_available()
-> Result<(), Box<dyn std::error::Error>> {
    let (root, mut store, collection) = context_collection_fixture()?;
    assert!(!store.is_uninitialized()?);
    assert_eq!(
        store.read_model(&AwaitedDelivery::Nothing)?.resource_count,
        0
    );
    assert!(store.authoritative_snapshot()?.resources.is_empty());
    assert!(
        store
            .authoritative_metadata_snapshot()?
            .resources
            .is_empty()
    );
    let document = store.create_context_document(
        &collection.id,
        "notes.md".into(),
        "Notes".into(),
        String::new(),
        ContentFormat::Markdown,
        "# Notes".into(),
    )?;
    drop(store);
    let mut reopened = LibraryStore::open(root.path())?;
    assert_eq!(
        reopened
            .read_model(&AwaitedDelivery::Nothing)?
            .resource_count,
        0
    );
    assert_eq!(reopened.read_context_document(&document.id)?, document);
    reopened.validate_current_schema()?;
    Ok(())
}

#[test]
fn default_context_paths_use_current_contents_and_preserve_existing_documents()
-> Result<(), Box<dyn std::error::Error>> {
    let (root, mut store, collection, original) = context_document_fixture()?;
    let second = store.create_context_document_from_name(&collection.id, "Review".into())?;
    let third = store.create_context_document_from_name(&collection.id, "Review".into())?;
    let fallback = store.create_context_document_from_name(&collection.id, "日本語".into())?;
    assert_eq!(second.relative_path, "review-2.md");
    assert_eq!(third.relative_path, "review-3.md");
    assert_eq!(fallback.relative_path, "document.md");
    assert_eq!(second.body, "# Review\n");
    assert_ne!(second.id, third.id);
    drop(store);
    let reopened = LibraryStore::open(root.path())?;
    assert_eq!(reopened.read_context_document(&original.id)?, original);
    assert_eq!(reopened.read_context_document(&third.id)?, third);
    Ok(())
}

#[test]
fn duplicate_context_document_preserves_original_and_allows_another_path()
-> Result<(), Box<dyn std::error::Error>> {
    let (root, mut store, collection, original) = context_document_fixture()?;
    let error = store
        .create_context_document(
            &collection.id,
            "review.md".into(),
            "Replacement".into(),
            String::new(),
            ContentFormat::Markdown,
            "Replacement body".into(),
        )
        .err()
        .ok_or("duplicate document creation unexpectedly succeeded")?;
    assert!(matches!(
        &error,
        LibraryError::Invalid(message) if message.contains("already exists in this context")
    ));
    let second = store.create_context_document(
        &collection.id,
        "review-2.md".into(),
        "Second".into(),
        String::new(),
        ContentFormat::Markdown,
        "Second body".into(),
    )?;
    assert_ne!(original.id, second.id);
    drop(store);
    let reopened = LibraryStore::open(root.path())?;
    assert_eq!(reopened.read_context_document(&original.id)?, original);
    assert_eq!(
        reopened
            .read_context_collection(&collection.id)?
            .documents
            .len(),
        2
    );
    assert_eq!(
        reopened.read_context_document(&second.id)?.body,
        "Second body"
    );
    Ok(())
}

#[test]
fn context_document_create_rolls_back_when_collection_touch_fails()
-> Result<(), Box<dyn std::error::Error>> {
    let (_root, mut store, collection) = context_collection_fixture()?;
    let initial_updated_at = collection.updated_at.clone();
    reject_context_collection_touches(&store.connection)?;

    assert_context_touch_failed(store.create_context_document(
        &collection.id,
        "review.md".into(),
        "Review".into(),
        "Review rules.".into(),
        ContentFormat::Markdown,
        "Original".into(),
    ))?;

    let persisted = store.read_context_collection(&collection.id)?;
    assert!(persisted.documents.is_empty());
    assert_eq!(persisted.updated_at, initial_updated_at);
    assert!(indexed_context_bodies(&store.connection, &collection.id)?.is_empty());
    Ok(())
}

#[test]
fn context_document_update_and_delete_roll_back_when_collection_touch_fails()
-> Result<(), Box<dyn std::error::Error>> {
    type Mutation = fn(&mut LibraryStore, &ContextDocument) -> Result<(), LibraryError>;
    let mutations: [(&str, Mutation); 2] = [
        ("update", |store, original| {
            store
                .update_context_document_if(
                    &original.id,
                    "review.xml".into(),
                    "Review XML".into(),
                    "Updated rules.".into(),
                    ContentFormat::Xml,
                    "<review>Updated</review>".into(),
                    &original.digest,
                    &original.updated_at,
                )
                .map(|_| ())
        }),
        ("delete", |store, original| {
            store
                .delete_context_document_if(&original.id, &original.digest, &original.updated_at)
                .map(|_| ())
        }),
    ];
    for (name, mutation) in mutations {
        let (_root, mut store, collection, original) = context_document_fixture()?;
        let initial_updated_at = store.read_context_collection(&collection.id)?.updated_at;
        reject_context_collection_touches(&store.connection)?;

        assert_context_touch_failed(mutation(&mut store, &original))?;

        assert_eq!(
            store.read_context_document(&original.id)?,
            original,
            "{name}"
        );
        assert_eq!(
            indexed_context_bodies(&store.connection, &collection.id)?,
            vec!["Original".to_owned()],
            "{name}"
        );
        assert_eq!(
            store.read_context_collection(&collection.id)?.updated_at,
            initial_updated_at,
            "{name}"
        );
    }
    Ok(())
}

#[test]
fn prompt_first_library_keeps_resource_reads_available() -> Result<(), Box<dyn std::error::Error>> {
    let root = tempdir()?;
    let mut store = LibraryStore::open(root.path())?;
    let prompt = store.create_prompt(CreatePromptInput {
        name: "First prompt".into(),
        description: String::new(),
        content: "Review this change.".into(),
        content_format: ContentFormat::Markdown,
    })?;
    assert!(!store.is_uninitialized()?);
    assert_eq!(
        store.read_model(&AwaitedDelivery::Nothing)?.resource_count,
        0
    );
    assert!(store.authoritative_snapshot()?.resources.is_empty());
    drop(store);
    let mut store = LibraryStore::open(root.path())?;
    assert_eq!(store.read_prompt(&prompt.id)?, prompt);
    assert_eq!(resource_page(&mut store, "", None, 0, 10)?.total_count, 0);
    assert!(matches!(
        store.delete_prompt_if(&prompt.id, &prompt.digest, &prompt.updated_at)?,
        crate::library_store::OptimisticDelete::Deleted
    ));
    store.validate_current_schema()?;
    Ok(())
}

#[test]
fn native_prompts_round_trip_through_search_and_delete() -> Result<(), Box<dyn std::error::Error>> {
    let root = tempdir()?;
    let mut store = LibraryStore::open(root.path())?;
    let prompt = store.create_prompt(CreatePromptInput {
        name: "Review prompt".into(),
        description: "Reusable review instructions".into(),
        content: "Review the change.".into(),
        content_format: ContentFormat::Markdown,
    })?;
    assert_eq!(store.read_prompt(&prompt.id)?.content, "Review the change.");

    let page = store.prompt_page(&engine::content::ContentPageRequest::new(0, 10, "review"))?;
    assert_eq!(page.total_count, 1);

    assert!(matches!(
        store.delete_prompt_if(&prompt.id, &prompt.digest, &prompt.updated_at)?,
        crate::library_store::OptimisticDelete::Deleted
    ));
    assert!(
        store
            .prompt_page(&engine::content::ContentPageRequest::new(0, 10, ""))?
            .entries
            .is_empty()
    );
    Ok(())
}

#[test]
fn native_prompt_search_preserves_case_insensitive_internal_substrings()
-> Result<(), Box<dyn std::error::Error>> {
    let root = tempdir()?;
    let mut store = LibraryStore::open(root.path())?;
    let prompt = store.create_prompt(CreatePromptInput {
        name: "Quarterly Review".into(),
        description: "Reusable review guidance".into(),
        content: "Summarize launch readiness.".into(),
        content_format: ContentFormat::Markdown,
    })?;

    for query in ["VIEW", "terly-re", "usable review", "aunch read"] {
        let page = store.prompt_page(&engine::content::ContentPageRequest::new(0, 10, query))?;
        assert_eq!(page.total_count, 1, "query {query}");
        assert_eq!(page.entries[0].id, prompt.id, "query {query}");
    }
    Ok(())
}

fn prompt_input(name: &str, description: &str, content: &str) -> CreatePromptInput {
    CreatePromptInput {
        name: name.into(),
        description: description.into(),
        content: content.into(),
        content_format: ContentFormat::Markdown,
    }
}

#[test]
fn prompts_with_the_same_name_get_distinct_slugs() -> Result<(), Box<dyn std::error::Error>> {
    let root = tempdir()?;
    let mut store = LibraryStore::open(root.path())?;
    let first = store.create_prompt(prompt_input("Review prompt", "", "Review"))?;
    let second = store.create_prompt(prompt_input("Review prompt", "", "Review again"))?;
    let third = store.create_prompt(prompt_input("Review prompt", "", "Review once more"))?;
    assert_eq!(first.slug, "review-prompt");
    assert_eq!(second.slug, "review-prompt-2");
    assert_eq!(third.slug, "review-prompt-3");
    Ok(())
}

/// A title long enough to fill a slug still gets distinct slugs within the limit when it collides,
/// and the Contexts and Prompts stay readable by them.
#[test]
fn colliding_long_titles_get_slugs_within_the_limit() -> Result<(), Box<dyn std::error::Error>> {
    let root = tempdir()?;
    let mut store = LibraryStore::open(root.path())?;
    let title = "Long title ".repeat(28);
    let mut context_slugs = std::collections::BTreeSet::new();
    let mut prompt_slugs = std::collections::BTreeSet::new();
    for _ in 0..3 {
        let collection = store.create_context_collection(title.clone(), String::new(), None)?;
        assert!(collection.slug.len() <= domain::identifiers::ResourceSlug::MAX_BYTES);
        assert!(!collection.slug.ends_with('-'));
        context_slugs.insert(collection.slug);
        for name in [title.clone(), format!("ctx {title}")] {
            let prompt = store.create_prompt(prompt_input(&name, "", "Body"))?;
            assert!(prompt.slug.len() <= domain::identifiers::ResourceSlug::MAX_BYTES);
            assert!(!prompt.slug.ends_with('-'));
            prompt_slugs.insert(prompt.slug);
        }
    }
    assert_eq!(context_slugs.len(), 3);
    assert_eq!(prompt_slugs.len(), 6);

    let page =
        store.context_collection_page(&engine::content::ContentPageRequest::new(0, 10, ""))?;
    assert_eq!(page.total_count, 3);
    for slug in &context_slugs {
        store.read_context_collection(slug)?;
    }
    Ok(())
}

/// A slug is a prompt's address in the CLI and MCP, so renaming never changes it, and a later
/// prompt with the old name gets a different slug.
#[test]
fn renaming_a_prompt_keeps_its_slug() -> Result<(), Box<dyn std::error::Error>> {
    let root = tempdir()?;
    let mut store = LibraryStore::open(root.path())?;
    let original = store.create_prompt(prompt_input("Review prompt", "", "Review"))?;
    let OptimisticUpdate::Updated(renamed) = store.update_prompt_if(
        UpdatePromptInput {
            id: original.id.clone(),
            name: "Code review".into(),
            description: String::new(),
            content: "Review".into(),
            content_format: ContentFormat::Markdown,
        },
        &original.digest,
        &original.updated_at,
    )?
    else {
        panic!("rename applies");
    };
    assert_eq!(renamed.name, "Code review");
    assert_eq!(renamed.slug, "review-prompt");
    let reused = store.create_prompt(prompt_input("Review prompt", "", "Another"))?;
    assert_eq!(reused.slug, "review-prompt-2");
    Ok(())
}

#[test]
fn prompts_read_by_id_or_slug() -> Result<(), Box<dyn std::error::Error>> {
    let root = tempdir()?;
    let mut store = LibraryStore::open(root.path())?;
    let prompt = store.create_prompt(prompt_input("Review prompt", "", "Review"))?;
    assert_eq!(store.read_prompt_by_id_or_slug(&prompt.id)?, prompt);
    assert_eq!(
        store
            .read_prompt_by_id_or_slug(&domain::identifiers::PromptId::try_new("review-prompt")?)?,
        prompt
    );
    assert!(matches!(
        store.read_prompt_by_id_or_slug(&domain::identifiers::PromptId::try_new("missing")?),
        Err(LibraryError::NotFound(_))
    ));
    Ok(())
}

fn prompt_search_names(
    store: &LibraryStore,
    query: &str,
) -> Result<Vec<String>, Box<dyn std::error::Error>> {
    Ok(store
        .prompt_page(&engine::content::ContentPageRequest::new(0, 10, query))?
        .entries
        .into_iter()
        .map(|entry| entry.name)
        .collect())
}

#[test]
fn prompt_search_matches_words_in_any_order_and_ranks_names_first()
-> Result<(), Box<dyn std::error::Error>> {
    let root = tempdir()?;
    let mut store = LibraryStore::open(root.path())?;
    store.create_prompt(prompt_input(
        "Changelog",
        "Summarise merged work",
        "Write release notes for the merged pull requests.",
    ))?;
    store.create_prompt(prompt_input(
        "Release notes",
        "Draft notes for a release",
        "Summarise the changes.",
    ))?;
    store.create_prompt(prompt_input(
        "Bug triage",
        "Sort new issues",
        "Label each bug.",
    ))?;

    assert_eq!(
        prompt_search_names(&store, "notes release")?,
        ["Release notes", "Changelog"],
        "every word matches anywhere, and a name match ranks above a content match"
    );
    assert_eq!(
        prompt_search_names(&store, "writing release notes")?,
        Vec::<String>::new()
    );
    assert_eq!(prompt_search_names(&store, "bug")?, ["Bug triage"]);
    assert_eq!(
        prompt_search_names(&store, "")?,
        ["Bug triage", "Changelog", "Release notes"],
        "without a query, prompts list by name"
    );
    let page = store.prompt_page(&engine::content::ContentPageRequest::new(0, 1, "release"))?;
    assert_eq!(page.total_count, 2);
    assert_eq!(page.entries.len(), 1);
    Ok(())
}

#[test]
fn prompt_search_treats_query_syntax_as_text() -> Result<(), Box<dyn std::error::Error>> {
    let root = tempdir()?;
    let mut store = LibraryStore::open(root.path())?;
    store.create_prompt(prompt_input(
        "Quoting",
        "",
        "Wrap \"names\" in quotes AND keep (brackets) * stars.",
    ))?;
    for query in [
        "\"names\"",
        "AND",
        "(brackets)",
        "*",
        "NEAR(",
        "a",
        "\"",
        "-",
    ] {
        let names = prompt_search_names(&store, query)?;
        assert!(names.len() <= 1, "query {query}: {names:?}");
    }
    assert_eq!(prompt_search_names(&store, "\"names\"")?, ["Quoting"]);
    assert_eq!(prompt_search_names(&store, "(brackets)")?, ["Quoting"]);
    Ok(())
}

#[test]
fn stale_prompt_update_returns_current_prompt_without_overwriting_it()
-> Result<(), Box<dyn std::error::Error>> {
    let root = tempdir()?;
    let mut store = LibraryStore::open(root.path())?;
    let original = store.create_prompt(CreatePromptInput {
        name: "Review prompt".into(),
        description: "Reusable review instructions".into(),
        content: "Original".into(),
        content_format: ContentFormat::Markdown,
    })?;
    let expected_digest = original.digest.clone();
    let expected_updated_at = original.updated_at.clone();
    let first = store.update_prompt_if(
        UpdatePromptInput {
            id: original.id.clone(),
            name: original.name.to_string(),
            description: original.description.clone(),
            content: "First writer".into(),
            content_format: original.content_format,
        },
        &expected_digest,
        &expected_updated_at,
    )?;
    assert!(matches!(first, OptimisticUpdate::Updated(prompt) if prompt.content == "First writer"));

    let stale = store.update_prompt_if(
        UpdatePromptInput {
            id: original.id.clone(),
            name: original.name.into_string(),
            description: original.description,
            content: "Stale writer".into(),
            content_format: original.content_format,
        },
        &expected_digest,
        &expected_updated_at,
    )?;
    assert!(
        matches!(stale, OptimisticUpdate::Conflict(prompt) if prompt.content == "First writer")
    );
    assert_eq!(store.read_prompt(&original.id)?.content, "First writer");
    Ok(())
}

#[test]
fn stale_context_document_update_returns_current_document_without_overwriting_it()
-> Result<(), Box<dyn std::error::Error>> {
    let root = tempdir()?;
    let mut store = LibraryStore::open(root.path())?;
    let collection = store.create_context_collection(
        "Engineering standards".into(),
        "Reusable review guidance.".into(),
        None,
    )?;
    let original = store.create_context_document(
        &collection.id,
        "review.md".into(),
        "Review".into(),
        "Review rules.".into(),
        ContentFormat::Markdown,
        "Original".into(),
    )?;
    let first = store.update_context_document_if(
        &original.id,
        original.relative_path.to_string(),
        original.name.to_string(),
        original.description.clone(),
        original.content_format,
        "First writer".into(),
        original.digest.as_str(),
        &original.updated_at,
    )?;
    assert!(
        matches!(first, OptimisticUpdate::Updated(document) if document.body == "First writer")
    );

    let stale = store.update_context_document_if(
        &original.id,
        original.relative_path.into_string(),
        original.name.into_string(),
        original.description,
        original.content_format,
        "Stale writer".into(),
        original.digest.as_str(),
        &original.updated_at,
    )?;
    assert!(
        matches!(stale, OptimisticUpdate::Conflict(document) if document.body == "First writer")
    );
    assert_eq!(
        store.read_context_document(&original.id)?.body,
        "First writer"
    );
    Ok(())
}
