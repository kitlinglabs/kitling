//! The semantic executor: every registered scenario under `TestAppContext` (no Metal), light
//! theme at regular width, with the same acts, expectations, and frame rules as the runner.
//!
//! The runner opens the sandbox's copy of the generated `apps/desktop/tests/fixtures/library`;
//! that folder is not committed, so this executor authors an equivalent Library from the same
//! sources (`library-source/fixture.json`) through the app's authoring path. Names, kinds,
//! descriptions, and tags match; ids and timestamps differ, and no scenario depends on them.

use crate::verify_app::KitlingVerify;
use desktop_features::verify::mount;
use desktop_features::verify::registry;
use desktop_features::verify::scenario::{LIBRARY_FIXTURE, Scenario, ScenarioRoute, Seed};
use gpui::TestAppContext;
use gpui_verify::pristine::Pristine;
use gpui_verify::query::{Query, RoleName};
use gpui_verify::report::Failure;
use gpui_verify::scenario::{Act, Expectation};
use serde::Deserialize;
use std::path::{Path, PathBuf};

#[derive(Deserialize)]
struct FixtureManifest {
    resources: Vec<FixtureResource>,
    #[serde(default, rename = "evalRuns")]
    eval_runs: Vec<storage::library_store::evals::FixtureEvalRun>,
}

#[derive(Deserialize)]
struct FixtureResource {
    kind: domain::resource::ResourceKind,
    name: String,
    description: String,
    tags: Vec<String>,
    content: PathBuf,
    #[serde(default)]
    evals: Option<PathBuf>,
}

fn eval_files(
    folder: &Path,
    prefix: &str,
    files: &mut Vec<(String, Vec<u8>)>,
) -> Result<(), Box<dyn std::error::Error>> {
    let mut entries = std::fs::read_dir(folder)?.collect::<Result<Vec<_>, _>>()?;
    entries.sort_by_key(std::fs::DirEntry::file_name);
    for entry in entries {
        let path = format!("{prefix}/{}", entry.file_name().to_string_lossy());
        if entry.file_type()?.is_dir() {
            eval_files(&entry.path(), &path, files)?;
        } else {
            files.push((path, std::fs::read(entry.path())?));
        }
    }
    Ok(())
}

fn author_fixture_library(library: &Path) -> Result<(), Box<dyn std::error::Error>> {
    let source = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/library-source");
    let manifest: FixtureManifest =
        serde_json::from_slice(&std::fs::read(source.join("fixture.json"))?)?;
    let authoring = storage::authoring::ResourceAuthoring::default();
    for resource in &manifest.resources {
        let created = authoring.create_resource(
            library,
            domain::inputs::CreateResourceInput {
                name: resource.name.clone(),
                description: resource.description.clone(),
                kind: resource.kind,
                content: std::fs::read_to_string(source.join(&resource.content))?,
                tags: resource.tags.clone(),
                invocation_policy: domain::resource::InvocationPolicy::default(),
            },
        )?;
        if let Some(evals) = &resource.evals {
            let mut files = Vec::new();
            eval_files(
                &source.join(evals),
                domain::eval_suite::EVALS_FOLDER,
                &mut files,
            )?;
            let resource_id = domain::identifiers::ResourceId::try_new(created.id.clone())?;
            let head = storage::library_store::LibraryStore::open(library)?
                .resource_head(&resource_id)?
                .ok_or("a new Resource has a head")?
                .revision_id;
            authoring.save_eval_suite(
                library,
                &resource_id,
                &files,
                &head,
                domain::revision::RevisionOrigin::EditedInKitling,
            )?;
        }
    }
    let mut store = storage::library_store::LibraryStore::open(library)?;
    for (index, run) in manifest.eval_runs.iter().enumerate() {
        store.record_fixture_eval_run(index, run, &|revision| {
            runtime::evals::loaded_head(revision).ok()
        })?;
    }
    Ok(())
}

fn run_scenario(
    scenario: &Scenario,
    pristine: &Pristine,
    cx: &TestAppContext,
) -> Result<Vec<Failure>, gpui_verify::app::HookError> {
    gpui_verify::semantic::run_scenario::<KitlingVerify>(scenario, pristine, cx)
}

