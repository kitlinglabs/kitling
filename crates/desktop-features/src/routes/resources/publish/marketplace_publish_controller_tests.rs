//! Add to a marketplace from the Share sheet ends in the Library's window, whether or not the
//! sheet is still open when the publish answers.

use std::path::{Path, PathBuf};

use crate::routes::resources::publish::share_sheet::SharedSkill;
use crate::shell::desktop_shell::KitlingDesktop;
use crate::shell::sheet_dialogs::Sheet;
use crate::test_harness::{TempLibrary, open_library, settle_library};
use gpui::{AppContext as _, Entity, VisualTestContext};
use runtime::marketplace_publish::CandidateStatus;

/// Opens the Share sheet on `skill` at Add to a marketplace, with `folder` chosen as `status`.
fn share_into(
    view: &Entity<KitlingDesktop>,
    skill: &SharedSkill,
    folder: &Path,
    status: CandidateStatus,
    cx: &mut VisualTestContext,
) {
    view.update_in(cx, |view, window, cx| {
        let publish = view.library.read(cx).publish().clone();
        publish.update(cx, |publish, cx| {
            publish.open_share(skill.clone(), window, cx);
            publish.share_sheet.entity(cx).update(cx, |sheet, cx| {
                let request = sheet.open_marketplace(skill.clone(), cx);
                sheet.receive_candidates(request, Ok(Vec::new()), cx);
                sheet.add_chosen(folder.to_path_buf(), status, cx);
            });
        });
    });
    settle_library(cx);
}

fn skill_file(folder: &Path) -> Option<PathBuf> {
    std::fs::read_dir(folder).ok()?.flatten().find_map(|entry| {
        let path = entry.path();
        if path.is_dir() {
            skill_file(&path)
        } else {
            (path.file_name()? == "SKILL.md").then_some(path)
        }
    })
}

#[gpui::test]
fn a_publish_whose_sheet_closed_still_asks_about_a_skill_changed_there(
    cx: &mut gpui::TestAppContext,
) {
    let library = TempLibrary::new().unwrap_or_else(|error| panic!("{error}"));
    let resource_id = library
        .create_skill("Review", "# Review")
        .unwrap_or_else(|error| panic!("{error}"));
    let marketplace = tempfile::tempdir().unwrap_or_else(|error| panic!("{error}"));
    // A marketplace is named for its folder, reached through a path without links.
    let root = marketplace
        .path()
        .canonicalize()
        .unwrap_or_else(|error| panic!("{error}"))
        .join("team-plugins");
    std::fs::create_dir(&root).unwrap_or_else(|error| panic!("{error}"));
    let (view, cx) = open_library(cx, &library);
    let controller = view.read_with(cx, |view, _| view.library.clone());
    let publish = view.read_with(cx, |view, cx| view.library.read(cx).publish().clone());
    let skill = SharedSkill {
        resource_id,
        name: "Review".to_owned(),
        slug: "review".to_owned(),
    };

    share_into(
        &view,
        &skill,
        &root,
        CandidateStatus::NotAMarketplaceYet,
        cx,
    );
    view.update_in(cx, |_, window, cx| {
        publish.update(cx, |publish, cx| {
            publish.share_publish(window, cx);
        });
    });
    settle_library(cx);
    view.update_in(cx, |_, window, cx| {
        publish.update(cx, |publish, cx| publish.cancel_share(window, cx));
    });
    settle_library(cx);
    let written = skill_file(&root).unwrap_or_else(|| panic!("the Skill was written"));
    std::fs::write(&written, "# Review\n\nChanged in the marketplace.\n")
        .unwrap_or_else(|error| panic!("{error}"));

    share_into(&view, &skill, &root, CandidateStatus::Marketplace, cx);
    let sheet = controller
        .read_with(cx, |library, cx| {
            library
                .sheet_dialogs()
                .read(cx)
                .dialog(Sheet::Share)
                .cloned()
        })
        .unwrap_or_else(|| panic!("the Share sheet is open"));
    cx.cx
        .update_window(sheet.window_handle(), |_, window, cx| {
            publish.update(cx, |publish, cx| publish.share_publish(window, cx));
        })
        .unwrap_or_else(|error| panic!("update the Share sheet: {error}"));
    // Its window closes before the publish answers.
    assert!(cx.cx.update(|app| app.remove_sheet(sheet.window_handle())));
    assert!(
        cx.cx
            .update(|app| !app.windows().contains(&sheet.window_handle())),
        "the sheet's window is gone"
    );
    settle_library(cx);

    assert!(
        controller.read_with(cx, |library, cx| {
            let dialogs = library.sheet_dialogs().read(cx);
            dialogs.dialog(Sheet::Share).is_none() && dialogs.dialog(Sheet::Replace).is_some()
        }),
        "the changed-there dialog did not open after the sheet closed"
    );
}

#[gpui::test]
fn a_publish_leaves_the_rows_of_the_skill_on_screen(cx: &mut gpui::TestAppContext) {
    let library = TempLibrary::new().unwrap_or_else(|error| panic!("{error}"));
    let create = |name: &str| {
        library
            .create_skill(name, "# Skill")
            .unwrap_or_else(|error| panic!("{error}"))
    };
    let (shared, shown) = (create("Review"), create("Deploy"));
    let marketplace = tempfile::tempdir().unwrap_or_else(|error| panic!("{error}"));
    let root = marketplace.path().join("team-plugins");
    std::fs::create_dir(&root).unwrap_or_else(|error| panic!("{error}"));
    let (view, cx) = open_library(cx, &library);
    let publish = view.read_with(cx, |view, cx| view.library.read(cx).publish().clone());
    let skill = SharedSkill {
        resource_id: shared,
        name: "Review".to_owned(),
        slug: "review".to_owned(),
    };
    publish.update(cx, |publish, cx| {
        publish.load_publications(shown.clone(), cx);
    });
    settle_library(cx);

    share_into(
        &view,
        &skill,
        &root,
        CandidateStatus::NotAMarketplaceYet,
        cx,
    );
    view.update_in(cx, |_, window, cx| {
        publish.update(cx, |publish, cx| publish.share_publish(window, cx));
    });
    settle_library(cx);
    assert!(skill_file(&root).is_some(), "the Skill was written");
    assert!(publish.read_with(cx, |publish, cx| {
        publish.publications.read(cx).shows(&shown)
    }));
}
