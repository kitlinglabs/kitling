//! Release Criterion coverage for `SQLite` page, token-footprint, portable snapshot, write, and
//! native-adoption costs.
//!
//! All databases and canonical bundles are generated below a disposable `TempDir` during setup.
//! Setup is outside measured iterations, and every fixture asserts nonzero resource and footprint
//! rows before it is used as benchmark input.

use criterion::{BatchSize, BenchmarkId, Criterion, black_box, criterion_group, criterion_main};
use domain::{discovery::DiscoveryCandidate, inputs::CreateResourceInput, resource::ResourceKind};
use engine::insights::{activity::ActivityWindow, resource_ordering::ResourceSort};
use engine::library_runtime::SourceRefreshRequest;
use engine::queries::ResourcePageRequest;
use engine::{
    commands::{CommandResult, LibraryCommand},
    config::CoordinatorConfig,
    coordinator::LibraryCoordinator,
    ids::LibraryId,
    mutations::{LibraryMutation, MutationOutcome},
};
use harnesses::{discovery::discover_native_resources, inventory::HarnessEnvironment};
use library_backend::SqliteLibraryBackend;
use storage::{
    authoring::ResourceAuthoring,
    library_store::{LibraryStore, ResourceTokenFootprint},
};
use tempfile::TempDir;

struct PreparedLibrary {
    root: TempDir,
    store: LibraryStore,
    snapshot: domain::library::LibrarySnapshot,
    resource_bundles: Vec<(String, String)>,
    footprints: Vec<ResourceTokenFootprint>,
}

fn prepared_library(resource_count: usize) -> PreparedLibrary {
    prepared_library_with_bytes(resource_count, 0)
}

fn prepared_library_with_bytes(resource_count: usize, content_bytes: usize) -> PreparedLibrary {
    let root = tempfile::tempdir().unwrap_or_else(|error| panic!("create fixture root: {error}"));
    let authoring = ResourceAuthoring::default();
    let mut resources = Vec::with_capacity(resource_count);
    for index in 0..resource_count {
        let resource = authoring
            .create_resource(
                root.path(),
                CreateResourceInput {
                    name: format!("Benchmark resource {index:04}"),
                    description: "Disposable Criterion fixture".to_owned(),
                    kind: ResourceKind::Skill,
                    content: format!(
                        "# Benchmark resource {index:04}\n\n{}",
                        "x".repeat(content_bytes)
                    ),
                    tags: vec!["benchmark".to_owned(), format!("group-{index}")],
                    invocation_policy: domain::resource::InvocationPolicy::default(),
                },
            )
            .unwrap_or_else(|error| panic!("create fixture resource: {error}"));
        resources.push(resource);
    }
    assert!(
        !resources.is_empty(),
        "SQLite benchmark fixture must contain rows"
    );

    let mut store = LibraryStore::open(root.path())
        .unwrap_or_else(|error| panic!("open SQLite benchmark fixture: {error}"));
    let snapshot = store
        .authoritative_snapshot()
        .unwrap_or_else(|error| panic!("read fixture snapshot: {error}"));
    assert_eq!(snapshot.resources.len(), resource_count);

    let resource_bundles = resources
        .iter()
        .map(|resource| (resource.id.to_string(), resource.bundle_digest.to_string()))
        .collect::<Vec<_>>();
    let footprints = resources
        .iter()
        .enumerate()
        .map(|(index, resource)| ResourceTokenFootprint {
            resource_id: resource.id.to_string(),
            bundle_digest: resource.bundle_digest.to_string(),
            harness: "codex".to_owned(),
            scope: "user".to_owned(),
            target_identity: format!("benchmark-codex-user-{index:04}"),
            primary_relative_path: "SKILL.md".to_owned(),
            tokenizer_profile: "benchmark-bpe-v1".to_owned(),
            adapter_contract_version: 1,
            instruction_tokens: 96,
            supporting_text_tokens: 24,
            full_text_tokens: 120,
            excluded_file_count: 0,
            computed_at_ms: 1_700_000_000_000 + i64::try_from(index).unwrap_or(i64::MAX),
            listing_tokens: None,
            listing_chars: None,
        })
        .collect::<Vec<_>>();

    PreparedLibrary {
        root,
        store,
        snapshot,
        resource_bundles,
        footprints,
    }
}

fn benchmark_empty_page(
    c: &mut Criterion,
    fixture: &mut PreparedLibrary,
    resource_count: usize,
    dimensions: &str,
) {
    let mut group = c.benchmark_group(format!("sqlite_page/warm_db/{dimensions}/footprints_empty"));
    group.bench_function(BenchmarkId::new("resource_page", dimensions), |benchmark| {
        benchmark.iter(|| {
            let page = fixture
                .store
                .indexed_resource_page(&ResourcePageRequest::new(0, resource_count, "", None), None)
                .unwrap_or_else(|error| panic!("resource page: {error}"));
            assert_eq!(page.total_count, resource_count);
            assert_ne!(
                page.entries,
                [] as [engine::read_models::ResourceListEntry; 0]
            );
            black_box(page);
        });
    });
    group.finish();
}