struct Bench {
    _root: tempfile::TempDir,
    home: PathBuf,
    pristine: Pristine,
}

fn bench(cx: &TestAppContext) -> Bench {
    let root = tempfile::tempdir().unwrap_or_else(|error| panic!("temporary folder: {error}"));
    let home = root.path().join("home");
    let library = root.path().join("library");
    for folder in [&home, &library] {
        std::fs::create_dir(folder)
            .unwrap_or_else(|error| panic!("creating {}: {error}", folder.display()));
    }
    author_fixture_library(&library)
        .unwrap_or_else(|error| panic!("authoring the fixture Library failed: {error}"));
    let pristine = Pristine::capture(root.path(), &home, &library)
        .unwrap_or_else(|error| panic!("snapshotting the home failed: {error}"));
    // Help reads and writes under the test's home, as the sandbox's does under its own.
    let host = desktop_app::host::Host {
        help: std::sync::Arc::new(crate::infrastructure::help_files::LogFolder::under(&home)),
        ..desktop_app::host::Host::inert()
    };
    cx.update(|cx| mount::prepare_app(host, &home, cx))
        .unwrap_or_else(|error| panic!("preparing the app failed: {error}"));
    Bench {
        _root: root,
        home,
        pristine,
    }
}

/// The scenarios of `route` that run at regular width, as the semantic executor runs them.
fn route_scenarios(route: ScenarioRoute) -> Vec<Scenario> {
    let scenarios: Vec<Scenario> = registry::scenarios()
        .unwrap_or_else(|error| panic!("{error}"))
        .into_iter()
        .filter(|scenario| {
            scenario.route == route && scenario.runs_at(gpui_verify::scenario::WidthClass::Regular)
        })
        .collect();
    assert!(!scenarios.is_empty(), "{route:?} has no scenario");
    scenarios
}

fn route_scenarios_meet_their_expectations(route: ScenarioRoute, cx: &TestAppContext) {
    let bench = bench(cx);
    let scenarios = route_scenarios(route);

    let mut report = Vec::new();
    for scenario in &scenarios {
        match run_scenario(scenario, &bench.pristine, cx) {
            Ok(failures) if failures.is_empty() => {}
            Ok(failures) => {
                report.push(format!("{} (light, regular):", scenario.id));
                report.extend(failures.iter().map(|failure| {
                    format!("  {}\n    actual: {}", failure.expectation, failure.actual)
                }));
            }
            Err(error) => report.push(format!("{}: could not run: {error}", scenario.id)),
        }
    }
    assert!(
        report.is_empty(),
        "{} of {} scenarios failed:\n{}",
        report.iter().filter(|line| !line.starts_with(' ')).count(),
        scenarios.len(),
        report.join("\n")
    );
}

/// Each scenario of `route` ends on a frame whose headings outline the page: exactly one level 1
/// heading (the route's title, visible or not), and no skipped level below it.
fn route_headings_outline_the_page(route: ScenarioRoute, cx: &TestAppContext) {
    let bench = bench(cx);
    let mut report = Vec::new();
    let scenarios = route_scenarios(route);
    for scenario in &scenarios {
        match gpui_verify::semantic::scenario_outline::<KitlingVerify>(
            scenario,
            &bench.pristine,
            cx,
        ) {
            Ok(headings) => {
                let failures = gpui_verify::outline::outline_failures(&headings);
                if !failures.is_empty() {
                    report.push(format!("{} (light, regular):", scenario.id));
                    report.extend(failures.iter().map(|failure| {
                        format!("  {}\n    actual: {}", failure.expectation, failure.actual)
                    }));
                }
            }
            Err(error) => report.push(format!("{}: could not run: {error}", scenario.id)),
        }
    }
    assert!(
        report.is_empty(),
        "{} of {} scenarios break the heading outline:\n{}",
        report.iter().filter(|line| !line.starts_with(' ')).count(),
        scenarios.len(),
        report.join("\n")
    );
}

