use super::*;
use desktop_app::library_watch::{PRESENCE_POLL_INTERVAL, PresencePollSchedule};
use std::time::{Duration, Instant};

type TestResult = Result<(), Box<dyn std::error::Error>>;

/// Never exists, so test watchers cannot observe the real user's Harness folders.
const TEST_HOME: &str = "/nonexistent/kitling-unit-test-home";

fn start(
    data_root: &Path,
    source_roots: &[PathBuf],
    activity_roots: &[ActivityWatchRoot],
) -> Result<LibraryWatchRuntime, LibraryWatchError> {
    start_with_sources_activity_and_detection(
        data_root,
        WatchedRoots {
            sources: source_roots,
            plugins: &[],
        },
        activity_roots,
        &[],
        Some(Path::new(TEST_HOME)),
        // These tests read the watch plan and presence polling, never a native event; only the
        // tests in nextest's `native-watch` group need real FSEvents.
        Watching::Inert,
    )
}

fn forward(
    root: &Path,
    source_roots: &[PathBuf],
    sender: &Sender<()>,
    mailbox: &WatchMailbox,
    event: Event,
) {
    forward_watch_result_with_sources(
        root,
        WatchedRoots {
            sources: source_roots,
            plugins: &[],
        },
        &[],
        &[],
        sender,
        mailbox,
        Ok(event),
    );
}

#[test]
fn plugin_root_events_ask_only_for_a_plugin_observation() -> TestResult {
    let temporary = tempfile::tempdir()?;
    let library = temporary.path().join("library");
    let claude = temporary.path().join("home/.claude");
    std::fs::create_dir_all(&library)?;
    std::fs::create_dir_all(claude.join("plugins/cache"))?;
    let settings = claude.join("settings.json");
    let cache = claude.join("plugins/cache");
    let plugin_roots = [settings.clone(), cache.clone()];
    let (sender, _receiver) = async_channel::bounded(1);
    let mailbox = WatchMailbox::default();
    for path in [
        settings.clone(),
        cache.join("acme/tools/1.0.0/skills/notes/SKILL.md"),
    ] {
        forward_watch_result_with_sources(
            &library,
            WatchedRoots {
                sources: &[],
                plugins: &plugin_roots,
            },
            &[],
            &[],
            &sender,
            &mailbox,
            Ok(Event::new(EventKind::Modify(ModifyKind::Data(
                notify::event::DataChange::Content,
            )))
            .add_path(path)),
        );
    }
    assert_eq!(
        drain_pending(&mailbox),
        vec![WatchMessage::Event(WatchInvalidation {
            plugins: true,
            ..WatchInvalidation::default()
        })]
    );

    let mut runtime = start_with_sources_activity_and_detection(
        &library,
        WatchedRoots {
            sources: &[],
            plugins: &plugin_roots,
        },
        &[],
        &[],
        Some(Path::new(TEST_HOME)),
        Watching::Inert,
    )?;
    assert!(runtime.catch_up_invalidation().plugin_observation());
    std::fs::write(&settings, "{}")?;
    assert_eq!(
        runtime.poll_presence(),
        Some(WatchInvalidation {
            plugins: true,
            plugin_root_changed: true,
            ..WatchInvalidation::default()
        }),
        "a plugin root appearing re-arms so its later changes are watched"
    );
    Ok(())
}

