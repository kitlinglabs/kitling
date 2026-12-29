use super::*;
use gpui::{AppContext as _, TestAppContext};
use harnesses::marketplace_publish::PublishError;
use runtime::marketplace_publish::CandidateReason;

fn skill() -> SharedSkill {
    SharedSkill {
        resource_id: desktop_app::test_id("ui-ux-review"),
        name: "ui-ux-review".into(),
        slug: "ui-ux-review".into(),
    }
}

fn candidate(name: &str, status: CandidateStatus) -> Candidate {
    Candidate {
        path: PathBuf::from("/work").join(name),
        name: name.to_owned(),
        reason: CandidateReason::Published,
        status,
    }
}

fn begin_publish(sheet: &mut ShareSheet, cx: &mut Context<ShareSheet>) -> ShareRequest {
    let (request, _) = sheet
        .begin_publish(cx)
        .unwrap_or_else(|| panic!("a marketplace is selected and nothing is published"));
    request
}

#[test]
fn the_sheet_says_what_happens_in_plain_words() {
    assert_eq!(share_title("ui-ux-review"), "Share ui-ux-review");
    assert_eq!(
        marketplace_title("ui-ux-review"),
        "Add ui-ux-review to a marketplace"
    );
    assert_eq!(add_to("team-plugins"), "Add to team-plugins");
    assert_eq!(files_to_add(1), "1 file to add");
    assert_eq!(files_to_add(3), "3 files to add");
    assert_eq!(files_differ(1), "1 file differs");
    assert_eq!(files_differ(2), "2 files differ");
    assert_eq!(
        changed_title("ui-ux-review", "team-plugins"),
        "ui-ux-review was changed in team-plugins"
    );
    assert_eq!(
        added_line("team-plugins", true),
        "Added to team-plugins. Next, commit and push the change. Anyone who follows \
         team-plugins gets the skill after that."
    );
    assert_eq!(
        added_line("team-plugins", false),
        "team-plugins already has this version. There is nothing new to commit."
    );
    assert_eq!(
        exported_line(Path::new("/Users/me/ui-ux-review.zip")),
        "Saved ui-ux-review.zip."
    );
    assert_eq!(export_file_name("ui-ux-review"), "ui-ux-review.zip");
    assert_eq!(
        with_export_extension(PathBuf::from("/x/copy")),
        PathBuf::from("/x/copy.zip")
    );
    assert_eq!(
        with_export_extension(PathBuf::from("/x/copy.zip")),
        PathBuf::from("/x/copy.zip")
    );
}

#[test]
fn disabled_rows_and_errors_say_why() {
    assert_eq!(disabled_reason(&CandidateStatus::Marketplace), None);
    assert_eq!(disabled_reason(&CandidateStatus::NotAMarketplaceYet), None);
    assert_eq!(
        disabled_reason(&CandidateStatus::HasOtherCode).as_deref(),
        Some(HAS_OTHER_CODE)
    );
    assert_eq!(
        disabled_reason(&CandidateStatus::Unsupported(
            "its plugins are all in other repositories".into()
        ))
        .as_deref(),
        Some("It has a catalog Kitling can't add to: its plugins are all in other repositories.")
    );
    assert_eq!(
        failure_line(
            "team-plugins",
            &PublishFailure::Publish(PublishError::Unsupported("a mix of layouts".into()))
        ),
        "team-plugins has a catalog Kitling can't add to: a mix of layouts."
    );
    assert_eq!(
        failure_line("app", &PublishFailure::HasOtherCode),
        HAS_OTHER_CODE
    );
    assert_eq!(
        failure_line("team-plugins", &PublishFailure::Library("disk full".into())),
        "Couldn't add to team-plugins: disk full."
    );
}