macro_rules! route_scenario_tests {
    (without scenarios: $($bare:ident)|*; $($name:ident, $outline:ident: $route:ident;)*) => {
        $(
            #[gpui::test]
            fn $name(cx: &TestAppContext) {
                route_scenarios_meet_their_expectations(ScenarioRoute::$route, cx);
            }

            #[gpui::test]
            fn $outline(cx: &TestAppContext) {
                route_headings_outline_the_page(ScenarioRoute::$route, cx);
            }
        )*

        #[test]
        fn every_route_has_a_scenario_test() {
            for scenario in registry::scenarios().unwrap_or_else(|error| panic!("{error}")) {
                match scenario.route {
                    $(ScenarioRoute::$route)|* => {}
                    $(ScenarioRoute::$bare => {
                        panic!("{} has no route test; add one", scenario.id)
                    })*
                }
            }
        }
    };
}

route_scenario_tests! {
    without scenarios: ;
    resources_scenarios_meet_their_expectations, resources_headings_outline_the_page: Resources;
    prompts_scenarios_meet_their_expectations, prompts_headings_outline_the_page: Prompts;
    contexts_scenarios_meet_their_expectations, contexts_headings_outline_the_page: Contexts;
    discover_scenarios_meet_their_expectations, discover_headings_outline_the_page: Discover;
    usage_scenarios_meet_their_expectations, usage_headings_outline_the_page: Usage;
    evals_scenarios_meet_their_expectations, evals_headings_outline_the_page: Evals;
    settings_scenarios_meet_their_expectations, settings_headings_outline_the_page: Settings;
    setup_scenarios_meet_their_expectations, setup_headings_outline_the_page: Setup;
}

#[test]
fn the_registry_is_valid() {
    let scenarios = registry::scenarios().unwrap_or_else(|error| panic!("{error}"));
    gpui_verify::scenario::validate_registry(&scenarios).unwrap_or_else(|error| panic!("{error}"));
}

fn fixture_scenario(state: &str) -> Scenario {
    Scenario::new(
        ScenarioRoute::Resources,
        state,
        Seed::Fixture(LIBRARY_FIXTURE.to_owned()),
    )
    .unwrap_or_else(|error| panic!("{error}"))
}

fn row(name: &str) -> Query {
    Query::role(RoleName::Listitem).named(name)
}

fn ask_to_delete_code_review(scenario: Scenario) -> Scenario {
    scenario
        .act(Act::Click(row("Code Review, Skill in the Library")))
        .act(Act::Click(
            Query::role(RoleName::Button).named("More actions"),
        ))
        .act(Act::Click(
            Query::role(RoleName::Menuitem).named("Delete skill…"),
        ))
}

/// Asserts that `scenario`'s acts and expectations pass. The frame rules are left to the
/// per-route scenario tests ([`route_scenarios_meet_their_expectations`]): a notification's
/// close button is unnamed (gpui-component), and these scenarios end with one.
fn assert_passes(scenario: &Scenario, pristine: &Pristine, cx: &TestAppContext) {
    let failures: Vec<Failure> = run_scenario(scenario, pristine, cx)
        .unwrap_or_else(|error| panic!("{error}"))
        .into_iter()
        .filter(|failure| !failure.expectation.starts_with("rule:"))
        .collect();
    assert!(
        failures.is_empty(),
        "{}:\n{}",
        scenario.id,
        failures
            .iter()
            .map(|failure| format!("  {}\n    actual: {}", failure.expectation, failure.actual))
            .collect::<Vec<_>>()
            .join("\n")
    );
}

#[gpui::test]
fn a_scenario_answers_the_delete_confirmation(cx: &TestAppContext) {
    let bench = bench(cx);
    let cancel = ask_to_delete_code_review(fixture_scenario("delete-cancel"))
        .act(Act::Click(Query::role(RoleName::Button).named("Cancel")))
        .expect(Expectation::Present(row(
            "Code Review, Skill in the Library",
        )))
        .expect(Expectation::Count {
            query: Query::role(RoleName::Listitem),
            count: 11,
        });
    assert_passes(&cancel, &bench.pristine, cx);

    let delete = ask_to_delete_code_review(fixture_scenario("delete-confirm"))
        .act(Act::Click(
            Query::role(RoleName::Button).named("Delete skill"),
        ))
        .expect(Expectation::Absent(row(
            "Code Review, Skill in the Library",
        )))
        .expect(Expectation::Count {
            query: Query::role(RoleName::Listitem),
            count: 10,
        });
    assert_passes(&delete, &bench.pristine, cx);
}

