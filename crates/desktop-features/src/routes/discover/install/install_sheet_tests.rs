use super::*;
use domain::{harness::HarnessId, resource::ResourceKind, trust::ApprovalKind};
use engine::install_preview::{Permission, PermissionsAsk, PreviewTarget};
use gpui::{AppContext as _, TestAppContext};

fn digest(fill: &str) -> BundleDigest {
    BundleDigest::try_new(format!("sha256:{}", fill.repeat(64)))
        .unwrap_or_else(|error| panic!("digest: {error}"))
}

pub(crate) fn preview() -> InstallPreview {
    InstallPreview {
        address: "/skills/release-notes".into(),
        commit: None,
        kind: ResourceKind::Skill,
        name: "release-notes".into(),
        description: "Writes notes.".into(),
        name_taken: false,
        linkable: None,
        replaceable: None,
        same_files: false,
        keep_both_slug: None,
        bundle_digest: digest("0"),
        files: Vec::new(),
        skipped: Vec::new(),
        targets: vec![PreviewTarget {
            target_id: "cursor:user:user".into(),
            harness: HarnessId::Cursor,
            label: "Cursor (User)".into(),
            reads_folder_of: None,
        }],
        project_name: None,
        project_id: None,
        flags: Vec::new(),
        decisions: vec![InstallDecision {
            path: "SKILL.md".into(),
            digest: "d2".into(),
            permissions: Some(PermissionsAsk::Fields(vec![Permission {
                field: "allowed-tools".into(),
                value: "Bash(*)".into(),
                entries: vec!["Bash(*)".into()],
            }])),
        }],
        licence: None,
    }
}

pub(crate) fn question(kind: ApprovalKind) -> FileApproval {
    FileApproval {
        path: "SKILL.md".into(),
        digest: "d2".into(),
        kind,
    }
}

fn folder() -> SheetSource {
    SheetSource::Folder("/skills/release-notes".into())
}

#[gpui::test]
fn declining_a_files_permissions_installs_bound_to_the_preview(cx: &mut TestAppContext) {
    let sheet = cx.new(|_| InstallSheet::default());
    sheet.update(cx, |sheet, cx| {
        let read = sheet.begin_loading(folder(), None, cx);
        sheet.receive(
            &read,
            Ok(Ok(SheetSubject::Install(Box::new(preview())))),
            cx,
        );
        assert_eq!(sheet.unanswered(), 1);
        assert!(sheet.begin_confirm(cx).is_none(), "nothing is preselected");
        sheet.set_answer(
            question(ApprovalKind::Permissions),
            InstallAnswer::DontAllow,
            cx,
        );
        sheet.toggle_target("cursor:user:user", cx);
        let Some(SheetConfirm::Install { path, reviewed, .. }) = sheet.begin_confirm(cx) else {
            panic!("every question is answered");
        };
        assert_eq!(path, "/skills/release-notes");
        assert!(reviewed.allowed.is_empty());
        assert_eq!(reviewed.declined, vec![question(ApprovalKind::Permissions)]);
        assert_eq!(
            reviewed.excluded_target_ids,
            vec!["cursor:user:user".to_owned()]
        );
        sheet.close(cx);
        assert!(sheet.is_shown(), "a decision in flight cannot be closed");
        let place = InstallPlace::Project("project-1".into());
        assert!(sheet.choose_place(place.clone(), cx).is_none());
        assert_eq!(sheet.chosen_place(), None, "it installs where it said");
        assert!(sheet.read_again(cx).is_none());
        assert!(matches!(sheet.phase(), InstallPhase::Busy(_)));
        sheet.confirm_failed(cx);
        assert!(matches!(
            sheet.phase(),
            InstallPhase::Ready {
                outcome: ConfirmOutcome::Failed,
                ..
            }
        ));
        assert_eq!(sheet.unanswered(), 0, "answers survive a failed install");
        assert!(sheet.choose_place(place, cx).is_some());
        sheet.confirm_failed(cx);
        assert!(
            matches!(sheet.phase(), InstallPhase::Loading(_)),
            "only the install that runs can end"
        );
    });
}

