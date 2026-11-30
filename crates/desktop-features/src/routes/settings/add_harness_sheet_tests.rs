//! The Add a harness sheet reads the skills folder once typing pauses, names each problem under
//! its field when Add harness is pressed, and saves a spec the registry loads.

use std::cell::RefCell;
use std::path::Path;
use std::rc::Rc;

use desktop_ui::rendered_node;
use gpui::{
    AppContext as _, Context, Entity, Subscription, TestAppContext, VisualTestContext, Window,
    prelude::*,
};
use gpui_component::v_flex;
use runtime::custom_harness::CustomHarness;

use super::{AddHarnessEvent, AddHarnessSheet, FOLDER_CHECK_PAUSE};

/// The sheet and its footer, as the dialog shows them, and every harness it saved.
struct Dialog {
    sheet: Entity<AddHarnessSheet>,
    saved: Rc<RefCell<Vec<(CustomHarness, bool)>>>,
    _subscription: Subscription,
}

impl Dialog {
    fn new(home: &Path, directory: &Path, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let (home, directory) = (home.to_path_buf(), directory.to_path_buf());
        let sheet = cx.new(|cx| {
            AddHarnessSheet::new(None, Vec::new(), Some(home), Some(directory), window, cx)
        });
        let saved = Rc::new(RefCell::new(Vec::new()));
        let record = Rc::clone(&saved);
        let subscription = cx.subscribe(&sheet, move |_, _, event: &AddHarnessEvent, _| {
            let AddHarnessEvent::Saved { harness, added } = event;
            record.borrow_mut().push((harness.clone(), *added));
        });
        Self {
            sheet,
            saved,
            _subscription: subscription,
        }
    }
}

impl gpui::Render for Dialog {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        v_flex()
            .size_full()
            .child(self.sheet.clone())
            .child(AddHarnessSheet::footer(&self.sheet, cx))
    }
}

/// A home with `~/.hermes/skills` holding two skill folders, and the folder specs save to.
fn home() -> tempfile::TempDir {
    let home = tempfile::tempdir().unwrap_or_else(|error| panic!("temp home: {error}"));
    for skill in ["notes", "deploy"] {
        let folder = home.path().join(".hermes/skills").join(skill);
        std::fs::create_dir_all(&folder).unwrap_or_else(|error| panic!("{error}"));
        std::fs::write(
            folder.join("SKILL.md"),
            "---\nname: x\ndescription: y\n---\n",
        )
        .unwrap_or_else(|error| panic!("{error}"));
    }
    home
}

fn open<'a>(
    home: &Path,
    cx: &'a mut TestAppContext,
) -> (Entity<Dialog>, &'a mut VisualTestContext) {
    cx.update(gpui_component::init);
    let directory = home.join("support/harnesses");
    let home = home.to_path_buf();
    let (sheet, cx) =
        cx.add_window_view(move |window, cx| Dialog::new(&home, &directory, window, cx));
    draw(cx);
    (sheet, cx)
}

fn draw(cx: &mut VisualTestContext) {
    cx.run_until_parked();
    cx.update(|window, cx| window.draw(cx).clear(cx));
}

/// Types `text` into `field` of the sheet, as a person does.
fn type_into(
    sheet: &Entity<Dialog>,
    field: fn(&AddHarnessSheet) -> &Entity<gpui_component::input::InputState>,
    text: &str,
    cx: &mut VisualTestContext,
) {
    cx.update(|window, cx| {
        let sheet = sheet.read(cx).sheet.clone();
        let input = field(sheet.read(cx)).clone();
        input.update(cx, |input, cx| input.focus(window, cx));
    });
    cx.simulate_input(text);
}

fn label(id: &'static str, cx: &mut VisualTestContext) -> Option<String> {
    cx.update(|window, _| {
        gpui_base::test_support::find(window, &[], &id.into())
            .and_then(|node| node.label().map(ToOwned::to_owned))
    })
}

fn press_add(sheet: &Entity<Dialog>, cx: &mut VisualTestContext) {
    cx.update(|_, cx| {
        let sheet = sheet.read(cx).sheet.clone();
        sheet.update(cx, AddHarnessSheet::save);
    });
    draw(cx);
}