fn initialize_footprints(fixture: &mut PreparedLibrary, resource_count: usize) {
    let written = fixture
        .store
        .replace_current_token_footprints(&fixture.resource_bundles, &fixture.footprints)
        .unwrap_or_else(|error| panic!("initialize token footprints: {error}"));
    assert_eq!(written, resource_count);
    let populated_rows = fixture
        .footprints
        .iter()
        .map(|footprint| {
            fixture
                .store
                .current_token_footprints(&footprint.resource_id, &footprint.bundle_digest)
                .unwrap_or_else(|error| panic!("read token footprints: {error}"))
                .len()
        })
        .sum::<usize>();
    assert_eq!(populated_rows, resource_count);
}

fn benchmark_footprints(
    c: &mut Criterion,
    fixture: &mut PreparedLibrary,
    resource_count: usize,
    dimensions: &str,
) {
    let mut group = c.benchmark_group(format!(
        "sqlite_token_footprints/warm_db/{dimensions}/rows_{resource_count}"
    ));
    group.bench_function("replace_current", |benchmark| {
        benchmark.iter(|| {
            let written = fixture
                .store
                .replace_current_token_footprints(&fixture.resource_bundles, &fixture.footprints)
                .unwrap_or_else(|error| panic!("replace token footprints: {error}"));
            assert_eq!(written, resource_count);
            black_box(written);
        });
    });
    group.bench_function("current_query_first_resource", |benchmark| {
        let first = &fixture.footprints[0];
        benchmark.iter(|| {
            let rows = fixture
                .store
                .current_token_footprints(&first.resource_id, &first.bundle_digest)
                .unwrap_or_else(|error| panic!("current token footprint query: {error}"));
            assert_eq!(rows.len(), 1);
            black_box(rows);
        });
    });
    group.finish();
}

fn benchmark_page_with_insights(
    c: &mut Criterion,
    fixture: &mut PreparedLibrary,
    resource_count: usize,
    dimensions: &str,
) {
    let mut group = c.benchmark_group(format!(
        "sqlite_page_with_insights/warm_db/{dimensions}/footprints_initialized"
    ));
    group.bench_function("current_footprint_sort", |benchmark| {
        benchmark.iter(|| {
            let page = fixture
                .store
                .indexed_resource_page(
                    &ResourcePageRequest::new(0, resource_count, "", None)
                        .with_activity_window(ActivityWindow::Lifetime)
                        .with_sort(ResourceSort::CurrentFootprintDescending),
                    None,
                )
                .unwrap_or_else(|error| panic!("resource page with insights: {error}"));
            assert_eq!(page.total_count, resource_count);
            assert_ne!(
                page.entries,
                [] as [engine::read_models::ResourceListEntry; 0]
            );
            black_box(page);
        });
    });
    group.finish();
}

fn benchmark_snapshot_serialization(
    c: &mut Criterion,
    fixture: &PreparedLibrary,
    resource_count: usize,
    dimensions: &str,
) {
    let encoded = serde_json::to_vec(&fixture.snapshot)
        .unwrap_or_else(|error| panic!("serialize snapshot fixture: {error}"));
    assert_ne!(encoded, [] as [u8; 0]);
    let mut group = c.benchmark_group(format!(
        "portable_snapshot_serialization/warm_memory/{dimensions}"
    ));
    group.bench_function("serialize", |benchmark| {
        benchmark.iter(|| {
            let bytes = serde_json::to_vec(black_box(&fixture.snapshot))
                .unwrap_or_else(|error| panic!("serialize snapshot: {error}"));
            black_box(bytes);
        });
    });
    group.bench_function("deserialize", |benchmark| {
        benchmark.iter(|| {
            let snapshot: domain::library::LibrarySnapshot =
                serde_json::from_slice(black_box(&encoded))
                    .unwrap_or_else(|error| panic!("deserialize snapshot: {error}"));
            assert_eq!(snapshot.resources.len(), resource_count);
            black_box(snapshot);
        });
    });
    group.finish();
}

fn sqlite_page_and_footprints(c: &mut Criterion) {
    for resource_count in [10, 100, 128] {
        let dimensions = format!("resources_{resource_count}_files_per_resource_1");
        let mut fixture = prepared_library(resource_count);
        benchmark_empty_page(c, &mut fixture, resource_count, &dimensions);
        initialize_footprints(&mut fixture, resource_count);
        benchmark_footprints(c, &mut fixture, resource_count, &dimensions);
        benchmark_page_with_insights(c, &mut fixture, resource_count, &dimensions);
        benchmark_snapshot_serialization(c, &fixture, resource_count, &dimensions);
    }
}