#[gpui::test]
fn closing_stops_the_read_in_flight_and_retry_reads_with_a_new_flag(cx: &mut TestAppContext) {
    let sheet = cx.new(|_| InstallSheet::default());
    sheet.update(cx, |sheet, cx| {
        let first = sheet.begin_loading(folder(), None, cx);
        let second = sheet.begin_loading(folder(), None, cx);
        assert!(first.is_cancelled(), "a new read stops the old one");
        assert!(!second.is_cancelled());
        sheet.close(cx);
        assert!(second.is_cancelled(), "Escape stops the fetch");
    });
}

#[gpui::test]
fn only_the_current_read_fills_the_sheet(cx: &mut TestAppContext) {
    let sheet = cx.new(|_| InstallSheet::default());
    sheet.update(cx, |sheet, cx| {
        let stopped = sheet.begin_loading(folder(), None, cx);
        sheet.close(cx);
        let read = sheet.begin_loading(folder(), None, cx);
        sheet.receive(&stopped, Err(ReadFailure::Offline), cx);
        assert!(matches!(sheet.phase(), InstallPhase::Loading(_)));
        let retried = sheet.begin_loading(folder(), None, cx);
        sheet.receive(&read, Err(ReadFailure::Offline), cx);
        assert!(matches!(sheet.phase(), InstallPhase::Loading(_)));
        sheet.receive(
            &retried,
            Ok(Ok(SheetSubject::Install(Box::new(preview())))),
            cx,
        );
        assert!(matches!(
            sheet.phase(),
            InstallPhase::Ready {
                outcome: ConfirmOutcome::Clean,
                ..
            }
        ));
    });
}

#[gpui::test]
fn a_conflict_reads_again_and_says_the_source_changed(cx: &mut TestAppContext) {
    let sheet = cx.new(|_| InstallSheet::default());
    sheet.update(cx, |sheet, cx| {
        let read = sheet.begin_loading(folder(), None, cx);
        let subject = SheetSubject::Install(Box::new(preview()));
        sheet.receive(&read, Ok(Ok(subject.clone())), cx);
        sheet.set_answer(
            question(ApprovalKind::Permissions),
            InstallAnswer::Allow,
            cx,
        );
        assert!(sheet.begin_confirm(cx).is_some());
        let Some((_, again)) = sheet.source_changed_since_review(cx) else {
            panic!("the folder is read again");
        };
        assert!(!sheet.source_changed(), "said once the files show");
        sheet.receive(&again, Ok(Ok(subject)), cx);
        assert!(sheet.source_changed());
        sheet.set_answer(
            question(ApprovalKind::Permissions),
            InstallAnswer::Allow,
            cx,
        );
        assert!(sheet.begin_confirm(cx).is_some());
        sheet.confirm_failed(cx);
        assert!(!sheet.source_changed(), "a new attempt starts clean");
    });
}

#[gpui::test]
fn a_command_line_request_binds_to_the_files_it_reviewed(cx: &mut TestAppContext) {
    let sheet = cx.new(|_| InstallSheet::default());
    sheet.update(cx, |sheet, cx| {
        let request = TrustRequestRef {
            id: "proposal-1".into(),
            digest: Some(digest("0")),
            allowed: vec![question(ApprovalKind::Permissions)],
            ..TrustRequestRef::default()
        };
        let read = sheet.begin_loading(folder(), Some(request.clone()), cx);
        sheet.receive(
            &read,
            Ok(Ok(SheetSubject::Install(Box::new(preview())))),
            cx,
        );
        assert!(sheet.can_confirm());
        let Some(SheetConfirm::Install { reviewed, .. }) = sheet.begin_confirm(cx) else {
            panic!("the request's answers are shown");
        };
        assert_eq!(reviewed.request_id.as_deref(), Some("proposal-1"));

        let stale = TrustRequestRef {
            digest: Some(digest("f")),
            ..request
        };
        sheet.finished(cx);
        let read = sheet.begin_loading(folder(), Some(stale), cx);
        sheet.receive(
            &read,
            Ok(Ok(SheetSubject::Install(Box::new(preview())))),
            cx,
        );
        assert!(sheet.request_is_stale());
        assert!(!sheet.can_confirm(), "changed files are never granted");
    });
}

