//! The Setup toasts: a save before Setup is confirmed says it reaches no harness yet, and a harness
//! found after Setup is offered the Library once.

use desktop_app::preference_writer::{SetupPreferenceChange, change_setup, load_setup};
use desktop_app::setup_stage::SetupStage::{Delivering, LibraryOnly, NotSetUp};
use desktop_app::supervisor::ApplicationSupervisor;
use domain::harness::HarnessId::{self, ClaudeCode, Codex, Cursor, Gemini};
use engine::harness_catalog::{DeviceHarnessState, HarnessConfigurationReadModel};
use gpui::{Entity, TestAppContext, VisualTestContext};
use gpui_base::test_support::{ElementSnapshot, snapshots};

use super::*;
use crate::test_harness::{root_shell_window, settle};

#[test]
fn harnesses_are_offered_only_once_setup_is_confirmed() {
    for ((stage, detected, enabled, offered), expected) in [
        ((NotSetUp, vec![ClaudeCode, Cursor], vec![], vec![]), vec![]),
        (
            (LibraryOnly, vec![Cursor, ClaudeCode], vec![], vec![]),
            vec![ClaudeCode, Cursor],
        ),
        (
            (
                Delivering,
                vec![ClaudeCode, Cursor],
                vec![ClaudeCode],
                vec![],
            ),
            vec![Cursor],
        ),
        (
            (Delivering, vec![Codex, Gemini], vec![], vec![Codex]),
            vec![],
        ),
    ] {
        assert_eq!(
            offer_now(stage, &detected, &enabled, &offered),
            expected,
            "{stage:?}, detected {detected:?}, enabled {enabled:?}, offered {offered:?}"
        );
    }
    assert_eq!(found_title(&[ClaudeCode]), "Claude Code found");
    assert_eq!(
        found_title(&[ClaudeCode, Cursor]),
        "Claude Code and Cursor found"
    );
}

fn shown(cx: &mut VisualTestContext) -> Vec<ElementSnapshot> {
    settle(cx);
    cx.update(|window, cx| {
        _ = window.draw(cx);
        snapshots(window)
    })
}

fn count(nodes: &[ElementSnapshot], label: &str) -> usize {
    nodes
        .iter()
        .filter(|node| node.label() == Some(label))
        .count()
}

fn click(label: &str, cx: &mut VisualTestContext) {
    let nodes = shown(cx);
    let node = nodes
        .iter()
        .find(|node| node.label() == Some(label))
        .unwrap_or_else(|| panic!("no {label}"));
    cx.simulate_click(node.bounds().center(), gpui::Modifiers::default());
    settle(cx);
    // The toast slides out before it closes.
    cx.executor()
        .advance_clock(std::time::Duration::from_secs(1));
    settle(cx);
}

/// Saves the harness choice and waits for it to apply.
fn choose(confirmed: bool, enabled: &[HarnessId], cx: &mut VisualTestContext) {
    cx.update(|_, cx| {
        drop(change_setup(
            SetupPreferenceChange::Harnesses {
                confirmed,
                enabled_mask: engine::harness_catalog::harnesses_to_mask(enabled.iter().copied()),
                offered_mask: 0,
            },
            cx,
        ));
    });
    settle(cx);
}

/// A window whose detection finds Claude Code, its Setup still unconfirmed.
fn claude_code_found(
    cx: &mut TestAppContext,
) -> (
    Entity<KitlingDesktop>,
    desktop_app::supervisor::SupervisorHandle,
    &mut VisualTestContext,
) {
    let handle = cx.update(|app| {
        ApplicationSupervisor::install_for_test(app);
        app.global::<ApplicationSupervisor>().handle()
    });
    cx.run_until_parked();
    handle.set_harness_detector_for_test(|host| HarnessConfigurationReadModel {
        confirmed: host.is_confirmed(),
        harnesses: vec![DeviceHarnessState {
            harness: ClaudeCode,
            detected: true,
            enabled: false,
            active: false,
            folder: None,
            folder_from_env: None,
        }],
    });
    let (shell, cx) = root_shell_window(cx);
    cx.update(|window, cx| {
        crate::shell::editor_lifecycle::register_window(&shell, window, cx);
        handle.detect_harnesses_for_test(cx);
    });
    settle(cx);
    (shell, handle, cx)
}