fn initialize_activity(fixture: &mut PreparedLibrary, event_count: usize) {
    let source_id = engine::usage::UsageSourceId::try_new("sessions-jsonl-v1")
        .unwrap_or_else(|error| panic!("benchmark usage source id: {error}"));
    let events = (0..event_count)
        .map(|index| {
            let resource = &fixture.snapshot.resources[index % fixture.snapshot.resources.len()];
            engine::insights::activity::ActivityObservation {
                event_key: format!("criterion-activity-{index:08}"),
                resource_id: resource.id.clone(),
                harness: domain::harness::HarnessId::Codex,
                source_id: source_id.clone(),
                scope: Some(domain::resource::Scope::User),
                observed_at_ms: 1_700_000_000_000 + i64::try_from(index).unwrap_or(i64::MAX),
                bundle_digest: Some(resource.bundle_digest.to_string()),
                confidence: engine::insights::activity::ActivityConfidence::Confirmed,
                detection_method: "criterion".to_owned(),
                instruction_tokens: Some(120),
            }
        })
        .collect::<Vec<_>>();
    let written = fixture
        .store
        .record_activity_events(&events, None)
        .unwrap_or_else(|error| panic!("record activity benchmark fixture: {error}"));
    assert_eq!(written, event_count);
}

fn benchmark_activity_scaling(c: &mut Criterion, event_count: usize) {
    let mut fixture = prepared_library(10);
    initialize_activity(&mut fixture, event_count);
    let mut group = c.benchmark_group(format!(
        "sqlite_activity_aggregation/warm_db/resources_10/events_{event_count}"
    ));
    group.sample_size(10);
    group.bench_function("last_observed_page", |benchmark| {
        benchmark.iter(|| {
            let page = fixture
                .store
                .indexed_resource_page(
                    &ResourcePageRequest::new(0, 10, "", None)
                        .with_activity_window(ActivityWindow::Lifetime)
                        .with_sort(ResourceSort::LastObservedNewest),
                    None,
                )
                .unwrap_or_else(|error| panic!("resource activity page: {error}"));
            assert_eq!(page.total_count, 10);
            black_box(page);
        });
    });
    group.finish();
}

fn sqlite_activity_scaling(c: &mut Criterion) {
    for event_count in [1_000, 100_000] {
        benchmark_activity_scaling(c, event_count);
    }
}

fn receipt_publication(c: &mut Criterion) {
    let mut group = c.benchmark_group("receipt_publication/warm_db");
    for (resources, bytes) in [(10, 256), (100, 256), (100, 65536)] {
        let mut fixture = prepared_library_with_bytes(resources, bytes);
        let _lock = storage::authoring::LibraryWriteSession::acquire(fixture.root.path())
            .unwrap_or_else(|error| panic!("fixture lock: {error}"));
        let resource = &fixture.snapshot.resources[0];
        let target = domain::installation::HarnessTarget {
            id: domain::identifiers::TargetId::try_new("benchmark-cursor")
                .unwrap_or_else(|error| panic!("target id: {error}")),
            harness: domain::harness::HarnessId::Cursor,
            scope: domain::resource::Scope::User,
            label: "Benchmark Cursor".to_owned(),
            root_path: fixture
                .root
                .path()
                .join("native")
                .to_string_lossy()
                .into_owned(),
            install_roots: domain::installation::ResourceInstallRoots::default(),
            project_id: None,
            available: true,
        };
        let receipt = domain::installation::InstallationReceipt {
            id: domain::identifiers::InstallationId::try_new("benchmark-receipt")
                .unwrap_or_else(|error| panic!("receipt id: {error}")),
            resource_id: resource.id.clone(),
            target_id: target.id.clone(),
            harness: target.harness,
            scope: target.scope,
            target_label: target.label.clone(),
            absolute_path: format!("{}/skills/{}/SKILL.md", target.root_path, resource.slug),
            artifact_root: format!("{}/skills/{}", target.root_path, resource.slug),
            digest: resource.bundle_digest.to_string(),
            files: Vec::new(),
            installed_at: "2026-09-05T00:00:00Z".to_owned(),
            status: domain::installation::InstallationStatus::InSync,
            shared_skill_harnesses: Vec::new(),
            linked_alias: None,
        };
        let precondition = storage::authoring::InstallationPrecondition {
            expected_bundle_digest: resource.bundle_digest.to_string(),
            expected_target_root: target.root_path.clone(),
        };
        group.bench_function(
            BenchmarkId::new(
                "one_receipt",
                format!("resources_{resources}_bytes_{bytes}"),
            ),
            |benchmark| {
                benchmark.iter_custom(|iterations| {
                    let mut elapsed = std::time::Duration::ZERO;
                    for _ in 0..iterations {
                        fixture
                            .store
                            .publish_authoritative_snapshot(&fixture.snapshot, "benchmark-reset")
                            .unwrap_or_else(|error| panic!("reset receipt and history: {error}"));
                        let started = std::time::Instant::now();
                        fixture
                            .store
                            .record_installation_authoritative(
                                receipt.clone(),
                                &target,
                                &precondition,
                            )
                            .unwrap_or_else(|error| panic!("receipt publication: {error}"));
                        elapsed += started.elapsed();
                    }
                    elapsed
                });
            },
        );
    }
    group.finish();
}

