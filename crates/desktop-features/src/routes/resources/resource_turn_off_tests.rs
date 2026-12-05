use super::*;
use crate::shell::desktop_shell::KitlingDesktop;
use crate::test_harness::{TempLibrary, open_library, settle_library};

/// More Skills than the write lane holds requests, so one write per Resource would refuse some.
const MANY: usize = 40;

fn notice_count(cx: &mut gpui::VisualTestContext) -> usize {
    cx.update(|window, cx| window.notifications(cx).len())
}

fn off_count(library: &TempLibrary, targets: &[TurnOffTarget]) -> usize {
    let store = storage::library_store::LibraryStore::open(library.path())
        .unwrap_or_else(|error| panic!("{error}"));
    targets
        .iter()
        .filter(|target| {
            store
                .is_off(target.resource_id.as_str())
                .unwrap_or_else(|error| panic!("{error}"))
        })
        .count()
}

fn switch_all(
    view: &gpui::Entity<KitlingDesktop>,
    targets: &[TurnOffTarget],
    switch: Switch,
    cx: &mut gpui::VisualTestContext,
) {
    view.update_in(cx, |view, window, cx| {
        view.resource_route.update(cx, |route, cx| {
            route.turn_off_resources(targets.to_vec(), switch, Announce::Always, window, cx);
        });
    });
    settle_library(cx);
}

/// Turn off of more Skills than the write lane holds turns every one off in one write, with one
/// notice; Turn on of them all turns every one on again, with one more.
#[gpui::test]
fn turning_off_many_skills_turns_off_every_one_with_one_notice(cx: &mut gpui::TestAppContext) {
    let library = TempLibrary::new().unwrap_or_else(|error| panic!("{error}"));
    let targets = (0..MANY)
        .map(|index| {
            let name = format!("Skill {index:02}");
            TurnOffTarget {
                resource_id: library
                    .create_skill(&name, &format!("# {name}"))
                    .unwrap_or_else(|error| panic!("{error}")),
                name,
                kind: ResourceKind::Skill,
            }
        })
        .collect::<Vec<_>>();
    let (view, cx) = open_library(cx, &library);

    switch_all(&view, &targets, Switch::Off, cx);
    assert_eq!(off_count(&library, &targets), MANY, "every Skill is off");
    assert_eq!(notice_count(cx), 1, "one notice for the action");

    switch_all(&view, &targets, Switch::On, cx);
    assert_eq!(off_count(&library, &targets), 0, "every Skill is on again");
    assert_eq!(notice_count(cx), 2, "one notice for each action");
    assert!(
        !view.read_with(cx, |view, cx| {
            targets.iter().any(|target| {
                view.library_route
                    .read(cx)
                    .resource_mutation_pending(&target.resource_id)
            })
        }),
        "nothing stays held after the action"
    );
}

/// The label the Library list draws for the row of `name`, now.
fn drawn_row(name: &str, cx: &mut gpui::VisualTestContext) -> Option<String> {
    let lead = format!("{name}, Skill");
    crate::test_harness::drawn_option_labels(cx)
        .into_iter()
        .find(|label| label.starts_with(&lead))
}

/// The frame after Turn off marks the row Off, before the write has run, and only that row;
/// the row stays Off once the write commits.
#[gpui::test]
fn the_list_marks_a_turn_off_before_the_write_commits(cx: &mut gpui::TestAppContext) {
    let library = TempLibrary::new().unwrap_or_else(|error| panic!("{error}"));
    let targets = ["Deploy", "Review"]
        .into_iter()
        .map(|name| TurnOffTarget {
            resource_id: library
                .create_skill(name, &format!("# {name}"))
                .unwrap_or_else(|error| panic!("{error}")),
            name: name.to_owned(),
            kind: ResourceKind::Skill,
        })
        .collect::<Vec<_>>();
    let (view, cx) = open_library(cx, &library);
    // Whether the row of `name` is drawn Off; `None` when it isn't drawn.
    let off = |name: &str, cx: &mut gpui::VisualTestContext| {
        drawn_row(name, cx).map(|label| label.contains(", Off"))
    };
    assert_eq!(off("Review", cx), Some(false));

    view.update_in(cx, |view, window, cx| {
        view.resource_route.update(cx, |route, cx| {
            route.turn_off_resources(
                vec![targets[1].clone()],
                Switch::Off,
                Announce::Always,
                window,
                cx,
            );
        });
    });
    assert_eq!(
        off("Review", cx),
        Some(true),
        "the row is not Off after the click"
    );
    assert_eq!(off("Deploy", cx), Some(false), "another row turned Off");
    assert_eq!(
        off_count(&library, &targets),
        0,
        "the write ran before the frame"
    );

    settle_library(cx);
    assert_eq!(off_count(&library, &targets[1..]), 1, "the write committed");
    assert_eq!(off("Review", cx), Some(true));
    assert_eq!(off("Deploy", cx), Some(false));
    assert_eq!(notice_count(cx), 1);
}
