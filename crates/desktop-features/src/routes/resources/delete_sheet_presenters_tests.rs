use super::*;
use domain::identifiers::ProjectId;
use domain::resource::Scope;

const HOME: Option<&str> = Some("/Users/ada");

fn project(id: &str, name: &str) -> Project {
    Project {
        id: id.to_owned(),
        name: name.to_owned(),
        path: format!("/work/{name}"),
        resource_ids: Vec::new(),
    }
}

fn copy(path: &str, harnesses: &[HarnessId], projects: &[&str]) -> DeletionArtifactPlan {
    DeletionArtifactPlan {
        artifact_id: path.to_owned(),
        display_path: path.to_owned(),
        harnesses: harnesses.to_vec(),
        scopes: vec![if projects.is_empty() {
            Scope::User
        } else {
            Scope::Project
        }],
        installation_ids: vec![format!("installation:{path}")],
        source_ids: Vec::new(),
        source_paths: Vec::new(),
        source_aliases: Vec::new(),
        project_ids: projects
            .iter()
            .map(|id| ProjectId::try_new(*id).unwrap_or_else(|error| panic!("{error}")))
            .collect(),
        state: DeletionArtifactState::Clean,
        reason: None,
        expected_fingerprint: Some("fingerprint".to_owned()),
    }
}

fn changed(mut artifact: DeletionArtifactPlan) -> DeletionArtifactPlan {
    artifact.state = DeletionArtifactState::Modified;
    artifact.reason = Some(DeletionBlock::ChangedInHarness);
    artifact
}

fn plan(artifacts: Vec<DeletionArtifactPlan>) -> ResourceDeletionPlan {
    ResourceDeletionPlan {
        resource_id: desktop_app::test_id("resource"),
        precondition: domain::lineage::Precondition::HeadAndBundle {
            head: desktop_app::test_id("head"),
            bundle_digest: desktop_app::test_id("digest"),
        },
        artifacts,
        linked_aliases: Vec::new(),
        created_at_ms: 1,
    }
}

fn skill(name: &str, artifacts: Vec<DeletionArtifactPlan>) -> SheetMember {
    SheetMember {
        name: name.to_owned(),
        kind: ResourceKind::Skill,
        review: MemberReview::Planned(plan(artifacts)),
    }
}

fn sentence(body: &SheetBody) -> &str {
    match body {
        SheetBody::Ready { sentence, .. } => sentence,
        other => panic!("not read yet: {other:?}"),
    }
}

/// A Resource in no harness is removed from the Library alone, with no folders.
#[test]
fn installed_nowhere_removes_it_from_the_library_alone() {
    let members = [skill("Code Review", Vec::new())];
    let body = sheet_body(&members, &[], HOME);
    assert_eq!(
        body,
        SheetBody::Ready {
            sentence: "Removes it from your Library. This can’t be undone.".to_owned(),
            member_lines: Vec::new(),
            blocking: Vec::new(),
            folders: Vec::new(),
        }
    );
    assert_eq!(delete_title(&members), "Delete Code Review everywhere?");
    assert_eq!(
        sheet_action(&members),
        SheetAction::Delete {
            label: "Delete skill".to_owned(),
            enabled: true
        }
    );
}

/// One harness's copy is named in the sentence and shown inline as a `~` path.
#[test]
fn one_harness_names_it_and_its_folder() {
    let members = [skill(
        "Code Review",
        vec![copy(
            "/Users/ada/.claude/skills/code-review",
            &[HarnessId::ClaudeCode],
            &[],
        )],
    )];
    let body = sheet_body(&members, &[], HOME);
    assert_eq!(
        sentence(&body),
        "Removes it from your Library and Claude Code. This can’t be undone."
    );
    let SheetBody::Ready { folders, .. } = body else {
        unreachable!()
    };
    assert_eq!(
        folders,
        [FolderRow {
            path: "~/.claude/skills/code-review".to_owned(),
            full_path: "/Users/ada/.claude/skills/code-review".to_owned(),
            detail: "Claude Code".to_owned(),
            reason: None,
        }]
    );
}