fn full_snapshot_publication(c: &mut Criterion) {
    let mut group = c.benchmark_group("full_snapshot_publication/warm_db");
    group.sample_size(10);
    for (resources, bytes) in [(100, 256), (100, 65536)] {
        let mut fixture = prepared_library_with_bytes(resources, bytes);
        let _lock = storage::authoring::LibraryWriteSession::acquire(fixture.root.path())
            .unwrap_or_else(|error| panic!("fixture lock: {error}"));
        group.bench_function(
            BenchmarkId::new("unchanged", format!("resources_{resources}_bytes_{bytes}")),
            |benchmark| {
                benchmark.iter(|| {
                    fixture
                        .store
                        .publish_authoritative_snapshot(&fixture.snapshot, "benchmark-publish")
                        .unwrap_or_else(|error| panic!("full snapshot publication: {error}"));
                });
            },
        );
    }
    group.finish();
}

fn resource_search_index(c: &mut Criterion) {
    let resource_count = 500;
    let mut fixture = prepared_library(resource_count);
    let mut group = c.benchmark_group(format!(
        "resource_search/warm_db/resources_{resource_count}"
    ));
    group.sample_size(10);
    group.bench_function("search_page", |benchmark| {
        benchmark.iter(|| {
            let page = fixture
                .store
                .indexed_resource_page(&ResourcePageRequest::new(0, 25, "resource 04", None), None)
                .unwrap_or_else(|error| panic!("search page: {error}"));
            assert!(page.total_count > 0);
            black_box(page);
        });
    });
    let authoring = ResourceAuthoring::default();
    let resource = fixture.snapshot.resources[resource_count / 2].clone();
    let mut generation = 0_u64;
    group.bench_function("editor_rename_upsert", |benchmark| {
        benchmark.iter(|| {
            generation += 1;
            // The benchmark measures the editor commit; the head read models the editor's
            // already-held head revision.
            let head = fixture
                .store
                .resource_head(&resource.id)
                .unwrap_or_else(|error| panic!("resource head: {error}"))
                .unwrap_or_else(|| panic!("benchmark Resource has no head"))
                .revision_id;
            let updated = authoring
                .update_resource(
                    fixture.root.path(),
                    domain::inputs::UpdateResourceInput {
                        name: format!("Renamed benchmark resource {generation}"),
                        ..domain::inputs::UpdateResourceInput::of(
                            &resource,
                            resource.entrypoint_content.clone(),
                        )
                    },
                    &domain::lineage::Precondition::Head(head),
                )
                .unwrap_or_else(|error| panic!("editor rename: {error}"));
            black_box(updated);
        });
    });
    group.finish();
}

/// A home folder with `count` skills of its own and an empty Library beside it, with what
/// discovery found there.
fn native_skills(
    count: usize,
) -> (
    TempDir,
    TempDir,
    LibraryCoordinator<SqliteLibraryBackend>,
    Vec<DiscoveryCandidate>,
) {
    let library =
        tempfile::tempdir().unwrap_or_else(|error| panic!("create library root: {error}"));
    let home = tempfile::tempdir().unwrap_or_else(|error| panic!("create home: {error}"));
    let skills = home.path().join(".cursor/skills");
    for index in 0..count {
        let name = format!("performance-skill-{index:03}");
        let root = skills.join(&name);
        std::fs::create_dir_all(&root)
            .unwrap_or_else(|error| panic!("create skill fixture: {error}"));
        std::fs::write(
            root.join("SKILL.md"),
            format!(
                "---\nname: {name}\ndescription: Performance fixture {index}\n---\n\n# {name}\n"
            ),
        )
        .unwrap_or_else(|error| panic!("write skill fixture: {error}"));
    }
    let environment = HarnessEnvironment::for_home(home.path());
    let scan = discover_native_resources(&environment, &[])
        .unwrap_or_else(|error| panic!("discover fixtures: {error}"));
    assert_eq!(scan.candidates.len(), count);
    let coordinator = LibraryCoordinator::new(
        LibraryId::from_u128(1),
        SqliteLibraryBackend::new(library.path(), environment),
        CoordinatorConfig::default(),
    );
    (library, home, coordinator, scan.candidates)
}

