//! `cargo xtask verify --library-copy <library> --adhoc <scenario.json>`: runs one ad hoc
//! scenario on a copy of a person's own Library, several times, and reports the app's own
//! timings (docs/agent-verification.md, Library copies; docs/performance.md).
//!
//! The real Library and its harness folders are only read: the database through SQLite's
//! online backup opened read-only, everything else through APFS clones (`cp -c`), once, into
//! `target/verify/library-snapshot/`. Each run clones that snapshot into a fresh sandbox,
//! rewrites every path under the real home into the sandbox, and scans the copy; one place
//! still naming somewhere outside the sandbox refuses the run (exit 2) before the app starts.
//! Nothing here records baselines or stamps `last-pass`.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command as ProcessCommand;

use anyhow::{Context, Result};
use clap::Args;
use gpui_verify_xtask::{
    EXIT_REGRESSION, EXIT_USAGE, Profile, Shots, VerifyOptions, failure,
    runner::{self, Frames, Invocation, ScenarioResult, Status},
};
use serde::{Deserialize, Serialize};
use storage::library_copy::{
    Fence, Rewrite, named_paths, rewrite_database, rewrite_symlinks, scan, snapshot_database,
};

use super::verify::CONFIG;
use crate::support::fs::repo_root;

/// The sandbox file the runner reads to find the copy (`verify_app_library_copy.rs`).
const MANIFEST: &str = "library-copy.json";
/// Written last into a finished snapshot.
const SNAPSHOT_DONE: &str = "snapshot.json";
/// Symlinks followed into further harness folders before the snapshot gives up.
const MAX_LINKS: usize = 10_000;

/// `--library-copy` and its options, beside `cargo xtask verify`'s own.
#[derive(Debug, Args)]
pub struct Options {
    /// Run the `--adhoc` scenario on a copy of this Library (a person's own, such as
    /// `~/Library/Application Support/Kitling/Library`) instead of the fixture. The Library and
    /// its harness folders are only read; see docs/agent-verification.md.
    #[arg(
        long,
        value_name = "LIBRARY",
        requires = "adhoc",
        conflicts_with_all = ["full", "changed", "update_baselines", "scenarios"]
    )]
    pub library_copy: Option<PathBuf>,
    /// Runs of the scenario, each on a fresh copy; the report gives the median and slowest.
    #[arg(long, value_name = "N", requires = "library_copy", default_value_t = 5)]
    pub runs: usize,
    /// Build the runner in release: timings from a debug build mislead.
    #[arg(long, requires = "library_copy")]
    pub release: bool,
    /// Take the snapshot of the Library again, even when one exists.
    #[arg(long, requires = "library_copy")]
    pub fresh_snapshot: bool,
}

/// What [`MANIFEST`] tells the runner.
#[derive(Debug, Serialize)]
struct Manifest<'a> {
    real_home: &'a Path,
    template: &'a Path,
    ledger: &'a Path,
}

/// What a snapshot holds, in [`SNAPSHOT_DONE`].
#[derive(Debug, Deserialize, Serialize)]
struct Snapshot {
    library: PathBuf,
    real_home: PathBuf,
    taken_at: String,
    copied: usize,
    linked: usize,
}

