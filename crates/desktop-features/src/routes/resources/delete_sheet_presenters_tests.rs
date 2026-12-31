use super::*;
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
        links: Vec::new(),
        plugin_loads: Vec::new(),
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

#[test]
fn a_delete_says_how_many_places_it_left() {
    assert_eq!(
        [0, 1, 2].map(|copies| deleted_notice("Review", copies)),
        [
            "Deleted Review",
            "Deleted Review from 1 location in your AI harnesses",
            "Deleted Review from 2 locations in your AI harnesses",
        ]
    );
}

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

fn loaded_from(harness: HarnessId, plugin: &str) -> PluginLoad {
    PluginLoad {
        harness,
        plugin: plugin.to_owned(),
        plugin_id: Some(format!("{plugin}@market")),
        switch: None,
        from: None,
        unconfirmed: false,
    }
}

fn loaded_skill(
    name: &str,
    artifacts: Vec<DeletionArtifactPlan>,
    loads: Vec<PluginLoad>,
) -> SheetMember {
    let mut plan = plan(artifacts);
    plan.plugin_loads = loads;
    SheetMember {
        name: name.to_owned(),
        kind: ResourceKind::Skill,
        review: MemberReview::Planned(plan),
    }
}

#[test]
fn a_harness_loading_it_from_a_plugin_is_said_to_still_load_it() {
    let members = [loaded_skill(
        "m01-ownership",
        vec![copy(
            "/Users/ada/.agents/skills/m01-ownership",
            &[HarnessId::Codex],
            &[],
        )],
        vec![loaded_from(HarnessId::ClaudeCode, "rust-skills")],
    )];
    assert_eq!(
        sentence(&sheet_body(&members, &[], HOME)),
        "Removes it from your Library and Codex. This can’t be undone. \
         Claude Code still loads it from the rust-skills plugin."
    );
}

#[test]
fn a_bulk_delete_counts_the_ones_a_plugin_still_loads() {
    let members = [
        loaded_skill(
            "m01-ownership",
            Vec::new(),
            vec![
                loaded_from(HarnessId::ClaudeCode, "rust-skills"),
                loaded_from(HarnessId::Codex, "rust-skills"),
            ],
        ),
        loaded_skill(
            "pdf",
            Vec::new(),
            vec![loaded_from(HarnessId::Codex, "documents")],
        ),
        skill("Code Review", Vec::new()),
    ];
    assert_eq!(
        sentence(&sheet_body(&members, &[], HOME)),
        "Removes them from your Library. This can’t be undone. \
         Claude Code and Codex still load 2 of them from the rust-skills and documents plugins."
    );
}

#[test]
fn nothing_is_said_when_no_plugin_loads_it() {
    assert_eq!(plugin_loads_sentence(&[&[], &[]], true), None);
}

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
        ["Codex", "Claude Code in comfy-app", "Claude Code in web"]
    );
    assert_eq!(show_locations(folders.len()), "Show 3 locations");
}

#[test]
fn a_link_is_a_location_beside_its_copy_in_the_sheet_and_the_notice() {
    let mut plan = plan(vec![
        copy(
            "/Users/ada/.agents/skills/review",
            &[HarnessId::ClaudeCode, HarnessId::Codex],
            &[],
        ),
        copy(
            "/Users/ada/.cursor/skills/review",
            &[HarnessId::Cursor],
            &[],
        ),
    ]);
    plan.links.push(engine::insights::deletion::DeletedLink {
        display_path: "/Users/ada/.claude/skills/review".to_owned(),
        harnesses: vec![HarnessId::ClaudeCode],
        project_ids: Vec::new(),
    });
    let left = plan.location_count();
    let members = [SheetMember {
        name: "Review".to_owned(),
        kind: ResourceKind::Skill,
        review: MemberReview::Planned(plan),
    }];
    let SheetBody::Ready { folders, .. } = sheet_body(&members, &[], HOME) else {
        unreachable!()
    };
    assert_eq!(
        folders
            .iter()
            .map(|row| (row.path.as_str(), row.detail.as_str()))
            .collect::<Vec<_>>(),
        [
            ("~/.agents/skills/review", "Claude Code, Codex"),
            ("~/.claude/skills/review", "Link for Claude Code"),
            ("~/.cursor/skills/review", "Cursor"),
        ]
    );
    assert_eq!(
        folders.len(),
        left,
        "the notice counts what the sheet lists"
    );
}