fn adopt(
    coordinator: &LibraryCoordinator<SqliteLibraryBackend>,
    candidates: Vec<DiscoveryCandidate>,
) {
    let count = candidates.len();
    let result = coordinator
        .execute(LibraryCommand::Mutate {
            generation: coordinator
                .current_generation()
                .unwrap_or_else(|error| panic!("library generation: {error}")),
            mutation: LibraryMutation::AdoptNativeResources {
                candidates: candidates.into_boxed_slice(),
            },
        })
        .unwrap_or_else(|error| panic!("adoption batch: {error}"));
    let CommandResult::Mutation {
        outcome:
            MutationOutcome::Adoption {
                adopted_count,
                failures,
                ..
            },
        ..
    } = result
    else {
        panic!("adoption batch did not complete");
    };
    assert_eq!(adopted_count, count as u64);
    assert_eq!(failures, [] as [engine::mutations::MutationFailure; 0]);
}

fn adoption_batch(c: &mut Criterion) {
    const RESOURCE_COUNT: usize = 129;
    let mut group = c.benchmark_group("adoption_batch/cold_library");
    group.sample_size(10);
    group.bench_function(format!("resources_{RESOURCE_COUNT}"), |benchmark| {
        benchmark.iter_batched(
            || native_skills(RESOURCE_COUNT),
            |(_library, _home, coordinator, candidates)| adopt(&coordinator, candidates),
            BatchSize::PerIteration,
        );
    });
    group.finish();
}

const SOURCE_REMOVAL_LIBRARY: usize = 250;
const SOURCE_REMOVAL_MEMBERS: usize = 68;

fn source_removal_fixture() -> (
    TempDir,
    TempDir,
    LibraryCoordinator<SqliteLibraryBackend>,
    Vec<domain::identifiers::ResourceId>,
) {
    let library = tempfile::tempdir().unwrap_or_else(|error| panic!("create library: {error}"));
    let home = tempfile::tempdir().unwrap_or_else(|error| panic!("create home: {error}"));
    let write_skill = |folder: &str, name: &str| {
        let root = home.path().join(folder).join(name);
        std::fs::create_dir_all(&root)
            .unwrap_or_else(|error| panic!("create skill fixture: {error}"));
        std::fs::write(
            root.join("SKILL.md"),
            format!("---\nname: {name}\ndescription: Removal fixture\n---\n\n# {name}\n"),
        )
        .unwrap_or_else(|error| panic!("write skill fixture: {error}"));
    };
    for index in 0..SOURCE_REMOVAL_LIBRARY {
        let name = format!("removal-skill-{index:03}");
        write_skill(".cursor/skills", &name);
        if index < SOURCE_REMOVAL_MEMBERS {
            write_skill(".claude/skills", &name);
            write_skill(".agents/skills", &name);
        }
    }
    let environment = HarnessEnvironment::for_home(home.path());
    let scan = discover_native_resources(&environment, &[])
        .unwrap_or_else(|error| panic!("discover fixtures: {error}"));
    let coordinator = LibraryCoordinator::new(
        LibraryId::from_u128(1),
        SqliteLibraryBackend::new(library.path(), environment),
        CoordinatorConfig::default(),
    );
    let generation = coordinator
        .current_generation()
        .unwrap_or_else(|error| panic!("library generation: {error}"));
    coordinator
        .execute(LibraryCommand::Mutate {
            generation,
            mutation: LibraryMutation::AdoptNativeResources {
                candidates: scan.candidates.into_boxed_slice(),
            },
        })
        .unwrap_or_else(|error| panic!("adopt fixtures: {error}"));
    let snapshot = LibraryStore::open(library.path())
        .and_then(|mut store| store.authoritative_snapshot())
        .unwrap_or_else(|error| panic!("read fixture snapshot: {error}"));
    assert_eq!(snapshot.resources.len(), SOURCE_REMOVAL_LIBRARY);
    let mut members = snapshot
        .resources
        .iter()
        .filter(|resource| resource.sources.len() > 1)
        .map(|resource| {
            domain::identifiers::ResourceId::try_new(resource.id.clone())
                .unwrap_or_else(|error| panic!("fixture resource id: {error}"))
        })
        .collect::<Vec<_>>();
    members.sort();
    assert_eq!(members.len(), SOURCE_REMOVAL_MEMBERS);
    (library, home, coordinator, members)
}