#[gpui::test]
fn candidates_fill_the_sheet_and_select_the_first_that_can_be_chosen(cx: &mut TestAppContext) {
    let sheet = cx.new(|_| ShareSheet::default());
    sheet.update(cx, |sheet, cx| {
        sheet.open(skill(), cx);
        assert_eq!(sheet.title(), "Share ui-ux-review");
        let stale = sheet.show_marketplace(cx);
        let current = sheet.show_marketplace(cx);
        assert_eq!(sheet.title(), "Add ui-ux-review to a marketplace");
        assert_eq!(
            sheet.receive_candidates(stale, Ok(Vec::new()), cx),
            None,
            "a replaced read"
        );
        assert_eq!(
            sheet.marketplace().map(|step| step.candidates.clone()),
            Some(Candidates::Loading)
        );
        let preview = sheet.receive_candidates(
            current,
            Ok(vec![
                candidate("app", CandidateStatus::HasOtherCode),
                candidate("team-plugins", CandidateStatus::Marketplace),
            ]),
            cx,
        );
        assert_eq!(
            preview.map(|(_, path)| path),
            Some(PathBuf::from("/work/team-plugins"))
        );
        let step = sheet.marketplace().cloned().unwrap_or_default();
        assert_eq!(step.selected, Some(1));
        assert_eq!(step.files, FilesPreview::Loading);
        assert_eq!(
            sheet.select(0, cx),
            None,
            "a disabled row is never selected"
        );
        assert_eq!(sheet.marketplace().and_then(|step| step.selected), Some(1));
    });
}

#[gpui::test]
fn a_chosen_folder_joins_the_list_once(cx: &mut TestAppContext) {
    let sheet = cx.new(|_| ShareSheet::default());
    sheet.update(cx, |sheet, cx| {
        let request = sheet.open_marketplace(skill(), cx);
        sheet.receive_candidates(request, Ok(Vec::new()), cx);
        let folder = PathBuf::from("/work/new-plugins");
        let preview = sheet.add_chosen(folder.clone(), CandidateStatus::NotAMarketplaceYet, cx);
        assert_eq!(preview.map(|(_, path)| path), Some(folder.clone()));
        sheet.add_chosen(folder.clone(), CandidateStatus::NotAMarketplaceYet, cx);
        let step = sheet.marketplace().cloned().unwrap_or_default();
        assert_eq!(step.rows().len(), 1);
        assert_eq!(step.rows()[0].destination(), Destination::Chosen(folder));
        assert_eq!(step.selected, Some(0));

        let app = PathBuf::from("/work/app");
        assert_eq!(
            sheet.add_chosen(app, CandidateStatus::HasOtherCode, cx),
            None
        );
        assert_eq!(
            sheet.marketplace().and_then(|step| step.selected),
            None,
            "a folder that can't be chosen is shown, not selected"
        );
    });
}

/// The folder picker can answer before the list does: the folder chosen there stays listed and
/// selected, so Publish never writes to another marketplace.
#[gpui::test]
fn a_folder_chosen_while_the_list_loads_stays_selected(cx: &mut TestAppContext) {
    let chosen = PathBuf::from("/work/new-plugins");
    let listed = || candidate("team-plugins", CandidateStatus::Marketplace);
    let also_chosen = || candidate("new-plugins", CandidateStatus::Marketplace);
    for (answer, rows) in [
        (Ok(vec![listed()]), vec!["team-plugins", "new-plugins"]),
        (
            Ok(vec![listed(), also_chosen()]),
            vec!["team-plugins", "new-plugins"],
        ),
        (Err("disk".to_owned()), vec!["new-plugins"]),
    ] {
        let sheet = cx.new(|_| ShareSheet::default());
        sheet.update(cx, |sheet, cx| {
            let request = sheet.open_marketplace(skill(), cx);
            let preview = sheet.add_chosen(chosen.clone(), CandidateStatus::Marketplace, cx);
            assert_eq!(
                sheet.receive_candidates(request, answer, cx),
                None,
                "the chosen folder's preview is already read"
            );
            let step = sheet.marketplace().cloned().unwrap_or_default();
            assert_eq!(
                step.rows()
                    .iter()
                    .map(|row| row.name.as_str())
                    .collect::<Vec<_>>(),
                rows
            );
            assert_eq!(
                step.selected_row().map(|row| row.path.clone()),
                Some(chosen.clone())
            );
            let (preview, _) = preview.unwrap_or_else(|| panic!("the folder can be chosen"));
            sheet.receive_preview(preview, Ok(vec!["SKILL.md".into()]), cx);
            assert_eq!(
                sheet.marketplace().map(|step| step.files.clone()),
                Some(FilesPreview::Ready(vec!["SKILL.md".into()]))
            );
        });
    }
}