#[gpui::test]
fn nothing_to_install_is_typed_and_has_no_retry(cx: &mut TestAppContext) {
    let sheet = cx.new(|_| InstallSheet::default());
    sheet.update(cx, |sheet, cx| {
        let read = sheet.begin_loading(folder(), None, cx);
        sheet.receive(&read, Ok(Err(InstallRefusal::NothingToInstall)), cx);
        assert_eq!(
            sheet.phase(),
            &InstallPhase::Refused {
                source: folder(),
                refusal: InstallRefusal::NothingToInstall
            }
        );
        assert_eq!(sheet.source(), None, "nothing to read again");
    });
}

#[test]
fn a_target_reading_another_harness_folder_says_so() {
    use crate::routes::discover::install::install_sheet_view::preview_target_label;
    let mut target = preview().targets[0].clone();
    target.label = "Claude Code in kitling".into();
    target.harness = HarnessId::ClaudeCode;
    assert_eq!(preview_target_label(&target), "Claude Code in kitling");
    target.reads_folder_of = Some(HarnessId::Codex);
    assert_eq!(
        preview_target_label(&target),
        "Claude Code in kitling, reads Codex's folder"
    );
}

#[gpui::test]
fn a_refused_install_keeps_its_answers(cx: &mut TestAppContext) {
    let sheet = cx.new(|_| InstallSheet::default());
    sheet.update(cx, |sheet, cx| {
        let read = sheet.begin_loading(folder(), None, cx);
        sheet.receive(
            &read,
            Ok(Ok(SheetSubject::Install(Box::new(preview())))),
            cx,
        );
        sheet.set_answer(
            question(ApprovalKind::Permissions),
            InstallAnswer::DontAllow,
            cx,
        );
        assert!(sheet.can_confirm());
        assert!(sheet.begin_confirm(cx).is_some());
        sheet.confirm_refused("Trust this project first. Nothing changed.", cx);
        assert_eq!(
            sheet.confirm_refusal(),
            Some("Trust this project first. Nothing changed.")
        );
        assert_eq!(
            sheet.answer(&question(ApprovalKind::Permissions)),
            Some(InstallAnswer::DontAllow)
        );
        sheet.begin_confirm(cx);
        assert_eq!(sheet.confirm_refusal(), None, "a new attempt starts clean");
    });
}

fn taken(same_files: bool) -> InstallPreview {
    let mut taken = preview();
    taken.decisions.clear();
    taken.name_taken = true;
    taken.same_files = same_files;
    taken.replaceable = Some(Ok(
        ResourceId::try_new("resource-mine").unwrap_or_else(|error| panic!("{error}"))
    ));
    taken
}

fn shown(sheet: &mut InstallSheet, preview: InstallPreview, cx: &mut Context<InstallSheet>) {
    let read = sheet.begin_loading(folder(), None, cx);
    sheet.receive(&read, Ok(Ok(SheetSubject::Install(Box::new(preview)))), cx);
}

