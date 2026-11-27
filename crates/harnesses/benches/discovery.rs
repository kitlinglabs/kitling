use std::fs;

use criterion::{BenchmarkId, Criterion, black_box, criterion_group, criterion_main};
use harnesses::{discovery::discover_native_resources, inventory::HarnessEnvironment};
use tempfile::TempDir;

fn prepared_fixture(resources: usize, files_per_resource: usize) -> TempDir {
    let fixture = tempfile::tempdir().unwrap_or_else(|error| panic!("fixture: {error}"));
    let skills = fixture.path().join(".cursor/skills");
    for resource in 0..resources {
        let root = skills.join(format!("performance-{resource:04}"));
        fs::create_dir_all(&root).unwrap_or_else(|error| panic!("resource root: {error}"));
        fs::write(
            root.join("SKILL.md"),
            format!(
                "---\nname: performance-{resource:04}\ndescription: criterion fixture\n---\n\n# fixture\n"
            ),
        )
        .unwrap_or_else(|error| panic!("entrypoint: {error}"));
        for file in 1..files_per_resource {
            fs::write(root.join(format!("support-{file:04}.md")), b"support\n")
                .unwrap_or_else(|error| panic!("support file: {error}"));
        }
    }
    fixture
}

fn prepared_oversized_fixture() -> TempDir {
    let fixture = tempfile::tempdir().unwrap_or_else(|error| panic!("fixture: {error}"));
    let root = fixture.path().join(".cursor/skills/performance-oversized");
    fs::create_dir_all(&root).unwrap_or_else(|error| panic!("resource root: {error}"));
    fs::write(
        root.join("SKILL.md"),
        b"---\nname: performance-oversized\ndescription: criterion fixture\n---\n",
    )
    .unwrap_or_else(|error| panic!("entrypoint: {error}"));
    fs::write(
        root.join("support-over-limit.md"),
        vec![b'x'; 10 * 1024 * 1024 + 1],
    )
    .unwrap_or_else(|error| panic!("oversized file: {error}"));
    fixture
}

fn discovery(c: &mut Criterion) {
    let mut group = c.benchmark_group("native_discovery/warm_fs");
    for (resources, files) in [(10, 10), (100, 10)] {
        let fixture = prepared_fixture(resources, files);
        let environment = HarnessEnvironment::for_home(fixture.path());
        group.bench_with_input(
            BenchmarkId::new("resources", format!("{resources}x{files}")),
            &environment,
            |benchmark, environment| {
                benchmark.iter(|| {
                    let scan = discover_native_resources(black_box(environment), &[])
                        .unwrap_or_else(|error| panic!("discovery: {error}"));
                    assert_eq!(scan.candidates.len(), resources);
                    black_box(scan);
                });
            },
        );
    }

    let oversized_fixture = prepared_oversized_fixture();
    let oversized_environment = HarnessEnvironment::for_home(oversized_fixture.path());
    group.bench_function(
        BenchmarkId::new("bounded_read_guard", "resources_1_files_2"),
        |benchmark| {
            benchmark.iter(|| {
                let scan = discover_native_resources(black_box(&oversized_environment), &[])
                    .unwrap_or_else(|error| panic!("bounded discovery: {error}"));
                assert_eq!(scan.candidates.len(), 1);
                assert_eq!(scan.candidates[0].files.len(), 1);
                black_box(scan);
            });
        },
    );
    group.finish();
}

criterion_group!(benches, discovery);
criterion_main!(benches);