/// Harnesses come in spec order and Projects are counted; each folder names its Project, and a
/// copy already missing removes nothing.
#[test]
fn harnesses_and_projects_are_named_and_counted() {
    let mut missing = copy(
        "/Users/ada/.cursor/skills/code-review",
        &[HarnessId::Cursor],
        &[],
    );
    missing.state = DeletionArtifactState::Missing;
    let members = [skill(
        "Code Review",
        vec![
            copy(
                "/Users/ada/.agents/skills/code-review",
                &[HarnessId::Codex],
                &[],
            ),
            copy(
                "/work/app/.claude/skills/code-review",
                &[HarnessId::ClaudeCode],
                &["app"],
            ),
            copy(
                "/work/web/.claude/skills/code-review",
                &[HarnessId::ClaudeCode],
                &["web"],
            ),
            missing,
        ],
    )];
    let projects = [project("app", "comfy-app"), project("web", "web")];
    let body = sheet_body(&members, &projects, HOME);
    assert_eq!(
        sentence(&body),
        "Removes it from your Library, Claude Code, Codex and 2 projects. This can’t be undone."
    );
    let SheetBody::Ready { folders, .. } = body else {
        unreachable!()
    };
    assert_eq!(
        folders
            .iter()
            .map(|row| row.detail.as_str())
            .collect::<Vec<_>>(),
        ["Codex", "Claude Code · comfy-app", "Claude Code · web"]
    );
    assert_eq!(show_folders(folders.len()), "Show 3 folders");
}

fn blocked(mut artifact: DeletionArtifactPlan) -> DeletionArtifactPlan {
    artifact.state = DeletionArtifactState::Blocked;
    artifact.reason = Some(DeletionBlock::OutsideAllowedRoots);
    artifact
}

/// A changed copy doesn't stop the delete: the sentence says it goes to the Trash, its row sits
/// first saying so, and the button is Delete everywhere.
#[test]
fn a_changed_copy_goes_to_the_trash() {
    let members = [skill(
        "Code Review",
        vec![
            copy(
                "/Users/ada/.claude/skills/code-review",
                &[HarnessId::ClaudeCode],
                &[],
            ),
            changed(copy(
                "/Users/ada/.codex/skills/code-review",
                &[HarnessId::Codex],
                &[],
            )),
        ],
    )];
    let body = sheet_body(&members, &[], HOME);
    assert_eq!(
        sentence(&body),
        "Removes it from your Library, Claude Code and Codex. The copy changed in Codex goes to \
         the Trash; the rest can’t be undone."
    );
    let SheetBody::Ready {
        blocking, folders, ..
    } = body
    else {
        unreachable!()
    };
    assert_eq!(
        blocking
            .iter()
            .map(|row| (row.path.as_str(), row.reason.as_deref()))
            .collect::<Vec<_>>(),
        [(
            "~/.codex/skills/code-review",
            Some("Changed in Codex · goes to the Trash")
        )]
    );
    assert_eq!(folders.len(), 1, "the clean copy is still listed");
    assert_eq!(
        sheet_action(&members),
        SheetAction::Delete {
            label: "Delete everywhere".to_owned(),
            enabled: true
        }
    );
}

/// Several changed copies are counted in the sentence.
#[test]
fn several_changed_copies_go_to_the_trash() {
    let members = [skill(
        "X",
        vec![
            changed(copy("/Users/ada/.codex/skills/x", &[HarnessId::Codex], &[])),
            changed(copy(
                "/Users/ada/.claude/skills/x",
                &[HarnessId::ClaudeCode],
                &[],
            )),
        ],
    )];
    assert_eq!(
        sentence(&sheet_body(&members, &[], HOME)),
        "Removes it from your Library, Claude Code and Codex. The 2 copies changed in Claude \
         Code and Codex go to the Trash; the rest can’t be undone."
    );
}

/// A changed copy beside a blocked one still can't go: Check again.
#[test]
fn a_changed_and_a_blocked_copy_still_block() {
    let members = [skill(
        "X",
        vec![
            changed(copy("/Users/ada/.codex/skills/x", &[HarnessId::Codex], &[])),
            blocked(copy(
                "/Users/ada/.claude/skills/x",
                &[HarnessId::ClaudeCode],
                &[],
            )),
        ],
    )];
    assert!(sentence(&sheet_body(&members, &[], HOME)).starts_with("Can’t delete it yet: "));
    assert_eq!(members[0].deletable_plan(), None);
    assert_eq!(sheet_action(&members), SheetAction::CheckAgain);
}

/// Each other reason reads as its own clause.
#[test]
fn every_block_reads_as_a_clause() {
    let cases = [
        (
            DeletionBlock::OutsideAllowedRoots,
            "Can’t delete it yet: 1 copy is outside the folders Kitling can delete from.",
        ),
        (
            DeletionBlock::EscapesProject,
            "Can’t delete it yet: 1 copy is reached through a link out of its project.",
        ),
        (
            DeletionBlock::BadLink,
            "Can’t delete it yet: the link to 1 copy changed.",
        ),
        (
            DeletionBlock::CantInspect,
            "Can’t delete it yet: 1 copy couldn’t be read.",
        ),
    ];
    for (reason, expected) in cases {
        let mut blocked = copy("/Users/ada/.claude/skills/x", &[HarnessId::ClaudeCode], &[]);
        blocked.state = DeletionArtifactState::Blocked;
        blocked.reason = Some(reason);
        let members = [skill("X", vec![blocked])];
        assert_eq!(sentence(&sheet_body(&members, &[], HOME)), expected);
    }
}