fn blocked(mut artifact: DeletionArtifactPlan) -> DeletionArtifactPlan {
    artifact.state = DeletionArtifactState::Blocked;
    artifact.reason = Some(DeletionBlock::OutsideAllowedRoots);
    artifact
}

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
            Some("Changed in Codex, goes to the Trash")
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

#[test]
fn a_plugin_is_offered_for_uninstall_once_and_only_when_its_command_can_run() {
    let mut cursor = loaded_from(HarnessId::Cursor, "pstack");
    cursor.plugin_id = Some("pstack@cursor-public".into());
    let mut unplain = loaded_from(HarnessId::ClaudeCode, "odd");
    unplain.plugin_id = Some("--all@x".into());
    let mut project = loaded_from(HarnessId::Codex, "documents");
    project.plugin_id = None;
    let members = [
        loaded_skill(
            "m01-ownership",
            Vec::new(),
            vec![loaded_from(HarnessId::ClaudeCode, "rust-skills"), cursor],
        ),
        loaded_skill(
            "m02-resource",
            Vec::new(),
            vec![
                loaded_from(HarnessId::ClaudeCode, "rust-skills"),
                unplain,
                project,
            ],
        ),
    ];
    assert_eq!(
        uninstall_offers(&members),
        [UninstallOffer {
            harness: HarnessId::ClaudeCode,
            plugin: "rust-skills".into(),
            plugin_id: "rust-skills@market".into(),
            also: Vec::new(),
        }]
    );
}

fn switchable(plugin: &str, skill: &str, off: bool) -> PluginLoad {
    PluginLoad {
        switch: Some(engine::read_models::SkillSwitch {
            name: format!("{plugin}:{skill}"),
            off,
        }),
        ..loaded_from(HarnessId::Codex, plugin)
    }
}

#[test]
fn a_harness_that_turns_one_skill_off_stops_loading_it_and_needs_no_uninstall() {
    let members = [
        loaded_skill(
            "m01-ownership",
            Vec::new(),
            vec![
                loaded_from(HarnessId::ClaudeCode, "rust-skills"),
                switchable("rust-skills", "m01-ownership", false),
            ],
        ),
        loaded_skill(
            "orchestrate",
            Vec::new(),
            vec![switchable("agent-router", "orchestrate", true)],
        ),
    ];
    assert_eq!(
        sentence(&sheet_body(&members, &[], HOME)),
        "Removes them from your Library. This can’t be undone. \
         Codex stops loading 1 of them from the rust-skills plugin; the plugin’s other skills \
         stay on. Claude Code still loads 1 of them from the rust-skills plugin."
    );
    assert_eq!(
        uninstall_offers(&members),
        [UninstallOffer {
            harness: HarnessId::ClaudeCode,
            plugin: "rust-skills".into(),
            plugin_id: "rust-skills@market".into(),
            also: Vec::new(),
        }]
    );
    let loads = members
        .iter()
        .filter_map(SheetMember::deletable_plan)
        .flat_map(|plan| plan.plugin_loads.iter())
        .collect::<Vec<_>>();
    let names = |enabled| {
        skill_switches(loads.iter().copied(), enabled)
            .into_iter()
            .map(|switch| (switch.harness, switch.name, switch.enabled))
            .collect::<Vec<_>>()
    };
    assert_eq!(
        names(false),
        [(
            HarnessId::Codex,
            "rust-skills:m01-ownership".to_owned(),
            false
        )],
        "Delete and Turn off turn off only what Codex loads"
    );
    assert_eq!(
        names(true),
        [(
            HarnessId::Codex,
            "agent-router:orchestrate".to_owned(),
            true
        )],
        "Turn on turns on only what Codex turns off"
    );

    let unplain = loaded_skill("x", Vec::new(), vec![switchable("rust skills", "x", false)]);
    assert_eq!(
        sentence(&sheet_body(&[unplain], &[], HOME)),
        "Removes it from your Library. This can’t be undone. \
         Codex still loads it from the rust skills plugin."
    );
}

#[test]
fn a_failed_switch_says_what_the_harness_still_does() {
    let mut switch = SkillSwitchRequest {
        harness: HarnessId::Codex,
        plugin: "rust-skills".into(),
        name: "rust-skills:m01-ownership".into(),
        enabled: false,
    };
    assert_eq!(
        skill_switch_failed(&switch, "the codex command was not found"),
        "Codex still loads m01-ownership from the rust-skills plugin: the codex command was not \
         found"
    );
    switch.enabled = true;
    assert_eq!(
        skill_switch_failed(&switch, ""),
        "Couldn’t turn m01-ownership back on in Codex’s rust-skills plugin."
    );
}