/// Runs `options.adhoc` on copies of `library`.
///
/// # Errors
///
/// Usage `2` (no scenario, an unreadable Library, or a copy the scan refused), a failed frame
/// `4`, and the runner's own failures.
pub fn run(options: &VerifyOptions, copy: &Options, library: &Path) -> Result<()> {
    let root = repo_root()?;
    let adhoc = options
        .adhoc
        .as_deref()
        .ok_or_else(|| failure(EXIT_USAGE, "--library-copy runs one --adhoc scenario"))?
        .canonicalize()
        .context("could not read the --adhoc file")?;
    if copy.runs == 0 {
        return Err(failure(EXIT_USAGE, "--runs must be at least 1"));
    }
    let real_home = std::env::var_os("HOME")
        .map(PathBuf::from)
        .context("HOME is not set")?
        .canonicalize()
        .context("could not resolve HOME")?;
    let library = library
        .canonicalize()
        .with_context(|| format!("could not read the Library at {}", library.display()))?;
    if !library.join("workspace.db").is_file() {
        return Err(failure(
            EXIT_USAGE,
            format!("{} holds no workspace.db", library.display()),
        ));
    }
    let verify_dir = std::env::var_os("CARGO_TARGET_DIR")
        .map_or_else(|| root.join("target"), PathBuf::from)
        .join("verify");
    let snapshot = verify_dir.join("library-snapshot");
    ensure_snapshot(copy.fresh_snapshot, &library, &real_home, &snapshot)?;
    let profile = if copy.release {
        Profile::Release
    } else {
        Profile::Debug
    };
    let built = gpui_verify_xtask::build_runner_with(&CONFIG, &root, profile)?;
    let batch = verify_dir.join(format!(
        "library-copy-{}",
        chrono::Utc::now().format("%Y%m%d-%H%M%S")
    ));
    fs::create_dir_all(&batch).with_context(|| format!("could not create {}", batch.display()))?;
    let binary = gpui_verify_xtask::stage_runner(&built, &batch)?;
    let mut runs = Vec::new();
    for run in 1..=copy.runs {
        let sandbox = batch.join(format!("run-{run}"));
        let sandbox = prepare_sandbox(&snapshot, &sandbox, &library, &real_home)?;
        eprintln!(
            "verify: run {run} of {} in {}",
            copy.runs,
            sandbox.display()
        );
        let output = runner::run(&Invocation {
            config: &CONFIG,
            binary: &binary,
            sandbox: &sandbox,
            home: &sandbox.join("home"),
            data_dir: &sandbox.join("data"),
            out: &sandbox.join("out"),
            scenarios: &[],
            adhoc: Some(&adhoc),
            shots: Shots::Capture,
            frames: Frames::LightRegular,
        })?;
        let ledger = fs::read_to_string(sandbox.join("performance.jsonl")).unwrap_or_default();
        runs.push(Run {
            number: run,
            results: output.results,
            timings: Timings::from_ledger(&ledger),
        });
        remove_copy(&sandbox)?;
    }
    let report = Report {
        scenario: adhoc,
        profile: profile.directory(),
        summary: Summary::of(&runs),
        runs,
    };
    let report_path = batch.join("report.json");
    gpui_verify_xtask::write_json_atomic(&report_path, &report)?;
    if options.json {
        println!("{}", serde_json::to_string_pretty(&report)?);
    } else {
        report.print();
    }
    eprintln!("verify: library copy report: {}", report_path.display());
    let failed = report
        .runs
        .iter()
        .flat_map(|run| &run.results)
        .any(|result| result.status != Status::Pass);
    if failed {
        return Err(failure(
            EXIT_REGRESSION,
            format!("a frame failed; see {}", report_path.display()),
        ));
    }
    Ok(())
}