fn deletion_plan(
    coordinator: &LibraryCoordinator<SqliteLibraryBackend>,
    resource_id: &domain::identifiers::ResourceId,
) -> engine::insights::deletion::ResourceDeletionPlan {
    let generation = coordinator
        .current_generation()
        .unwrap_or_else(|error| panic!("library generation: {error}"));
    let CommandResult::Resource { detail, .. } = coordinator
        .execute(LibraryCommand::ReadResource {
            generation,
            resource_id: resource_id.clone(),
        })
        .unwrap_or_else(|error| panic!("read member: {error}"))
    else {
        panic!("member read did not complete");
    };
    let CommandResult::ResourceDeletionPlan { plan, .. } = coordinator
        .execute(LibraryCommand::PrepareResourceDeletion {
            generation,
            resource_id: resource_id.clone(),
            precondition: detail.precondition(),
        })
        .unwrap_or_else(|error| panic!("plan member deletion: {error}"))
    else {
        panic!("member deletion plan did not complete");
    };
    assert!(plan.is_executable(), "fixture member deletion is blocked");
    assert_eq!(plan.artifacts.len(), 3, "fixture member has three copies");
    plan
}

fn source_removal(c: &mut Criterion) {
    let mut group = c.benchmark_group(format!(
        "source_removal/members_{SOURCE_REMOVAL_MEMBERS}/library_{SOURCE_REMOVAL_LIBRARY}"
    ));
    group.sample_size(10);
    group.bench_function("one_by_one", |benchmark| {
        benchmark.iter_batched(
            source_removal_fixture,
            |(_library, _home, coordinator, members)| {
                for plan in members
                    .iter()
                    .map(|member| deletion_plan(&coordinator, member))
                    .collect::<Vec<_>>()
                {
                    let result = coordinator
                        .execute(LibraryCommand::Mutate {
                            generation: coordinator
                                .current_generation()
                                .unwrap_or_else(|error| panic!("library generation: {error}")),
                            mutation: LibraryMutation::DeleteResource {
                                plan: Box::new(plan),
                            },
                        })
                        .unwrap_or_else(|error| panic!("delete member: {error}"));
                    assert!(matches!(
                        result,
                        CommandResult::Mutation {
                            outcome: MutationOutcome::ResourceDeleted { .. },
                            ..
                        }
                    ));
                }
            },
            BatchSize::PerIteration,
        );
    });
    group.bench_function("one_run", |benchmark| {
        benchmark.iter_batched(
            source_removal_fixture,
            |(_library, _home, coordinator, members)| {
                let plans = members
                    .iter()
                    .map(|member| deletion_plan(&coordinator, member))
                    .collect::<Vec<_>>();
                let result = coordinator
                    .execute(LibraryCommand::Mutate {
                        generation: coordinator
                            .current_generation()
                            .unwrap_or_else(|error| panic!("library generation: {error}")),
                        mutation: LibraryMutation::DeleteResources { plans },
                    })
                    .unwrap_or_else(|error| panic!("delete members: {error}"));
                let CommandResult::Mutation {
                    outcome:
                        MutationOutcome::ResourcesDeleted {
                            deleted,
                            skipped,
                            stopped,
                        },
                    ..
                } = result
                else {
                    panic!("the deletion run did not complete");
                };
                assert_eq!(
                    (deleted.len(), skipped, stopped),
                    (SOURCE_REMOVAL_MEMBERS, Vec::new(), None)
                );
            },
            BatchSize::PerIteration,
        );
    });
    group.finish();
}

const TURN_OFF_LIBRARY: usize = 200;
const TURN_OFF_RESOURCES: usize = 20;

struct TurnOffTemplate {
    base: TempDir,
    resource_ids: Vec<domain::identifiers::ResourceId>,
    copies: usize,
}

