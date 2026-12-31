//! The semantic executor: every registered scenario under `TestAppContext` (no Metal), with the
//! same acts, expectations, and frame rules as the runner.
//!
//! The generated fixture Library is not committed, so this executor authors an equivalent one
//! from the same sources; ids and timestamps differ, and no scenario depends on them.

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
            runtime::evals::overview::loaded_head(revision).ok()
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
        .map(|outcome| outcome.failures)
}

struct Bench {
    _root: tempfile::TempDir,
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
    // Help and harness connections stay under the test's home, as the sandbox's do under its own.
    let host = desktop_app::host::Host {
        agent_setup: std::sync::Arc::new(
            crate::infrastructure::agent_connections::AgentConnections::sandboxed(&home),
        ),
        help: std::sync::Arc::new(crate::infrastructure::help_files::LogFolder::under(&home)),
        ..desktop_app::host::Host::inert()
    };
    cx.update(|cx| mount::prepare_app(host, &home, cx))
        .unwrap_or_else(|error| panic!("preparing the app failed: {error}"));
    Bench {
        _root: root,
        pristine,
    }
}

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

/// Also checks the headings outline the page: exactly one level 1 heading and no skipped level.
fn route_scenarios_meet_their_expectations(
    route: ScenarioRoute,
    part: usize,
    of: usize,
    cx: &TestAppContext,
) {
    let bench = bench(cx);
    let scenarios = route_scenarios(route);
    assert!(
        part < scenarios.len(),
        "{route:?} has no scenario for part {part}"
    );

    let mut failed = 0;
    let mut report = Vec::new();
    for scenario in scenarios.iter().skip(part).step_by(of) {
        let result =
            gpui_verify::semantic::run_scenario::<KitlingVerify>(scenario, &bench.pristine, cx);
        let failures = match result {
            Ok(outcome) => {
                let mut failures = outcome.failures;
                failures.extend(gpui_verify::outline::outline_failures(&outcome.headings));
                failures
            }
            Err(error) => {
                failed += 1;
                report.push(format!("{}: could not run: {error}", scenario.id));
                continue;
            }
        };
        if !failures.is_empty() {
            failed += 1;
            report.push(format!("{} (light, regular):", scenario.id));
            report.extend(failures.iter().map(|failure| {
                format!("  {}\n    actual: {}", failure.expectation, failure.actual)
            }));
        }
    }
    assert!(
        report.is_empty(),
        "{failed} scenarios failed:\n{}",
        report.join("\n")
    );
}

/// Split into parts, so a route with many scenarios does not hold up the rest of the suite.
macro_rules! route_scenario_tests {
    (without scenarios: $($bare:ident)|*; $($route:ident in $of:tt: $($name:ident = $part:literal),+;)*) => {
        $($(
            #[gpui::test]
            fn $name(cx: &TestAppContext) {
                route_scenarios_meet_their_expectations(ScenarioRoute::$route, $part, $of, cx);
            }
        )+)*

        #[test]
        fn every_part_of_a_route_has_a_test() {
            $(
                let parts: &[usize] = &[$($part),+];
                assert!(parts.iter().copied().eq(0..$of), "{}", stringify!($route));
            )*
        }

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
    Instructions in 1: instructions_scenarios = 0;
    Skills in 3: skills_scenarios = 0, skills_scenarios_2 = 1, skills_scenarios_3 = 2;
    Agents in 1: agents_scenarios = 0;
    Commands in 1: commands_scenarios = 0;
    Prompts in 1: prompts_scenarios = 0;
    Contexts in 1: contexts_scenarios = 0;
    Discover in 1: discover_scenarios = 0;
    Usage in 1: usage_scenarios = 0;
    Evals in 1: evals_scenarios = 0;
    Settings in 1: settings_scenarios = 0;
    Setup in 1: setup_scenarios = 0;
}

#[test]
fn the_registry_is_valid() {
    let scenarios = registry::scenarios().unwrap_or_else(|error| panic!("{error}"));
    gpui_verify::scenario::validate_registry(&scenarios).unwrap_or_else(|error| panic!("{error}"));
}

fn fixture_scenario(state: &str) -> Scenario {
    Scenario::new(
        ScenarioRoute::Skills,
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
            Query::role(RoleName::Menuitem).named("Delete skill"),
        ))
}

/// Skips the frame rules: a notification's close button is unnamed (gpui-component), and these
/// scenarios end with one.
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
            count: 6,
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
            count: 5,
        });
    assert_passes(&delete, &bench.pristine, cx);
}

#[gpui::test]
fn scenarios_never_see_each_others_changes(cx: &TestAppContext) {
    let bench = bench(cx);
    let create = fixture_scenario("create")
        .act(Act::Click(Query::role(RoleName::Button).named("New")))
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
            count: 6,
        });
    assert_passes(&untouched, &bench.pristine, cx);
}

#[gpui::test]
fn scenarios_never_see_each_others_home(cx: &TestAppContext) {
    let bench = bench(cx);
    let with_claude = Scenario::new(
        ScenarioRoute::Setup,
        "with-claude",
        Seed::ClaudeCodeInstalled,
    )
    .unwrap_or_else(|error| panic!("{error}"))
    .expect(Expectation::Present(
        Query::role(RoleName::Checkbox).named("Claude Code"),
    ));
    assert_passes(&with_claude, &bench.pristine, cx);

    let clean = Scenario::new(ScenarioRoute::Setup, "clean-home", Seed::fixture())
        .unwrap_or_else(|error| panic!("{error}"))
        .expect(Expectation::Absent(
            Query::role(RoleName::Checkbox).named("Claude Code"),
        ))
        .expect(Expectation::Present(Query::button(
            "Continue without a harness",
        )));
    assert_passes(&clean, &bench.pristine, cx);
}