/// Snapshots `library` and the harness paths it names under `real_home` into `snapshot`.
/// Only reads both: the database through the online backup, everything else through clones.
fn take_snapshot(library: &Path, real_home: &Path, snapshot: &Path) -> Result<()> {
    eprintln!("verify: snapshotting {}", library.display());
    if snapshot.exists() {
        fs::remove_dir_all(snapshot)
            .with_context(|| format!("could not remove {}", snapshot.display()))?;
    }
    let library_copy = snapshot.join("library");
    fs::create_dir_all(&library_copy)?;
    for entry in fs::read_dir(library)? {
        let entry = entry?;
        let name = entry.file_name().to_string_lossy().into_owned();
        // The database comes through the backup below; locks and other databases (an
        // upgrade's backup, which names the same paths) stay behind.
        if is_database(&name) || has_extension(&name, "lock") {
            continue;
        }
        clone(&entry.path(), &library_copy.join(&name))?;
    }
    let database = library_copy.join("workspace.db");
    snapshot_database(&library.join("workspace.db"), &database)?;

    let named = named_paths(&database, real_home)?;
    let home_copy = snapshot.join("home");
    fs::create_dir_all(&home_copy)?;
    let in_copy = |path: &Path| {
        path.strip_prefix(real_home)
            .map(|rest| home_copy.join(rest))
    };
    let mut cloned: BTreeSet<PathBuf> = BTreeSet::new();
    for path in &named.copies {
        if fs::symlink_metadata(path).is_ok() && !cloned.iter().any(|done| path.starts_with(done)) {
            clone_or_skip(path, &in_copy(path)?)?;
            cloned.insert(path.clone());
        }
    }
    // A link-only source is a symlink in a harness folder into a plugin's folder: copy the
    // links beside the copied paths, then each folder a link points into, until none is left.
    let parents: BTreeSet<&Path> = named
        .copies
        .iter()
        .filter_map(|path| path.parent())
        .collect();
    for parent in parents {
        let Ok(entries) = fs::read_dir(parent) else {
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if entry.file_type().is_ok_and(|kind| kind.is_symlink())
                && !cloned.iter().any(|done| path.starts_with(done))
            {
                clone_or_skip(&path, &in_copy(&path)?)?;
                cloned.insert(path);
            }
        }
    }
    let mut linked = 0;
    let mut pending = symlinks_under(&home_copy)?;
    while let Some(link) = pending.pop() {
        linked += 1;
        if linked > MAX_LINKS {
            anyhow::bail!("more than {MAX_LINKS} symlinks to follow in the harness folders");
        }
        let real_link = real_home.join(link.strip_prefix(&home_copy)?);
        let target = fs::read_link(&link)?;
        let target = lexical(&real_link.parent().unwrap_or(real_home).join(target));
        let wanted = target.starts_with(real_home)
            && target != real_home
            && !named.folders.contains(&target)
            && !cloned.iter().any(|done| target.starts_with(done))
            && fs::symlink_metadata(&target).is_ok();
        if wanted {
            let destination = in_copy(&target)?;
            if clone_or_skip(&target, &destination)? {
                pending.extend(symlinks_under(&destination)?);
            }
            cloned.insert(target);
        }
    }
    for folder in &named.folders {
        let folder = in_copy(folder)?;
        if let Some(link) = link_on_the_way(&folder) {
            eprintln!(
                "verify: not making {}: {} is a link",
                folder.display(),
                link.display()
            );
        } else {
            fs::create_dir_all(folder)?;
        }
    }
    gpui_verify_xtask::write_json_atomic(
        &snapshot.join(SNAPSHOT_DONE),
        &Snapshot {
            library: library.to_path_buf(),
            real_home: real_home.to_path_buf(),
            taken_at: chrono::Utc::now().to_rfc3339(),
            copied: cloned.len(),
            linked,
        },
    )?;
    Ok(())
}

/// Clones `snapshot` into `sandbox`, points the copy at it, and scans it. Returns the sandbox's
/// canonical path.
///
/// # Errors
///
/// Exit `2` when the scan finds any place outside the sandbox: the runner never starts.
fn prepare_sandbox(
    snapshot: &Path,
    sandbox: &Path,
    library: &Path,
    real_home: &Path,
) -> Result<PathBuf> {
    fs::create_dir_all(sandbox.join("out"))?;
    let sandbox = sandbox.canonicalize()?;
    let (data, home) = (sandbox.join("data"), sandbox.join("home"));
    clone(&snapshot.join("library"), &data)?;
    clone(&snapshot.join("home"), &home)?;
    let rewrite = Rewrite::new([
        (library.to_path_buf(), data.clone()),
        (real_home.to_path_buf(), home.clone()),
    ])?;
    let database = data.join("workspace.db");
    let values = rewrite_database(&database, &rewrite)?;
    let links = rewrite_symlinks(&home, &rewrite)? + rewrite_symlinks(&data, &rewrite)?;
    let other_databases: Vec<PathBuf> = walk(&data)?
        .into_iter()
        .filter(|path| {
            path != &database
                && path
                    .file_name()
                    .is_some_and(|name| is_database(&name.to_string_lossy()))
        })
        .collect();
    let escapes = scan(
        &database,
        &[&home, &data],
        &Fence::new(real_home, &sandbox, &home)?,
    )?;
    if !other_databases.is_empty() || !escapes.is_empty() {
        for path in &other_databases {
            eprintln!("verify: unscanned database {}", path.display());
        }
        for escape in escapes.iter().take(20) {
            eprintln!("verify: {escape}");
        }
        return Err(failure(
            EXIT_USAGE,
            format!(
                "refusing the copy in {}: {} places name somewhere outside the sandbox and {} \
                 databases were not scanned",
                sandbox.display(),
                escapes.len(),
                other_databases.len()
            ),
        ));
    }
    eprintln!(
        "verify: copy rewritten ({values} values, {links} links) and scanned: nothing outside the sandbox"
    );
    fs::write(sandbox.join(CONFIG.sandbox_marker), b"")?;
    gpui_verify_xtask::write_json_atomic(
        &sandbox.join(MANIFEST),
        &Manifest {
            real_home,
            template: &data,
            ledger: &sandbox.join("performance.jsonl"),
        },
    )?;
    Ok(sandbox)
}