impl TurnOffTemplate {
    fn build() -> Self {
        let base = tempfile::tempdir().unwrap_or_else(|error| panic!("create base: {error}"));
        let library = base.path().join("work/library");
        let home = base.path().join("work/home");
        for root in [".cursor", ".codex", ".claude", ".config/opencode", ".pi"] {
            std::fs::create_dir_all(home.join(root))
                .unwrap_or_else(|error| panic!("create harness root: {error}"));
        }
        std::fs::create_dir_all(&library).unwrap_or_else(|error| panic!("create library: {error}"));
        let authoring = ResourceAuthoring::default();
        let resources = (0..TURN_OFF_LIBRARY)
            .map(|index| {
                authoring
                    .create_resource(
                        &library,
                        CreateResourceInput {
                            name: format!("Turn off skill {index:03}"),
                            description: "Turn off fixture".to_owned(),
                            kind: ResourceKind::Skill,
                            content: format!("# Turn off skill {index:03}\n"),
                            tags: Vec::new(),
                            invocation_policy: domain::resource::InvocationPolicy::default(),
                        },
                    )
                    .unwrap_or_else(|error| panic!("create fixture resource: {error}"))
            })
            .collect::<Vec<_>>();
        let environment = HarnessEnvironment::for_home(&home);
        let mut store = LibraryStore::open(&library)
            .unwrap_or_else(|error| panic!("open fixture library: {error}"));
        let mut snapshot = store
            .authoritative_snapshot()
            .unwrap_or_else(|error| panic!("read fixture snapshot: {error}"));
        harnesses::inventory::apply_harness_inventory(&mut snapshot, &environment);
        let mut install_roots = std::collections::HashSet::new();
        let targets = snapshot
            .targets
            .iter()
            .filter(|target| target.available && target.scope == domain::resource::Scope::User)
            .filter(|target| install_roots.insert(target.install_root(ResourceKind::Skill)))
            .cloned()
            .collect::<Vec<_>>();
        for target in &targets {
            std::fs::create_dir_all(target.install_root(ResourceKind::Skill))
                .unwrap_or_else(|error| panic!("create install root: {error}"));
        }
        assert!(
            targets.len() >= 3,
            "fixture needs several harnesses: {targets:?}"
        );
        let mut copies = 0;
        for (index, resource) in resources.iter().enumerate() {
            let bundle = storage::load_resource_files(&library, resource)
                .unwrap_or_else(|error| panic!("load fixture bundle: {error}"));
            let reach = if index < TURN_OFF_RESOURCES {
                targets.len()
            } else {
                1
            };
            for target in &targets[..reach] {
                let plan = harnesses::workflow::plan_install(resource, &bundle, target, None)
                    .unwrap_or_else(|error| panic!("plan fixture install: {error}"));
                let receipt = harnesses::workflow::apply_install(
                    resource,
                    &bundle,
                    target,
                    &plan,
                    None,
                    "2026-12-05T00:00:00Z",
                )
                .unwrap_or_else(|error| panic!("install fixture copy: {error}"));
                snapshot.installation_receipts.push(receipt);
                if index < TURN_OFF_RESOURCES {
                    copies += 1;
                }
            }
        }
        store
            .publish_authoritative_snapshot(&snapshot, "turn-off-fixture")
            .unwrap_or_else(|error| panic!("publish fixture receipts: {error}"));
        drop(store);
        std::fs::rename(base.path().join("work"), base.path().join("template"))
            .unwrap_or_else(|error| panic!("keep the template: {error}"));
        let resource_ids = resources[..TURN_OFF_RESOURCES]
            .iter()
            .map(|resource| {
                domain::identifiers::ResourceId::try_new(resource.id.clone())
                    .unwrap_or_else(|error| panic!("fixture resource id: {error}"))
            })
            .collect();
        Self {
            base,
            resource_ids,
            copies,
        }
    }

    fn fixture(&self) -> LibraryCoordinator<SqliteLibraryBackend> {
        let work = self.base.path().join("work");
        if work.exists() {
            std::fs::remove_dir_all(&work)
                .unwrap_or_else(|error| panic!("clear the last clone: {error}"));
        }
        let mut clone = std::process::Command::new("cp");
        #[cfg(target_os = "macos")]
        clone.arg("-c");
        let status = clone
            .arg("-R")
            .arg(self.base.path().join("template"))
            .arg(&work)
            .status()
            .unwrap_or_else(|error| panic!("clone the template: {error}"));
        assert!(status.success(), "cloning the template failed: {status}");
        let library = work.join("library");
        let mut store =
            LibraryStore::open(&library).unwrap_or_else(|error| panic!("open the clone: {error}"));
        let snapshot = store
            .authoritative_snapshot()
            .unwrap_or_else(|error| panic!("read the clone: {error}"));
        store
            .publish_authoritative_snapshot(&snapshot, "turn-off-clone")
            .unwrap_or_else(|error| panic!("verify the clone: {error}"));
        drop(store);
        LibraryCoordinator::new(
            LibraryId::from_u128(1),
            SqliteLibraryBackend::new(&library, HarnessEnvironment::for_home(work.join("home"))),
            CoordinatorConfig::default(),
        )
    }
}

fn turn_off(c: &mut Criterion) {
    let template = TurnOffTemplate::build();
    let mut group = c.benchmark_group(format!(
        "turn_off/resources_{TURN_OFF_RESOURCES}/copies_{}/library_{TURN_OFF_LIBRARY}",
        template.copies
    ));
    group.sample_size(10);
    group.bench_function("one_write", |benchmark| {
        benchmark.iter_batched(
            || template.fixture(),
            |coordinator| {
                let result = coordinator
                    .execute(LibraryCommand::Mutate {
                        generation: coordinator
                            .current_generation()
                            .unwrap_or_else(|error| panic!("library generation: {error}")),
                        mutation: LibraryMutation::TurnOff {
                            resource_ids: template.resource_ids.clone(),
                        },
                    })
                    .unwrap_or_else(|error| panic!("turn off: {error}"));
                let CommandResult::Mutation {
                    outcome:
                        MutationOutcome::TurnedOff {
                            turned_off,
                            refused,
                        },
                    ..
                } = result
                else {
                    panic!("the Turn off did not complete");
                };
                assert!(refused.is_empty(), "{refused:?}");
                assert_eq!(
                    turned_off
                        .iter()
                        .map(|resource| resource.removed)
                        .sum::<usize>(),
                    template.copies,
                    "every copy Kitling wrote goes"
                );
            },
            BatchSize::PerIteration,
        );
    });
    group.finish();
}

