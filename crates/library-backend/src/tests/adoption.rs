//! Native resource adoption.

use super::*;
use crate::source_reconciliation::{SourceInventory, refresh_snapshot_resources};

#[test]
fn adoption_mutation_preserves_native_bytes_and_publishes_indexed_state()
-> Result<(), Box<dyn Error>> {
    let library = tempdir()?;
    let home = tempdir()?;
    let native_skill = home.path().join(".cursor/skills/review");
    fs::create_dir_all(&native_skill)?;
    let native_content = "---\nname: review\ndescription: Review code\n---\n\n# Review\n";
    fs::write(native_skill.join("SKILL.md"), native_content)?;
    let before = fs::read(native_skill.join("SKILL.md"))?;
    let environment = HarnessEnvironment::for_home(home.path());
    let scan = discover_native_resources(&environment, &[])?;
    assert_eq!(scan.report.items.len(), 1);
    assert_eq!(scan.report.items[0].status, DiscoveryStatus::New);

    let coordinator = LibraryCoordinator::new(
        LibraryId::from_u128(1),
        SqliteLibraryBackend::new(library.path(), environment),
        CoordinatorConfig::default(),
    );
    let result = coordinator.execute(LibraryCommand::Mutate {
        generation: coordinator.current_generation()?,
        mutation: LibraryMutation::AdoptNativeResources {
            candidates: scan.candidates.into_boxed_slice(),
        },
    })?;
    let CommandResult::Mutation {
        read_model,
        outcome:
            MutationOutcome::Adoption {
                adopted_count,
                remaining_review_count,
                failures,
                ..
            },
        ..
    } = result
    else {
        return Err("adoption mutation did not complete".into());
    };
    assert_eq!(adopted_count, 1);
    assert_eq!(remaining_review_count, 0);
    assert!(failures.is_empty());
    assert_eq!(read_model.resource_count, 1);
    let adopted = load_test_snapshot(library.path())?.resources[0].clone();
    assert_eq!(adopted.sources.len(), 1);
    assert_eq!(
        load_resource_files(library.path(), &adopted)?.files()[0].content,
        before
    );
    assert_eq!(fs::read(native_skill.join("SKILL.md"))?, before);
    Ok(())
}

