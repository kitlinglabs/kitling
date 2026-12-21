//! Renaming Kitling's plugin while the app runs: open Libraries deliver under the new name, and
//! what they delivered before moves out of the former plugin folder.

#![expect(
    clippy::needless_pass_by_ref_mut,
    reason = "`#[gpui::test]` passes `&mut TestAppContext`"
)]

use super::tests::{register_with, settle, temp_root};
use super::{LibrarySubscription, SupervisorHandle};
use gpui::TestAppContext;
use protocol::request::{Request, RequestEnvelope};
use std::path::{Path, PathBuf};
use tempfile::TempDir;

struct Scratch {
    _library: TempDir,
    home: TempDir,
    handle: SupervisorHandle,
    subscription: LibrarySubscription,
}

impl Scratch {
    fn open(cx: &TestAppContext) -> Self {
        Self::open_with(
            cx,
            &[(domain::harness::HarnessId::ClaudeCode, ".claude", "claude")],
        )
    }

    /// A scratch home where each `(harness, folder, command)` is installed and active.
    fn open_with(
        cx: &TestAppContext,
        harnesses: &[(domain::harness::HarnessId, &str, &str)],
    ) -> Self {
        let library = temp_root();
        let home = temp_root();
        for (_, folder, command) in harnesses {
            std::fs::create_dir_all(home.path().join(folder))
                .unwrap_or_else(|error| panic!("{folder}: {error}"));
            let bin = home.path().join(".local/bin").join(command);
            std::fs::create_dir_all(bin.parent().unwrap_or_else(|| panic!("bin dir")))
                .unwrap_or_else(|error| panic!("bin dir: {error}"));
            std::fs::write(&bin, "#!/bin/sh\n")
                .unwrap_or_else(|error| panic!("{command} bin: {error}"));
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt as _;
                std::fs::set_permissions(&bin, std::fs::Permissions::from_mode(0o755))
                    .unwrap_or_else(|error| panic!("chmod {command}: {error}"));
            }
        }
        let (handle, subscription) = register_with(cx, library.path(), |handle| {
            handle.use_scratch_home_for_test(home.path());
        });
        cx.update(|app| {
            assert!(handle.configure_harnesses(
                app,
                true,
                harnesses.iter().map(|(harness, _, _)| *harness)
            ));
        });
        settle(cx);
        Self {
            _library: library,
            home,
            handle,
            subscription,
        }
    }

    fn create_skill(&self, cx: &TestAppContext, name: &str) {
        let host = self.handle.command_line_host_for_test();
        // The CLI host blocks its caller until this thread runs the lanes.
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
        cx.update(|app| {
            self.handle.set_plugin_name(app, Some(name.to_owned()));
        });
        settle(cx);
    }

    fn plugin(&self, name: &str) -> PathBuf {
        self.home.path().join(".claude/skills").join(name)
    }
}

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

#[gpui::test]
fn changing_the_prefix_renames_only_kitlings_deliveries(cx: &mut TestAppContext) {
    use domain::harness::HarnessId;
    let scratch = Scratch::open_with(
        cx,
        &[
            (HarnessId::ClaudeCode, ".claude", "claude"),
            (HarnessId::Codex, ".codex", "codex"),
        ],
    );
    let skills = scratch.home.path().join(".agents/skills");
    std::fs::create_dir_all(skills.join("notes"))
        .unwrap_or_else(|error| panic!("their folder: {error}"));
    std::fs::write(skills.join("notes/README"), "theirs")
        .unwrap_or_else(|error| panic!("their file: {error}"));
    scratch.create_skill(cx, "Review");
    assert!(
        skills.join("kitling-review/SKILL.md").is_file(),
        "{:?}",
        skills_below(&skills)
    );

    scratch.rename(cx, "af");

    let prefixed = std::fs::read_to_string(skills.join("af-review/SKILL.md"))
        .unwrap_or_else(|error| panic!("{error}: {:?}", skills_below(scratch.home.path())));
    assert!(prefixed.contains("\nname: af-review\n"), "{prefixed}");
    assert!(
        !skills.join("kitling-review").exists(),
        "the former copy stayed"
    );
    assert_eq!(
        skills_below(&scratch.plugin("af")),
        [scratch.plugin("af/skills/review/SKILL.md")],
        "Claude Code shows /af:review"
    );
    assert!(
        skills.join("notes/README").is_file(),
        "a folder Kitling did not write was touched"
    );
    scratch.subscription.unregister();
}
