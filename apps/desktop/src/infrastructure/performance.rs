//! Privacy-safe lifecycle milestones used by local performance profiles.
//!
//! These events intentionally contain only bounded enum names, phase, duration, and a
//! process-local sequence number. They never carry Library paths, resource identifiers, prompts,
//! file contents, or account data. The events are diagnostic evidence; native xctrace remains the
//! source of truth for device-level timing when its templates are available.

use serde::Serialize;
use std::{
    fs::{self, File, OpenOptions},
    io::{self, Write},
    path::Path,
    sync::{
        Mutex, OnceLock,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
    time::{Duration, Instant},
};

use desktop_app::diagnostics::{Diagnostics, Milestone};

static NEXT_EVENT_ID: AtomicU64 = AtomicU64::new(1);
static PROCESS_STARTED: OnceLock<Instant> = OnceLock::new();
static LEDGER: OnceLock<Mutex<Option<Ledger>>> = OnceLock::new();
/// Whether `LEDGER` holds an open ledger, so milestones skip its lock when capture is off.
static LEDGER_ACTIVE: AtomicBool = AtomicBool::new(false);

const LEDGER_SCHEMA_VERSION: u32 = 1;

struct Ledger {
    file: File,
    sequence: u64,
}

impl Ledger {
    fn open(path: &Path) -> io::Result<Self> {
        if let Some(parent) = path
            .parent()
            .filter(|parent| !parent.as_os_str().is_empty())
        {
            fs::create_dir_all(parent)?;
        }
        let file = OpenOptions::new()
            .create(true)
            .truncate(true)
            .write(true)
            .open(path)?;
        Ok(Self { file, sequence: 0 })
    }

    fn write(&mut self, event: &LedgerEvent) -> io::Result<()> {
        serde_json::to_writer(&mut self.file, event).map_err(io::Error::other)?;
        self.file.write_all(b"\n")?;
        self.file.flush()?;
        self.sequence = self.sequence.saturating_add(1);
        Ok(())
    }
}

#[derive(Serialize)]
struct LedgerEvent {
    schema_version: u32,
    sequence: u64,
    name: String,
    phase: &'static str,
    elapsed_ns: u64,
    /// The process's resident memory, on the `resident_memory` sample only.
    #[serde(skip_serializing_if = "Option::is_none")]
    resident_bytes: Option<u64>,
}

/// Enables the opt-in application ledger used by the native performance runner.
///
/// The output path is used only as a destination. It is never written into the ledger, and all
/// event fields are bounded lifecycle names or monotonic process-relative timestamps.
pub fn initialize(output: Option<&Path>) {
    let _ = PROCESS_STARTED.set(Instant::now());
    let ledger = output.and_then(|path| match Ledger::open(path) {
        Ok(ledger) => Some(ledger),
        Err(error) => {
            tracing::warn!(error = %error, path = %path.display(), "performance ledger unavailable");
            None
        }
    });
    let active = ledger.is_some();
    if LEDGER.set(Mutex::new(ledger)).is_ok() {
        LEDGER_ACTIVE.store(active, Ordering::Release);
    }
}

pub fn enabled() -> bool {
    LEDGER_ACTIVE.load(Ordering::Acquire)
}

fn elapsed_ns() -> u64 {
    u64::try_from(
        PROCESS_STARTED
            .get_or_init(Instant::now)
            .elapsed()
            .as_nanos()
            .min(u128::from(u64::MAX)),
    )
    .unwrap_or(u64::MAX)
}

fn ledger_event(name: &'static str, phase: &'static str) {
    ledger_sample(name, phase, None);
}

fn ledger_sample(name: &'static str, phase: &'static str, resident_bytes: Option<u64>) {
    if !enabled() {
        return;
    }
    let Some(ledger) = LEDGER.get() else {
        return;
    };
    let Ok(mut ledger) = ledger.lock() else {
        return;
    };
    record_ledger_sample(&mut ledger, name, phase, resident_bytes);
    if ledger.is_none() {
        LEDGER_ACTIVE.store(false, Ordering::Release);
    }
}

#[cfg(test)]
fn record_ledger_event(ledger: &mut Option<Ledger>, name: &'static str, phase: &'static str) {
    record_ledger_sample(ledger, name, phase, None);
}

fn record_ledger_sample(
    ledger: &mut Option<Ledger>,
    name: &'static str,
    phase: &'static str,
    resident_bytes: Option<u64>,
) {
    let Some(active) = ledger.as_mut() else {
        return;
    };
    let event = LedgerEvent {
        schema_version: LEDGER_SCHEMA_VERSION,
        sequence: active.sequence,
        name: if phase == "event" {
            name.to_owned()
        } else {
            format!("{name}_{phase}")
        },
        phase,
        elapsed_ns: elapsed_ns(),
        resident_bytes,
    };
    if let Err(error) = active.write(&event) {
        tracing::warn!(error = %error, sequence = event.sequence, event = name, phase,
            "performance ledger write failed; capture disabled");
        *ledger = None;
    }
}

/// Records the process's resident memory in the ledger as a `resident_memory` event, off the
/// main thread: reading it runs `ps`, which must not delay the frame being measured.
fn sample_resident_memory() {
    if !enabled() {
        return;
    }
    let spawned = std::thread::Builder::new()
        .name("kitling-memory-sample".into())
        .spawn(|| {
            if let Some(bytes) = resident_bytes() {
                ledger_sample("resident_memory", "event", Some(bytes));
            } else {
                tracing::debug!("resident memory could not be read");
            }
        });
    if let Err(error) = spawned {
        tracing::debug!(error = %error, "resident memory sample not started");
    }
}

/// This process's resident set size, from `ps` (which reports kibibytes).
fn resident_bytes() -> Option<u64> {
    let output = std::process::Command::new("/bin/ps")
        .args(["-o", "rss=", "-p", &std::process::id().to_string()])
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    parse_resident_kibibytes(&String::from_utf8_lossy(&output.stdout))
}

fn parse_resident_kibibytes(text: &str) -> Option<u64> {
    text.trim().parse::<u64>().ok()?.checked_mul(1024)
}

/// The ledger and log name of `milestone`.
const fn milestone_name(milestone: Milestone) -> &'static str {
    use Milestone as M;
    match milestone {
        M::ProcessEntry => "process_entry",
        M::AppRunEntered => "app_run_entered",
        M::ComponentInitComplete => "component_init_complete",
        M::MenuBarReady => "menu_bar_ready",
        M::WindowRendererReady => "window_renderer_ready",
        M::WindowOrderedFront => "window_ordered_front",
        M::WindowDisplayLinkStarted => "window_display_link_started",
        M::SupervisorRegistered => "supervisor_registered",
        M::WindowRequested => "window_requested",
        M::WindowPlatformReady => "window_platform_ready",
        M::WindowRootCreated => "window_root_created",
        M::Reconcile => "indexed_reconcile",
        M::ResourcePage => "page_query",
        M::FirstIndexedData => "first_indexed_data",
        M::PageReceived => "page_received",
        M::PageAccepted => "page_accepted",
        M::ContentRendered => "content_rendered",
        M::AfterContentFrame => "after_content_frame",
        M::SetupReadyRendered => "setup_ready_rendered",
        M::AfterSetupReadyFrame => "after_setup_ready_frame",
        M::NativeAdoptionBatch => "native_adoption_batch",
        M::SourceObservation => "source_observation",
        M::ActivityObservation => "activity_observation",
        M::ResourceMutationSubmitted => "resource_mutation_submitted",
        M::ResourceMutation => "resource_mutation",
        M::QueryEdited => "query_edited",
        M::PageFrame => "page_frame",
        M::MutationCommit => "mutation_commit",
        M::AttentionRecount => "attention_recount",
        M::SourceReferencesAfterCommit => "source_references_after_commit",
        M::MutationPublication => "mutation_publication",
        M::SourcesCurrent => "sources_current",
        M::ChangeShown => "change_shown",
        M::DeleteSheetRequested => "delete_sheet_requested",
        M::DeleteSheetReady => "delete_sheet_ready",
        M::ResourceRead => "resource_read",
        M::RevisionsRead => "revisions_read",
        M::DeletionPlansRead => "deletion_plans_read",
        M::HarnessReconciliation => "harness_reconciliation",
        M::AutomaticHarnessMutation => "automatic_harness_mutation",
        M::LaneWork => "lane_work",
        M::SourcesRead => "sources_read",
        M::HarnessPluginsRead => "harness_plugins_read",
        M::LibrarySkillsRead => "library_skills_read",
        M::LibraryDelivery => "library_delivery",
        M::StatusDelivery => "status_delivery",
        M::WaitingApprovalsRead => "waiting_approvals_read",
    }
}

