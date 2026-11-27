//! Renaming Kitling's plugin while the app runs: open Libraries deliver under the new name, and
//! what they delivered before moves out of the former plugin folder.

use super::tests::settle;
use super::{ApplicationSupervisor, LibrarySubscription, SupervisorHandle};
use gpui::TestAppContext;
use protocol::request::{Request, RequestEnvelope};
use std::path::{Path, PathBuf};

/// A Library opened through the real supervisor, its Harnesses read from a scratch home where
/// only Claude Code is present.
struct Scratch {
    _library: tempfile::TempDir,
    home: tempfile::TempDir,
    handle: SupervisorHandle,
    subscription: LibrarySubscription,
}

impl Scratch {
    fn open(cx: &TestAppContext) -> Self {
        let library = tempfile::tempdir().unwrap_or_else(|error| panic!("library: {error}"));
        let home = tempfile::tempdir().unwrap_or_else(|error| panic!("home: {error}"));
        std::fs::create_dir_all(home.path().join(".claude"))
            .unwrap_or_else(|error| panic!("Claude Code folder: {error}"));
        let (handle, subscription) = cx.update(|app| {
            ApplicationSupervisor::install_for_test(app);
            let handle = app.global::<ApplicationSupervisor>().handle();
            handle.use_scratch_home_for_test(home.path());
            let subscription = handle
                .register_library_blocking(app, library.path())
                .unwrap_or_else(|error| panic!("library registration: {error}"));
            (handle, subscription)
        });
        settle(cx);
        Self {
            _library: library,
            home,
            handle,
            subscription,
        }
    }

    /// Creates the Skill `name` from the command line, which delivers it to Claude Code.
    fn create_skill(&self, cx: &TestAppContext, name: &str) {
        let host = self
            .handle
            .state
            .borrow()
            .agent_hosts
            .find(None)
            .unwrap_or_else(|error| panic!("CLI host: {}", error.message));
        // The CLI host blocks its caller until the app's lanes answer, so the request is made
        // from its own thread while this one runs the lanes.
        let (answered, response) = async_channel::bounded(1);
        let name = name.to_owned();
        std::thread::spawn(move || {
            let _ = answered.send_blocking(host.handle(RequestEnvelope {
                actor: Some("cli:test".to_owned()),
                ..RequestEnvelope::new(Request::ResourceCreate {
                    kind: domain::resource::ResourceKind::Skill,
                    name,
                    description: "Reviews changes.".to_owned(),
                    content: "# Review".to_owned(),
                    tags: Vec::new(),
                    project_id: None,
                    idempotency_key: None,
                })
            }));
        });
        cx.executor().allow_parking();
        let response = cx
            .foreground_executor()
            .block_test(response.recv())
            .unwrap_or_else(|_| panic!("the CLI request thread exited without answering"));
        assert!(response.ok, "{response:?}");
        settle(cx);
    }

    fn rename(&self, cx: &TestAppContext, name: &str) {
        cx.update(|app| self.handle.set_plugin_name(app, Some(name.to_owned())));
        settle(cx);
    }

    /// Claude Code's plugin folder named `name`.
    fn plugin(&self, name: &str) -> PathBuf {
        self.home.path().join(".claude/skills").join(name)
    }
}

/// Every `SKILL.md` below `folder`.
fn skills_below(folder: &Path) -> Vec<PathBuf> {
    let Ok(entries) = std::fs::read_dir(folder) else {
        return Vec::new();
    };
    entries
        .flatten()
        .flat_map(|entry| {
            let path = entry.path();
            if path.is_dir() {
                skills_below(&path)
            } else if path.file_name().is_some_and(|name| name == "SKILL.md") {
                vec![path]
            } else {
                Vec::new()
            }
        })
        .collect()
}

#[gpui::test]
#[allow(clippy::needless_pass_by_ref_mut)]
fn a_skill_delivered_after_a_rename_lands_in_the_renamed_plugin(cx: &mut TestAppContext) {
    let scratch = Scratch::open(cx);
    scratch.rename(cx, "moonpay");

    scratch.create_skill(cx, "Review");

    assert_eq!(
        skills_below(&scratch.plugin("moonpay")).len(),
        1,
        "the Skill was not delivered into the renamed plugin: {:?}",
        skills_below(scratch.home.path())
    );
    assert!(
        scratch
            .plugin("moonpay/.claude-plugin/plugin.json")
            .is_file(),
        "the renamed plugin has no manifest"
    );
    assert!(!scratch.plugin("kitling").exists());
    scratch.subscription.unregister();
}

#[gpui::test]
#[allow(clippy::needless_pass_by_ref_mut)]
fn a_rename_after_delivery_moves_the_skill_and_retires_the_former_plugin(cx: &mut TestAppContext) {
    let scratch = Scratch::open(cx);
    scratch.create_skill(cx, "Review");
    assert_eq!(
        skills_below(&scratch.plugin("kitling")).len(),
        1,
        "the Skill was not delivered into the default plugin: {:?}",
        skills_below(scratch.home.path())
    );

    scratch.rename(cx, "moonpay");

    assert_eq!(
        skills_below(&scratch.plugin("moonpay")).len(),
        1,
        "the Skill did not move into the renamed plugin: {:?}",
        skills_below(scratch.home.path())
    );
    assert!(
        !scratch.plugin("kitling").exists(),
        "the former plugin folder was not retired"
    );
    scratch.subscription.unregister();
}