#[gpui::test]
fn a_taken_name_keeps_both_unless_yours_is_replaced(cx: &mut TestAppContext) {
    let sheet = cx.new(|_| InstallSheet::default());
    sheet.update(cx, |sheet, cx| {
        shown(sheet, taken(false), cx);
        assert_eq!(
            sheet.name_clash(),
            Some(NameClash::Taken { replaceable: true })
        );
        assert_eq!(
            sheet.clash_answer(),
            Some(ClashAnswer::KeepBoth),
            "preselected: nothing of theirs changes"
        );
        let Some(SheetConfirm::Install { replace, .. }) = sheet.begin_confirm(cx) else {
            panic!("Keep both installs");
        };
        assert_eq!(replace, None);
        sheet.confirm_failed(cx);
        sheet.set_clash_answer(ClashAnswer::ReplaceYours, cx);
        let Some(SheetConfirm::Install { replace, .. }) = sheet.begin_confirm(cx) else {
            panic!("Replace yours installs");
        };
        assert_eq!(
            replace.as_ref().map(ResourceId::as_str),
            Some("resource-mine")
        );
    });
}

#[gpui::test]
fn replace_yours_needs_a_replaceable_skill(cx: &mut TestAppContext) {
    let sheet = cx.new(|_| InstallSheet::default());
    sheet.update(cx, |sheet, cx| {
        let mut preview = taken(false);
        preview.replaceable = Some(Err(engine::install_preview::NotReplaceable::EditedIn(
            HarnessId::Codex,
        )));
        shown(sheet, preview, cx);
        sheet.set_clash_answer(ClashAnswer::ReplaceYours, cx);
        assert_eq!(sheet.clash_answer(), Some(ClashAnswer::KeepBoth));
        assert!(sheet.can_confirm());
    });
}

#[gpui::test]
fn the_same_files_cannot_be_installed(cx: &mut TestAppContext) {
    let sheet = cx.new(|_| InstallSheet::default());
    sheet.update(cx, |sheet, cx| {
        shown(sheet, taken(true), cx);
        assert_eq!(sheet.name_clash(), Some(NameClash::SameFiles));
        assert_eq!(sheet.unanswered(), 0);
        assert!(!sheet.can_confirm());
        assert!(sheet.begin_confirm(cx).is_none());
    });
}

#[gpui::test]
fn an_opened_zip_lives_as_long_as_its_sheet(cx: &mut TestAppContext) {
    use std::io::Write as _;
    let temp = tempfile::tempdir().unwrap_or_else(|error| panic!("{error}"));
    let archive = temp.path().join("Code Review.zip");
    let mut zip = zip::ZipWriter::new(
        std::fs::File::create(&archive).unwrap_or_else(|error| panic!("{error}")),
    );
    zip.start_file(
        "code-review/SKILL.md",
        zip::write::SimpleFileOptions::default(),
    )
    .unwrap_or_else(|error| panic!("{error}"));
    zip.write_all(b"---\nname: Code Review\n---\n")
        .unwrap_or_else(|error| panic!("{error}"));
    zip.finish().unwrap_or_else(|error| panic!("{error}"));
    let directory = temp.path().join("opened");
    let open = || {
        runtime::opened_archives::open_archive(&directory, &archive)
            .unwrap_or_else(|error| panic!("{error}"))
    };
    let source = SheetSource::Archive {
        path: archive.to_string_lossy().into_owned(),
    };
    let sheet = cx.new(|_| InstallSheet::default());
    sheet.update(cx, |sheet, cx| {
        let stopped = sheet.begin_loading(source.clone(), None, cx);
        let read = sheet.begin_loading(source.clone(), None, cx);
        let late = open();
        let late_folder = late.folder().to_path_buf();
        assert!(!sheet.hold_archive(&stopped, late));
        assert!(!late_folder.exists(), "a stopped read's zip is removed");
        let opened = open();
        let folder = opened.folder().to_path_buf();
        assert!(sheet.hold_archive(&read, opened));
        let mut preview = preview();
        preview.address = folder.to_string_lossy().into_owned();
        sheet.receive(&read, Ok(Ok(SheetSubject::Install(Box::new(preview)))), cx);
        assert_eq!(sheet.archive_name().as_deref(), Some("Code Review.zip"));
        assert_eq!(sheet.source(), Some(source.clone()));
        sheet.close(cx);
        assert!(
            !folder.exists(),
            "closing the sheet removes the unpacked folder"
        );
    });
}
