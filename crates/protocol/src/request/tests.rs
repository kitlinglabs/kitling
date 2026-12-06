use domain::errors::ValidationError;
use domain::identifiers::ContextCollectionId;
use proptest::option;
use proptest::prelude::*;

use super::*;

const DIGEST: &str = "sha256:0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";
const CREATED: &str = "2026-12-01T00:00:00Z";
const UPDATED: &str = "2026-12-02T00:00:00Z";

/// What a patch leaves out is the current value, never an empty one and never another field's:
/// every current value differs from the others and from any patched one.
fn current_prompt() -> Result<Prompt, ValidationError> {
    Prompt::try_new(
        "prompt-1".to_owned(),
        "Current name".to_owned(),
        "current-name".to_owned(),
        "Current description".to_owned(),
        ContentFormat::Markdown,
        "Current content".to_owned(),
        DIGEST.to_owned(),
        CREATED.to_owned(),
        UPDATED.to_owned(),
    )
}

fn current_collection() -> Result<ContextCollection, ValidationError> {
    ContextCollection::try_new(
        ContextCollectionId::try_new("collection-1")?,
        "Current title".to_owned(),
        "current-title".to_owned(),
        "Current description".to_owned(),
        None,
        Vec::new(),
        Vec::new(),
        CREATED.to_owned(),
        UPDATED.to_owned(),
    )
}

fn current_document() -> Result<ContextDocument, ValidationError> {
    ContextDocument::try_new(
        domain::identifiers::ContextDocumentId::try_new("document-1")?,
        ContextCollectionId::try_new("collection-1")?,
        "notes/current.md".to_owned(),
        "Current name".to_owned(),
        "Current description".to_owned(),
        ContentFormat::Markdown,
        "Current body".to_owned(),
        DIGEST.to_owned(),
        CREATED.to_owned(),
        UPDATED.to_owned(),
    )
}

/// A patched value; the empty text is one too.
fn patched() -> impl Strategy<Value = Option<String>> {
    option::of("[a-z/.]{0,8}")
}

fn formats() -> impl Strategy<Value = Option<ContentFormat>> {
    option::of(prop_oneof![
        Just(ContentFormat::Markdown),
        Just(ContentFormat::PlainText)
    ])
}

fn preconditions() -> impl Strategy<Value = ContentPrecondition> {
    ("sha256:[0-9a-f]{64}", "[ -~]{1,30}")
        .prop_map(|(digest, updated_at)| ContentPrecondition { digest, updated_at })
}

fn or_current(patched: Option<&String>, current: &str) -> String {
    patched.map_or_else(|| current.to_owned(), Clone::clone)
}

