//! Authoring tests and the fixtures they share.

use super::bundle_transaction::commit_metadata;
use super::fs_support::{digest, ensure_directory};
use super::journal::recover_authoring;
use super::journal::write_journal;
use super::write_session::{FOREIGN_WAIT, LockWait, ON_WAIT};
use super::*;
use crate::library_store::{LibraryStore, RevisionOrigins};
use crate::test_support::{head_revision_id, skill_input, source_ref};
use domain::harness::HarnessId;
use domain::identifiers::{BundleDigest, RevisionId};
use domain::three_way::FileChoice;
use domain::{
    identifiers::ResourceId,
    inputs::{AddProjectInput, ImportResourceInput, UpdateResourceInput},
    installation::ChangeKind,
    resource::{ResourceOrigin, SourceStatus},
};
use serde_json::Value;
use std::cell::RefCell;
use std::collections::VecDeque;
use std::process::{Command, Stdio};
use std::thread;
use std::time::{Duration, Instant};
use tempfile::tempdir;

mod attempts;
mod library_transfer;
mod native_adoption;
mod portable;
mod projects;
mod receipts;
mod recovery;
mod resource_writes;
mod saved_copies;
mod upstream;

const CHILD_ROOT_ENV: &str = "STORAGE_LOCK_CHILD_ROOT";

const CHILD_READY_ENV: &str = "STORAGE_LOCK_CHILD_READY";

const CHILD_RELEASE_ENV: &str = "STORAGE_LOCK_CHILD_RELEASE";

fn load_authority_snapshot(root: &Path) -> Result<LibrarySnapshot, LibraryError> {
    let mut store = LibraryStore::open(root)?;
    store.authoritative_snapshot()
}

struct SequenceIds {
    values: RefCell<VecDeque<String>>,
}

impl SequenceIds {
    fn new(values: &[&str]) -> Self {
        Self {
            values: RefCell::new(values.iter().map(ToString::to_string).collect()),
        }
    }
}

impl IdGenerator for SequenceIds {
    fn next_id(&self) -> String {
        self.values
            .borrow_mut()
            .pop_front()
            .unwrap_or_else(|| "missing-test-id".to_owned())
    }
}