/// One automatic delivery pass over the whole Library, as every launch runs it: each Resource's
/// detail read, then a plan for each Target it can be delivered to.
fn reconciliation_plans(c: &mut Criterion) {
    let template = TurnOffTemplate::build();
    let coordinator = template.fixture();
    let generation = coordinator
        .current_generation()
        .unwrap_or_else(|error| panic!("library generation: {error}"));
    let resource_ids = LibraryStore::open(template.base.path().join("work/library"))
        .and_then(|mut store| store.authoritative_snapshot())
        .unwrap_or_else(|error| panic!("read the fixture: {error}"))
        .resources
        .into_iter()
        .map(|resource| {
            domain::identifiers::ResourceId::try_new(resource.id.clone())
                .unwrap_or_else(|error| panic!("fixture resource id: {error}"))
        })
        .collect::<Vec<_>>();
    assert_eq!(resource_ids.len(), TURN_OFF_LIBRARY);
    let mut group = c.benchmark_group(format!(
        "reconciliation/library_{TURN_OFF_LIBRARY}/copies_{}",
        template.copies
    ));
    group.sample_size(10);
    group.bench_function("plan_every_target", |benchmark| {
        benchmark.iter(|| {
            let mut plans = 0_usize;
            for resource_id in &resource_ids {
                let CommandResult::Resource { detail, .. } = coordinator
                    .execute(LibraryCommand::ReadResource {
                        generation,
                        resource_id: resource_id.clone(),
                    })
                    .unwrap_or_else(|error| panic!("read resource: {error}"))
                else {
                    panic!("resource read did not complete");
                };
                let discovered: std::sync::Arc<[domain::installation::HarnessTarget]> =
                    detail.targets.as_slice().into();
                for target in detail.targets.iter().filter(|target| {
                    target.available && target.scope == domain::resource::Scope::User
                }) {
                    let plan = coordinator.execute(LibraryCommand::PrepareInstallPlan {
                        generation,
                        resource_id: resource_id.clone(),
                        target_id: target.id.to_string(),
                        expected_target_root: target
                            .install_root(detail.resource.kind)
                            .to_string_lossy()
                            .into_owned(),
                        precondition: detail.precondition(),
                        targets: Some(std::sync::Arc::clone(&discovered)),
                    });
                    if matches!(plan, Ok(CommandResult::TargetInstallPlan { .. })) {
                        plans += 1;
                    }
                }
            }
            assert!(plans >= resource_ids.len(), "{plans} plans");
            black_box(plans);
        });
    });
    group.finish();
}

/// One look at the harness folders with nothing changed in them, as a full scan and as the watcher
/// asks after a write to one folder.
fn source_observation(c: &mut Criterion) {
    const RESOURCE_COUNT: usize = 200;
    let (_library, home, coordinator, candidates) = native_skills(RESOURCE_COUNT);
    adopt(&coordinator, candidates);
    let generation = coordinator
        .current_generation()
        .unwrap_or_else(|error| panic!("library generation: {error}"));
    let observe = |request: SourceRefreshRequest| {
        let result = coordinator
            .execute(LibraryCommand::ObserveSources {
                generation,
                request,
            })
            .unwrap_or_else(|error| panic!("observe sources: {error}"));
        assert!(
            matches!(result, CommandResult::SourceRefresh { .. }),
            "the observation did not complete"
        );
    };
    observe(SourceRefreshRequest::full_scan());
    let mut group = c.benchmark_group(format!(
        "source_observation/adopted_resources_{RESOURCE_COUNT}"
    ));
    group.sample_size(10);
    group.bench_function("full_scan", |benchmark| {
        benchmark.iter(|| observe(SourceRefreshRequest::full_scan()));
    });
    let changed = home.path().join(".cursor/skills");
    group.bench_function("one_folder", |benchmark| {
        benchmark.iter(|| observe(SourceRefreshRequest::dirty_roots([changed.clone()])));
    });
    group.finish();
}

criterion_group!(
    benches,
    reconciliation_plans,
    sqlite_page_and_footprints,
    sqlite_activity_scaling,
    receipt_publication,
    full_snapshot_publication,
    resource_search_index,
    adoption_batch,
    source_removal,
    source_observation,
    turn_off
);
criterion_main!(benches);