/// A SQLite database or one of its side files, by name.
fn is_database(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    has_extension(name, "db")
        || has_extension(name, "sqlite")
        || lower.contains(".db-")
        || lower.contains(".sqlite-")
}

fn has_extension(name: &str, extension: &str) -> bool {
    Path::new(name)
        .extension()
        .is_some_and(|found| found.eq_ignore_ascii_case(extension))
}

/// Takes the snapshot when asked or missing, and checks it is of `library`.
fn ensure_snapshot(fresh: bool, library: &Path, real_home: &Path, snapshot: &Path) -> Result<()> {
    if fresh || !snapshot.join(SNAPSHOT_DONE).is_file() {
        take_snapshot(library, real_home, snapshot)?;
    }
    let taken: Snapshot = serde_json::from_slice(
        &fs::read(snapshot.join(SNAPSHOT_DONE)).context("could not read the snapshot")?,
    )?;
    if taken.library != library || taken.real_home != real_home {
        return Err(failure(
            EXIT_USAGE,
            format!(
                "the snapshot is of {}; pass --fresh-snapshot to take one of {}",
                taken.library.display(),
                library.display()
            ),
        ));
    }
    eprintln!(
        "verify: library copy from the snapshot taken {} ({} harness paths, {} links)",
        taken.taken_at, taken.copied, taken.linked
    );
    Ok(())
}

/// Removes a finished run's copy: it is large and the person's. Its shots and ledger stay.
fn remove_copy(sandbox: &Path) -> Result<()> {
    for folder in ["home", "data", "frames"] {
        let path = sandbox.join(folder);
        if path.exists() {
            fs::remove_dir_all(&path)
                .with_context(|| format!("could not remove {}", path.display()))?;
        }
    }
    Ok(())
}

/// Clones `from` (a file, folder, or link, never followed) to `to`, whose parent is made.
///
/// # Errors
///
/// `to` already exists or lies under a symlink (a copied link still names the person's own
/// folder, so writing through it would write there), or `cp` failed.
fn clone(from: &Path, to: &Path) -> Result<()> {
    if let Some(link) = link_on_the_way(to) {
        anyhow::bail!(
            "refusing to clone into {}: {} is a link",
            to.display(),
            link.display()
        );
    }
    if fs::symlink_metadata(to).is_ok() {
        anyhow::bail!("refusing to clone over {}", to.display());
    }
    if let Some(parent) = to.parent() {
        fs::create_dir_all(parent)?;
    }
    let status = ProcessCommand::new("/bin/cp")
        .args(["-c", "-R", "-P"])
        .arg(from)
        .arg(to)
        .status()
        .context("could not run cp")?;
    anyhow::ensure!(
        status.success(),
        "could not clone {} to {}",
        from.display(),
        to.display()
    );
    Ok(())
}

/// [`clone`] for a harness path, skipped (and said so) when `to` lies under a copied link or
/// is already there. Returns whether it cloned.
fn clone_or_skip(from: &Path, to: &Path) -> Result<bool> {
    if let Some(link) = link_on_the_way(to) {
        eprintln!(
            "verify: not copying {}: {} is a link",
            from.display(),
            link.display()
        );
        return Ok(false);
    }
    if fs::symlink_metadata(to).is_ok() {
        return Ok(false);
    }
    clone(from, to).map(|()| true)
}