#[test]
#[ignore = "manual read-only scan of KITLING_SMOKE_HOME (a temporary home when unset) with an isolated temporary Library"]
#[allow(clippy::too_many_lines)]
fn real_home_automatic_adoption_smoke() -> Result<(), Box<dyn Error>> {
    let started = std::time::Instant::now();
    // Never resolve the process HOME: scan an explicitly named home, or an empty temporary one.
    let temporary_home = tempdir()?;
    let environment =
        HarnessEnvironment::for_home(std::env::var_os("KITLING_SMOKE_HOME").map_or_else(
            || temporary_home.path().to_path_buf(),
            std::path::PathBuf::from,
        ));
    let library = tempdir()?;
    let initial = discover_native_resources(&environment, &[])?;
    eprintln!(
        "real-home discovery elapsed: {:.3}s",
        started.elapsed().as_secs_f64()
    );
    let mut statuses = std::collections::BTreeMap::<String, usize>::new();
    for candidate in &initial.candidates {
        *statuses
            .entry(format!("{:?}", candidate.item.status))
            .or_default() += 1;
    }
    eprintln!(
        "real-home discovery: candidates={}, statuses={statuses:?}",
        initial.candidates.len()
    );
    let mut importable = Vec::new();
    for candidate in initial.candidates {
        if matches!(
            candidate.item.status,
            DiscoveryStatus::New | DiscoveryStatus::Updated | DiscoveryStatus::Adopted
        ) {
            importable.push(candidate);
        } else {
            eprintln!(
                "skipped {:?}: {} ({:?})",
                candidate.item.status, candidate.item.name, candidate.item.diagnostics
            );
        }
    }
    assert!(
        !importable.is_empty(),
        "real-home smoke must discover resources"
    );
    let coordinator = LibraryCoordinator::new(
        LibraryId::from_u128(1),
        SqliteLibraryBackend::new(library.path(), environment.clone()),
        CoordinatorConfig::default(),
    );
    let mut adopted_total = 0;
    let batch_size = std::env::var("KITLING_ADOPTION_PROBE_BATCH_SIZE")
        .ok()
        .map(|value| value.parse::<usize>())
        .transpose()?
        .unwrap_or(512);
    assert!(batch_size > 0);
    let max_batch_bytes = importable
        .chunks(batch_size)
        .map(|batch| {
            batch
                .iter()
                .flat_map(|candidate| &candidate.item.files)
                .map(|file| file.size)
                .sum::<u64>()
        })
        .max()
        .unwrap_or(0);
    eprintln!("real-home maximum batch bytes: {max_batch_bytes}");
    let adoption_started = std::time::Instant::now();
    for batch in importable.chunks(batch_size) {
        let CommandResult::Mutation {
            outcome:
                MutationOutcome::Adoption {
                    adopted_count,
                    linked_count,
                    remaining_review_count,
                    failures,
                    ..
                },
            ..
        } = coordinator.execute(LibraryCommand::Mutate {
            generation: coordinator.current_generation()?,
            mutation: LibraryMutation::AdoptNativeResources {
                candidates: batch.to_vec().into_boxed_slice(),
            },
        })?
        else {
            return Err("real-home adoption did not complete".into());
        };
        assert!(
            failures.is_empty(),
            "real-home adoption failures: {failures:?}"
        );
        assert_eq!(remaining_review_count, 0);
        adopted_total += adopted_count + linked_count;
        if adopted_total % 64 == 0 || usize::try_from(adopted_total)? == importable.len() {
            eprintln!(
                "real-home adoption progress: {adopted_total}/{}",
                importable.len()
            );
        }
    }
    eprintln!(
        "real-home adoption elapsed: {:.3}s (batch size {batch_size})",
        adoption_started.elapsed().as_secs_f64()
    );
    if let Ok(limit) = std::env::var("KITLING_SETUP_MAX_SECONDS") {
        let limit = limit.parse::<f64>()?;
        assert!(
            started.elapsed().as_secs_f64() <= limit,
            "discovery and import exceeded {limit}s: {:.3}s",
            started.elapsed().as_secs_f64()
        );
    }
    drop(coordinator);
    let reopened = LibraryCoordinator::new(
        LibraryId::from_u128(1),
        SqliteLibraryBackend::new(library.path(), environment.clone()),
        CoordinatorConfig::default(),
    );
    reopened.execute(LibraryCommand::Refresh {
        generation: reopened.current_generation()?,
    })?;
    let snapshot = load_test_snapshot(library.path())?;
    // Scan every supported Harness again, including dormant Harness locations.
    eprintln!(
        "real-home canonical resource count: {}",
        snapshot.resources.len()
    );
    let rescanned = refresh_snapshot_resources(
        &snapshot,
        &environment,
        &mut SourceInventory::default(),
        &SourceRefreshRequest::full_scan(),
        &harnesses::inventory::supported_harnesses(),
    )?;
    let mut verified_locations = 0;
    let mut verified_files = 0;
    for candidate in &importable {
        let observed = rescanned
            .candidates
            .iter()
            .find(|observed| observed.candidate.item.id == candidate.item.id)
            .ok_or_else(|| format!("candidate missing after restart: {}", candidate.item.name))?;
        if observed.candidate.item.status != DiscoveryStatus::Adopted {
            eprintln!(
                "real-home verification mismatch: name={}, initial_fingerprint={}, observed_fingerprint={}, files_unchanged={}, diagnostics={:?}",
                candidate.item.name,
                candidate.item.fingerprint,
                observed.candidate.item.fingerprint,
                observed.candidate.files == candidate.files,
                observed.candidate.item.diagnostics,
            );
            for source in snapshot
                .resources
                .iter()
                .flat_map(|resource| &resource.sources)
            {
                if observed
                    .candidate
                    .item
                    .locations
                    .iter()
                    .any(|location| source_matches_location(source, location))
                {
                    eprintln!(
                        "matching source: harness={:?}, logical_path={}, real_path={}, adopted_digest={}",
                        source.harness,
                        source.logical_path,
                        source.real_path,
                        source.adopted_digest,
                    );
                }
            }
        }
        assert_eq!(
            observed.candidate.item.status,
            DiscoveryStatus::Adopted,
            "resource was not loaded after restart: {}",
            candidate.item.name
        );
        assert_eq!(
            observed.candidate.files, candidate.files,
            "native bytes changed: {}",
            candidate.item.name
        );
        for location in &candidate.item.locations {
            let source = snapshot
                .resources
                .iter()
                .flat_map(|resource| &resource.sources)
                .find(|source| source_matches_location(source, location))
                .ok_or_else(|| format!("source missing: {}", candidate.item.name))?;
            assert!(
                domain::bundle_digest::bundle_digest_matches(
                    &source.adopted_digest,
                    &candidate.item.files
                ),
                "source baseline differs: {}",
                candidate.item.name
            );
            verified_files += candidate.files.len();
            verified_locations += 1;
        }
    }
    assert_eq!(usize::try_from(adopted_total)?, importable.len());
    eprintln!(
        "real-home verified: importable={}, adopted={}, canonical_resources={}, source_locations={}, baseline_files={}, cold_start_adopted={}, native_bytes_unchanged=true",
        importable.len(),
        adopted_total,
        snapshot.resources.len(),
        verified_locations,
        verified_files,
        importable.len()
    );
    Ok(())
}

fn paths_match(left: &str, right: &str) -> bool {
    if left == right {
        return true;
    }
    match (
        Path::new(left).canonicalize(),
        Path::new(right).canonicalize(),
    ) {
        (Ok(left), Ok(right)) => left == right,
        _ => false,
    }
}

/// Compares a persisted source with one discovered location while collapsing filesystem aliases.
fn source_matches_location(
    source: &NativeSourceRef,
    location: &domain::discovery::DiscoveryLocation,
) -> bool {
    source.harness == location.harness
        && source.scope == location.scope
        && source.project_id == location.project_id
        && source.format == location.format
        && (paths_match(&source.real_path, &location.real_path)
            || paths_match(&source.logical_path, &location.logical_path))
}