/// The production [`Diagnostics`]: a `tracing` debug line per milestone and, when
/// [`initialize`] opened one, the performance ledger.
pub struct PerformanceDiagnostics;

impl Diagnostics for PerformanceDiagnostics {
    fn enabled(&self) -> bool {
        enabled()
    }

    fn event(&self, milestone: Milestone) {
        let event_id = NEXT_EVENT_ID.fetch_add(1, Ordering::Relaxed);
        ledger_event(milestone_name(milestone), "event");
        if matches!(milestone, Milestone::AfterContentFrame) {
            sample_resident_memory();
        }
        tracing::debug!(
            target: "kitling.performance",
            milestone = milestone_name(milestone),
            phase = "event",
            event_id,
            "performance milestone"
        );
    }

    fn begin(&self, milestone: Milestone) -> u64 {
        let event_id = NEXT_EVENT_ID.fetch_add(1, Ordering::Relaxed);
        tracing::debug!(
            target: "kitling.performance",
            milestone = milestone_name(milestone),
            phase = "begin",
            event_id,
            "performance milestone"
        );
        ledger_event(milestone_name(milestone), "start");
        event_id
    }

    fn end(&self, milestone: Milestone, event_id: u64, elapsed: Duration) {
        let duration_ns =
            u64::try_from(elapsed.as_nanos().min(u128::from(u64::MAX))).unwrap_or(u64::MAX);
        tracing::debug!(
            target: "kitling.performance",
            milestone = milestone_name(milestone),
            phase = "end",
            event_id,
            duration_ns,
            "performance milestone"
        );
        ledger_event(milestone_name(milestone), "end");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn failed_ledger_write_reports_once_and_disables_capture() -> io::Result<()> {
        // Keep a second dispatcher registered while capturing. With a single live dispatcher,
        // tracing-core computes a new callsite's interest from the registering thread's default, so
        // a callsite first hit by a concurrent test without a subscriber stays disabled here.
        let _second_dispatcher =
            tracing::Dispatch::new(tracing::subscriber::NoSubscriber::default());
        let destination = tempfile::NamedTempFile::new()?;
        let capture = tempfile::NamedTempFile::new()?;
        let subscriber = tracing_subscriber::fmt()
            .with_ansi(false)
            .with_writer(Mutex::new(capture.reopen()?))
            .finish();
        let mut ledger = Some(Ledger {
            file: File::open(destination.path())?,
            sequence: 7,
        });
        tracing::subscriber::with_default(subscriber, || {
            record_ledger_event(&mut ledger, "library_open", "start");
            record_ledger_event(&mut ledger, "library_open", "end");
        });
        assert!(ledger.is_none());
        assert!(fs::read(destination.path())?.is_empty());
        let saved = fs::read_to_string(capture.path())?;
        assert_eq!(saved.matches("performance ledger write failed").count(), 1);
        assert!(saved.contains("sequence=7"));
        assert!(saved.contains("library_open"));
        assert!(saved.contains("error="));
        Ok(())
    }

    #[test]
    fn ledger_rejects_unavailable_destination_and_preserves_complete_events() -> io::Result<()> {
        let directory = tempfile::tempdir()?;
        assert!(Ledger::open(directory.path()).is_err());
        let destination = directory.path().join("nested/events.jsonl");
        let mut ledger = Some(Ledger::open(&destination)?);
        record_ledger_event(&mut ledger, "library_open", "start");
        record_ledger_event(&mut ledger, "library_open", "end");
        let saved = fs::read_to_string(destination)?;
        let records = saved
            .lines()
            .map(serde_json::from_str::<serde_json::Value>)
            .collect::<Result<Vec<_>, _>>()?;
        assert_eq!(records.len(), 2);
        assert_eq!(records[0]["sequence"], 0);
        assert_eq!(records[1]["sequence"], 1);
        assert_eq!(records[1]["name"], "library_open_end");
        Ok(())
    }
}
