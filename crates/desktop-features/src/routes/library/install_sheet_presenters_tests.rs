use super::*;

/// A permission row stays within eight words however many fields or tools it names; the
/// sentence is kept when it fits.
#[test]
fn permission_rows_stay_within_eight_words() {
    use engine::install_preview::Permission;
    let ask = |fields: &[(&str, &str)]| {
        PermissionsAsk::Fields(
            fields
                .iter()
                .map(|(field, value)| Permission {
                    field: (*field).to_owned(),
                    value: (*value).to_owned(),
                    entries: vec![(*value).to_owned()],
                })
                .collect(),
        )
    };
    assert_eq!(
        permission_label(None, &ask(&[("allowed-tools", "Bash(git push:*)")])),
        "Runs Bash(git push:*) without asking"
    );
    assert_eq!(
        permission_label(Some("agents/openai.yaml"), &ask(&[("model", "gpt-5")])),
        "agents/openai.yaml · Uses the gpt-5 model"
    );
    for (file, fields) in [
        (
            None,
            vec![(
                "allowed-tools",
                "Bash(git push:*), Read, Write, Edit, WebFetch, Grep",
            )],
        ),
        (
            Some("agents/openai.yaml"),
            vec![
                ("allowed-tools", "Bash(git push:*)"),
                ("model", "opus"),
                ("hooks", "PreToolUse and PostToolUse"),
            ],
        ),
        (
            None,
            vec![(
                "permissionMode",
                "bypass permissions entirely for all tools",
            )],
        ),
    ] {
        let label = permission_label(file, &ask(&fields));
        let words = label.split_whitespace().filter(|word| *word != "·").count();
        assert!(words <= 8, "{label}");
    }
    assert_eq!(
        permission_label(
            None,
            &ask(&[
                ("allowed-tools", "Bash(git push:*)"),
                ("model", "opus"),
                ("hooks", "PreToolUse"),
            ])
        ),
        "Runs Bash(git push:*) without asking · 2 more"
    );
}
use domain::{identifiers::BundleDigest, resource::ResourceKind, trust::TrustFlagKind};
use engine::install_preview::Permission;

fn preview(flags: Vec<TrustFlag>) -> InstallPreview {
    InstallPreview {
        address: "/skills/release\u{202E}notes".into(),
        commit: None,
        kind: ResourceKind::Skill,
        name: "release\u{200B}notes".into(),
        description: "Writes notes.".into(),
        name_taken: false,
        linkable: None,
        replaceable: None,
        same_files: false,
        keep_both_slug: None,
        bundle_digest: BundleDigest::try_new(format!("sha256:{}", "0".repeat(64)))
            .unwrap_or_else(|error| panic!("digest: {error}")),
        files: vec![PreviewFile {
            path: "scripts/x.sh".into(),
            size: 20,
            executable: true,
            digest: "d1".into(),
        }],
        skipped: Vec::new(),
        targets: Vec::new(),
        project_name: None,
        project_id: None,
        flags,
        decisions: Vec::new(),
        licence: None,
    }
}

/// Install copy names what the files can do, quotes values, and never reassures.
#[test]
fn install_copy_never_reassures_and_shows_hidden_characters() {
    let flag = TrustFlag {
        kind: TrustFlagKind::Executable,
        path: "scripts/x.sh".into(),
        line: None,
        detail: None,
    };
    let clean = preview(Vec::new());
    let flagged = preview(vec![flag.clone()]);
    let subject = SheetSubject::Install(Box::new(clean.clone()));
    let tools = PermissionsAsk::Fields(vec![Permission {
        field: "allowed-tools".into(),
        value: "Bash(*)".into(),
        entries: vec!["Bash(*)".into()],
    }]);
    let lines = [
        sheet_title(Some(&subject)),
        source_line(&subject),
        details_label(&flagged, false),
        honesty_line(&clean),
        honesty_line(&flagged),
        flag_line(&flag),
        file_line(&clean.files[0]),
        permission_sentence(&tools),
        permission_sentence(&PermissionsAsk::Unreadable),
        harnesses_can_run(1).unwrap_or_default().to_owned(),
        harnesses_can_run(2).unwrap_or_default().to_owned(),
        INSTALL_FAILED.to_owned(),
        SOURCE_CHANGED.to_owned(),
        PROJECT_UNTRUSTED_LINE.to_owned(),
        REQUEST_SCOPE_LINE.to_owned(),
    ];
    for line in &lines {
        let lower = line.to_lowercase();
        for word in ["safe", "verified", "no issues"] {
            assert!(!lower.contains(word), "{line}");
        }
    }
    assert_eq!(
        sheet_title(Some(&subject)),
        format!("Install {}", visible_text(&clean.name))
    );
    assert!(source_line(&subject).contains("⟦U+202E⟧"));
    assert_eq!(
        honesty_line(&clean),
        "No licence · No flags. Flags are hints. Read what you install."
    );
    assert_eq!(details_label(&flagged, false), "Show details · 1 flag");
    assert_eq!(
        file_line(&clean.files[0]),
        "scripts/x.sh · 20 bytes · Executable"
    );
    assert_eq!(permission_sentence(&tools), "Runs Bash(*) without asking");
}