const TITLE: &str = "Claude Code found";

#[gpui::test]
fn a_found_harness_is_offered_once_setup_is_confirmed(cx: &mut TestAppContext) {
    let (_, handle, cx) = claude_code_found(cx);
    assert_eq!(count(&shown(cx), TITLE), 0, "Setup shows it before then");
    choose(true, &[], cx);
    let nodes = shown(cx);
    assert_eq!(count(&nodes, TITLE), 1);
    assert_eq!(count(&nodes, DELIVER), 1);
    assert_eq!(count(&nodes, NOT_NOW), 1);
    cx.update(|_, cx| handle.detect_harnesses_for_test(cx));
    assert_eq!(count(&shown(cx), TITLE), 1, "never stacked");
}

#[gpui::test]
fn deliver_turns_the_found_harness_on(cx: &mut TestAppContext) {
    let (_, _, cx) = claude_code_found(cx);
    choose(true, &[Cursor], cx);
    click(DELIVER, cx);
    let saved = cx.update(|_, cx| load_setup(cx).0);
    assert!(saved.harness_configuration_confirmed);
    assert_eq!(
        engine::harness_catalog::harnesses_from_mask(saved.enabled_harnesses_mask),
        [ClaudeCode, Cursor]
    );
    assert_eq!(saved.offered_harnesses(), [ClaudeCode]);
    assert_eq!(count(&shown(cx), TITLE), 0);
}

#[gpui::test]
fn not_now_is_not_asked_again(cx: &mut TestAppContext) {
    let (_, handle, cx) = claude_code_found(cx);
    choose(true, &[], cx);
    click(NOT_NOW, cx);
    let saved = cx.update(|_, cx| load_setup(cx).0);
    assert_eq!(saved.offered_harnesses(), [ClaudeCode]);
    assert_eq!(saved.enabled_harnesses_mask, 0);
    cx.update(|_, cx| handle.detect_harnesses_for_test(cx));
    assert_eq!(count(&shown(cx), TITLE), 0);
}

#[gpui::test]
fn a_save_before_setup_says_it_reaches_no_harness(cx: &mut TestAppContext) {
    let (shell, _, cx) = claude_code_found(cx);
    cx.update(|window, cx| {
        show_not_delivered(window, cx);
        show_not_delivered(window, cx);
    });
    let nodes = shown(cx);
    assert_eq!(count(&nodes, SAVED_TO_LIBRARY), 1, "never stacked");
    let toast = nodes
        .iter()
        .find(|node| node.label() == Some(SAVED_TO_LIBRARY))
        .unwrap_or_else(|| panic!("no toast"));
    assert_eq!(toast.description(), Some(NOT_DELIVERED_YET));
    let finish = nodes
        .iter()
        .filter(|node| node.label() == Some(FINISH_SETUP))
        .find(|node| {
            node.path()
                .last()
                .is_some_and(|id| *id == gpui::ElementId::from("not-delivered-finish-setup"))
        })
        .unwrap_or_else(|| panic!("no Finish setup in the toast"));
    cx.simulate_click(finish.bounds().center(), gpui::Modifiers::default());
    settle(cx);
    cx.executor()
        .advance_clock(std::time::Duration::from_secs(1));
    settle(cx);
    assert_eq!(
        shell.read_with(cx, KitlingDesktop::route),
        desktop_app::navigation::Route::Setup
    );
    assert_eq!(count(&shown(cx), SAVED_TO_LIBRARY), 0);

    choose(true, &[], cx);
    cx.update(show_not_delivered);
    assert_eq!(count(&shown(cx), SAVED_TO_LIBRARY), 0, "Library only");
}