/// In bulk a member with only changed copies goes too, saying so; a blocked member gets one
/// line, and the button counts only the rest.
#[test]
fn bulk_counts_the_rest_and_names_a_blocked_member() {
    let members = [
        skill(
            "Code Review",
            vec![changed(copy(
                "/Users/ada/.codex/skills/code-review",
                &[HarnessId::Codex],
                &[],
            ))],
        ),
        skill(
            "Test Plan",
            vec![copy(
                "/Users/ada/.claude/skills/test-plan",
                &[HarnessId::ClaudeCode],
                &[],
            )],
        ),
        skill(
            "Lint",
            vec![blocked(copy(
                "/Users/ada/.cursor/skills/lint",
                &[HarnessId::Cursor],
                &[],
            ))],
        ),
        skill("Commit Message", Vec::new()),
    ];
    assert_eq!(delete_title(&members), "Delete 4 skills everywhere?");
    let body = sheet_body(&members, &[], HOME);
    let SheetBody::Ready {
        sentence,
        member_lines,
        folders,
        ..
    } = body
    else {
        panic!("not read yet");
    };
    assert_eq!(
        sentence,
        "Removes them from your Library, Claude Code and Codex. The copy changed in Codex goes \
         to the Trash; the rest can’t be undone."
    );
    assert_eq!(
        member_lines,
        [
            "Code Review: the copy changed in Codex goes to the Trash.",
            "Lint can’t be deleted yet: outside the folders Kitling can delete from."
        ]
    );
    assert_eq!(folders.len(), 2);
    assert_eq!(
        sheet_action(&members),
        SheetAction::Delete {
            label: "Delete 3 skills".to_owned(),
            enabled: true
        }
    );
}

/// Mixed kinds are resources; a plan still on its way disables Delete and shows the spinner.
#[test]
fn mixed_kinds_are_resources_and_loading_waits() {
    let mut agent = skill("Planner", Vec::new());
    agent.kind = ResourceKind::Agent;
    let mut loading = skill("Test Plan", Vec::new());
    loading.review = MemberReview::Loading;
    let members = [skill("Code Review", Vec::new()), agent, loading];
    assert_eq!(delete_title(&members), "Delete 3 resources everywhere?");
    assert_eq!(sheet_body(&members, &[], HOME), SheetBody::Loading);
    assert_eq!(
        sheet_action(&members),
        SheetAction::Delete {
            label: "Delete 2 resources".to_owned(),
            enabled: false
        }
    );
}

/// Every copy in one Project: the harnesses are said to be in it, by name.
#[test]
fn copies_only_in_one_project_name_it() {
    let members = [skill(
        "deploy",
        vec![copy(
            "/Users/ada/comfy-app/.claude/skills/deploy",
            &[HarnessId::ClaudeCode],
            &["app"],
        )],
    )];
    let projects = [project("app", "comfy-app")];
    assert_eq!(
        sentence(&sheet_body(&members, &projects, HOME)),
        "Removes it from your Library and Claude Code in comfy-app. This can’t be undone."
    );
}

/// Every copy in Projects, two of them: the harnesses are said to be in them, counted.
#[test]
fn copies_only_in_two_projects_count_them() {
    let members = [skill(
        "deploy",
        vec![
            copy(
                "/work/app/.claude/skills/deploy",
                &[HarnessId::ClaudeCode],
                &["app"],
            ),
            copy(
                "/work/web/.codex/skills/deploy",
                &[HarnessId::Codex],
                &["web"],
            ),
        ],
    )];
    let projects = [project("app", "comfy-app"), project("web", "web")];
    assert_eq!(
        sentence(&sheet_body(&members, &projects, HOME)),
        "Removes it from your Library and from Claude Code and Codex in 2 projects. This \
         can’t be undone."
    );
}

/// Two blocking copies each keep their reason.
#[test]
fn several_blocking_rows_each_say_why() {
    let mut unreadable = copy("/Users/ada/.cursor/skills/x", &[HarnessId::Cursor], &[]);
    unreadable.state = DeletionArtifactState::Blocked;
    unreadable.reason = Some(DeletionBlock::CantInspect);
    let members = [skill(
        "X",
        vec![
            changed(copy("/Users/ada/.codex/skills/x", &[HarnessId::Codex], &[])),
            unreadable,
        ],
    )];
    let SheetBody::Ready { blocking, .. } = sheet_body(&members, &[], HOME) else {
        panic!("not read yet");
    };
    assert_eq!(
        blocking
            .iter()
            .map(|row| row.reason.as_deref())
            .collect::<Vec<_>>(),
        [Some("Changed in Codex"), Some("Couldn’t be read")]
    );
}