/// A folder not read yet is named in the title, and a read that failed never shows the
/// engine's text.
#[test]
fn an_unread_folder_is_named_and_says_why_it_failed() {
    use desktop_app::catalog::ReadFailure;
    let folder = SheetSource::Folder("/skills/release-notes".into());
    assert_eq!(unread_title(&folder), "Install release-notes");
    assert_eq!(
        read_failure_line(&folder, &ReadFailure::Failed("io error: denied".into())),
        "Couldn't read release-notes",
        "engine text never shows"
    );
    assert_eq!(
        read_failure_line(&folder, &ReadFailure::NeedsGit),
        NEEDS_GIT
    );
}

#[test]
fn the_line_under_the_title_says_where() {
    use domain::harness::HarnessId;
    assert_eq!(
        adds_line(&[HarnessId::ClaudeCode, HarnessId::Codex]),
        "Adds to Claude Code and Codex"
    );
    assert_eq!(adds_line(&[HarnessId::Codex]), "Adds to Codex");
    assert_eq!(adds_line(&[]), LIBRARY_ONLY);
}

/// The footer counts what is left to answer.
#[test]
fn the_footer_counts_what_is_left() {
    assert_eq!(unanswered_line(1), "1 question left");
    assert_eq!(unanswered_line(3), "3 questions left");
    assert_eq!(harnesses_can_run(0), None);
}

/// The header names where the install lands: the Project, or all projects; a refusal no
/// retry can change is named in plain words.
#[test]
fn the_header_names_the_project_and_refusals_are_plain() {
    let mut into = preview(Vec::new());
    assert_eq!(
        install_place(&SheetSubject::Install(Box::new(into.clone()))).as_deref(),
        Some(ALL_PROJECTS)
    );
    into.project_name = Some("comfy\u{200B}-app".into());
    assert_eq!(
        install_place(&SheetSubject::Install(Box::new(into))).as_deref(),
        Some("comfy⟦U+200B⟧-app"),
        "a hidden character is shown, never kept"
    );
    assert_eq!(
        install_refusal("project_untrusted: trust this project before installing into it"),
        Some(PROJECT_UNTRUSTED_LINE)
    );
    assert_eq!(
        install_refusal("request_scope: a command-line request installs where it was filed"),
        Some(REQUEST_SCOPE_LINE)
    );
    assert_eq!(install_refusal("disk full"), None);
}

/// A replaced skill's copy that could not move is named, from the preview's members, with its
/// harness and why, from the backend's typed detail; any other conflict says nothing here.
#[test]
fn a_changed_copy_names_the_skill_and_its_harness() {
    use engine::install_preview::{CopyChange, copy_changed_detail};
    let resource_id = domain::identifiers::ResourceId::try_new("resource-1")
        .unwrap_or_else(|error| panic!("{error}"));
    let detail = |change| {
        format!(
            "SQLite authoring failed: {}",
            copy_changed_detail(domain::harness::HarnessId::ClaudeCode, &resource_id, change)
        )
    };
    let names = [(resource_id.clone(), "review".to_owned())];
    assert_eq!(
        copy_changed_line(&detail(CopyChange::Edited), &names).as_deref(),
        Some("A copy of review in Claude Code changed while moving. Nothing installed.")
    );
    assert_eq!(
        copy_changed_line(&detail(CopyChange::Managed), &names).as_deref(),
        Some("Claude Code manages its copy of review, so it can't move. Nothing installed.")
    );
    assert_eq!(
        copy_changed_line(&detail(CopyChange::Edited), &[]).as_deref(),
        Some("A copy of a skill in Claude Code changed while moving. Nothing installed.")
    );
    assert_eq!(
        copy_changed_line("source changed since it was read", &names),
        None
    );
}