#[gpui::test]
fn a_publish_ends_on_done_or_says_why_in_the_sheet(cx: &mut TestAppContext) {
    let sheet = cx.new(|_| ShareSheet::default());
    sheet.update(cx, |sheet, cx| {
        let request = sheet.open_marketplace(skill(), cx);
        sheet.receive_candidates(
            request,
            Ok(vec![candidate(
                "team-plugins",
                CandidateStatus::Marketplace,
            )]),
            cx,
        );
        let publish = begin_publish(sheet, cx);
        assert!(sheet.begin_publish(cx).is_none(), "one publish at a time");
        sheet.publish_ended(
            publish,
            "team-plugins",
            Err(&PublishFailure::Library("disk full".into())),
            cx,
        );
        let step = sheet.marketplace().cloned().unwrap_or_default();
        assert!(!step.busy);
        assert_eq!(
            step.error.as_deref(),
            Some("Couldn't add to team-plugins: disk full.")
        );
        let publish = begin_publish(sheet, cx);
        sheet.publish_ended(
            publish,
            "team-plugins",
            Err(&PublishFailure::ChangedThere(PathBuf::from("/x"))),
            cx,
        );
        assert_eq!(
            sheet.marketplace().and_then(|step| step.error.clone()),
            None
        );
        let publish = begin_publish(sheet, cx);
        let folder = PathBuf::from("/work/team-plugins/skills/ui-ux-review");
        sheet.publish_ended(publish, "team-plugins", Ok((folder.clone(), true)), cx);
        assert_eq!(
            sheet.step(),
            &ShareStep::Added {
                name: "team-plugins".into(),
                folder,
                wrote_files: true
            }
        );
    });
}

/// The Marketplace step of `sheet`, for `skill`, with one marketplace selected.
fn choose_team_plugins(sheet: &mut ShareSheet, skill: SharedSkill, cx: &mut Context<ShareSheet>) {
    let request = sheet.open_marketplace(skill, cx);
    sheet.receive_candidates(
        request,
        Ok(vec![candidate(
            "team-plugins",
            CandidateStatus::Marketplace,
        )]),
        cx,
    );
}

fn other_skill() -> SharedSkill {
    SharedSkill {
        resource_id: desktop_app::test_id("deploy"),
        name: "deploy".into(),
        slug: "deploy".into(),
    }
}

#[gpui::test]
fn a_publish_is_never_reported_on_the_next_skill_shared(cx: &mut TestAppContext) {
    let sheet = cx.new(|_| ShareSheet::default());
    sheet.update(cx, |sheet, cx| {
        choose_team_plugins(sheet, skill(), cx);
        let publish = begin_publish(sheet, cx);
        sheet.close(cx);
        choose_team_plugins(sheet, other_skill(), cx);
        let shown = sheet.step().clone();

        sheet.publish_ended(
            publish,
            "team-plugins",
            Ok((PathBuf::from("/work/team-plugins"), true)),
            cx,
        );
        assert_eq!(sheet.step(), &shown);
    });
}

#[gpui::test]
fn an_exported_copy_is_never_reported_on_the_next_skill_shared(cx: &mut TestAppContext) {
    let sheet = cx.new(|_| ShareSheet::default());
    sheet.update(cx, |sheet, cx| {
        sheet.open(skill(), cx);
        let export = sheet.begin_export();
        sheet.close(cx);
        sheet.exporting(export, cx);
        assert_eq!(sheet.step(), &ShareStep::Closed);

        sheet.open(other_skill(), cx);
        sheet.exporting(export, cx);
        sheet.export_ended(export, Ok(PathBuf::from("/x/ui-ux-review.zip")), cx);
        assert_eq!(sheet.step(), &ShareStep::Choose);
    });
}