/// Every scenario starts from the pristine fixture Library: what one scenario changes (here a
/// new Resource) never reaches the next.
#[gpui::test]
fn scenarios_never_see_each_others_changes(cx: &TestAppContext) {
    let bench = bench(cx);
    let create = fixture_scenario("create")
        .act(Act::Click(
            Query::role(RoleName::Button).named("New resource"),
        ))
        .act(Act::Type {
            target: Query::role(RoleName::Textbox).named("Name"),
            text: "Leak Probe".to_owned(),
        })
        .act(Act::Type {
            target: Query::role(RoleName::Textbox).named("Description"),
            text: "Probe skill.".to_owned(),
        })
        .act(Act::Click(
            Query::role(RoleName::Button).named("Create skill"),
        ))
        .expect(Expectation::Present(row(
            "Leak Probe, Skill in the Library",
        )));
    assert_passes(&create, &bench.pristine, cx);

    let untouched = fixture_scenario("untouched")
        .expect(Expectation::Absent(row("Leak Probe, Skill in the Library")))
        .expect(Expectation::Count {
            query: Query::role(RoleName::Listitem),
            count: 11,
        });
    assert_passes(&untouched, &bench.pristine, cx);
}

/// Every scenario starts from the pristine home, where its seeds go and the app reads, as under
/// the runner: Codex's numbered copies, seeded for one scenario, show with their `~` path there
/// and never reach the next, whose project seed scans every harness folder in the home.
#[gpui::test]
fn scenarios_never_see_each_others_home(cx: &TestAppContext) {
    const REVIEW: &str = "Copies Kitling made by mistake";
    let bench = bench(cx);
    let numbered = Scenario::new(ScenarioRoute::Resources, "numbered", Seed::NumberedCopies)
        .unwrap_or_else(|error| panic!("{error}"))
        .act(Act::WaitMs(3_000))
        .expect(Expectation::Present(Query::name(REVIEW)))
        .expect(Expectation::Present(Query::name(
            "impact — ~/.codex/skills/impact-2",
        )));
    assert_passes(&numbered, &bench.pristine, cx);

    let project = Scenario::new(ScenarioRoute::Resources, "project", Seed::Project)
        .unwrap_or_else(|error| panic!("{error}"))
        .act(Act::WaitMs(3_000))
        .expect(Expectation::Absent(Query::name(REVIEW)))
        .expect(Expectation::Present(
            Query::role(RoleName::Heading).named("comfy-app"),
        ));
    assert_passes(&project, &bench.pristine, cx);
}

fn registered(id: &str) -> Scenario {
    registry::scenarios()
        .unwrap_or_else(|error| panic!("{error}"))
        .into_iter()
        .find(|scenario| scenario.id.as_str() == id)
        .unwrap_or_else(|| panic!("no scenario {id}"))
}

/// Agent writes off is seeded in the frame's home, where the frame's Library reads it, and
/// never in the process's support folder (the real user's under `cargo test`), and the next
/// frame starts from the pristine home with default agent writes on.
#[gpui::test]
fn agent_writes_off_stays_in_its_frames_home(cx: &TestAppContext) {
    let bench = bench(cx);
    let home = &bench.home;
    assert!(
        !crate::verify_app::process_preferences_in(home),
        "the test's support folder is the process's"
    );
    let agent_writes_off = Scenario::new(
        ScenarioRoute::Resources,
        "agent-writes-off-isolation",
        Seed::HarnessEdit(desktop_features::verify::scenario::HarnessEditSeed::Synced),
    )
    .unwrap_or_else(|error| panic!("{error}"))
    .act(Act::WaitMs(500));
    assert_passes(&agent_writes_off, &bench.pristine, cx);
    assert_eq!(
        runtime::preferences::load_agent_write_policy_in(home),
        runtime::preferences::AgentWritePolicy::Off,
        "the frame's home kept the seeded Off policy"
    );
    assert_passes(
        &registered("resources/edited-in-harness"),
        &bench.pristine,
        cx,
    );
    assert_eq!(
        runtime::preferences::load_agent_write_policy_in(home),
        runtime::preferences::AgentWritePolicy::On,
        "the next frame started from the pristine home with agent writes on"
    );
}