/// Nothing is said while typing; once it pauses, the sheet says what the folder holds.
#[gpui::test]
fn the_folder_is_read_once_typing_pauses(cx: &mut TestAppContext) {
    let home = home();
    let (sheet, cx) = open(home.path(), cx);
    type_into(&sheet, |sheet| &sheet.folder, "~/.hermes/skills", cx);
    cx.update(|window, cx| window.draw(cx).clear(cx));
    assert_eq!(label("add-harness-folder-status", cx), None, "still typing");

    cx.executor().advance_clock(FOLDER_CHECK_PAUSE);
    draw(cx);
    assert_eq!(
        label("add-harness-folder-status", cx).as_deref(),
        Some(
            "Found 2 skills there. Kitling adds them to your Library, then sends your skills there."
        )
    );
}

/// Add harness is never disabled: pressed with no name and a folder outside the home folder,
/// it names both problems under their fields and writes nothing.
#[gpui::test]
fn add_harness_names_each_problem_under_its_field(cx: &mut TestAppContext) {
    let home = home();
    let (sheet, cx) = open(home.path(), cx);
    type_into(&sheet, |sheet| &sheet.folder, "/opt/hermes/skills", cx);
    press_add(&sheet, cx);

    let save = cx.update(|window, _| rendered_node(window, "add-harness-save"));
    assert_ne!(save.disabled(), Some(true), "{save:?}");
    assert_eq!(
        label("add-harness-name-problem", cx).as_deref(),
        Some("Give it a name with a letter or a number.")
    );
    assert_eq!(
        label("add-harness-folder-status", cx).as_deref(),
        Some("Choose a folder in your home folder.")
    );
    assert!(sheet.read_with(cx, |sheet, _| sheet.saved.borrow().is_empty()));
    assert!(!home.path().join("support/harnesses").exists());
}

/// Another harness's folder is refused: that app already gets the skills through it.
#[gpui::test]
fn another_harnesss_folder_is_refused(cx: &mut TestAppContext) {
    let home = home();
    let (sheet, cx) = open(home.path(), cx);
    type_into(&sheet, |sheet| &sheet.name, "Hermes", cx);
    type_into(&sheet, |sheet| &sheet.folder, "~/.agents/skills", cx);
    cx.executor().advance_clock(FOLDER_CHECK_PAUSE);
    draw(cx);
    assert_eq!(
        label("add-harness-folder-status", cx).as_deref(),
        Some("Codex already uses ~/.agents/skills, so this app gets your skills through Codex.")
    );
    press_add(&sheet, cx);
    assert!(sheet.read_with(cx, |sheet, _| sheet.saved.borrow().is_empty()));
}

/// A name and a folder in the home folder save `harnesses/<slug>.toml`, which the footer named
/// before it was saved and the spec loader reads as `custom:<slug>`.
#[gpui::test]
fn add_harness_saves_a_spec_the_registry_loads(cx: &mut TestAppContext) {
    let home = home();
    let (sheet, cx) = open(home.path(), cx);
    type_into(&sheet, |sheet| &sheet.name, "Hermes", cx);
    type_into(&sheet, |sheet| &sheet.folder, "~/.hermes/skills", cx);
    type_into(&sheet, |sheet| &sheet.project, ".hermes/skills", cx);
    draw(cx);
    let saved_as = cx.update(|_, cx| {
        let sheet = sheet.read(cx).sheet.clone();
        sheet.read(cx).saved_as(cx)
    });
    assert_eq!(saved_as.as_deref(), Some("harnesses/hermes.toml"));

    press_add(&sheet, cx);

    let saved = sheet.read_with(cx, |sheet, _| sheet.saved.borrow().clone());
    let [(harness, added)] = saved.as_slice() else {
        panic!("one harness saved: {saved:?}");
    };
    assert!(added);
    assert_eq!(harness.harness.wire_value(), "custom:hermes");
    assert_eq!(harness.draft.skills_folder, "~/.hermes/skills");
    assert_eq!(harness.draft.project_folder, ".hermes/skills");
    let file = home.path().join("support/harnesses/hermes.toml");
    assert_eq!(harness.file, file);
    let loaded = harnesses::spec::load_user_specs(&home.path().join("support/harnesses"));
    assert!(
        loaded
            .specs
            .iter()
            .any(|spec| spec.id == "custom:hermes" && spec.name == "Hermes"),
        "{loaded:?}"
    );
}