#[gpui::test]
fn the_offer_waits_while_setup_shows(cx: &mut TestAppContext) {
    let (shell, _, cx) = claude_code_found(cx);
    choose(true, &[], cx);
    assert_eq!(count(&shown(cx), TITLE), 1);
    shell.update_in(cx, |shell, window, cx| {
        shell.show_setup(&crate::actions::ShowSetup, window, cx);
    });
    settle(cx);
    // The toast slides out before it closes.
    cx.executor()
        .advance_clock(std::time::Duration::from_secs(1));
    settle(cx);
    assert_eq!(count(&shown(cx), TITLE), 0, "Setup shows it itself");
    shell.update_in(cx, |shell, window, cx| {
        shell.show_skills(&crate::actions::ShowSkills, window, cx);
    });
    settle(cx);
    assert_eq!(count(&shown(cx), TITLE), 1, "hiding it answered nothing");
}

/// The toast's action is reachable from the page with Tab (WCAG 2.1.1).
#[gpui::test]
fn tab_reaches_the_toasts_action(cx: &mut TestAppContext) {
    let (_, _, cx) = claude_code_found(cx);
    choose(true, &[], cx);
    let deliver_focused = |cx: &mut VisualTestContext| {
        shown(cx)
            .iter()
            .any(|node| node.label() == Some(DELIVER) && node.focused() == Some(true))
    };
    let mut reached = false;
    for _ in 0..80 {
        cx.simulate_keystrokes("tab");
        settle(cx);
        if deliver_focused(cx) {
            reached = true;
            break;
        }
    }
    assert!(reached, "Tab never reached Deliver");
}

/// The label of the node at the centre of the one `label` names, found as the platform finds the
/// element under the pointer: the last child in tree order whose bounds hold the point.
fn found_at_the_centre_of(label: &str, cx: &mut VisualTestContext) -> Option<String> {
    cx.update(|window, cx| {
        window.force_a11y_active_for_tests(true);
        window.draw(cx).clear(cx);
        let tree = window
            .last_a11y_tree()
            .unwrap_or_else(|| panic!("no accessibility tree"));
        let node = |id| {
            tree.nodes
                .iter()
                .find(|(node, _)| *node == id)
                .map(|(_, node)| node)
        };
        let bounds = tree
            .nodes
            .iter()
            .find(|(_, node)| node.label() == Some(label))
            .and_then(|(_, node)| node.bounds())
            .unwrap_or_else(|| panic!("no node named {label}"));
        let (x, y) = (
            f64::midpoint(bounds.x0, bounds.x1),
            f64::midpoint(bounds.y0, bounds.y1),
        );
        let mut found = None;
        // Each node before its children, the last child first: the first hit with none deeper.
        let root = tree.tree.as_ref().map(|tree| tree.root)?;
        let mut stack = vec![(root, false)];
        while let Some((id, visited)) = stack.pop() {
            let Some(at) = node(id) else { continue };
            if visited {
                if at
                    .bounds()
                    .is_some_and(|it| it.x0 <= x && x < it.x1 && it.y0 <= y && y < it.y1)
                {
                    found = Some(format!("{:?} {:?}", at.role(), at.label()));
                    break;
                }
                continue;
            }
            stack.push((id, true));
            stack.extend(at.children().iter().map(|child| (*child, false)));
        }
        found
    })
}

/// A toast's button and a dialog's field are what assistive technology finds where they are
/// drawn, not the page behind.
#[gpui::test]
fn overlays_are_found_above_the_page(cx: &mut TestAppContext) {
    let (shell, _, cx) = claude_code_found(cx);
    choose(true, &[], cx);
    assert_eq!(
        found_at_the_centre_of(DELIVER, cx).as_deref(),
        Some("Button Some(\"Deliver\")")
    );
    shell.update_in(cx, |shell, window, cx| shell.open_global_search(window, cx));
    settle(cx);
    assert_eq!(
        found_at_the_centre_of("Search Library", cx).as_deref(),
        Some("TextInput Some(\"Search Library\")")
    );
}