struct FixedClock(&'static str);

impl Clock for FixedClock {
    fn now(&self) -> String {
        self.0.to_owned()
    }
}

fn author(ids: &[&str]) -> ResourceAuthoring<SequenceIds, FixedClock> {
    ResourceAuthoring::new(
        SequenceIds::new(ids),
        FixedClock("2026-08-08T12:34:56.789Z"),
    )
}

fn adopted_input(name: &str, content: &str, source_id: &str) -> AdoptedResourceInput {
    AdoptedResourceInput {
        invocation_policy: domain::resource::InvocationPolicy::default(),
        instruction: None,
        name: name.to_owned(),
        description: format!("{name} description"),
        kind: ResourceKind::Skill,
        format: RepresentationFormat::AgentSkill,
        entrypoint_path: "SKILL.md".into(),
        files: vec![AdoptedResourceFile {
            relative_path: "SKILL.md".into(),
            content: content.as_bytes().to_vec(),
            executable: false,
            media_type: "text/markdown".into(),
        }],
        sources: vec![source_ref(
            source_id,
            HarnessId::Cursor,
            &format!("/native/{source_id}"),
        )],
        linked_resource_id: None,
        delivered_command_harness: None,
        declared: domain::discovery::DeclaredMetadata::default(),
    }
}

#[test]
fn library_write_session_holds_the_lock_until_drop() -> Result<(), Box<dyn std::error::Error>> {
    let root = tempdir()?;
    let session = LibraryWriteSession::acquire(root.path())?;

    assert!(matches!(
        LibraryLock::acquire(root.path()),
        Err(AuthoringError::Locked { .. })
    ));
    drop(session);
    assert!(LibraryLock::acquire(root.path()).is_ok());
    Ok(())
}

/// Writers on different threads of one process queue for the lock: a second writer waits for
/// the first to finish instead of failing as if another process owned the Library.
#[test]
fn a_writer_on_another_thread_waits_for_the_in_process_holder()
-> Result<(), Box<dyn std::error::Error>> {
    let root = tempdir()?;
    let session = LibraryWriteSession::acquire(root.path())?;
    let (waiting_sender, waiting) = std::sync::mpsc::channel();
    let (acquired_sender, acquired) = std::sync::mpsc::channel();
    let path = root.path().to_path_buf();
    let writer = thread::spawn(move || {
        ON_WAIT.set(Some(Box::new(move |wait| {
            let _ = waiting_sender.send(wait);
        })));
        let result = LibraryWriteSession::acquire(&path).map(drop);
        let _ = acquired_sender.send(());
        result
    });
    // The second writer says it waits for this process's holder just before it blocks.
    assert_eq!(
        waiting.recv_timeout(Duration::from_secs(10))?,
        LockWait::InProcessHolder
    );
    // While the first session is held the second writer is still waiting: it has neither
    // acquired the lock nor given up with an error.
    assert_eq!(
        acquired.try_recv(),
        Err(std::sync::mpsc::TryRecvError::Empty),
        "the second writer finished while the first session was held"
    );
    assert!(!writer.is_finished());
    drop(session);

    acquired.recv_timeout(Duration::from_secs(10))?;
    let result = writer.join().map_err(|_| "writer panicked")?;
    assert!(result.is_ok(), "{:?}", result.err());
    Ok(())
}

/// Re-entering the lock on the thread that holds it can never succeed by waiting, so it still
/// fails at once.
#[test]
fn a_writer_reentering_its_own_lock_fails_at_once() -> Result<(), Box<dyn std::error::Error>> {
    let root = tempdir()?;
    let _session = LibraryWriteSession::acquire(root.path())?;
    let started = Instant::now();
    assert!(matches!(
        LibraryWriteSession::acquire(root.path()),
        Err(AuthoringError::Locked { .. })
    ));
    assert!(started.elapsed() < Duration::from_secs(1));
    Ok(())
}

/// A child spawned by any thread briefly keeps a copy of every open descriptor, including the
/// lock file's, until it execs; on macOS that copy keeps the `flock` held after this process
/// released it. The next writer must wait that copy out instead of reporting another writer.
#[test]
fn a_writer_waits_out_a_released_lock_a_spawning_child_still_holds()
-> Result<(), Box<dyn std::error::Error>> {
    let root = tempdir()?;
    drop(LibraryWriteSession::acquire(root.path())?);
    // The inherited copy: the same lock file locked through a description no writer owns.
    let inherited = fs::File::open(root.path().join(LOCK_FILE))?;
    inherited.try_lock()?;
    // The copy goes away only once the writer is waiting for it, so the writer must wait it
    // out rather than find the lock already free.
    let (polling, polled) = std::sync::mpsc::channel();
    let releaser = thread::spawn(move || {
        let waited = polled.recv().is_ok();
        drop(inherited);
        waited
    });
    ON_WAIT.set(Some(Box::new(move |wait| {
        if wait == LockWait::ForeignHolder {
            let _ = polling.send(());
        }
    })));

    let session = LibraryWriteSession::acquire(root.path());
    ON_WAIT.set(None);
    let waited = releaser.join().map_err(|_| "releaser panicked")?;

    assert!(waited, "the writer never waited for the inherited copy");
    assert!(session.is_ok(), "{:?}", session.err());
    Ok(())
}

#[test]
fn second_process_cannot_enter_an_active_write_transaction()
-> Result<(), Box<dyn std::error::Error>> {
    let root = tempdir()?;
    let ready = root.path().join("child-ready");
    let release = root.path().join("child-release");
    let executable = std::env::current_exe()?;
    let mut child = Command::new(executable)
        .arg("--exact")
        .arg("--ignored")
        .arg("authoring::tests::lock_holder_child")
        .arg("--nocapture")
        .env(CHILD_ROOT_ENV, root.path())
        .env(CHILD_READY_ENV, &ready)
        .env(CHILD_RELEASE_ENV, &release)
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()?;
    let deadline = Instant::now() + Duration::from_secs(5);
    while !ready.exists() && Instant::now() < deadline {
        if child.try_wait()?.is_some() {
            return Err("lock-holder child exited before acquiring the lock".into());
        }
        thread::sleep(Duration::from_millis(10));
    }
    if !ready.exists() {
        let _ = child.kill();
        return Err("lock-holder child did not become ready".into());
    }

    // The child holds the lock for as long as this test lets it, so waiting it out for long
    // proves nothing more than waiting briefly.
    FOREIGN_WAIT.set(Some(Duration::from_millis(50)));
    let waited = std::rc::Rc::new(std::cell::Cell::new(false));
    let noted = std::rc::Rc::clone(&waited);
    ON_WAIT.set(Some(Box::new(move |wait| {
        noted.set(noted.get() || wait == LockWait::ForeignHolder);
    })));
    let result = author(&["resource-1", "tx-1"])
        .create_resource(root.path(), skill_input("Locked Skill", "content"));
    ON_WAIT.set(None);
    FOREIGN_WAIT.set(None);
    fs::write(&release, b"release")?;
    let status = child.wait()?;
    assert!(
        waited.get(),
        "the writer waited for the other process first"
    );
    assert!(status.success());
    assert!(matches!(result, Err(AuthoringError::Locked { .. })));
    assert!(!root.path().join(super::super::STATE_FILE).exists());
    Ok(())
}

#[test]
#[ignore = "spawned by second_process_cannot_enter_an_active_write_transaction"]
fn lock_holder_child() -> Result<(), Box<dyn std::error::Error>> {
    let Some(root) = std::env::var_os(CHILD_ROOT_ENV) else {
        return Ok(());
    };
    let ready = std::env::var_os(CHILD_READY_ENV).ok_or("missing child ready path")?;
    let release = std::env::var_os(CHILD_RELEASE_ENV).ok_or("missing child release path")?;
    let _lock = LibraryLock::acquire(Path::new(&root))?;
    fs::write(&ready, b"ready")?;
    let deadline = Instant::now() + Duration::from_secs(5);
    while !Path::new(&release).exists() && Instant::now() < deadline {
        thread::sleep(Duration::from_millis(10));
    }
    if !Path::new(&release).exists() {
        return Err("parent did not release child lock".into());
    }
    Ok(())
}