/// The first of `path`'s ancestors that is a symlink.
fn link_on_the_way(path: &Path) -> Option<PathBuf> {
    path.ancestors()
        .skip(1)
        .find(|ancestor| fs::symlink_metadata(ancestor).is_ok_and(|metadata| metadata.is_symlink()))
        .map(Path::to_path_buf)
}

/// Every path under `root`, links not followed.
fn walk(root: &Path) -> Result<Vec<PathBuf>> {
    let mut found = Vec::new();
    let mut pending = vec![root.to_path_buf()];
    while let Some(path) = pending.pop() {
        let kind = fs::symlink_metadata(&path)?.file_type();
        if kind.is_dir() {
            for entry in fs::read_dir(&path)? {
                pending.push(entry?.path());
            }
        }
        found.push(path);
    }
    Ok(found)
}

fn symlinks_under(root: &Path) -> Result<Vec<PathBuf>> {
    Ok(walk(root)?
        .into_iter()
        .filter(|path| fs::symlink_metadata(path).is_ok_and(|metadata| metadata.is_symlink()))
        .collect())
}

/// `path` with `.` and `..` resolved without reading the disk.
fn lexical(path: &Path) -> PathBuf {
    let mut resolved = PathBuf::new();
    for component in path.components() {
        match component {
            std::path::Component::ParentDir => {
                resolved.pop();
            }
            std::path::Component::CurDir => {}
            other => resolved.push(other),
        }
    }
    resolved
}

/// One run: the frame's result and its ledger's timings.
#[derive(Debug, Serialize)]
struct Run {
    number: usize,
    results: Vec<ScenarioResult>,
    timings: Timings,
}

/// The timings one run's performance ledger gives (milliseconds).
#[derive(Debug, Default, Serialize)]
struct Timings {
    /// `resource_mutation_submitted` events: one per mutation a window submitted.
    submitted: usize,
    /// First `delete_sheet_requested` → the next `delete_sheet_ready` (every member of the
    /// Delete sheet answered, so Delete can be pressed).
    click_to_sheet_ready_ms: Option<f64>,
    /// First submission → the next `change_shown` (a frame drew the change's result).
    click_to_result_ms: Option<f64>,
    /// First submission → the last write's `resource_mutation_end`.
    click_to_committed_ms: Option<f64>,
    /// Last `resource_mutation_end` → the next `sources_current`.
    committed_to_sources_ms: Option<f64>,
    /// Last `resource_mutation_end` → the next `page_accepted` (the Library page read again
    /// after the write, taken in by a window).
    committed_to_page_ms: Option<f64>,
    /// `resource_mutation` intervals (the write lane's work per mutation).
    writes: Span,
    /// From one write's end to the next's start.
    gaps: Span,
    /// The other timed steps: `mutation_commit`, `attention_recount`,
    /// `source_references_after_commit`, `mutation_publication`.
    steps: BTreeMap<String, Span>,
}

/// Count, total, median, and slowest of some durations (milliseconds).
#[derive(Debug, Default, Serialize)]
struct Span {
    count: usize,
    total_ms: f64,
    median_ms: Option<f64>,
    max_ms: Option<f64>,
}

impl Span {
    fn of(durations: &[f64]) -> Self {
        Self {
            count: durations.len(),
            total_ms: durations
                .iter()
                .fold(0.0, |total, duration| total + duration),
            median_ms: median(durations),
            max_ms: durations.iter().copied().reduce(f64::max),
        }
    }
}

#[derive(Debug, Deserialize)]
struct LedgerLine {
    name: String,
    phase: String,
    elapsed_ns: u64,
}

/// Timed steps reported besides the writes.
const STEPS: [&str; 4] = [
    "mutation_commit",
    "attention_recount",
    "source_references_after_commit",
    "mutation_publication",
];

