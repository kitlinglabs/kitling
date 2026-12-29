//! What the Evals page and the command line read back: skills, their results and past runs.

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;
use std::sync::{Mutex, PoisonError};

use domain::eval_result::EvalResultV1;
use domain::eval_run::EvalRunId;
use domain::identifiers::{ResourceId, RevisionId};
use engine::commands::{CommandResult, LibraryCommand};
use engine::eval_estimate::TrialStats;
use engine::eval_overview::{EvalOverview, LoadedHead, LoadedSkill, SuiteError, build_overview};
use engine::eval_records::{EvalRevision, LatestEvalResults};
use engine::eval_reuse::RunContext;
use eval_runner::arm::{SkillLoadError, revision_arm_and_suite, revision_facts};
use eval_runner::trial::ArmInput;

use super::environment::EvalHarness;
use super::{EvalError, execute, read_revisions, unexpected};
use crate::library::LibraryRuntime;
use crate::preferences::eval_setup::EvalSetup;

/// The Evals overview's loaded heads and baselines, by Revision.
///
/// A Revision never changes, so one read (and its bytes verified) once is not read again
/// while it stays a head or a baseline; only those of the latest overview are kept.
#[derive(Default)]
pub struct HeadCache(Mutex<BTreeMap<RevisionId, (LoadedSkill, bool)>>);

impl HeadCache {
    fn get(&self, revision_id: &RevisionId, need_full: bool) -> Option<LoadedSkill> {
        let heads = self.heads();
        heads
            .get(revision_id)
            .filter(|(_, is_full)| !need_full || *is_full)
            .map(|(loaded, _)| loaded.clone())
    }

    /// Loads every `(resource_id, revision_id, full)` not already held in the cache in one
    /// batched Library read, then parses and hashes them in parallel.
    fn load_missing(
        &self,
        runtime: &LibraryRuntime,
        requests: &[(ResourceId, RevisionId, bool)],
    ) -> Result<(), EvalError> {
        let needed = self.missing_revisions(requests);
        if needed.is_empty() {
            return Ok(());
        }
        let batch_keys: Vec<(ResourceId, RevisionId)> = needed
            .iter()
            .map(|(revision_id, (resource_id, _))| (resource_id.clone(), revision_id.clone()))
            .collect();
        let fetched = read_revisions(runtime, batch_keys)?;
        let work: Vec<RevisionWork> = fetched
            .into_iter()
            .map(|(revision_id, result)| {
                let full = needed.get(&revision_id).is_some_and(|(_, full)| *full);
                RevisionWork {
                    revision_id,
                    full,
                    result,
                }
            })
            .collect();
        let parsed = parse_revisions_parallel(work);
        self.insert_parsed(parsed);
        Ok(())
    }

    fn missing_revisions(
        &self,
        requests: &[(ResourceId, RevisionId, bool)],
    ) -> BTreeMap<RevisionId, (ResourceId, bool)> {
        let mut needed: BTreeMap<RevisionId, (ResourceId, bool)> = BTreeMap::new();
        let heads = self.heads();
        for (resource_id, revision_id, full) in requests {
            let cached_ok = heads
                .get(revision_id)
                .is_some_and(|(_, is_full)| !*full || *is_full);
            if cached_ok {
                continue;
            }
            needed
                .entry(revision_id.clone())
                .and_modify(|(_, existing_full)| *existing_full |= *full)
                .or_insert_with(|| (resource_id.clone(), *full));
        }
        drop(heads);
        needed
    }

    fn insert_parsed(&self, parsed: Vec<(RevisionId, bool, Option<LoadedSkill>)>) {
        let mut heads = self.heads();
        for (revision_id, full, outcome) in parsed {
            if let Some(loaded) = outcome {
                heads.insert(revision_id, (loaded, full));
            }
        }
        drop(heads);
    }

    #[cfg(test)]
    pub(super) fn loaded(
        &self,
        revision_id: &RevisionId,
        read: impl FnOnce() -> Result<EvalRevision, EvalError>,
    ) -> LoadedSkill {
        if let Some(held) = self.get(revision_id, true) {
            return held;
        }
        let revision = match read() {
            Ok(revision) => revision,
            Err(error) => return Err(suite_error(&error)),
        };
        let loaded = loaded_head(revision).map_err(|error| skill_load_error(&error));
        self.heads()
            .insert(revision_id.clone(), (loaded.clone(), true));
        loaded
    }