/// A behaviour flag reads "label · path:line · detail"; the detail is untrusted text from the
/// file, shown with hidden characters made visible.
#[test]
fn behaviour_flags_read_as_label_path_and_detail() {
    let settings = TrustFlag {
        kind: TrustFlagKind::EditsAgentSettings,
        path: "SKILL.md".into(),
        line: Some(10),
        detail: Some("~/.claude/settings.json".into()),
    };
    assert_eq!(
        flag_line(&settings),
        "Changes agent settings · SKILL.md:10 · ~/.claude/settings.json"
    );
    let link = TrustFlag {
        kind: TrustFlagKind::SuspiciousUrl,
        path: "SKILL.md".into(),
        line: Some(7),
        detail: Some("bit.ly\u{202E}".into()),
    };
    assert_eq!(
        flag_line(&link),
        "Unusual link · SKILL.md:7 · bit.ly⟦U+202E⟧"
    );
}

/// A zip is named by its file while it opens, by its stem in the title, and by "From" once
/// read.
#[test]
fn an_opened_zip_is_named_by_its_file() {
    let zip = SheetSource::Archive {
        path: "/Users/ada/Downloads/Code Review.zip".into(),
    };
    assert_eq!(install_loading(&zip), "Opening Code Review.zip");
    assert_eq!(unread_title(&zip), "Install Code Review");
    assert_eq!(archive_line("Code Review.zip"), "From Code Review.zip");
    assert_eq!(
        name_taken_line("Code Review"),
        "You already have a skill named Code Review."
    );
}

/// Each refused zip says what was wrong and what to do.
#[test]
fn a_refused_zip_says_why() {
    use harnesses::skill_archive::SkillArchiveRefusal as Refusal;
    for (refusal, line) in [
        (
            Refusal::SeveralFolders { count: 2 },
            "This zip holds 2 skill folders. Open a zip with one skill.",
        ),
        (
            Refusal::OutsideFolder {
                path: "../notes.md".into(),
            },
            "This zip has a file outside its folder (../notes.md), so Kitling didn't open it.",
        ),
        (
            Refusal::TooLarge {
                limit_bytes: 50 * 1024 * 1024,
            },
            "This zip is larger than 50 MB, Kitling's limit for one skill.",
        ),
        (
            Refusal::TooManyFiles { limit: 1000 },
            "This zip holds more than 1,000 files, Kitling's limit for one skill.",
        ),
        (
            Refusal::FileTooLarge {
                path: "code-review/video.mp4".into(),
                limit_bytes: 10 * 1024 * 1024,
            },
            "This zip has a file larger than 10 MB (code-review/video.mp4), so Kitling didn't \
             open it.",
        ),
        (
            Refusal::Link {
                path: "code-review/secrets".into(),
            },
            "This zip has a link (code-review/secrets), so Kitling didn't open it.",
        ),
        (
            Refusal::NamesCollide {
                first: "s/Notes.md".into(),
                second: "s/notes.md".into(),
            },
            "This zip has two files that would be one on this Mac (s/Notes.md and s/notes.md), \
             so Kitling didn't open it.",
        ),
        (
            Refusal::UnsafeName {
                path: "s\\x".into(),
            },
            "This zip has a file name Kitling can't use (s\\x), so it didn't open it.",
        ),
        (
            Refusal::NotAZip,
            "This file isn't a zip. Open a .zip that holds one skill.",
        ),
        (
            Refusal::Damaged,
            "This zip is damaged, so Kitling didn't open it.",
        ),
    ] {
        assert_eq!(archive_refusal_line(&refusal), line);
    }
}

/// Keep both names the slug the import derives; Replace yours names what stops it.
#[test]
fn a_taken_name_says_what_each_answer_does() {
    use domain::harness::HarnessId;
    use engine::install_preview::NotReplaceable;
    assert_eq!(keep_both_line("code-review-2"), "Adds it as code-review-2.");
    assert_eq!(
        replace_unavailable_line("Code Review", NotReplaceable::EditedIn(HarnessId::Codex)),
        "Your Code Review was changed in Codex, so it can't be replaced here."
    );
    assert_eq!(
        replace_unavailable_line("Code Review", NotReplaceable::OutOfReach(HarnessId::Cursor)),
        "Kitling can't change your Code Review in Cursor, so it can't be replaced here."
    );
}