#[test]
fn gemini_turns_an_extension_skill_off_by_its_bare_name() {
    let load = PluginLoad {
        harness: HarnessId::Gemini,
        plugin: "acme".into(),
        plugin_id: Some("acme@gemini-extensions".into()),
        switch: Some(engine::read_models::SkillSwitch {
            name: "release-notes".into(),
            off: false,
        }),
        from: None,
        unconfirmed: false,
    };
    assert_eq!(
        plugin_switch_sentence(&[std::slice::from_ref(&load)], false).as_deref(),
        Some(
            "Gemini CLI stops loading it from the acme plugin; the plugin’s other skills stay on."
        )
    );
    assert_eq!(
        plugin_loads_sentence(&[std::slice::from_ref(&load)], false),
        None
    );
    assert_eq!(
        skill_switches([&load], false)
            .into_iter()
            .map(|switch| switch.name)
            .collect::<Vec<_>>(),
        ["release-notes"]
    );
}

#[test]
fn a_claude_code_plugin_cursor_loads_is_offered_once_as_claude_codes() {
    let in_cursor = PluginLoad {
        from: Some(HarnessId::ClaudeCode),
        ..loaded_from(HarnessId::Cursor, "rust-skills")
    };
    let members = [loaded_skill(
        "m01-ownership",
        Vec::new(),
        vec![
            loaded_from(HarnessId::ClaudeCode, "rust-skills"),
            in_cursor.clone(),
        ],
    )];
    let offers = uninstall_offers(&members);
    assert_eq!(
        offers,
        [UninstallOffer {
            harness: HarnessId::ClaudeCode,
            plugin: "rust-skills".into(),
            plugin_id: "rust-skills@market".into(),
            also: vec![HarnessId::Cursor],
        }]
    );
    assert_eq!(
        offers[0].label(),
        "Also uninstall rust-skills from Claude Code (Cursor stops loading it too)"
    );
    assert_eq!(
        uninstall_offers(&[loaded_skill("m01-ownership", Vec::new(), vec![in_cursor])])[0].harness,
        HarnessId::ClaudeCode,
        "Claude Code's own command, though only Cursor is active"
    );
}

#[test]
fn amp_is_told_to_stop_loading_a_claude_code_plugin_skill() {
    let in_amp = PluginLoad {
        from: Some(HarnessId::ClaudeCode),
        switch: Some(engine::read_models::SkillSwitch {
            name: "m01-ownership".into(),
            off: false,
        }),
        ..loaded_from(HarnessId::Amp, "rust-skills")
    };
    let loads = [in_amp];
    assert_eq!(
        plugin_switch_sentence(&[&loads], false).as_deref(),
        Some(
            "Amp stops loading it from the rust-skills plugin; the plugin’s other skills stay on."
        )
    );
    assert_eq!(plugin_loads_sentence(&[&loads], false), None);
    assert_eq!(
        skill_switches(&loads, false),
        [SkillSwitchRequest {
            harness: HarnessId::Amp,
            plugin: "rust-skills".into(),
            name: "m01-ownership".into(),
            enabled: false,
        }]
    );
    assert!(
        uninstall_offers(&[loaded_skill("m01-ownership", Vec::new(), loads.to_vec())]).is_empty()
    );
}

#[test]
fn a_cursor_marketplace_plugin_is_said_to_maybe_load_it() {
    let maybe = PluginLoad {
        unconfirmed: true,
        plugin_id: None,
        ..loaded_from(HarnessId::Cursor, "pstack")
    };
    let loads = [maybe];
    assert_eq!(
        plugin_maybe_sentence(&[&loads], false).as_deref(),
        Some(
            "Cursor may still load a skill with its name from the pstack plugin; only Cursor’s \
             Plugins settings can uninstall it."
        )
    );
    assert_eq!(plugin_loads_sentence(&[&loads], false), None);
    assert!(
        uninstall_offers(&[loaded_skill(
            "create-verification-skill",
            Vec::new(),
            loads.to_vec()
        )])
        .is_empty()
    );
    let confirmed = [loaded_from(HarnessId::ClaudeCode, "rust-skills")];
    assert_eq!(plugin_maybe_sentence(&[&confirmed], false), None);
}