impl Timings {
    fn from_ledger(ledger: &str) -> Self {
        let lines: Vec<LedgerLine> = ledger
            .lines()
            .filter_map(|line| serde_json::from_str(line).ok())
            .collect();
        #[allow(
            clippy::cast_precision_loss,
            reason = "milliseconds of a run, far below 2^52 ns"
        )]
        let at = |line: &LedgerLine| line.elapsed_ns as f64 / 1e6;
        let events = |name: &str| -> Vec<f64> {
            lines
                .iter()
                .filter(|line| line.name == name && line.phase == "event")
                .map(at)
                .collect()
        };
        let intervals = |base: &str| -> Vec<(f64, f64)> {
            let (start, end) = (format!("{base}_start"), format!("{base}_end"));
            let mut open = Vec::new();
            let mut pairs = Vec::new();
            for line in &lines {
                if line.name == start {
                    open.push(at(line));
                } else if line.name == end
                    && let Some(started) = open.pop()
                {
                    pairs.push((started, at(line)));
                }
            }
            pairs.sort_by(|a, b| a.0.total_cmp(&b.0));
            pairs
        };
        let submitted = events("resource_mutation_submitted");
        let sheet_requested = events("delete_sheet_requested");
        let sheet_ready = events("delete_sheet_ready");
        let shown = events("change_shown");
        let sources = events("sources_current");
        let pages = events("page_accepted");
        let writes = intervals("resource_mutation");
        let first_after =
            |times: &[f64], after: f64| times.iter().copied().find(|time| *time >= after);
        let click = submitted.first().copied();
        let committed = writes.iter().map(|(_, end)| *end).reduce(f64::max);
        Self {
            submitted: submitted.len(),
            click_to_sheet_ready_ms: sheet_requested.first().and_then(|requested| {
                first_after(&sheet_ready, *requested).map(|ready| ready - requested)
            }),
            click_to_result_ms: click
                .and_then(|click| first_after(&shown, click).map(|frame| frame - click)),
            click_to_committed_ms: click
                .zip(committed)
                .map(|(click, committed)| committed - click),
            committed_to_sources_ms: committed.and_then(|committed| {
                first_after(&sources, committed).map(|current| current - committed)
            }),
            committed_to_page_ms: committed.and_then(|committed| {
                first_after(&pages, committed).map(|accepted| accepted - committed)
            }),
            writes: Span::of(
                &writes
                    .iter()
                    .map(|(start, end)| end - start)
                    .collect::<Vec<_>>(),
            ),
            gaps: Span::of(
                &writes
                    .windows(2)
                    .map(|pair| pair[1].0 - pair[0].1)
                    .collect::<Vec<_>>(),
            ),
            steps: STEPS
                .iter()
                .map(|step| {
                    let durations: Vec<f64> = intervals(step)
                        .iter()
                        .map(|(start, end)| end - start)
                        .collect();
                    ((*step).to_owned(), Span::of(&durations))
                })
                .collect(),
        }
    }
}

fn median(values: &[f64]) -> Option<f64> {
    let mut sorted = values.to_vec();
    sorted.sort_by(f64::total_cmp);
    let middle = sorted.len() / 2;
    match sorted.len() {
        0 => None,
        length if length % 2 == 0 => Some(f64::midpoint(sorted[middle - 1], sorted[middle])),
        _ => Some(sorted[middle]),
    }
}

/// One measure across the runs.
#[derive(Debug, Serialize)]
struct Spread {
    median_ms: Option<f64>,
    slowest_ms: Option<f64>,
    runs: usize,
}

impl Spread {
    fn of(values: impl Iterator<Item = Option<f64>>) -> Self {
        let values: Vec<f64> = values.flatten().collect();
        Self {
            median_ms: median(&values),
            slowest_ms: values.iter().copied().reduce(f64::max),
            runs: values.len(),
        }
    }
}

/// Every measure across the runs, by name.
#[derive(Debug, Serialize)]
struct Summary(BTreeMap<String, Spread>);