/// Polls in real time: the watcher's thread delivers through a channel this cannot block on.
fn wait_for_invalidation(
    runtime: &LibraryWatchRuntime,
    wanted: impl Fn(&WatchInvalidation) -> bool,
) -> Option<WatchInvalidation> {
    let deadline = Instant::now() + Duration::from_secs(10);
    let mut seen: Option<WatchInvalidation> = None;
    while Instant::now() < deadline {
        for message in runtime.drain_messages() {
            if let WatchMessage::Event(invalidation) = message {
                seen = WatchInvalidation::coalesce(seen.into_iter().chain([invalidation]));
            }
        }
        if seen.as_ref().is_some_and(&wanted) {
            return seen;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    seen
}

#[test]
fn a_plugin_root_created_after_arming_is_watched_after_its_rearm() -> TestResult {
    let temporary = tempfile::tempdir()?;
    let base = temporary.path().canonicalize()?;
    let library = base.join("library");
    let claude = base.join("home/.claude");
    std::fs::create_dir_all(&library)?;
    std::fs::create_dir_all(&claude)?;
    let settings = claude.join("settings.local.json");
    // A source root gives the rearmed watcher something to report before the edit.
    let skills = claude.join("skills");
    std::fs::create_dir_all(&skills)?;
    let mut runtime = start_with_sources_activity_and_detection(
        &library,
        WatchedRoots {
            sources: std::slice::from_ref(&skills),
            plugins: std::slice::from_ref(&settings),
        },
        &[],
        &[],
        Some(Path::new(TEST_HOME)),
        Watching::Native,
    )?;
    assert!(!runtime.plan.source_roots_watched.contains(&settings));

    std::fs::write(&settings, "{}")?;
    let appeared = runtime
        .poll_presence()
        .ok_or("the plugin record appearing was not observed")?;
    assert!(appeared.plugin_observation());
    assert!(appeared.needs_plugin_rearm());
    runtime.rearm()?;
    assert!(runtime.plan.source_roots_watched.contains(&settings));

    // Once the rearmed watcher reports a later write, everything before it has been reported
    // too, so the plugin edit that follows is the only plugin change left to see.
    std::fs::write(skills.join("probe"), "probe")?;
    wait_for_invalidation(&runtime, |change| change.sources.is_some())
        .ok_or("the rearmed watcher reported nothing")?;
    std::fs::write(&settings, r#"{"enabledPlugins":{}}"#)?;
    let edited = wait_for_invalidation(&runtime, WatchInvalidation::plugin_observation)
        .ok_or("an edit to the appeared plugin record was not observed")?;
    assert!(edited.plugin_observation());
    Ok(())
}

/// Returns once macOS has reported everything already done under `base`. It numbers file events in
/// order and a new watcher starts after the latest number, so one started now sees none of it.
#[cfg(target_os = "macos")]
fn wait_for_earlier_events(base: &Path) -> TestResult {
    use notify::Watcher as _;

    let probe = base.join("probe");
    let (sender, receiver) = std::sync::mpsc::channel();
    let mut watcher = notify::recommended_watcher(sender)?;
    watcher.watch(base, RecursiveMode::Recursive)?;
    std::fs::write(&probe, "probe")?;
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        let event: Event =
            receiver.recv_timeout(deadline.saturating_duration_since(Instant::now()))??;
        if event.paths.contains(&probe) {
            return Ok(());
        }
    }
}

fn plugin_change() -> WatchInvalidation {
    WatchInvalidation {
        plugins: true,
        ..WatchInvalidation::default()
    }
}

/// Both files are watched themselves, not through their folder, and saved by writing a new file
/// over them: how Kitling delivers an Instruction and how most tools save their settings.
#[cfg(target_os = "macos")]
#[test]
fn a_watched_file_saved_over_stays_watched_without_a_rearm() -> TestResult {
    let temporary = tempfile::tempdir()?;
    let base = temporary.path().canonicalize()?;
    let library = base.join("library");
    let claude = base.join("home/.claude");
    std::fs::create_dir_all(&library)?;
    std::fs::create_dir_all(&claude)?;
    let instruction = claude.join("CLAUDE.md");
    let settings = claude.join("settings.json");
    std::fs::write(&instruction, "# Notes")?;
    std::fs::write(&settings, "{}")?;
    // A late report of the folders being created would look like the watched roots being replaced.
    wait_for_earlier_events(&base)?;
    let runtime = start_with_sources_activity_and_detection(
        &library,
        WatchedRoots {
            sources: std::slice::from_ref(&instruction),
            plugins: std::slice::from_ref(&settings),
        },
        &[],
        &[],
        Some(Path::new(TEST_HOME)),
        Watching::Native,
    )?;
    let save_over = |path: &Path, content: &str| -> std::io::Result<()> {
        let staged = base.join("staged");
        std::fs::write(&staged, content)?;
        std::fs::rename(&staged, path)
    };
    let both = |change: &WatchInvalidation| change.sources.is_some() && change.plugins;
    // The second save is of the files the first one put there.
    for content in ["one", "two"] {
        save_over(&instruction, content)?;
        save_over(&settings, content)?;
        assert_eq!(
            wait_for_invalidation(&runtime, both),
            Some(WatchInvalidation {
                sources: Some(RootedRequest {
                    root_changed: false,
                    request: SourceRefreshRequest::paths(
                        [instruction.clone()],
                        [instruction.clone()]
                    ),
                }),
                ..plugin_change()
            }),
            "{content}"
        );
    }
    std::fs::remove_file(&instruction)?;
    let removed = wait_for_invalidation(&runtime, WatchInvalidation::needs_source_rearm);
    assert!(
        removed.is_some_and(|change| change.needs_source_rearm()),
        "a removed root is looked for again"
    );
    Ok(())
}

#[test]
fn plugin_root_replacement_rearms_and_inner_writes_do_not() {
    let settings = PathBuf::from("/tmp/home/.claude/settings.json");
    let cache = PathBuf::from("/tmp/home/.claude/plugins/cache");
    let event = |kind: EventKind, path: &Path| Event::new(kind).add_path(path.to_path_buf());
    let rearms = |root: &Path, event: &Event| {
        watch_invalidation::for_plugin_root(root, event, || false)
            .is_some_and(|change| change.plugin_observation() && change.needs_plugin_rearm())
    };
    assert!(rearms(
        &settings,
        &event(
            EventKind::Modify(ModifyKind::Name(RenameMode::To)),
            &settings
        )
    ));
    assert!(rearms(
        &settings,
        &event(EventKind::Remove(RemoveKind::File), &settings)
    ));
    assert!(rearms(
        &cache,
        &event(EventKind::Create(CreateKind::Folder), &cache)
    ));
    assert!(rearms(
        &cache,
        &event(
            EventKind::Create(CreateKind::Folder),
            Path::new("/tmp/home/.claude/plugins")
        )
    ));
    let write = |path: &Path| {
        event(
            EventKind::Modify(ModifyKind::Data(notify::event::DataChange::Content)),
            path,
        )
    };
    assert!(!rearms(&settings, &write(&settings)));
    assert_eq!(
        watch_invalidation::for_plugin_root(
            &settings,
            &event(
                EventKind::Modify(ModifyKind::Name(RenameMode::To)),
                &settings
            ),
            || true
        ),
        Some(plugin_change()),
        "a watch that follows the replaced file keeps running"
    );
    assert!(!rearms(
        &cache,
        &event(
            EventKind::Create(CreateKind::File),
            &cache.join("acme/tools/1.0.0/skills/notes/SKILL.md")
        )
    ));
    assert!(!rearms(
        &cache,
        &write(&cache.join("acme/tools/1.0.0/README.md"))
    ));
}

#[test]
fn presence_polling_pauses_while_energy_constrained_and_resumes_after() {
    let start = Instant::now();
    let mut schedule = PresencePollSchedule::starting_at(start);
    assert!(
        !schedule.take_due(start, false),
        "not due before the interval"
    );
    assert_eq!(schedule.deadline(), start + PRESENCE_POLL_INTERVAL);

    let due = schedule.deadline();
    assert!(
        !schedule.take_due(due, true),
        "an energy-constrained check skips the filesystem poll"
    );
    assert_eq!(
        schedule.deadline(),
        due + PRESENCE_POLL_INTERVAL,
        "a skipped poll still re-arms the next check"
    );

    let resumed = schedule.deadline();
    assert!(
        schedule.take_due(resumed, false),
        "the first check after the constraint lifts polls again"
    );
    assert_eq!(schedule.deadline(), resumed + PRESENCE_POLL_INTERVAL);
}
use engine::library_runtime::SourceRefreshRequest;
use engine::usage::ActivityScanRequest;
use notify::event::{AccessKind, CreateKind, Flag, ModifyKind, RemoveKind, RenameMode};

fn root() -> PathBuf {
    PathBuf::from("/tmp/kitling-library")
}

fn codex_usage_source() -> UsageSourceKey {
    let Ok(source_id) =
        engine::usage::UsageSourceId::try_new(harnesses::usage::CODEX_USAGE_SOURCE_ID)
    else {
        panic!("static Codex usage source id is invalid");
    };
    UsageSourceKey::new(domain::harness::HarnessId::Codex, source_id)
}

fn usage_change(paths: &[&str]) -> UsageSourceChange {
    let paths = paths.iter().map(|path| {
        UsageChangedPath::try_new(*path)
            .unwrap_or_else(|error| panic!("invalid fixture path: {error}"))
    });
    UsageSourceChange::new(codex_usage_source(), paths)
        .unwrap_or_else(|error| panic!("invalid fixture change: {error}"))
}

#[test]
fn database_events_are_ignored_and_canonical_events_trigger_refreshes() {
    let root = root();
    let database = Event::new(EventKind::Modify(ModifyKind::Data(
        notify::event::DataChange::Content,
    )))
    .add_path(root.join("workspace.db"));
    let canonical = Event::new(EventKind::Create(CreateKind::File))
        .add_path(root.join("resources/one/canonical/SKILL.md"));
    let canonical_dir = Event::new(EventKind::Remove(RemoveKind::Folder))
        .add_path(root.join("resources/one/canonical"));

    assert_eq!(watch_invalidation::for_library_root(&root, &database), None);
    assert!(
        watch_invalidation::for_library_root(&root, &canonical)
            .is_some_and(|invalidation| invalidation.library_refresh())
    );
    assert!(
        watch_invalidation::for_library_root(&root, &canonical_dir)
            .is_some_and(|invalidation| invalidation.library_refresh())
    );
}

#[test]
fn root_renames_and_rescan_events_rearm_the_recursive_watch() {
    let root = root();
    let renamed = Event::new(EventKind::Modify(ModifyKind::Name(RenameMode::Both)))
        .add_path(root.with_extension("old"))
        .add_path(root.clone());
    let rescan = Event::new(EventKind::Other).set_flag(Flag::Rescan);

    assert!(
        watch_invalidation::for_library_root(&root, &renamed)
            .is_some_and(|invalidation| invalidation.root_changed())
    );
    assert_eq!(
        watch_invalidation::for_library_root(&root, &rescan),
        Some(WatchInvalidation {
            library: Some(LibraryWatchChange {
                resource_ids: None,
                root_changed: true,
                rescan: true,
            }),
            sources: None,
            activity: None,
            harness_detection_changed: false,
            plugins: false,
            plugin_root_changed: false,
        })
    );
}

#[test]
fn access_and_transaction_sidecar_events_are_ignored() {
    let root = root();
    let access =
        Event::new(EventKind::Access(AccessKind::Read)).add_path(root.join("workspace.db"));
    let lock =
        Event::new(EventKind::Modify(ModifyKind::Any)).add_path(root.join(".kitling-library.lock"));
    let journal = Event::new(EventKind::Create(CreateKind::File))
        .add_path(root.join(".kitling-authoring-transaction.json"));
    let state_temporary =
        Event::new(EventKind::Create(CreateKind::File)).add_path(root.join(".state-123.tmp"));
    let canonical_staging = Event::new(EventKind::Create(CreateKind::Folder))
        .add_path(root.join("resources/one/canonical.staging"));

    assert_eq!(watch_invalidation::for_library_root(&root, &access), None);
    assert_eq!(watch_invalidation::for_library_root(&root, &lock), None);
    assert_eq!(watch_invalidation::for_library_root(&root, &journal), None);
    assert_eq!(
        watch_invalidation::for_library_root(&root, &state_temporary),
        None
    );
    assert_eq!(
        watch_invalidation::for_library_root(&root, &canonical_staging),
        None
    );
}

#[test]
fn watcher_mailbox_coalesces_bursts_without_losing_root_rearm_flags() {
    let root = root();
    let (sender, receiver) = async_channel::bounded(1);
    let mailbox = WatchMailbox::default();
    let canonical = Event::new(EventKind::Create(CreateKind::File))
        .add_path(root.join("resources/one/canonical/SKILL.md"));
    let rescan = Event::new(EventKind::Other).set_flag(Flag::Rescan);

    forward(&root, &[], &sender, &mailbox, canonical);
    forward(&root, &[], &sender, &mailbox, rescan);

    assert!(receiver.try_recv().is_ok());
    assert_eq!(
        drain_pending(&mailbox),
        vec![WatchMessage::Event(WatchInvalidation {
            library: Some(LibraryWatchChange {
                resource_ids: None,
                root_changed: true,
                rescan: true,
            }),
            sources: None,
            activity: None,
            harness_detection_changed: false,
            plugins: false,
            plugin_root_changed: false,
        })]
    );
}

#[test]
fn source_events_trigger_only_a_read_only_source_refresh() {
    let root = root().join("native");
    let changed = Event::new(EventKind::Modify(ModifyKind::Data(
        notify::event::DataChange::Content,
    )))
    .add_path(root.join("skills/review/SKILL.md"));
    let removed = Event::new(EventKind::Remove(RemoveKind::Folder)).add_path(root.clone());

    assert_eq!(
        watch_invalidation::for_source_root(&root, &changed, || false),
        Some(WatchInvalidation {
            library: None,
            sources: Some(RootedRequest {
                root_changed: false,
                request: SourceRefreshRequest::paths(
                    [root.clone()],
                    [root.join("skills/review/SKILL.md")],
                ),
            }),
            activity: None,
            harness_detection_changed: false,
            plugins: false,
            plugin_root_changed: false,
        })
    );
    assert_eq!(
        watch_invalidation::for_source_root(&root, &removed, || false),
        Some(WatchInvalidation {
            library: None,
            sources: Some(RootedRequest::sources_root_changed()),
            activity: None,
            harness_detection_changed: false,
            plugins: false,
            plugin_root_changed: false,
        })
    );
}

#[test]
fn what_a_delivery_stages_beside_a_copy_is_no_source_change() {
    let root = PathBuf::from("/tmp/home/.claude/skills");
    let copy = root.join("pdf");
    let sidecar = |suffix: &str| {
        root.join(format!(
            ".pdf.kitling-7f0c1b52-7a4b-4c52-9d0e-2b8f6f1f3a10.{suffix}"
        ))
    };
    let event = |kind: EventKind, paths: &[&Path]| {
        let event = paths
            .iter()
            .fold(Event::new(kind), |event, path| event.add_path(path.into()));
        watch_invalidation::for_source_root(&root, &event, || false)
    };
    for staged in [
        sidecar("stage"),
        sidecar("stage").join("SKILL.md"),
        sidecar("backup"),
        sidecar("journal.json"),
        sidecar("discard").join("scripts/check.sh"),
    ] {
        for kind in [
            EventKind::Create(CreateKind::Any),
            EventKind::Modify(ModifyKind::Metadata(notify::event::MetadataKind::Any)),
            EventKind::Remove(RemoveKind::Any),
        ] {
            assert_eq!(
                event(kind, &[&staged]),
                None,
                "{kind:?} at {}",
                staged.display()
            );
        }
    }
    assert_eq!(
        event(
            EventKind::Modify(ModifyKind::Name(RenameMode::Both)),
            &[&sidecar("stage"), &copy]
        ),
        Some(WatchInvalidation {
            sources: Some(RootedRequest {
                root_changed: false,
                request: SourceRefreshRequest::paths([root.clone()], [copy.clone()]),
            }),
            ..WatchInvalidation::default()
        })
    );
}

#[test]
fn editing_a_file_source_root_is_not_a_root_replacement() {
    let root = PathBuf::from("/tmp/project/AGENTS.md");
    let sources_when = |still_watched: bool, kind: EventKind, path: &Path| {
        watch_invalidation::for_source_root(&root, &Event::new(kind).add_path(path.into()), || {
            still_watched
        })
        .and_then(|invalidation| invalidation.sources)
    };
    let sources = |kind: EventKind, path: &Path| sources_when(false, kind, path);
    assert_eq!(
        sources(
            EventKind::Modify(ModifyKind::Data(notify::event::DataChange::Content)),
            &root
        ),
        Some(RootedRequest {
            root_changed: false,
            request: SourceRefreshRequest::paths([root.clone()], [root.clone()]),
        })
    );
    assert_eq!(
        sources(
            EventKind::Modify(ModifyKind::Metadata(notify::event::MetadataKind::Any)),
            &root
        ),
        Some(RootedRequest {
            root_changed: false,
            request: SourceRefreshRequest::paths([root.clone()], []),
        })
    );
    let ancestor = Path::new("/tmp/project");
    for (kind, path) in [
        (EventKind::Modify(ModifyKind::Name(RenameMode::To)), &*root),
        (EventKind::Remove(RemoveKind::File), &*root),
        (EventKind::Create(CreateKind::File), &*root),
        (
            EventKind::Modify(ModifyKind::Name(RenameMode::Any)),
            ancestor,
        ),
    ] {
        assert_eq!(
            sources(kind, path),
            Some(RootedRequest::sources_root_changed()),
            "{kind:?} at {}",
            path.display()
        );
        let ordinary = RootedRequest {
            root_changed: false,
            request: SourceRefreshRequest::paths([root.clone()], [root.clone()]),
        };
        assert_eq!(
            sources_when(true, kind, path),
            Some(if path == ancestor {
                RootedRequest::sources_root_changed()
            } else {
                ordinary
            }),
            "{kind:?} at {}, still watched",
            path.display()
        );
    }
}

#[test]
fn unrelated_harness_runtime_files_do_not_trigger_source_reconciliation() {
    let codex = PathBuf::from("/tmp/home/.codex");
    let session = Event::new(EventKind::Modify(ModifyKind::Data(
        notify::event::DataChange::Content,
    )))
    .add_path(codex.join("sessions/2026/08/15/rollout.jsonl"));
    let history = Event::new(EventKind::Modify(ModifyKind::Data(
        notify::event::DataChange::Content,
    )))
    .add_path(codex.join("history.jsonl"));
    let skill = Event::new(EventKind::Modify(ModifyKind::Data(
        notify::event::DataChange::Content,
    )))
    .add_path(codex.join("skills/review/SKILL.md"));

    let roots = discovery_watch_roots_for_harnesses(
        &HarnessEnvironment::for_home("/tmp/home"),
        &[],
        [domain::harness::HarnessId::Codex],
    );
    let triggers = |event: &Event| {
        roots
            .iter()
            .any(|root| watch_invalidation::for_source_root(root, event, || false).is_some())
    };
    assert!(!triggers(&session));
    assert!(!triggers(&history));
    assert!(triggers(&skill));
}

#[test]
fn claude_code_transcripts_do_not_trigger_source_reconciliation() {
    let claude = PathBuf::from("/tmp/home/.claude");
    let modify = |path: PathBuf| {
        Event::new(EventKind::Modify(ModifyKind::Data(
            notify::event::DataChange::Content,
        )))
        .add_path(path)
    };
    let session = modify(claude.join("projects/-Users-me-project/5b19752c.jsonl"));
    let subagent =
        modify(claude.join("projects/-Users-me-project/5b19752c/subagents/agent-a1.jsonl"));
    let skill = modify(claude.join("skills/review/SKILL.md"));

    let roots = discovery_watch_roots_for_harnesses(
        &HarnessEnvironment::for_home("/tmp/home"),
        &[],
        [domain::harness::HarnessId::ClaudeCode],
    );
    let triggers = |event: &Event| {
        roots
            .iter()
            .any(|root| watch_invalidation::for_source_root(root, event, || false).is_some())
    };
    assert!(!triggers(&session));
    assert!(!triggers(&subagent));
    assert!(triggers(&skill));
}

#[test]
fn activity_roots_are_typed_and_scoped_to_session_logs() {
    let home = tempfile::tempdir().unwrap_or_else(|error| panic!("temporary home: {error}"));
    let environment = HarnessEnvironment::for_home(home.path());
    let Ok(claude_source_id) =
        engine::usage::UsageSourceId::try_new(harnesses::usage::CLAUDE_CODE_USAGE_SOURCE_ID)
    else {
        panic!("static Claude Code usage source id is invalid");
    };
    let Ok(cursor_source_id) =
        engine::usage::UsageSourceId::try_new(harnesses::usage::CURSOR_USAGE_SOURCE_ID)
    else {
        panic!("static Cursor usage source id is invalid");
    };
    let Ok(opencode_source_id) =
        engine::usage::UsageSourceId::try_new(harnesses::usage::OPENCODE_USAGE_SOURCE_ID)
    else {
        panic!("static OpenCode usage source id is invalid");
    };
    let Ok(pi_source_id) =
        engine::usage::UsageSourceId::try_new(harnesses::usage::PI_USAGE_SOURCE_ID)
    else {
        panic!("static Pi usage source id is invalid");
    };
    let Ok(antigravity_cli_source_id) =
        engine::usage::UsageSourceId::try_new(harnesses::usage::ANTIGRAVITY_CLI_USAGE_SOURCE_ID)
    else {
        panic!("static Antigravity CLI usage source id is invalid");
    };
    let Ok(antigravity_app_source_id) =
        engine::usage::UsageSourceId::try_new(harnesses::usage::ANTIGRAVITY_APP_USAGE_SOURCE_ID)
    else {
        panic!("static Antigravity App usage source id is invalid");
    };
    assert_eq!(
        activity_watch_roots_for_harnesses(&environment, supported_harnesses()),
        vec![
            ActivityWatchRoot {
                source: UsageSourceKey::new(
                    domain::harness::HarnessId::ClaudeCode,
                    claude_source_id,
                ),
                path: home.path().join(".claude/projects"),
            },
            ActivityWatchRoot {
                source: codex_usage_source(),
                path: home.path().join(".codex/sessions"),
            },
            ActivityWatchRoot {
                source: UsageSourceKey::new(domain::harness::HarnessId::Cursor, cursor_source_id),
                path: home.path().join(".cursor/projects"),
            },
            ActivityWatchRoot {
                source: UsageSourceKey::new(
                    domain::harness::HarnessId::OpenCode,
                    opencode_source_id,
                ),
                path: home.path().join(".local/share/opencode"),
            },
            ActivityWatchRoot {
                source: UsageSourceKey::new(domain::harness::HarnessId::Pi, pi_source_id.clone()),
                path: home.path().join(".pi/agent/sessions"),
            },
            ActivityWatchRoot {
                source: UsageSourceKey::new(
                    domain::harness::HarnessId::Antigravity,
                    antigravity_cli_source_id,
                ),
                path: home.path().join(".gemini/antigravity-cli"),
            },
            ActivityWatchRoot {
                source: UsageSourceKey::new(
                    domain::harness::HarnessId::Antigravity,
                    antigravity_app_source_id,
                ),
                path: home.path().join(".gemini/antigravity"),
            },
            // omp writes Pi's session log format, so it shares Pi's source id.
            ActivityWatchRoot {
                source: UsageSourceKey::new(domain::harness::HarnessId::Omp, pi_source_id),
                path: home.path().join(".omp/agent/sessions"),
            },
        ]
    );
}

#[test]
fn passive_detection_remains_watched_when_deeper_work_is_disabled() {
    let home = tempfile::tempdir().unwrap_or_else(|error| panic!("temporary home: {error}"));
    let environment = HarnessEnvironment::for_home(home.path());

    assert!(activity_watch_roots_for_harnesses(&environment, []).is_empty());
    assert!(discovery_watch_roots_for_harnesses(&environment, &[], []).is_empty());
    assert_eq!(
        harness_detection_watch_roots(&environment),
        environment.detection_watch_roots()
    );
}

#[test]
fn harness_detection_events_trigger_only_a_device_status_refresh() {
    let root = PathBuf::from("/tmp/home/.codex");
    let created = Event::new(EventKind::Create(CreateKind::Folder)).add_path(root.clone());
    let trigger = watch_invalidation::for_harness_configuration_root(&root, &created)
        .unwrap_or_else(|| panic!("Harness detection event did not trigger"));

    assert!(trigger.library_refresh());
    assert!(trigger.harness_detection_refresh());
    assert!(!trigger.source_refresh());
    assert!(!trigger.activity_refresh());

    let nested = Event::new(EventKind::Create(CreateKind::File))
        .add_path(root.join("skills/review/SKILL.md"));
    assert_eq!(
        watch_invalidation::for_harness_configuration_root(&root, &nested),
        None
    );
}

#[test]
fn activity_events_trigger_only_activity_observation() {
    let root = PathBuf::from("/tmp/home/.codex/sessions");
    let changed = Event::new(EventKind::Modify(ModifyKind::Data(
        notify::event::DataChange::Content,
    )))
    .add_path(root.join("2026/08/22/rollout.jsonl"));
    let trigger = watch_invalidation::for_activity_root(
        &ActivityWatchRoot {
            source: codex_usage_source(),
            path: root,
        },
        &changed,
    )
    .unwrap_or_else(|| panic!("activity event did not trigger"));

    assert!(!trigger.library_refresh());
    assert!(!trigger.source_refresh());
    assert!(trigger.activity_refresh());
    let activity = trigger
        .activity
        .as_ref()
        .unwrap_or_else(|| panic!("activity invalidation is missing"));
    assert_eq!(
        activity.request,
        ActivityScanRequest::dirty_sources(vec![usage_change(&["2026/08/22/rollout.jsonl"])])
    );
}

#[test]
fn activity_events_coalesce_and_dedupe_harnesses_in_the_mailbox() {
    let root = PathBuf::from("/tmp/home/.codex/sessions");
    let (sender, receiver) = async_channel::bounded(1);
    let mailbox = WatchMailbox::default();
    let activity_root = ActivityWatchRoot {
        source: codex_usage_source(),
        path: root.clone(),
    };
    let first =
        Event::new(EventKind::Create(CreateKind::File)).add_path(root.join("2026/08/22/one.jsonl"));
    let second = Event::new(EventKind::Modify(ModifyKind::Data(
        notify::event::DataChange::Content,
    )))
    .add_path(root.join("2026/08/22/two.jsonl"));

    forward_watch_result_with_sources(
        Path::new("/tmp/library"),
        WatchedRoots::default(),
        std::slice::from_ref(&activity_root),
        &[],
        &sender,
        &mailbox,
        Ok(first),
    );
    forward_watch_result_with_sources(
        Path::new("/tmp/library"),
        WatchedRoots::default(),
        &[activity_root],
        &[],
        &sender,
        &mailbox,
        Ok(second),
    );

    assert!(receiver.try_recv().is_ok());
    let messages = drain_pending(&mailbox);
    let [WatchMessage::Event(trigger)] = messages.as_slice() else {
        panic!("activity event was not coalesced");
    };
    let activity = trigger
        .activity
        .as_ref()
        .unwrap_or_else(|| panic!("activity invalidation is missing"));
    assert_eq!(
        activity.request,
        ActivityScanRequest::dirty_sources(vec![usage_change(&[
            "2026/08/22/one.jsonl",
            "2026/08/22/two.jsonl"
        ])])
    );
    assert!(trigger.activity_refresh());
    assert!(!trigger.library_refresh());
    assert!(!trigger.source_refresh());
}

#[test]
fn nested_activity_root_does_not_install_an_overlapping_native_watch() -> TestResult {
    let temporary = tempfile::tempdir()?;
    let codex = temporary.path().join(".codex");
    let sessions = codex.join("sessions");
    std::fs::create_dir_all(&sessions)?;
    let mut runtime = start(
        &temporary.path().join("library"),
        std::slice::from_ref(&codex),
        &[ActivityWatchRoot {
            source: codex_usage_source(),
            path: sessions,
        }],
    )?;
    runtime.rearm()?;
    assert!(runtime.plan.activity_roots_watched.is_empty());
    Ok(())
}

#[test]
fn missing_roots_never_watch_their_existing_parent() -> TestResult {
    let temporary = tempfile::tempdir()?;
    let home = temporary.path().join("home");
    let library = home.join("Library/Kitling");
    let codex = home.join(".codex");
    let project = temporary.path().join("project");
    for directory in [&library, &codex, &project] {
        std::fs::create_dir_all(directory)?;
    }
    let plan = plan_watches(
        &library,
        &[project.join(".cursor/skills"), codex.join("skills")],
        &[ActivityWatchRoot {
            source: codex_usage_source(),
            path: codex.join("sessions"),
        }],
        Some(&home),
    );
    assert_eq!(
        plan.watches,
        vec![
            (home.join("Library"), RecursiveMode::NonRecursive),
            (library, RecursiveMode::Recursive),
        ]
    );
    Ok(())
}

#[test]
fn missing_activity_root_is_found_by_presence_polling_and_rearmed() -> TestResult {
    let temporary = tempfile::tempdir()?;
    let activity_root = temporary.path().join(".codex/sessions");
    let mut runtime = start(
        &temporary.path().join("library"),
        &[],
        &[ActivityWatchRoot {
            source: codex_usage_source(),
            path: activity_root.clone(),
        }],
    )?;

    assert!(runtime.plan.activity_roots_watched.is_empty());
    std::fs::create_dir_all(&activity_root)?;
    let appeared = runtime
        .poll_presence()
        .ok_or("the activity root appearing was not observed")?;
    assert!(appeared.needs_activity_rearm());
    runtime.rearm()?;
    assert!(runtime.plan.activity_roots_watched.contains(&activity_root));
    Ok(())
}

#[test]
fn source_and_library_events_coalesce_without_crossing_refresh_boundaries() {
    let root = root();
    let (sender, receiver) = async_channel::bounded(1);
    let mailbox = WatchMailbox::default();
    let source = Event::new(EventKind::Create(CreateKind::File))
        .add_path(root.join("native/skills/review/SKILL.md"));
    let second_source = Event::new(EventKind::Modify(ModifyKind::Data(
        notify::event::DataChange::Content,
    )))
    .add_path(root.join("other-native/skills/another/SKILL.md"));
    let library = Event::new(EventKind::Modify(ModifyKind::Data(
        notify::event::DataChange::Content,
    )))
    .add_path(root.join("resources/one/canonical/SKILL.md"));

    let source_roots = [root.join("native"), root.join("other-native")];
    forward(&root, &source_roots, &sender, &mailbox, source);
    forward(&root, &source_roots, &sender, &mailbox, second_source);
    forward(&root, &source_roots, &sender, &mailbox, library);

    assert!(receiver.try_recv().is_ok());
    assert_eq!(
        drain_pending(&mailbox),
        vec![WatchMessage::Event(WatchInvalidation {
            library: Some(LibraryWatchChange {
                resource_ids: Some(vec![
                    desktop_app::test_id::<domain::identifiers::ResourceId>("one")
                ]),
                root_changed: false,
                rescan: false,
            }),
            sources: Some(RootedRequest {
                root_changed: false,
                request: SourceRefreshRequest::paths(
                    [root.join("native"), root.join("other-native")],
                    [
                        root.join("native/skills/review/SKILL.md"),
                        root.join("other-native/skills/another/SKILL.md")
                    ],
                ),
            }),
            activity: None,
            harness_detection_changed: false,
            plugins: false,
            plugin_root_changed: false,
        })]
    );
}

#[test]
fn missing_library_keeps_the_parent_watch_and_rearms_after_creation() -> TestResult {
    let temporary = tempfile::tempdir()?;
    let root = temporary.path().join("library");
    let mut runtime = start(&root, &[], &[])?;

    assert!(!runtime.root_watched());
    std::fs::create_dir(&root)?;
    runtime.rearm()?;
    assert!(runtime.root_watched());
    Ok(())
}

#[test]
fn missing_source_root_is_found_by_presence_polling_and_rearmed() -> TestResult {
    let temporary = tempfile::tempdir()?;
    let config = temporary.path().join("custom-config");
    let source = config.join("prompts");
    let mut runtime = start(
        &temporary.path().join("library"),
        std::slice::from_ref(&source),
        &[],
    )?;
    std::fs::create_dir(&config)?;
    assert_eq!(runtime.poll_presence(), None);
    runtime.rearm()?;
    assert!(!runtime.plan.watched_parents.contains(&config));
    std::fs::create_dir(&source)?;
    let appeared = runtime
        .poll_presence()
        .ok_or("the source root appearing was not observed")?;
    assert!(appeared.needs_source_rearm());
    runtime.rearm()?;
    assert!(runtime.plan.source_roots_watched.contains(&source));
    assert!(!runtime.plan.source_roots_watched.contains(&config));
    Ok(())
}

#[test]
fn source_watch_start_deduplicates_shared_parents() -> TestResult {
    let temporary = tempfile::tempdir()?;
    let root = temporary.path().join("library");
    let first = temporary.path().join(".claude");
    let second = temporary.path().join(".cursor");
    let stale = temporary.path().join("gone/project/.claude");
    std::fs::create_dir_all(&first)?;
    std::fs::create_dir_all(&second)?;

    let mut runtime = start(&root, &[first.clone(), second.clone(), stale.clone()], &[])?;
    assert!(!runtime.root_watched());
    runtime.rearm()?;
    let watched: Vec<&PathBuf> = runtime.plan.watches.iter().map(|(path, _)| path).collect();
    let distinct: std::collections::BTreeSet<&&PathBuf> = watched.iter().collect();
    assert_eq!(
        watched.len(),
        distinct.len(),
        "a path is watched twice: {watched:?}"
    );
    assert!(runtime.plan.source_roots_watched.contains(&first));
    assert!(runtime.plan.source_roots_watched.contains(&second));
    assert!(!runtime.plan.source_roots_watched.contains(&stale));
    Ok(())
}

#[test]
fn watch_plan_never_watches_home_and_leaves_missing_roots_to_presence_polling() -> TestResult {
    let temporary = tempfile::tempdir()?;
    let home = temporary.path().join("home");
    let library = home.join("Library/Kitling");
    let codex_skills = home.join(".codex/skills");
    let claude = home.join(".claude");
    let project = temporary.path().join("project");
    for directory in [&library, &codex_skills, &claude, &project] {
        std::fs::create_dir_all(directory)?;
    }
    let sessions = home.join(".codex/sessions");
    std::fs::create_dir_all(&sessions)?;
    let plan = plan_watches(
        &library,
        &[
            codex_skills.clone(),
            claude.join("skills"),
            home.join(".cursor/skills"),
            project.join("AGENTS.md"),
        ],
        &[ActivityWatchRoot {
            source: codex_usage_source(),
            path: sessions.clone(),
        }],
        Some(&home),
    );

    assert_eq!(
        plan.watches,
        vec![
            (home.join("Library"), RecursiveMode::NonRecursive),
            (library, RecursiveMode::Recursive),
            (codex_skills, RecursiveMode::Recursive),
            (sessions, RecursiveMode::Recursive),
        ]
    );
    assert!(
        !plan
            .watches
            .iter()
            .any(|(path, _)| home.starts_with(path) || path == &project),
        "broad parents must not be watched: {:?}",
        plan.watches
    );
    Ok(())
}

#[test]
fn presence_polling_reports_a_newly_installed_harness_once() -> TestResult {
    let temporary = tempfile::tempdir()?;
    let home = temporary.path().join("home");
    std::fs::create_dir_all(&home)?;
    let cursor = home.join(".cursor");
    let mut runtime = start_with_sources_activity_and_detection(
        &temporary.path().join("library"),
        WatchedRoots::default(),
        &[],
        &[DetectionWatchRoot::presence(cursor.clone())],
        Some(&home),
        Watching::Inert,
    )?;
    assert!(!runtime.plan.watched_parents.contains(&home));
    assert_eq!(runtime.poll_presence(), None);

    std::fs::create_dir(&cursor)?;
    let change = runtime
        .poll_presence()
        .ok_or("Harness installation was not observed")?;
    assert!(change.harness_detection_refresh());
    assert!(change.library_refresh());
    assert!(!change.root_changed());
    assert_eq!(runtime.poll_presence(), None);
    Ok(())
}

#[test]
fn a_harness_installed_before_a_rearm_is_reported_by_its_catch_up() -> TestResult {
    let temporary = tempfile::tempdir()?;
    let cursor = temporary.path().join("home/.cursor");
    let mut runtime = start_with_sources_activity_and_detection(
        &temporary.path().join("library"),
        WatchedRoots::default(),
        &[],
        &[DetectionWatchRoot::presence(cursor.clone())],
        None,
        Watching::Inert,
    )?;
    assert!(!runtime.catch_up_invalidation().harness_detection_refresh());

    std::fs::create_dir_all(&cursor)?;
    runtime.rearm()?;
    assert!(runtime.catch_up_invalidation().harness_detection_refresh());
    assert_eq!(runtime.poll_presence(), None);
    runtime.rearm()?;
    assert!(!runtime.catch_up_invalidation().harness_detection_refresh());
    Ok(())
}

#[test]
fn presence_polling_reports_a_node_version_installed_after_the_watch_started() -> TestResult {
    let temporary = tempfile::tempdir()?;
    let home = temporary.path().join("home");
    let versions = home.join(".nvm/versions/node");
    std::fs::create_dir_all(versions.join("v22.1.0/bin"))?;
    let environment = HarnessEnvironment::for_home(&home);
    let mut runtime = start_with_sources_activity_and_detection(
        &temporary.path().join("library"),
        WatchedRoots::default(),
        &[],
        &harness_detection_watch_roots(&environment),
        Some(&home),
        Watching::Inert,
    )?;
    assert_eq!(runtime.poll_presence(), None);

    std::fs::create_dir_all(versions.join("v24.0.0/bin"))?;
    let change = runtime
        .poll_presence()
        .ok_or("the new Node version was not observed")?;
    assert!(change.harness_detection_refresh());
    assert_eq!(runtime.poll_presence(), None);
    Ok(())
}

#[test]
fn catch_up_after_rearm_rescans_every_observed_scope_without_rearming_again() -> TestResult {
    let temporary = tempfile::tempdir()?;
    let codex = temporary.path().join(".codex");
    std::fs::create_dir_all(codex.join("sessions"))?;
    let runtime = start(
        &temporary.path().join("library"),
        std::slice::from_ref(&codex),
        &[ActivityWatchRoot {
            source: codex_usage_source(),
            path: codex.join("sessions"),
        }],
    )?;
    let catch_up = runtime.catch_up_invalidation();
    assert!(catch_up.library_refresh());
    assert!(
        catch_up
            .source_refresh_request()
            .is_some_and(|request| request.full_scan)
    );
    assert_eq!(
        catch_up.activity_scan_request(),
        Some(engine::usage::ActivityScanRequest::full_scan())
    );
    assert!(!catch_up.root_changed());
    assert!(!catch_up.needs_source_rearm());
    assert!(!catch_up.needs_activity_rearm());
    assert!(!catch_up.harness_detection_refresh());
    Ok(())
}

#[test]
fn project_source_watches_are_bounded_and_leave_the_repo_instruction_files_alone() {
    let project = tempfile::tempdir().unwrap_or_else(|error| panic!("temporary project: {error}"));
    let project_root = project.path().to_path_buf();
    let roots = discovery_watch_roots_for_harnesses(
        &HarnessEnvironment::for_home(project.path().join("home")),
        &[Project {
            id: "project-1".into(),
            name: "Project".into(),
            path: project_root.to_string_lossy().into_owned(),
            resource_ids: Vec::new(),
        }],
        supported_harnesses(),
    );

    assert!(!roots.contains(&project_root));
    for instructions in ["AGENTS.md", "CLAUDE.md"] {
        assert!(
            !roots.contains(&project_root.join(instructions)),
            "a Project's instruction files belong to the repository"
        );
    }
    assert!(roots.contains(&project_root.join(".claude/skills")));
    assert!(!roots.iter().any(|root| root.ends_with("src")));
    assert!(!roots.iter().any(|root| root.ends_with("Cargo.toml")));

    let skills = project_root.join(".claude/skills");
    let event = Event::new(EventKind::Create(CreateKind::File)).add_path(skills.join("x/SKILL.md"));
    assert!(
        watch_invalidation::for_source_root(&skills, &event, || false)
            .is_some_and(|invalidation| invalidation.source_refresh())
    );
}

#[test]
fn an_inert_watcher_registers_no_native_watch() -> TestResult {
    let library = tempfile::tempdir()?;
    let home = tempfile::tempdir()?;
    let runtime = start_with_configuration(
        library.path(),
        &[],
        &[],
        &HarnessEnvironment::for_home(home.path().to_path_buf()),
        &HarnessConfiguration::new(true, []),
        Watching::Inert,
    )?;
    assert_eq!(runtime.watching(), Watching::Inert);
    assert!(
        runtime.root_watched(),
        "the inert watch still plans the Library root"
    );
    Ok(())
}