proptest! {
    #[test]
    fn a_prompt_patch_changes_only_what_it_names(
        name in patched(),
        description in patched(),
        content in patched(),
        content_format in formats(),
        expected in option::of(preconditions()),
        proposal in option::of(option::of("[a-z]{1,8}")),
    ) {
        let current = current_prompt()?;
        let patch = PromptPatch {
            id: current.id.clone(),
            name: name.clone(),
            description: description.clone(),
            content: content.clone(),
            content_format,
            expected: expected.clone(),
            via: proposal.clone().map_or(PatchVia::Update, |proposal_id| PatchVia::Proposal {
                proposal_id,
            }),
        };
        let name = or_current(name.as_ref(), "Current name");
        let description = or_current(description.as_ref(), "Current description");
        let content = or_current(content.as_ref(), "Current content");
        let content_format = content_format.unwrap_or(ContentFormat::Markdown);
        let expected = expected.unwrap_or_else(|| ContentPrecondition {
            digest: DIGEST.to_owned(),
            updated_at: UPDATED.to_owned(),
        });
        let mutation = match proposal {
            None => PromptMutation::Update {
                input: UpdatePromptInput {
                    id: current.id.clone(),
                    name,
                    description,
                    content,
                    content_format,
                },
                expected,
            },
            Some(proposal_id) => PromptMutation::Propose {
                proposal: ProposedPrompt {
                    prompt: Some("prompt-1".to_owned()),
                    name,
                    description,
                    content,
                    content_format,
                },
                if_match: Some(format!("{}@{}", expected.digest, expected.updated_at)),
                proposal_id,
            },
        };
        prop_assert_eq!(patch.into_mutation(&current), mutation);
    }

    #[test]
    fn a_context_patch_changes_only_what_it_names(
        title in patched(),
        description in patched(),
        project in prop_oneof![
            Just(ProjectChange::Keep),
            Just(ProjectChange::Clear),
            "[a-z]{1,8}".prop_map(ProjectChange::Set),
        ],
        expected_updated_at in "[ -~]{1,30}",
    ) {
        let current = current_collection()?;
        let patch = ContextPatch {
            id: "collection-1".to_owned(),
            title: title.clone(),
            description: description.clone(),
            project: project.clone(),
            expected_updated_at: expected_updated_at.clone(),
        };
        prop_assert_eq!(
            patch.into_mutation(&current),
            ContextMutation::UpdateCollection {
                id: "collection-1".to_owned(),
                title: or_current(title.as_ref(), "Current title"),
                description: or_current(description.as_ref(), "Current description"),
                project_id: project,
                expected_updated_at,
            }
        );
    }

    #[test]
    fn a_context_document_patch_changes_only_what_it_names(
        relative_path in patched(),
        name in patched(),
        description in patched(),
        content_format in formats(),
        body in patched(),
        expected in preconditions(),
    ) {
        let current = current_document()?;
        let patch = ContextDocumentPatch {
            id: "document-1".to_owned(),
            relative_path: relative_path.clone(),
            name: name.clone(),
            description: description.clone(),
            content_format,
            body: body.clone(),
            expected: expected.clone(),
        };
        prop_assert_eq!(
            patch.into_mutation(&current),
            ContextMutation::UpdateDocument {
                id: "document-1".to_owned(),
                relative_path: or_current(relative_path.as_ref(), "notes/current.md"),
                name: or_current(name.as_ref(), "Current name"),
                description: or_current(description.as_ref(), "Current description"),
                content_format: content_format.unwrap_or(ContentFormat::Markdown),
                body: or_current(body.as_ref(), "Current body"),
                expected,
            }
        );
    }

    #[test]
    fn a_content_etag_reads_back_as_its_precondition(expected in preconditions()) {
        let etag = content_etag(&expected.digest, &expected.updated_at);
        prop_assert_eq!(parse_content_etag(&etag), Ok(expected));
    }

    #[test]
    fn a_resource_etag_reads_back_as_its_precondition(
        head in "[a-z0-9-]{1,32}",
        digest in "sha256:[0-9a-f]{64}",
    ) {
        let authored = AuthoredDigest::try_new(digest.clone())?;
        prop_assert_eq!(
            parse_resource_etag(&resource_etag(&authored)),
            Ok(Precondition::Authored(authored))
        );
        let head_id = RevisionId::try_new(head.clone())?;
        prop_assert_eq!(parse_resource_etag(&head), Ok(Precondition::Head(head_id.clone())));
        prop_assert_eq!(
            parse_resource_etag(&format!("{head}@{digest}")),
            Ok(Precondition::HeadAndBundle {
                head: head_id,
                bundle_digest: BundleDigest::try_new(digest)?,
            })
        );
    }
}

#[test]
fn a_content_etag_names_both_a_digest_and_a_time() {
    for etag in ["", "@", "digest", "digest@", "@2026-12-02T00:00:00Z"] {
        assert_eq!(
            parse_content_etag(etag),
            Err(ErrorBody::usage(
                "invalid if_match: expected <digest>@<updated_at>"
            )),
            "{etag:?}"
        );
    }
}