impl Summary {
    fn of(runs: &[Run]) -> Self {
        let mut measures: BTreeMap<String, Spread> = BTreeMap::new();
        let mut add = |name: &str, value: fn(&Timings) -> Option<f64>| {
            measures.insert(
                name.to_owned(),
                Spread::of(runs.iter().map(|run| value(&run.timings))),
            );
        };
        add("click_to_sheet_ready", |timings| {
            timings.click_to_sheet_ready_ms
        });
        add("click_to_result", |timings| timings.click_to_result_ms);
        add("click_to_committed", |timings| {
            timings.click_to_committed_ms
        });
        add("committed_to_sources", |timings| {
            timings.committed_to_sources_ms
        });
        add("committed_to_page", |timings| timings.committed_to_page_ms);
        add("writes_total", |timings| {
            (timings.writes.count > 0).then_some(timings.writes.total_ms)
        });
        add("write_median", |timings| timings.writes.median_ms);
        add("gap_between_writes_median", |timings| {
            timings.gaps.median_ms
        });
        for step in STEPS {
            measures.insert(
                format!("{step}_total"),
                Spread::of(runs.iter().map(|run| {
                    run.timings
                        .steps
                        .get(step)
                        .filter(|span| span.count > 0)
                        .map(|span| span.total_ms)
                })),
            );
        }
        Self(measures)
    }
}

/// `target/verify/library-copy-<time>/report.json`.
#[derive(Debug, Serialize)]
struct Report {
    scenario: PathBuf,
    profile: &'static str,
    summary: Summary,
    runs: Vec<Run>,
}

impl Report {
    fn print(&self) {
        println!(
            "library copy: {} ({})",
            self.scenario.display(),
            self.profile
        );
        for run in &self.runs {
            let statuses: Vec<String> = run
                .results
                .iter()
                .map(|result| format!("{:?}", result.status).to_lowercase())
                .collect();
            println!(
                "  run {}: {} · {} mutations submitted · {} writes",
                run.number,
                statuses.join(", "),
                run.timings.submitted,
                run.timings.writes.count
            );
            for result in &run.results {
                for failure in &result.failures {
                    println!("    {} → {}", failure.expectation, failure.actual);
                }
            }
        }
        println!(
            "  {:<40} {:>12} {:>12} {:>5}",
            "measure", "median ms", "slowest ms", "runs"
        );
        let shown = |value: Option<f64>| {
            value.map_or_else(|| "—".to_owned(), |value| format!("{value:.1}"))
        };
        for (name, spread) in &self.summary.0 {
            println!(
                "  {name:<40} {:>12} {:>12} {:>5}",
                shown(spread.median_ms),
                shown(spread.slowest_ms),
                spread.runs
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_ledger_gives_click_result_write_gap_and_sources_timings() {
        let ledger = [
            ("delete_sheet_requested", "event", 40),
            ("delete_sheet_ready", "event", 70),
            ("resource_mutation_submitted", "event", 100),
            ("resource_mutation_start", "start", 110),
            ("mutation_commit_start", "start", 111),
            ("mutation_commit_end", "end", 150),
            ("resource_mutation_end", "end", 160),
            ("resource_mutation_start", "start", 200),
            ("resource_mutation_end", "end", 260),
            ("change_shown", "event", 270),
            ("sources_current", "event", 300),
            ("page_accepted", "event", 320),
        ]
        .iter()
        .map(|(name, phase, ms)| {
            format!(
                r#"{{"schema_version":1,"sequence":0,"name":"{name}","phase":"{phase}","elapsed_ns":{}}}"#,
                ms * 1_000_000
            )
        })
        .collect::<Vec<_>>()
        .join("\n");

        let timings = Timings::from_ledger(&ledger);

        assert_eq!(timings.submitted, 1);
        assert_eq!(timings.click_to_sheet_ready_ms, Some(30.0));
        assert_eq!(timings.click_to_result_ms, Some(170.0));
        assert_eq!(timings.click_to_committed_ms, Some(160.0));
        assert_eq!(timings.committed_to_sources_ms, Some(40.0));
        assert_eq!(timings.committed_to_page_ms, Some(60.0));
        assert_eq!(timings.writes.count, 2);
        assert_eq!(timings.writes.total_ms, 110.0);
        assert_eq!(timings.gaps.median_ms, Some(40.0));
        assert_eq!(timings.steps["mutation_commit"].total_ms, 39.0);
    }
}