    fn keep_only(&self, heads: &BTreeSet<&RevisionId>) {
        self.heads()
            .retain(|revision_id, _| heads.contains(revision_id));
    }

    pub(super) fn heads(
        &self,
    ) -> std::sync::MutexGuard<'_, BTreeMap<RevisionId, (LoadedSkill, bool)>> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

struct RevisionWork {
    revision_id: RevisionId,
    full: bool,
    result: Result<EvalRevision, String>,
}

fn parse_revisions_parallel(
    work: Vec<RevisionWork>,
) -> Vec<(RevisionId, bool, Option<LoadedSkill>)> {
    let parse_one = |item: RevisionWork| {
        // A read the Library couldn't answer is not cached, so the next overview tries again.
        let loaded = item.result.ok().map(|revision| {
            let parsed = if item.full {
                loaded_head(revision)
            } else {
                loaded_baseline(revision)
            };
            parsed.map_err(|error| skill_load_error(&error))
        });
        (item.revision_id, item.full, loaded)
    };
    let workers = std::thread::available_parallelism()
        .map_or(1, std::num::NonZeroUsize::get)
        .min(work.len());
    if workers <= 1 {
        return work.into_iter().map(parse_one).collect();
    }
    let chunk_size = work.len().div_ceil(workers);
    let mut chunks: Vec<Vec<RevisionWork>> = Vec::with_capacity(workers);
    let mut iter = work.into_iter();
    loop {
        let chunk: Vec<_> = iter.by_ref().take(chunk_size).collect();
        if chunk.is_empty() {
            break;
        }
        chunks.push(chunk);
    }
    std::thread::scope(|scope| {
        let handles: Vec<_> = chunks
            .into_iter()
            .map(|chunk| scope.spawn(move || chunk.into_iter().map(parse_one).collect::<Vec<_>>()))
            .collect();
        let mut results = Vec::new();
        for handle in handles {
            if let Ok(part) = handle.join() {
                results.extend(part);
            }
        }
        results
    })
}

#[cfg(test)]
pub(super) fn suite_error(error: &EvalError) -> SuiteError {
    match error {
        EvalError::Skill(error) => skill_load_error(error),
        error => SuiteError {
            message: "Kitling couldn't read this version from your Library.".to_owned(),
            detail: error.to_string(),
        },
    }
}

fn skill_load_error(error: &SkillLoadError) -> SuiteError {
    let message = match error {
        SkillLoadError::Folder(_) => "Kitling couldn't read the skill's files.".to_owned(),
        SkillLoadError::NoEntrypoint => {
            "The skill has no SKILL.md, or SKILL.md isn't text.".to_owned()
        }
        SkillLoadError::Invalid(_) | SkillLoadError::Bundle(_) => {
            "The skill's files don't make a valid skill.".to_owned()
        }
        // The reader's own words stay under Details; the sentence names only the case.
        SkillLoadError::Suite(error) => error.case.as_ref().map_or_else(
            || "The cases under evals/ aren't in a form Kitling reads.".to_owned(),
            |case| format!("The case “{case}” under evals/ isn't in a form Kitling reads."),
        ),
    };
    SuiteError {
        message,
        detail: error.to_string(),
    }
}

/// What a next run of a skill on the Evals page runs on.
///
/// `setup`'s harnesses in order, each at its version in `probed` (Set up evals' cached probe),
/// on `setup`'s models, judged on its drafting model. Without a setup nothing runs, so nothing
/// is reused or stale.
#[must_use]
pub fn run_context(setup: Option<&EvalSetup>, probed: &[EvalHarness]) -> RunContext {
    let Some(setup) = setup else {
        return RunContext::default();
    };
    RunContext {
        harnesses: setup
            .harnesses()
            .map(|harness| {
                let version = probed
                    .iter()
                    .find(|probe| probe.harness == harness)
                    .and_then(|probe| probe.probed.as_ref().ok())
                    .cloned();
                (harness, version)
            })
            .collect(),
        models: setup
            .models()
            .iter()
            .map(|(harness, model)| (*harness, model.as_str().to_owned()))
            .collect(),
        efforts: setup.efforts().clone(),
        judge_model: Some(setup.drafting_model().as_str().to_owned()),
    }
}

/// Reads everything the Evals page shows.
///
/// The skills, each one's newest arms, each head Revision (an untested skill's too, for its
/// Quality checks) and each listed skill's baseline (once per Revision, [`HeadCache`]), and the
/// Library's loads in the 7 and 30 days up to `now_ms`, and what a next run runs on (`context`,
/// [`run_context`]). A skill's baseline is always the version before its head.
pub fn read_overview(
    runtime: &LibraryRuntime,
    context: &RunContext,
    now_ms: i64,
) -> Result<EvalOverview, EvalError> {
    let CommandResult::EvalSkills { skills } = execute(runtime, |generation| {
        LibraryCommand::ReadEvalSkills { generation }
    })?
    else {
        return Err(unexpected("an eval read"));
    };
    let results = latest_results(runtime)?;
    // Read after the results: a run they show running that the lane doesn't run now was cut
    // short by a quit or crash, and its trials count as an interrupted run's.
    // Every id the run going records counts as live: a check's admission records the update's
    // own cases under an id of their own ([`Going::run_own_cases`]).
    let live = runtime.scheduler().eval_lane().recording();
    let stale: Vec<EvalRunId> = results
        .running
        .iter()
        .filter(|run_id| !live.contains(run_id))
        .cloned()
        .collect();
    let results = if stale.is_empty() {
        results
    } else {
        match execute(runtime, |generation| LibraryCommand::InterruptEvalRuns {
            generation,
            runs: stale,
        })? {
            CommandResult::EvalRunsInterrupted { .. } => latest_results(runtime)?,
            _ => return Err(unexpected("an eval write")),
        }
    };
    let cache = runtime.eval_heads();
    let any_listed = skills.iter().any(engine::eval_records::EvalSkill::listed);
    let mut requests: Vec<(ResourceId, RevisionId, bool)> = Vec::new();
    let mut head_targets: Vec<(&ResourceId, &RevisionId)> = Vec::new();
    let mut baseline_targets: Vec<&RevisionId> = Vec::new();
    let mut kept: BTreeSet<&RevisionId> = BTreeSet::new();
    // Only read untested skills' bundles when no listed skills exist (the empty-state picker
    // page needs their Quality checks to suggest skills). When listed skills exist, skipping
    // untested skills avoids reading and hashing every skill in the Library on first load.
    for skill in &skills {
        let Some(head) = skill.head() else {
            continue;
        };
        if any_listed && !skill.listed() {
            continue;
        }
        requests.push((skill.resource_id.clone(), head.revision_id.clone(), true));
        head_targets.push((&skill.resource_id, &head.revision_id));
        kept.insert(&head.revision_id);
        if !skill.listed() {
            continue;
        }
        if let Some(baseline) = skill.previous() {
            requests.push((
                skill.resource_id.clone(),
                baseline.revision_id.clone(),
                false,
            ));
            baseline_targets.push(&baseline.revision_id);
            kept.insert(&baseline.revision_id);
        }
    }
    cache.load_missing(runtime, &requests)?;
    let mut loaded = BTreeMap::new();
    for (resource_id, revision_id) in head_targets {
        let entry = cache.get(revision_id, true).unwrap_or_else(|| {
            Err(SuiteError {
                message: "Kitling couldn't read this version from your Library.".to_owned(),
                detail: format!("revision {revision_id} was not available"),
            })
        });
        loaded.insert(resource_id.clone(), entry);
    }
    let mut versions = BTreeMap::new();
    for revision_id in baseline_targets {
        if let Some(entry) = cache.get(revision_id, false) {
            versions.insert(revision_id.clone(), entry);
        }
    }
    cache.keep_only(&kept);
    Ok(EvalOverview {
        trial_stats: read_trial_stats(runtime)?,
        loads: read_recent_loads(runtime, now_ms)?,
        ..build_overview(&skills, &results, &loaded, &versions, context)
    })
}

fn read_recent_loads(
    runtime: &LibraryRuntime,
    now_ms: i64,
) -> Result<BTreeMap<ResourceId, engine::eval_overview::RecentLoads>, EvalError> {
    match execute(runtime, |generation| LibraryCommand::ReadRecentLoads {
        generation,
        now_ms,
    })? {
        CommandResult::RecentLoads { loads } => Ok(loads),
        _ => Err(unexpected("an activity read")),
    }
}

fn latest_results(runtime: &LibraryRuntime) -> Result<LatestEvalResults, EvalError> {
    match execute(runtime, |generation| {
        LibraryCommand::ReadEvalLatestResults { generation }
    })? {
        CommandResult::EvalLatestResults { results } => Ok(results),
        _ => Err(unexpected("an eval read")),
    }
}

pub fn read_trial_stats(runtime: &LibraryRuntime) -> Result<TrialStats, EvalError> {
    match execute(runtime, |generation| LibraryCommand::ReadEvalTrialStats {
        generation,
    })? {
        CommandResult::EvalTrialStats { stats } => Ok(stats),
        _ => Err(unexpected("an eval read")),
    }
}

/// What the Evals overview shows of a skill's head Revision.
///
/// That is its suite, its Quality checks, Security level and idle cost, and the results
/// committed in its files. Tests that can't be read leave the rest: they are reported beside it.
pub fn loaded_head(revision: EvalRevision) -> Result<LoadedHead, SkillLoadError> {
    let (arm, suite) = revision_arm_and_suite(revision)?;
    let committed = match &arm {
        ArmInput::Revision { bundle, .. } => {
            let files: Vec<(String, &[u8])> = bundle
                .files()
                .iter()
                .map(|file| (file.relative_path.clone(), file.content.as_slice()))
                .collect();
            committed_results(&files)
        }
        ArmInput::NoSkill => Vec::new(),
    };
    let (suite, suite_error) = match suite {
        Ok(suite) => (suite, None),
        Err(error) => (None, Some(skill_load_error(&SkillLoadError::Suite(error)))),
    };
    Ok(LoadedHead {
        facts: revision_facts(&arm),
        delivered: Some(arm.delivered_digest()),
        suite,
        suite_error,
        committed,
    })
}

/// Lightweight load for a baseline revision: skips Quality/Security facts and committed
/// `evals/results/*.json` scanning since `build_overview` only uses a baseline's delivered
/// digest and suite cases.
fn loaded_baseline(revision: EvalRevision) -> Result<LoadedHead, SkillLoadError> {
    let (arm, suite) = revision_arm_and_suite(revision)?;
    let (suite, suite_error) = match suite {
        Ok(suite) => (suite, None),
        Err(error) => (None, Some(skill_load_error(&SkillLoadError::Suite(error)))),
    };
    Ok(LoadedHead {
        facts: None,
        delivered: Some(arm.delivered_digest()),
        suite,
        suite_error,
        committed: Vec::new(),
    })
}

/// The committed results in a skill's files: `evals/results/*.json`, each a record or an array
/// of records. A record that isn't a valid `EvalResultV1` is skipped, never trusted.
pub(super) fn committed_results(files: &[(String, &[u8])]) -> Vec<(String, EvalResultV1)> {
    let mut records = Vec::new();
    for (path, bytes) in files {
        let Some(name) = path.strip_prefix("evals/results/") else {
            continue;
        };
        if name.contains('/')
            || !Path::new(name)
                .extension()
                .is_some_and(|extension| extension.eq_ignore_ascii_case("json"))
        {
            continue;
        }
        let Ok(value) = serde_json::from_slice::<serde_json::Value>(bytes) else {
            continue;
        };
        let values = match value {
            serde_json::Value::Array(values) => values,
            single => vec![single],
        };
        records.extend(values.into_iter().filter_map(|value| {
            EvalResultV1::from_json(&value.to_string())
                .ok()
                .map(|record| (path.clone(), record))
        }));
    }
    records
}
