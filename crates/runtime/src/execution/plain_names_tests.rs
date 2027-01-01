//! A person's items keep their names and their folders: what automatic delivery does to a home
//! that already has skills, and to one an earlier Kitling delivered into under other names.

use super::*;
use crate::test_support::TestResult;
use domain::harness::HarnessId;
use domain::installation::{InstallationReceipt, ReceiptFile};
use domain::resource::{ResourceKind, Scope};
use engine::read_models::{AlsoLoaded, ResourceDetail, TakenCopyReason};
use std::collections::BTreeMap;
use std::path::PathBuf;

const DEPLOY: &str = "---\nname: deploy\ndescription: Ships it.\n---\nRun the script.\n";

struct PlainHome {
    root: tempfile::TempDir,
    home: PathBuf,
    enabled: Vec<HarnessId>,
    harness: CreateHarness,
}

/// What one path under the home is: bytes, mode and inode for a file.
#[derive(Clone, Debug, Eq, PartialEq)]
enum Entry {
    Folder,
    File {
        bytes: Vec<u8>,
        mode: u32,
        inode: u64,
    },
    Link(PathBuf),
}

fn tree(folder: &Path) -> TestResult<BTreeMap<PathBuf, Entry>> {
    use std::os::unix::fs::{MetadataExt as _, PermissionsExt as _};
    let mut entries = BTreeMap::new();
    let mut pending = vec![folder.to_path_buf()];
    while let Some(current) = pending.pop() {
        for entry in std::fs::read_dir(&current)? {
            let path = entry?.path();
            let metadata = std::fs::symlink_metadata(&path)?;
            let kind = if metadata.is_symlink() {
                Entry::Link(std::fs::read_link(&path)?)
            } else if metadata.is_dir() {
                pending.push(path.clone());
                Entry::Folder
            } else {
                Entry::File {
                    bytes: std::fs::read(&path)?,
                    mode: metadata.permissions().mode(),
                    inode: metadata.ino(),
                }
            };
            entries.insert(path.strip_prefix(folder)?.to_path_buf(), kind);
        }
    }
    Ok(entries)
}

impl PlainHome {
    /// A home with a folder for each of `enabled`, prepared before Kitling opens it.
    fn new(
        enabled: &[HarnessId],
        prepare: impl FnOnce(&Path) -> std::io::Result<()>,
    ) -> TestResult<Self> {
        let root = tempfile::tempdir()?;
        let home = root.path().canonicalize()?.join("home");
        for harness in enabled {
            let folder = match harness {
                HarnessId::ClaudeCode => ".claude",
                HarnessId::Codex => ".codex",
                HarnessId::Cursor => ".cursor",
                HarnessId::Amp => ".config/amp",
                HarnessId::OpenCode => ".config/opencode",
                HarnessId::Omp => ".omp/agent",
                HarnessId::Antigravity => ".gemini/config",
                other => return Err(format!("no folder known for {other:?}").into()),
            };
            std::fs::create_dir_all(home.join(folder))?;
        }
        std::fs::create_dir_all(root.path().join("library"))?;
        prepare(&home)?;
        let harness = open(&home, root.path(), enabled);
        Ok(Self {
            root,
            home,
            enabled: enabled.to_vec(),
            harness,
        })
    }

    fn library(&self) -> PathBuf {
        self.root.path().join("library")
    }

    /// Adopts what is there and delivers, as the app does after each scan.
    fn settle(&self) -> TestResult {
        observe_and_adopt(&self.harness)?;
        assert!(self.harness.scheduler().enqueue_refresh());
        reconcile_everything(&self.harness);
        Ok(())
    }

    fn create(&self, kind: ResourceKind, name: &str, content: &str) -> TestResult {
        mutate(
            &self.harness,
            engine::mutations::LibraryMutation::CreateResource {
                input: domain::inputs::CreateResourceInput {
                    name: name.into(),
                    description: "Ships it.".into(),
                    kind,
                    content: content.into(),
                    tags: Vec::new(),
                    invocation_policy: domain::resource::InvocationPolicy::default(),
                },
                project_id: None,
                idempotency_key: None,
            },
        )?;
        reconcile_everything(&self.harness);
        Ok(())
    }

    /// Saves the one Skill with `content`, as the app's editor does, and delivers it.
    fn edit_skill(&self, content: &str) -> TestResult {
        let detail = self.detail(ResourceKind::Skill)?;
        mutate(
            &self.harness,
            engine::mutations::LibraryMutation::UpdateResource {
                input: domain::inputs::UpdateResourceInput {
                    id: detail.resource.id.clone(),
                    name: detail.resource.name.clone(),
                    description: "Ships it.".into(),
                    content: content.into(),
                    tags: Vec::new(),
                    invocation_policy: detail.resource.invocation_policy,
                },
                precondition: domain::lineage::Precondition::Head(detail.head_revision_id.clone()),
            },
        )?;
        self.settle()?;
        self.settle()
    }

    fn snapshot(&self) -> TestResult<domain::library::LibrarySnapshot> {
        Ok(storage::library_store::LibraryStore::open(self.library())?
            .authoritative_metadata_snapshot()?)
    }

    fn detail(&self, kind: ResourceKind) -> TestResult<ResourceDetail> {
        let resource_id = self
            .snapshot()?
            .resources
            .into_iter()
            .find(|resource| resource.kind == kind)
            .ok_or("no such Resource")?
            .id
            .clone();
        match self
            .harness
            .runtime
            .execute(LibraryCommand::ReadResourceReview {
                generation: self.harness.coordinator().current_generation()?,
                resource_id,
            }) {
            Ok(CommandResult::Resource { detail, .. }) => Ok(*detail),
            Ok(_) => Err("read returned another result".into()),
            Err(failure) => Err(failure.detail.into()),
        }
    }

    fn name_taken_in(&self, kind: ResourceKind) -> TestResult<Vec<HarnessId>> {
        let request = engine::queries::ResourcePageRequest::new(0, 25, "", Some(kind));
        let page = match self
            .harness
            .runtime
            .execute(LibraryCommand::ReadResourcePage {
                generation: self.harness.coordinator().current_generation()?,
                request,
            }) {
            Ok(CommandResult::Page { page, .. }) => page,
            Ok(_) => return Err("read returned another result".into()),
            Err(failure) => return Err(failure.detail.into()),
        };
        let [row] = page.entries.as_slice() else {
            return Err(format!("one {kind:?} expected: {:?}", page.entries).into());
        };
        assert_eq!(
            page.not_synced_count,
            usize::from(!row.off && !row.name_taken_in.is_empty()),
            "the count follows the row's label"
        );
        Ok(row.name_taken_in.clone())
    }

    /// The distinct skill folders named `slug` or `*-slug` each harness loads.
    fn loads(&self, slug: &str) -> TestResult<BTreeMap<HarnessId, Vec<PathBuf>>> {
        let environment = harnesses::inventory::HarnessEnvironment::for_home(&self.home);
        let mut loads = BTreeMap::<HarnessId, Vec<PathBuf>>::new();
        for candidate in
            harnesses::discovery::discover_native_resources(&environment, &[])?.candidates
        {
            for location in candidate.item.locations {
                let real = PathBuf::from(&location.real_path);
                let named = real
                    .file_name()
                    .and_then(|name| name.to_str())
                    .is_some_and(|name| name == slug || name.ends_with(&format!("-{slug}")));
                let folders = loads.entry(location.harness).or_default();
                if named && !folders.contains(&real) {
                    folders.push(real);
                }
            }
        }
        loads.retain(|harness, _| self.enabled.contains(harness));
        Ok(loads)
    }

    /// Closes the Library, lets `change` rewrite what an earlier Kitling left, and opens it
    /// again.
    fn reopen(
        &mut self,
        change: impl FnOnce(&Path, &mut domain::library::LibrarySnapshot) -> TestResult,
    ) -> TestResult {
        self.harness.runtime.close();
        let mut store = storage::library_store::LibraryStore::open(self.library())?;
        let mut snapshot = store.authoritative_metadata_snapshot()?;
        change(&self.home, &mut snapshot)?;
        store.publish_authoritative_snapshot(&snapshot, "an-earlier-kitling")?;
        drop(store);
        self.harness = open(&self.home, self.root.path(), &self.enabled);
        Ok(())
    }
}

fn open(home: &Path, root: &Path, enabled: &[HarnessId]) -> CreateHarness {
    CreateHarness::new(
        home,
        &root.join("library"),
        &HarnessConfiguration::new(true, enabled.iter().copied()),
    )
}

fn write(path: &Path, content: &str) -> std::io::Result<()> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    std::fs::write(path, content)
}

/// Moves the copy `receipt` records to `folder`, named `name` in its frontmatter, as an earlier
/// Kitling delivered it.
fn make_former(receipt: &mut InstallationReceipt, folder: &Path, name: &str) -> TestResult {
    rewrite_delivered(receipt, folder, |entrypoint| {
        entrypoint.replace("name: deploy\n", &format!("name: {name}\n"))
    })
}

/// Puts the copy `receipt` records in `folder` with its `SKILL.md` rewritten, as an earlier
/// Kitling delivered it.
fn rewrite_delivered(
    receipt: &mut InstallationReceipt,
    folder: &Path,
    rewrite: impl Fn(&str) -> String,
) -> TestResult {
    let current = PathBuf::from(&receipt.artifact_root);
    let mut files = Vec::new();
    for file in &receipt.files {
        let mut content = std::fs::read_to_string(current.join(&file.relative_path))?;
        if file.relative_path == "SKILL.md" {
            content = rewrite(&content);
        }
        files.push((file.relative_path.clone(), content));
    }
    receipt.files.clear();
    for (relative_path, content) in files {
        let path = folder.join(&relative_path);
        write(&path, &content)?;
        receipt.files.push(ReceiptFile {
            relative_path,
            absolute_path: path.to_string_lossy().into_owned(),
            digest: harnesses::fingerprint::sha256(content.as_bytes()),
            executable: false,
        });
    }
    receipt.linked_alias = None;
    receipt.shared_skill_harnesses.clear();
    receipt.artifact_root = folder.to_string_lossy().into_owned();
    receipt.absolute_path = folder.join("SKILL.md").to_string_lossy().into_owned();
    receipt.digest = harnesses::fingerprint::target_fingerprint(
        &receipt
            .files
            .iter()
            .map(|file| harnesses::fingerprint::TargetArtifactEntry {
                path: file.absolute_path.clone(),
                digest: file.digest.clone(),
                executable: false,
                kind: harnesses::fingerprint::TargetEntryKind::File,
                size: 0,
            })
            .collect::<Vec<_>>(),
    );
    Ok(())
}

/// Takes away the plain copies the former ones stand for.
fn remove_copy(copy: &Path) -> std::io::Result<()> {
    if std::fs::symlink_metadata(copy)?.is_symlink() {
        std::fs::remove_file(copy)
    } else {
        std::fs::remove_dir_all(copy)
    }
}

fn write_plugin_manifest(folder: &Path, name: &str) -> std::io::Result<()> {
    write(
        &folder.join(".claude-plugin/plugin.json"),
        &format!(
            "{{\n  \"name\": \"{name}\",\n  \"version\": \"1.0.0\",\n  \"description\": \"Your Kitling library. Kitling writes this folder; edit its skills in Kitling.\"\n}}\n"
        ),
    )
}

/// A home where an earlier Kitling delivered `deploy` with the prefix `prefix`: into its plugin
/// in Claude Code, and as `<prefix>-deploy` in Codex.
fn delivered_with_prefix(prefix: &str) -> TestResult<PlainHome> {
    delivered_with_prefix_to(prefix, &[HarnessId::ClaudeCode, HarnessId::Codex])
}

fn delivered_with_prefix_to(prefix: &str, enabled: &[HarnessId]) -> TestResult<PlainHome> {
    let mut home = PlainHome::new(enabled, |_| Ok(()))?;
    home.create(ResourceKind::Skill, "deploy", DEPLOY)?;
    let prefix = prefix.to_owned();
    home.reopen(|home, snapshot| {
        assert_eq!(snapshot.installation_receipts.len(), enabled.len());
        let plugin = home.join(".claude/skills").join(&prefix);
        write_plugin_manifest(&plugin, &prefix)?;
        let plain = snapshot
            .installation_receipts
            .iter()
            .map(|receipt| PathBuf::from(&receipt.artifact_root))
            .collect::<Vec<_>>();
        for receipt in &mut snapshot.installation_receipts {
            if receipt.harness == HarnessId::ClaudeCode {
                make_former(receipt, &plugin.join("skills/deploy"), "deploy")?;
            } else {
                let name = format!("{prefix}-deploy");
                make_former(receipt, &home.join(".agents/skills").join(&name), &name)?;
            }
        }
        for copy in plain {
            remove_copy(&copy)?;
        }
        Ok(())
    })?;
    Ok(home)
}

/// The home holds `deploy` by its own name in both harnesses and nothing of the earlier names.
fn assert_plain(home: &PlainHome, prefix: &str, body: &str) -> TestResult {
    for folder in [".claude/skills", ".agents/skills"] {
        let text = std::fs::read_to_string(home.home.join(folder).join("deploy/SKILL.md"))?;
        assert!(
            text.contains("name: deploy\n") && text.contains(body),
            "{folder}: {text}"
        );
        let left = std::fs::read_dir(home.home.join(folder))?
            .map(|entry| Ok(entry?.file_name().to_string_lossy().into_owned()))
            .collect::<std::io::Result<Vec<_>>>()?;
        assert_eq!(left, ["deploy"], "{folder}, prefix {prefix}");
    }
    let snapshot = home.snapshot()?;
    assert_eq!(snapshot.resources.len(), 1, "{:?}", snapshot.resources);
    assert_eq!(snapshot.installation_receipts.len(), 2);
    Ok(())
}

#[test]
fn the_same_skill_in_two_harnesses_is_one_resource_and_no_original_changes() -> TestResult {
    use std::os::unix::fs::PermissionsExt as _;
    // No title, no blank line after the frontmatter, eval cases, a script and a private mode:
    // everything a fresh copy would be written differently from.
    let home = PlainHome::new(&[HarnessId::ClaudeCode, HarnessId::Codex], |home| {
        for folder in [".claude/skills/deploy", ".agents/skills/deploy"] {
            let folder = home.join(folder);
            write(&folder.join("SKILL.md"), DEPLOY)?;
            write(&folder.join("scripts/ship.sh"), "#!/bin/sh\necho ship\n")?;
            write(&folder.join("evals/ships/prompt.md"), "Ship it.\n")?;
            for (file, mode) in [("SKILL.md", 0o600), ("scripts/ship.sh", 0o750)] {
                std::fs::set_permissions(folder.join(file), std::fs::Permissions::from_mode(mode))?;
            }
        }
        write(
            &home.join(".claude/agents/reviewer.md"),
            "---\nname: reviewer\ndescription: Reviews.\n---\nReview it.\n",
        )?;
        write(&home.join(".claude/commands/ship.md"), "Ship $ARGUMENTS\n")
    })?;
    let folders = [
        ".claude/skills",
        ".claude/agents",
        ".claude/commands",
        ".agents",
    ];
    let before = folders
        .iter()
        .map(|folder| tree(&home.home.join(folder)))
        .collect::<TestResult<Vec<_>>>()?;

    home.settle()?;
    home.settle()?;

    for (folder, before) in folders.iter().zip(before) {
        assert_eq!(tree(&home.home.join(folder))?, before, "{folder}");
    }
    let mut kinds = home
        .snapshot()?
        .resources
        .iter()
        .map(|resource| (resource.slug.to_string(), resource.kind.wire_value()))
        .collect::<Vec<_>>();
    kinds.sort_unstable();
    assert_eq!(
        kinds,
        [
            ("deploy".to_owned(), "skill"),
            ("reviewer".to_owned(), "agent"),
            ("ship".to_owned(), "command"),
        ]
    );
    let detail = home.detail(ResourceKind::Skill)?;
    assert_eq!(detail.taken_copies, [], "nothing waits");
    assert_eq!(detail.own_copy_targets, [] as [String; 0]);
    Ok(())
}

#[test]
fn claude_code_cursor_and_amp_each_load_a_skill_once() -> TestResult {
    let enabled = [HarnessId::ClaudeCode, HarnessId::Cursor, HarnessId::Amp];
    // Written by Kitling, and found in the one folder all three read.
    let created = PlainHome::new(&enabled, |_| Ok(()))?;
    created.create(ResourceKind::Skill, "deploy", DEPLOY)?;
    let found = PlainHome::new(&enabled, |home| {
        write(&home.join(".claude/skills/deploy/SKILL.md"), DEPLOY)
    })?;
    found.settle()?;
    for home in [created, found] {
        let folder = home.home.join(".claude/skills/deploy");
        assert_eq!(
            home.loads("deploy")?,
            enabled
                .into_iter()
                .map(|harness| (harness, vec![folder.clone()]))
                .collect()
        );
    }
    Ok(())
}

/// With Codex on too, Cursor reads both skill folders: Claude Code's is a link to Codex's, so
/// there is one skill to load.
#[test]
fn a_harness_reading_two_folders_finds_one_skill_in_them() -> TestResult {
    let home = PlainHome::new(
        &[HarnessId::ClaudeCode, HarnessId::Codex, HarnessId::Cursor],
        |_| Ok(()),
    )?;
    home.create(ResourceKind::Skill, "deploy", DEPLOY)?;
    let folder = home.home.join(".agents/skills/deploy");
    for (harness, folders) in home.loads("deploy")? {
        assert_eq!(folders, std::slice::from_ref(&folder), "{harness:?}");
    }
    Ok(())
}

/// The person, or another tool, linked Claude Code's folder to the shared one before Kitling:
/// Claude Code loads the Skill, so nothing waits, and an edit in Kitling reaches it through the
/// link.
#[test]
fn a_link_to_a_copy_kitling_found_delivers_the_skill_and_its_edits() -> TestResult {
    let home = PlainHome::new(&[HarnessId::ClaudeCode, HarnessId::Codex], |home| {
        write(&home.join(".agents/skills/deploy/SKILL.md"), DEPLOY)?;
        std::fs::create_dir_all(home.join(".claude/skills"))?;
        std::os::unix::fs::symlink(
            "../../.agents/skills/deploy",
            home.join(".claude/skills/deploy"),
        )
    })?;
    let link = home.home.join(".claude/skills/deploy");
    home.settle()?;
    home.settle()?;
    assert_eq!(
        home.detail(ResourceKind::Skill)?.taken_copies,
        [],
        "nothing waits"
    );

    home.edit_skill(&DEPLOY.replace("Run the script.", "Run the new script."))?;

    assert!(
        std::fs::read_to_string(link.join("SKILL.md"))?.contains("Run the new script."),
        "the edit didn't reach Claude Code"
    );
    assert_eq!(
        std::fs::read_link(&link)?,
        Path::new("../../.agents/skills/deploy"),
        "the link stays"
    );
    assert_eq!(
        home.detail(ResourceKind::Skill)?.taken_copies,
        [],
        "nor after an edit"
    );
    assert_eq!(home.snapshot()?.resources.len(), 1);
    Ok(())
}

/// The folder is known only through the link, so Kitling never writes there: an edit that can't
/// reach it is said.
#[test]
fn a_link_to_a_folder_outside_the_harnesses_is_still_named_and_never_written() -> TestResult {
    let home = PlainHome::new(&[HarnessId::ClaudeCode], |home| {
        write(&home.join("dev/deploy/SKILL.md"), DEPLOY)?;
        std::fs::create_dir_all(home.join(".claude/skills"))?;
        std::os::unix::fs::symlink(home.join("dev/deploy"), home.join(".claude/skills/deploy"))
    })?;
    home.settle()?;
    home.edit_skill(&DEPLOY.replace("Run the script.", "Run the new script."))?;

    assert_eq!(
        std::fs::read_to_string(home.home.join("dev/deploy/SKILL.md"))?,
        DEPLOY
    );
    let detail = home.detail(ResourceKind::Skill)?;
    assert!(
        matches!(
            detail.taken_copies.as_slice(),
            [copy] if matches!(copy.reason, TakenCopyReason::LinkOutside { .. })
        ),
        "{:?}",
        detail.taken_copies
    );
    Ok(())
}

#[test]
fn a_skill_turned_off_for_cursor_is_said_to_load_from_claude_code() -> TestResult {
    let home = PlainHome::new(&[HarnessId::ClaudeCode, HarnessId::Cursor], |_| Ok(()))?;
    home.create(ResourceKind::Skill, "deploy", DEPLOY)?;
    let detail = home.detail(ResourceKind::Skill)?;
    assert_eq!(detail.also_loaded, [], "on in both");
    let cursor = detail
        .targets
        .iter()
        .find(|target| target.harness == HarnessId::Cursor && target.scope == Scope::User)
        .ok_or("no Cursor target")?
        .id
        .to_string();

    mutate(
        &home.harness,
        engine::mutations::LibraryMutation::ExcludeTarget {
            resource_id: detail.resource.id.clone(),
            target_id: cursor.clone(),
        },
    )?;
    reconcile_everything(&home.harness);

    assert!(!home.home.join(".cursor/skills/deploy").exists());
    assert!(home.home.join(".claude/skills/deploy/SKILL.md").is_file());
    assert_eq!(
        home.detail(ResourceKind::Skill)?.also_loaded,
        [AlsoLoaded {
            target_id: cursor,
            from: HarnessId::ClaudeCode,
        }]
    );
    Ok(())
}

/// Claude Code runs Skills and Commands by one set of names: the one it has keeps the name, and
/// the other waits there with the reason.
#[test]
fn a_skill_and_a_command_of_one_name_never_overwrite_each_other_in_claude_code() -> TestResult {
    const COMMAND: &str = "Ship $ARGUMENTS\n";
    let created = PlainHome::new(&[HarnessId::ClaudeCode, HarnessId::OpenCode], |_| Ok(()))?;
    created.create(ResourceKind::Skill, "deploy", DEPLOY)?;
    let skill = created.home.join(".claude/skills/deploy/SKILL.md");
    let written = std::fs::read(&skill)?;
    created.create(ResourceKind::Command, "deploy", COMMAND)?;

    // The person's own command file, and a Skill made in Kitling after it.
    let found = PlainHome::new(&[HarnessId::ClaudeCode], |home| {
        write(&home.join(".claude/commands/deploy.md"), COMMAND)
    })?;
    found.settle()?;
    found.create(ResourceKind::Skill, "deploy", DEPLOY)?;

    assert_eq!(std::fs::read(&skill)?, written, "the Skill's copy stays");
    assert_eq!(
        std::fs::read_to_string(found.home.join(".claude/commands/deploy.md"))?,
        COMMAND
    );
    assert!(!found.home.join(".claude/skills/deploy").exists());
    for (home, held, holder) in [
        (&created, ResourceKind::Command, ResourceKind::Skill),
        (&found, ResourceKind::Skill, ResourceKind::Command),
    ] {
        // Before the detail is read: the delivery that waited is what tells the list.
        assert_eq!(home.name_taken_in(held)?, [HarnessId::ClaudeCode]);
        assert_eq!(home.name_taken_in(holder)?, []);
        let detail = home.detail(held)?;
        let [taken] = detail.taken_copies.as_slice() else {
            return Err(format!("one line expected: {:?}", detail.taken_copies).into());
        };
        assert!(
            matches!(&taken.reason, TakenCopyReason::NameInUse(other) if other.kind == holder),
            "{held:?}: {:?}",
            taken.reason
        );
        assert_eq!(home.detail(holder)?.taken_copies, [], "{holder:?} is there");
    }
    assert!(
        created
            .home
            .join(".config/opencode/commands/deploy.md")
            .is_file(),
        "only the Claude Code Target waits"
    );
    Ok(())
}

#[test]
fn unrelated_broken_links_and_folders_stay_in_place() -> TestResult {
    let home = PlainHome::new(&[HarnessId::ClaudeCode, HarnessId::Codex], |home| {
        write(&home.join(".claude/skills/deploy/SKILL.md"), DEPLOY)?;
        write(
            &home.join(".claude/skills/notes/README.md"),
            "Not a skill.\n",
        )?;
        write(&home.join(".agents/skills/kitling/todo.txt"), "Mine.\n")?;
        std::os::unix::fs::symlink(home.join("dev/gone"), home.join(".claude/skills/gone"))?;
        std::os::unix::fs::symlink("nowhere", home.join(".agents/skills/broken"))
    })?;
    let kept = |home: &PlainHome| -> TestResult<Vec<(PathBuf, Entry)>> {
        let mut kept = Vec::new();
        for folder in [".claude/skills", ".agents/skills"] {
            kept.extend(
                tree(&home.home.join(folder))?
                    .into_iter()
                    .filter(|(path, _)| !path.starts_with("deploy"))
                    .map(|(path, entry)| (Path::new(folder).join(path), entry)),
            );
        }
        Ok(kept)
    };
    let before = kept(&home)?;
    assert_eq!(before.len(), 6, "{before:?}");
    home.settle()?;
    home.settle()?;
    assert_eq!(kept(&home)?, before);
    assert!(
        home.home.join(".agents/skills/deploy/SKILL.md").is_file(),
        "and delivery goes on around them"
    );
    assert!(!home.home.join(".Trash").exists());
    Ok(())
}

#[test]
fn copies_under_a_prefix_and_in_the_plugin_become_plain_and_a_second_pass_changes_nothing()
-> TestResult {
    for prefix in ["kitling", "af"] {
        let home = delivered_with_prefix(prefix)?;
        home.settle()?;
        assert_plain(&home, prefix, "Run the script.")?;
        let before = tree(&home.home)?;
        home.settle()?;
        assert_eq!(tree(&home.home)?, before, "prefix {prefix}: run twice");
    }
    Ok(())
}

#[test]
fn a_move_interrupted_after_the_new_copy_was_written_finishes() -> TestResult {
    for (harness, folder) in [
        (HarnessId::ClaudeCode, ".claude/skills"),
        (HarnessId::Codex, ".agents/skills"),
    ] {
        // What delivery writes, taken from a home it finished in.
        let finished = PlainHome::new(&[harness], |_| Ok(()))?;
        finished.create(ResourceKind::Skill, "deploy", DEPLOY)?;
        let written = tree(&finished.home.join(folder).join("deploy"))?;

        let home = delivered_with_prefix_to("kitling", &[harness])?;
        let former = tree(&home.home.join(folder))?.len();
        for (path, entry) in written {
            if let Entry::File { bytes, .. } = entry {
                let path = home.home.join(folder).join("deploy").join(path);
                write(&path, &String::from_utf8(bytes)?)?;
            }
        }
        assert!(
            tree(&home.home.join(folder))?.len() > former,
            "both are there"
        );

        home.settle()?;
        let left = std::fs::read_dir(home.home.join(folder))?
            .map(|entry| Ok(entry?.file_name().to_string_lossy().into_owned()))
            .collect::<std::io::Result<Vec<_>>>()?;
        assert_eq!(left, ["deploy"], "{harness:?}");
        let snapshot = home.snapshot()?;
        assert_eq!(snapshot.resources.len(), 1);
        assert_eq!(
            snapshot
                .installation_receipts
                .iter()
                .map(|receipt| Path::new(&receipt.artifact_root).to_path_buf())
                .collect::<Vec<_>>(),
            [home.home.join(folder).join("deploy")]
        );
    }
    Ok(())
}

/// Finder and Python leave files in a folder that is looked at or run: they never keep a former
/// copy loading beside the plain one.
#[test]
fn leftovers_in_a_former_copy_do_not_keep_it() -> TestResult {
    let home = delivered_with_prefix("kitling")?;
    for leftover in [
        ".agents/skills/kitling-deploy/.DS_Store",
        ".agents/skills/kitling-deploy/scripts/__pycache__/ship.pyc",
        ".claude/skills/kitling/.DS_Store",
    ] {
        write(&home.home.join(leftover), "leftover")?;
    }
    home.settle()?;
    assert_plain(&home, "kitling", "Run the script.")
}

#[test]
fn an_edited_former_copy_waits_and_its_edit_becomes_the_plain_copys() -> TestResult {
    let home = delivered_with_prefix("kitling")?;
    let former = home.home.join(".agents/skills/kitling-deploy/SKILL.md");
    let edited = std::fs::read_to_string(&former)?.replace("Run the script.", "Run it twice.");
    std::fs::write(&former, &edited)?;

    // A pass before anything saw the edit.
    reconcile_everything(&home.harness);
    assert_eq!(
        std::fs::read_to_string(&former)?,
        edited,
        "the edit is not taken in yet, so nothing moves the copy"
    );
    assert!(!home.home.join(".agents/skills/deploy").exists());

    home.settle()?;
    assert_plain(&home, "kitling", "Run it twice.")?;
    let snapshot = home.snapshot()?;
    assert!(
        storage::load_resource_files(&home.library(), &snapshot.resources[0])?
            .files()
            .iter()
            .any(|file| {
                let text = String::from_utf8_lossy(&file.content);
                text.contains("Run it twice.") && text.contains("name: deploy\n")
            }),
        "the Library took the edit in, and not the earlier name"
    );
    Ok(())
}

#[test]
fn a_former_copy_stays_while_the_persons_folder_has_its_plain_name() -> TestResult {
    const MINE: &str = "---\nname: deploy\ndescription: Mine.\n---\nMy own way.\n";
    let home = delivered_with_prefix("kitling")?;
    let mine = home.home.join(".agents/skills/deploy/SKILL.md");
    write(&mine, MINE)?;
    home.settle()?;
    assert_eq!(std::fs::read_to_string(&mine)?, MINE, "never written over");
    assert!(
        home.home
            .join(".agents/skills/kitling-deploy/SKILL.md")
            .is_file(),
        "Codex keeps Kitling's copy until the person chooses"
    );
    Ok(())
}

/// Everything under the home as a person would compare it: no inodes, since a file put back is a
/// new one.
fn contents(home: &PlainHome) -> TestResult<BTreeMap<PathBuf, Entry>> {
    let mut entries = tree(&home.home)?;
    for entry in entries.values_mut() {
        if let Entry::File { inode, .. } = entry {
            *inode = 0;
        }
    }
    Ok(entries)
}

const MY_REVIEW: &str = "---\nname: review\ndescription: Reviews.\n---\nMine for Claude.\n";
const OTHER_REVIEW: &str = "---\nname: review\ndescription: Reviews.\n---\nMine for Codex.\n";

/// A home with the person's skills, set up: `deploy` only in Claude Code, `review` in Claude Code
/// and Codex with other content, and Codex's replaced because the person chose Claude Code's.
/// Returns what the home held before Kitling delivered anything.
fn set_up_home() -> TestResult<(PlainHome, BTreeMap<PathBuf, Entry>)> {
    use std::os::unix::fs::PermissionsExt as _;
    let mut home = PlainHome::new(
        &[HarnessId::ClaudeCode, HarnessId::Codex, HarnessId::Amp],
        |home| {
            write(&home.join(".claude/skills/deploy/SKILL.md"), DEPLOY)?;
            write(&home.join(".claude/skills/deploy/run.sh"), "echo ship\n")?;
            std::fs::set_permissions(
                home.join(".claude/skills/deploy/run.sh"),
                std::fs::Permissions::from_mode(0o750),
            )?;
            write(&home.join(".claude/skills/review/SKILL.md"), MY_REVIEW)?;
            let codex = home.join(".agents/skills/review");
            write(&codex.join("SKILL.md"), OTHER_REVIEW)?;
            write(&codex.join("notes.txt"), "only here\n")?;
            write(&codex.join(".private"), "never adopted\n")?;
            std::fs::set_permissions(
                codex.join("SKILL.md"),
                std::fs::Permissions::from_mode(0o600),
            )?;
            std::os::unix::fs::symlink("/nowhere", home.join(".agents/skills/gone"))
        },
    )?;
    let before = contents(&home)?;
    home.settle()?;
    let review = home
        .snapshot()?
        .resources
        .into_iter()
        .find(|resource| resource.slug.as_str() == "review")
        .ok_or("review was not adopted")?;
    let codex = home.target(HarnessId::Codex)?;
    mutate(
        &home.harness,
        engine::mutations::LibraryMutation::SyncCopies {
            resource_id: review.id.clone(),
            target_ids: vec![codex],
        },
    )?;
    reconcile_everything(&home.harness);
    assert_eq!(
        std::fs::read_to_string(home.home.join(".agents/skills/review/SKILL.md"))?,
        MY_REVIEW,
        "the chosen version replaced the other"
    );
    assert!(home.home.join(".agents/skills/deploy/SKILL.md").exists());
    assert_ne!(contents(&home)?, before);
    home.close_harnesses();
    Ok((home, before))
}

impl PlainHome {
    fn target(&self, harness: HarnessId) -> TestResult<String> {
        Ok(self
            .detail(ResourceKind::Skill)?
            .targets
            .into_iter()
            .find(|target| target.harness == harness && target.scope == Scope::User)
            .ok_or("no such Target")?
            .id
            .to_string())
    }

    /// Library only, as the app leaves it before undoing Setup.
    fn close_harnesses(&mut self) {
        self.harness.runtime.close();
        self.enabled.clear();
        self.harness = open(&self.home, self.root.path(), &[]);
    }

    fn undo_available(&self) -> TestResult<bool> {
        match self.harness.runtime.execute(LibraryCommand::ReadSetupUndo {
            generation: self.harness.coordinator().current_generation()?,
        }) {
            Ok(CommandResult::SetupUndo { available }) => Ok(available),
            Ok(_) => Err("read returned another result".into()),
            Err(failure) => Err(failure.detail.into()),
        }
    }

    fn undo(&self) -> TestResult<Vec<String>> {
        Ok(self
            .undone()?
            .kept
            .into_iter()
            .map(|kept| kept.path)
            .collect())
    }

    fn undone(&self) -> TestResult<engine::setup::SetupUndone> {
        match self.harness.runtime.execute(LibraryCommand::UndoSetup {
            generation: self.harness.coordinator().current_generation()?,
        }) {
            Ok(CommandResult::SetupUndone { undone }) => Ok(undone),
            Ok(_) => Err("undo returned another result".into()),
            Err(failure) => Err(failure.detail.into()),
        }
    }
}

#[test]
fn undoing_setup_gives_every_folder_back_as_it_was() -> TestResult {
    let (mut home, before) = set_up_home()?;
    assert!(home.undo_available()?);
    assert_eq!(home.undo()?, Vec::<String>::new());
    assert_eq!(contents(&home)?, before);
    let snapshot = home.snapshot()?;
    assert_eq!(snapshot.resources.len(), 2, "the Library keeps its items");
    assert!(snapshot.installation_receipts.is_empty());

    assert!(!home.undo_available()?, "nothing is left to undo");
    assert_eq!(home.undo()?, Vec::<String>::new());
    home.settle()?;
    home.close_harnesses();
    assert_eq!(contents(&home)?, before, "Library only writes nothing");
    Ok(())
}

/// The Claude Code plugin `plugin`, from a git marketplace, that gives the skill `deploy` as
/// [`DEPLOY`].
fn write_deploy_plugin(home: &Path, plugin: &str) -> std::io::Result<()> {
    const COMMIT: &str = "f8c5e7a1dcb71b10cb74586224b5401f3de5db28";
    let claude = home.join(".claude");
    let folder = claude
        .join("plugins/cache/acme")
        .join(plugin)
        .join("f8c5e7a");
    let clone = claude.join("plugins/marketplaces/acme");
    write(
        &folder.join(".claude-plugin/plugin.json"),
        &serde_json::json!({ "name": plugin }).to_string(),
    )?;
    write(&folder.join("skills/deploy/SKILL.md"), DEPLOY)?;
    write(
        &clone.join(".claude-plugin/marketplace.json"),
        &serde_json::json!({ "name": "acme", "plugins": [{
            "name": plugin,
            "source": format!("./plugins/{plugin}"),
        }] })
        .to_string(),
    )?;
    write(
        &claude.join("plugins/installed_plugins.json"),
        &serde_json::json!({ "version": 2, "plugins": { format!("{plugin}@acme"): [{
            "scope": "user",
            "installPath": folder,
            "version": "f8c5e7a",
            "gitCommitSha": COMMIT,
        }] } })
        .to_string(),
    )?;
    write(
        &claude.join("plugins/known_marketplaces.json"),
        &serde_json::json!({ "acme": {
            "source": { "source": "github", "repo": "acme/tools" },
            "installLocation": clone,
        } })
        .to_string(),
    )?;
    write(
        &claude.join("settings.json"),
        &serde_json::json!({ "enabledPlugins": { format!("{plugin}@acme"): true } }).to_string(),
    )
}

/// Whether Kitling brings in the plugins harnesses have.
fn bring_in_plugins(home: &Path, adopt: bool) -> std::io::Result<()> {
    write(
        &crate::preferences::preference_file_path_in(home),
        &format!(
            "version=11\nlifecycle=complete\nautomatic_source_checks=true\nlaunch_at_login=false\n\
             harness_configuration_confirmed=true\nenabled_harnesses_mask=3\n\
             adopt_harness_plugins={adopt}\ndismissed_announcement_id=0\n"
        ),
    )
}

/// Takes in what the harnesses have, then their plugins, with no delivery pass in between: with
/// many skills waiting, a plugin comes in before the pass reaches the one it gives. Goes straight
/// to the coordinator, since the runtime would deliver after each step.
fn adopt_then_bring_plugins_in(home: &PlainHome) -> TestResult {
    bring_in_plugins(&home.home, true)?;
    let coordinator = home.harness.coordinator();
    let CommandResult::SourceRefresh { result, .. } =
        coordinator.execute(LibraryCommand::ObserveSources {
            generation: coordinator.current_generation()?,
            request: SourceRefreshRequest::full_scan(),
        })?
    else {
        return Err("source observation returned another result".into());
    };
    let candidates = result
        .candidates
        .into_iter()
        .map(|candidate| candidate.candidate)
        .collect::<Vec<_>>();
    coordinator.execute(LibraryCommand::Mutate {
        generation: coordinator.current_generation()?,
        mutation: engine::mutations::LibraryMutation::AdoptNativeResources {
            candidates: candidates.into_boxed_slice(),
        },
    })?;
    let CommandResult::PluginsAdopted { pass } =
        coordinator.execute(LibraryCommand::AdoptHarnessPlugins {
            generation: coordinator.current_generation()?,
            update: true,
        })?
    else {
        return Err("plugin adoption returned another result".into());
    };
    assert_eq!(pass.adopted, 1);
    Ok(())
}

/// The person had the plugin's skill in Codex's folder, and the Library has it, before the
/// plugin is brought in. That takes their copy over: it leaves its folder before Kitling writes
/// the plugin's at `delivered`.
fn undo_after_a_plugin_took_a_copy_over(plugin: &str, delivered: &str) -> TestResult {
    let mut home = PlainHome::new(&[HarnessId::ClaudeCode, HarnessId::Codex], |home| {
        bring_in_plugins(home, false)?;
        write_deploy_plugin(home, plugin)?;
        write(&home.join(".agents/skills/deploy/SKILL.md"), DEPLOY)
    })?;
    bring_in_plugins(&home.home, true)?;
    let before = contents(&home)?;
    adopt_then_bring_plugins_in(&home)?;
    assert_eq!(
        contents(&home)?,
        before,
        "the harness has the skill until the plugin's is delivered"
    );
    home.settle()?;
    assert_eq!(
        home.home.join(".agents/skills/deploy").exists(),
        delivered.ends_with("/deploy"),
        "a copy under another name leaves once the plugin's is there"
    );
    let sources =
        storage::library_store::LibraryStore::open(home.library())?.upstream_sources(10, 0)?;
    assert_eq!(sources.len(), 1, "the plugin was brought in");
    assert_eq!(
        home.snapshot()?.resources.len(),
        1,
        "the plugin took the person's skill over"
    );
    assert!(home.home.join(delivered).join("SKILL.md").is_file());
    home.close_harnesses();

    assert_eq!(home.undo()?, Vec::<String>::new());
    assert_eq!(contents(&home)?, before);
    Ok(())
}

/// Setup writes for a while, and Undo can come in between.
#[test]
fn undoing_setup_before_a_taken_over_copy_is_delivered_keeps_it() -> TestResult {
    let mut home = PlainHome::new(&[HarnessId::ClaudeCode, HarnessId::Codex], |home| {
        bring_in_plugins(home, false)?;
        write_deploy_plugin(home, "ops")?;
        write(&home.join(".agents/skills/deploy/SKILL.md"), DEPLOY)
    })?;
    bring_in_plugins(&home.home, true)?;
    let before = contents(&home)?;
    adopt_then_bring_plugins_in(&home)?;
    home.close_harnesses();

    assert_eq!(home.undo()?, Vec::<String>::new());
    assert_eq!(contents(&home)?, before);
    Ok(())
}

#[test]
fn undoing_setup_gives_back_a_copy_a_plugin_took_over_in_its_own_folder() -> TestResult {
    undo_after_a_plugin_took_a_copy_over("deploy", ".agents/skills/deploy")
}

#[test]
fn undoing_setup_gives_back_a_copy_a_plugin_took_over_under_another_name() -> TestResult {
    undo_after_a_plugin_took_a_copy_over("ops", ".agents/skills/ops-deploy")
}

/// Kitling's data deleted and Setup run again: what the earlier Library delivered for a plugin is
/// on disk with no receipt, and is that plugin's items, not the person's own.
#[test]
fn a_plugins_copies_from_an_earlier_library_are_not_taken_in_again() -> TestResult {
    const REVIEWER: &str = "---\nname: reviewer\ndescription: Reviews code\n---\n\nReview it.\n";
    const SHIP: &str = "---\ndescription: Ship the release\n---\n\nShip it.\n";
    let enabled = [HarnessId::ClaudeCode, HarnessId::Codex, HarnessId::Cursor];
    let mut home = PlainHome::new(&enabled, |home| {
        bring_in_plugins(home, true)?;
        write_deploy_plugin(home, "ops")?;
        let plugin = home.join(".claude/plugins/cache/acme/ops/f8c5e7a");
        write(&plugin.join("agents/reviewer.md"), REVIEWER)?;
        write(&plugin.join("commands/ship.md"), SHIP)
    })?;
    home.settle()?;
    let names = |home: &PlainHome| -> TestResult<Vec<String>> {
        let mut names = home
            .snapshot()?
            .resources
            .into_iter()
            .map(|resource| format!("{} {}", resource.kind.wire_value(), resource.slug))
            .collect::<Vec<_>>();
        names.sort();
        Ok(names)
    };
    assert_eq!(
        names(&home)?,
        ["agent reviewer", "command ship", "skill deploy"]
    );
    let delivered = contents(&home)?;
    assert!(home.home.join(".codex/agents/ops-reviewer.toml").is_file());

    home.harness.runtime.close();
    std::fs::remove_dir_all(home.library())?;
    std::fs::create_dir_all(home.library())?;
    bring_in_plugins(&home.home, false)?;
    home.harness = open(&home.home, home.root.path(), &enabled);
    adopt_then_bring_plugins_in(&home)?;
    home.settle()?;

    assert_eq!(
        names(&home)?,
        ["agent reviewer", "command ship", "skill deploy"]
    );
    assert_eq!(contents(&home)?, delivered, "the copies there are kept");
    Ok(())
}

/// A plugin's copy an earlier Library delivered, which this one tracks as the harnesses' own and
/// has no receipt for: it holds the Library's version under its delivered name, not another one.
#[test]
fn a_plugins_copy_from_an_earlier_library_is_not_a_different_version() -> TestResult {
    let enabled = [HarnessId::ClaudeCode, HarnessId::Codex, HarnessId::Cursor];
    let mut home = PlainHome::new(&enabled, |home| {
        bring_in_plugins(home, true)?;
        write_deploy_plugin(home, "ops")
    })?;
    home.settle()?;
    let copy = home.home.join(".agents/skills/ops-deploy");
    let delivered = std::fs::read_to_string(copy.join("SKILL.md"))?;
    assert!(delivered.contains("name: ops-deploy"), "{delivered}");
    home.reopen(|_, snapshot| {
        snapshot
            .installation_receipts
            .retain(|receipt| receipt.harness != HarnessId::Codex);
        let path = copy.to_string_lossy().into_owned();
        for resource in &mut snapshot.resources {
            let sources = [HarnessId::Codex, HarnessId::Cursor]
                .map(|harness| domain::resource::NativeSourceRef {
                    id: format!("native:{harness:?}"),
                    harness,
                    scope: Scope::User,
                    project_id: None,
                    logical_path: path.clone(),
                    real_path: path.clone(),
                    format: domain::resource::RepresentationFormat::AgentSkill,
                    adopted_digest: resource.bundle_digest.to_string(),
                    delivered_bundle_digest: None,
                    status: domain::resource::SourceStatus::InSync,
                    ownership: domain::resource::SourceOwnership::Uncommitted,
                    approved_digest: None,
                    observed_digest: None,
                })
                .to_vec();
            resource.replace_sources(sources)?;
        }
        Ok(())
    })?;
    let before = contents(&home)?;
    home.settle()?;
    home.settle()?;

    assert_eq!(
        home.name_taken_in(ResourceKind::Skill)?,
        [] as [HarnessId; 0]
    );
    let detail = home.detail(ResourceKind::Skill)?;
    assert!(detail.taken_copies.is_empty(), "{:?}", detail.taken_copies);
    assert_eq!(
        contents(&home)?,
        before,
        "the copy is taken over without writing a byte"
    );
    mutate(
        &home.harness,
        engine::mutations::LibraryMutation::UpdateResource {
            input: domain::inputs::UpdateResourceInput {
                id: detail.resource.id.clone(),
                name: detail.resource.name.clone(),
                description: "Ships it.".into(),
                content: DEPLOY.replace("Run the script.", "Run the new script."),
                tags: Vec::new(),
                invocation_policy: detail.resource.invocation_policy,
            },
            precondition: domain::lineage::Precondition::Head(detail.head_revision_id.clone()),
        },
    )?;
    home.settle()?;
    home.settle()?;
    assert_eq!(
        std::fs::read_to_string(copy.join("SKILL.md"))?,
        delivered.replace("Run the script.", "Run the new script."),
        "a later edit arrives, still under the folder's name"
    );
    assert_eq!(
        home.name_taken_in(ResourceKind::Skill)?,
        [] as [HarnessId; 0]
    );
    assert_eq!(home.loads("deploy")?[&HarnessId::Codex].len(), 1);
    Ok(())
}

/// The Library's version holds Finder's `.DS_Store`, and the harness's copy, from an earlier
/// Library, does not.
#[test]
fn a_copy_without_the_librarys_leftovers_is_not_a_different_version() -> TestResult {
    let home = PlainHome::new(&[HarnessId::ClaudeCode, HarnessId::Codex], |home| {
        write(&home.join(".claude/skills/deploy/SKILL.md"), DEPLOY)?;
        write(&home.join(".claude/skills/deploy/.DS_Store"), "finder\n")?;
        write(&home.join(".codex/skills/deploy/SKILL.md"), DEPLOY)
    })?;
    home.settle()?;
    home.settle()?;
    assert_eq!(home.snapshot()?.resources.len(), 1);
    assert_eq!(
        home.name_taken_in(ResourceKind::Skill)?,
        [] as [HarnessId; 0]
    );
    let detail = home.detail(ResourceKind::Skill)?;
    assert!(detail.taken_copies.is_empty(), "{:?}", detail.taken_copies);
    Ok(())
}

/// Python and Finder leave files in a skill's folder, and the Library takes the folder in whole.
#[test]
fn undoing_setup_takes_away_an_unedited_copy_holding_leftovers() -> TestResult {
    let mut home = PlainHome::new(&[HarnessId::ClaudeCode, HarnessId::Codex], |home| {
        let deploy = home.join(".claude/skills/deploy");
        write(&deploy.join("SKILL.md"), DEPLOY)?;
        write(&deploy.join(".DS_Store"), "finder\n")?;
        write(&deploy.join("scripts/run.py"), "print()\n")?;
        write(&deploy.join("scripts/__pycache__/run.pyc"), "cache\n")
    })?;
    let before = contents(&home)?;
    home.settle()?;
    assert!(home.home.join(".agents/skills/deploy/SKILL.md").exists());
    home.close_harnesses();

    assert_eq!(home.undo()?, Vec::<String>::new(), "nothing was edited");
    assert_eq!(contents(&home)?, before);
    Ok(())
}

#[test]
fn undoing_setup_leaves_and_names_a_copy_edited_since() -> TestResult {
    let (home, mut before) = set_up_home()?;
    let copy = home.home.join(".agents/skills/deploy");
    std::fs::write(copy.join("SKILL.md"), format!("{DEPLOY}Edited here.\n"))?;
    let edited = contents(&home)?;
    assert_eq!(home.undo()?, [copy.to_string_lossy()]);
    before.extend(
        edited
            .into_iter()
            .filter(|(path, _)| path.starts_with(".agents/skills/deploy")),
    );
    assert_eq!(contents(&home)?, before);
    assert!(!home.undo_available()?);
    Ok(())
}

#[test]
fn a_copy_whose_edit_is_in_the_library_stays_when_setup_is_undone() -> TestResult {
    let home = PlainHome::new(&[HarnessId::ClaudeCode, HarnessId::Codex], |home| {
        write(&home.join(".claude/skills/deploy/SKILL.md"), DEPLOY)
    })?;
    home.settle()?;
    let copy = home.home.join(".agents/skills/deploy");
    let edited = format!("{DEPLOY}Edited here.\n");
    std::fs::write(copy.join("SKILL.md"), &edited)?;
    home.settle()?;
    let original = home.home.join(".claude/skills/deploy/SKILL.md");
    assert_eq!(
        std::fs::read_to_string(&original)?,
        edited,
        "the edit reached the person's own folder"
    );
    let mut home = home;
    home.close_harnesses();
    assert_eq!(home.undo()?, [copy.to_string_lossy()]);
    assert_eq!(std::fs::read_to_string(copy.join("SKILL.md"))?, edited);
    assert_eq!(std::fs::read_to_string(original)?, DEPLOY);
    Ok(())
}

#[test]
fn setup_can_be_undone_after_reopening_and_after_an_undo_that_stopped() -> TestResult {
    let (mut home, before) = set_up_home()?;
    // An undo that stopped after its first folder.
    std::fs::remove_dir_all(home.home.join(".agents/skills/deploy"))?;
    std::fs::rename(
        home.home.join(".agents/skills/review"),
        home.home.join(".agents/skills/.review.kitling-undone"),
    )?;
    home.reopen(|_, _| Ok(()))?;
    assert!(home.undo_available()?);
    assert_eq!(home.undo()?, Vec::<String>::new());
    assert_eq!(contents(&home)?, before);
    Ok(())
}

/// The home [`set_up_home`] starts from, with nothing set up: the preview asks about `review`.
fn clashing_home() -> TestResult<(PlainHome, engine::setup::SetupPreview)> {
    let chosen = [HarnessId::ClaudeCode, HarnessId::Codex, HarnessId::Amp];
    let mut home = PlainHome::new(&chosen, |home| {
        write(&home.join(".claude/skills/deploy/SKILL.md"), DEPLOY)?;
        write(&home.join(".claude/skills/review/SKILL.md"), MY_REVIEW)?;
        write(&home.join(".claude/skills/review/checklist.md"), "one\n")?;
        write(&home.join(".agents/skills/review/SKILL.md"), OTHER_REVIEW)
    })?;
    home.close_harnesses();
    let before = tree(&home.home)?;
    let library = home.snapshot()?;
    let preview = crate::setup_preview::preview_setup(
        &home.library(),
        &harnesses::inventory::HarnessEnvironment::for_home(&home.home),
        &chosen,
    )?;
    assert_eq!(tree(&home.home)?, before, "a preview writes nothing");
    assert_eq!(home.snapshot()?.resources, library.resources);
    Ok((home, preview))
}

impl PlainHome {
    fn set_up(&mut self, choice: engine::setup::SetupChoice) -> TestResult {
        self.set_up_on(
            &[HarnessId::ClaudeCode, HarnessId::Codex, HarnessId::Amp],
            choice,
        )
    }

    /// Answers `choice` and turns the harnesses on, as finishing Setup does.
    fn set_up_on(
        &mut self,
        enabled: &[HarnessId],
        choice: engine::setup::SetupChoice,
    ) -> TestResult {
        match self
            .harness
            .runtime
            .execute(LibraryCommand::RecordSetupChoices {
                generation: self.harness.coordinator().current_generation()?,
                choices: vec![choice],
            }) {
            Ok(CommandResult::SetupChoicesRecorded {}) => {}
            Ok(_) => return Err("recording the choice returned another result".into()),
            Err(failure) => return Err(failure.detail.into()),
        }
        self.harness.runtime.close();
        self.enabled = enabled.to_vec();
        self.harness = open(&self.home, self.root.path(), &self.enabled);
        for _ in 0..3 {
            self.settle()?;
        }
        Ok(())
    }

    fn review(&self, folder: &str) -> std::io::Result<String> {
        std::fs::read_to_string(self.home.join(folder).join("review/SKILL.md"))
    }

    /// What Version history keeps of the item `slug`.
    fn versions(&self, slug: &str) -> TestResult<Vec<String>> {
        let mut store = storage::library_store::LibraryStore::open(self.library())?;
        let resource = store
            .authoritative_metadata_snapshot()?
            .resources
            .into_iter()
            .find(|resource| resource.slug.as_str() == slug)
            .ok_or("no such item")?;
        let mut versions = Vec::new();
        for revision in store.resource_revision_history(resource.id.as_str(), 20)? {
            let files = store.revision_files(&resource.id, revision.revision_id())?;
            versions.extend(
                files
                    .files
                    .iter()
                    .filter(|file| file.relative_path == "SKILL.md")
                    .filter_map(|file| match &file.content {
                        engine::read_models::RevisionFileContent::Text(text) => Some(text.clone()),
                        engine::read_models::RevisionFileContent::Binary(_) => None,
                    }),
            );
        }
        Ok(versions)
    }
}

#[test]
fn a_preview_says_which_harness_takes_no_commands() -> TestResult {
    let chosen = [HarnessId::ClaudeCode, HarnessId::Codex];
    let mut home = PlainHome::new(&chosen, |home| {
        write(&home.join(".claude/skills/deploy/SKILL.md"), DEPLOY)?;
        write(&home.join(".claude/commands/tidy.md"), "Tidy the code.\n")
    })?;
    home.close_harnesses();
    let preview = crate::setup_preview::preview_setup(
        &home.library(),
        &harnesses::inventory::HarnessEnvironment::for_home(&home.home),
        &chosen,
    )?;
    assert_eq!(
        preview.skipped,
        [engine::setup::SetupSkipped {
            harness: HarnessId::Codex,
            kind: ResourceKind::Command,
            name: "tidy".to_owned(),
        }]
    );
    Ok(())
}

#[test]
fn a_preview_says_what_stays_what_is_added_and_what_to_choose() -> TestResult {
    use engine::setup::SetupOutcome::{Added, Kept, Waits};
    let (home, preview) = clashing_home()?;
    let files = preview
        .files
        .iter()
        .map(|file| {
            Ok((
                Path::new(&file.path)
                    .strip_prefix(&home.home)?
                    .to_string_lossy()
                    .into_owned(),
                file.outcome,
            ))
        })
        .collect::<TestResult<Vec<_>>>()?;
    assert_eq!(
        files,
        [
            (".agents/skills/deploy".to_owned(), Added),
            (".agents/skills/review".to_owned(), Waits),
            (".claude/skills/deploy".to_owned(), Kept),
            (".claude/skills/review".to_owned(), Kept),
        ]
    );
    let [question] = preview.questions.as_slice() else {
        return Err(format!("{:?}", preview.questions).into());
    };
    assert_eq!(question.slug.as_str(), "review");
    let versions = question
        .versions
        .iter()
        .map(|version| {
            (
                version.harnesses.contains(&HarnessId::ClaudeCode),
                version.slug.as_str(),
            )
        })
        .collect::<Vec<_>>();
    assert_eq!(versions, [(true, "review"), (false, "review-codex")]);
    Ok(())
}

/// The preview takes a plugin in as Setup does, also one that gives a skill the person has, so
/// the total it shows is the one Setup ends with.
#[test]
fn a_preview_counts_what_the_library_then_holds() -> TestResult {
    let enabled = [HarnessId::ClaudeCode, HarnessId::Codex];
    let mut home = PlainHome::new(&enabled, |home| {
        bring_in_plugins(home, false)?;
        write_deploy_plugin(home, "ops")?;
        let plugin = home.join(".claude/plugins/cache/acme/ops/f8c5e7a");
        write(&plugin.join("commands/ship.md"), "Ship it.\n")?;
        write(&home.join(".claude/CLAUDE.md"), "Prefer small commits.\n")?;
        write(&home.join(".agents/skills/deploy/SKILL.md"), DEPLOY)
    })?;
    home.close_harnesses();
    bring_in_plugins(&home.home, true)?;
    let before = tree(&home.home)?;
    let preview = crate::setup_preview::preview_setup(
        &home.library(),
        &harnesses::inventory::HarnessEnvironment::for_home(&home.home),
        &enabled,
    )?;
    assert_eq!(tree(&home.home)?, before, "a preview writes nothing");
    assert_eq!(preview.questions, [], "the same content is no question");

    home.harness.runtime.close();
    bring_in_plugins(&home.home, false)?;
    home.harness = open(&home.home, home.root.path(), &enabled);
    adopt_then_bring_plugins_in(&home)?;
    home.settle()?;
    let listed = home.harness.coordinator().read_model()?.resource_count;
    assert_eq!(listed, 2, "the skill and the command, not the instructions");
    assert_eq!(preview.library_items, listed);
    Ok(())
}

#[test]
fn a_preview_suggests_the_version_edited_last_and_says_what_differs() -> TestResult {
    let chosen = [HarnessId::ClaudeCode, HarnessId::Codex];
    for (newest, folder) in [(".claude", 0), (".agents", 1)] {
        let mut home = PlainHome::new(&chosen, |home| {
            write(&home.join(".claude/skills/review/SKILL.md"), MY_REVIEW)?;
            write(&home.join(".agents/skills/review/SKILL.md"), OTHER_REVIEW)?;
            for (at, folder) in [".claude", ".agents"].iter().enumerate() {
                let days = if *folder == newest {
                    40
                } else {
                    10 + at as u64
                };
                std::fs::File::options()
                    .write(true)
                    .open(home.join(folder).join("skills/review/SKILL.md"))?
                    .set_modified(
                        std::time::UNIX_EPOCH + std::time::Duration::from_secs(days * 86_400),
                    )?;
            }
            Ok(())
        })?;
        home.close_harnesses();
        std::fs::remove_dir_all(home.library())?;
        std::fs::create_dir_all(home.library())?;
        home.harness.runtime.close();
        home.harness = open(&home.home, home.root.path(), &[]);
        let preview = crate::setup_preview::preview_setup(
            &home.library(),
            &harnesses::inventory::HarnessEnvironment::for_home(&home.home),
            &chosen,
        )?;
        let [question] = preview.questions.as_slice() else {
            return Err(format!("{:?}", preview.questions).into());
        };
        let suggested = &question.versions[question.suggested];
        assert!(
            suggested.paths[0].contains(newest),
            "{folder}: {:?}",
            suggested.paths
        );
        assert_eq!(suggested.edited_at_ms, Some(40 * 86_400_000));
        assert!(question.versions[0].changes.is_none());
        let changes = question.versions[1]
            .changes
            .as_ref()
            .ok_or("no differences")?;
        assert_eq!(changes.files.len(), 1);
    }
    Ok(())
}

/// Claude Code's `deploy`, and Codex's other version of it in `~/.codex/skills`, a folder Codex
/// loads and Kitling never delivers into.
fn home_with_another_version_in_codexs_own_folder() -> TestResult<PlainHome> {
    PlainHome::new(&[HarnessId::ClaudeCode, HarnessId::Codex], |home| {
        write(&home.join(".claude/skills/deploy/SKILL.md"), DEPLOY)?;
        write(&home.join(".codex/skills/deploy/SKILL.md"), CODEX_DEPLOY)
    })
}

const CODEX_DEPLOY: &str = "---\nname: deploy\ndescription: Ships it.\n---\nAsk me first.\n";

#[test]
fn another_version_in_a_folder_kitling_does_not_deliver_into_is_named_and_can_be_replaced()
-> TestResult {
    let home = home_with_another_version_in_codexs_own_folder()?;
    home.settle()?;
    let codexs = home.home.join(".codex/skills/deploy/SKILL.md");
    assert_eq!(
        home.name_taken_in(ResourceKind::Skill)?,
        [HarnessId::Codex],
        "the list says so before the item is opened"
    );
    home.settle()?;
    assert_eq!(
        std::fs::read_to_string(&codexs)?,
        CODEX_DEPLOY,
        "nothing replaces it on its own"
    );

    let detail = home.detail(ResourceKind::Skill)?;
    let [taken] = detail.taken_copies.as_slice() else {
        return Err(format!("Codex's version is named: {:?}", detail.taken_copies).into());
    };
    assert_eq!(
        taken.reason,
        TakenCopyReason::NameTaken {
            path: "~/.codex/skills/deploy".to_owned()
        }
    );

    mutate(
        &home.harness,
        engine::mutations::LibraryMutation::SyncCopies {
            resource_id: detail.resource.id.clone(),
            target_ids: taken.target_ids.clone(),
        },
    )?;
    assert_eq!(
        home.name_taken_in(ResourceKind::Skill)?,
        [] as [HarnessId; 0],
        "the list stops saying so at once"
    );
    home.settle()?;
    assert!(
        home.versions("deploy")?
            .iter()
            .any(|version| version == CODEX_DEPLOY),
        "Codex's version is kept in Version history"
    );
    let loaded = [".codex/skills", ".agents/skills"]
        .iter()
        .filter_map(|folder| {
            std::fs::read_to_string(home.home.join(folder).join("deploy/SKILL.md")).ok()
        })
        .collect::<Vec<_>>();
    assert_eq!(loaded, [DEPLOY], "Codex loads the Library's version, once");
    assert!(home.detail(ResourceKind::Skill)?.taken_copies.is_empty());
    Ok(())
}

/// The lines the harness's copy has (`+`) and lacks (`-`) against the Library's version.
fn copy_changes(home: &PlainHome, kind: ResourceKind) -> TestResult<Vec<String>> {
    use engine::revision_changes::{ChangedLine, ContentChanges};
    let detail = home.detail(kind)?;
    let [taken] = detail.taken_copies.as_slice() else {
        return Err(format!("one copy expected: {:?}", detail.taken_copies).into());
    };
    let result = home
        .harness
        .runtime
        .execute(LibraryCommand::ReadTakenCopyChanges {
            generation: home.harness.coordinator().current_generation()?,
            resource_id: detail.resource.id.clone(),
            target_id: taken.target_ids[0].clone(),
        });
    let changes = match result {
        Ok(CommandResult::RevisionChanges { changes }) => changes,
        Ok(_) => return Err("the comparison returned another result".into()),
        Err(failure) => return Err(failure.detail.into()),
    };
    Ok(changes
        .files
        .iter()
        .filter_map(|file| match &file.content {
            ContentChanges::Text(text) => Some(text),
            ContentChanges::Same | ContentChanges::Binary => None,
        })
        .flat_map(|text| &text.lines)
        .filter_map(|line| match line {
            ChangedLine::Added(text) => Some(format!("+{text}")),
            ChangedLine::Removed(text) => Some(format!("-{text}")),
            ChangedLine::Unchanged(_) | ChangedLine::Skipped(_) => None,
        })
        .collect())
}

#[test]
fn a_skills_other_version_is_compared_with_the_librarys() -> TestResult {
    let home = home_with_another_version_in_codexs_own_folder()?;
    home.settle()?;
    assert_eq!(
        copy_changes(&home, ResourceKind::Skill)?,
        ["-Run the script.", "+Ask me first."]
    );
    Ok(())
}

#[test]
fn an_agents_other_version_is_compared_in_the_harnesss_own_format() -> TestResult {
    let home = PlainHome::new(&[HarnessId::ClaudeCode, HarnessId::Codex], |home| {
        write(
            &home.join(".claude/agents/tester.md"),
            "---\nname: tester\ndescription: Tests it.\n---\nWrite tests.\n",
        )?;
        write(
            &home.join(".codex/agents/tester.toml"),
            "name = \"tester\"\ndescription = \"Tests it.\"\ndeveloper_instructions = \"Run tests.\"\n",
        )
    })?;
    home.settle()?;
    let changes = copy_changes(&home, ResourceKind::Agent)?;
    assert!(
        changes.iter().any(|line| line.contains("Write tests."))
            && changes.iter().any(|line| line.contains("Run tests.")),
        "{changes:?}"
    );
    assert!(
        !changes.iter().any(|line| line.contains("---")),
        "Markdown frontmatter is never compared with TOML: {changes:?}"
    );
    Ok(())
}

#[test]
fn setups_choice_replaces_another_version_in_a_folder_kitling_does_not_deliver_into() -> TestResult
{
    let mut home = home_with_another_version_in_codexs_own_folder()?;
    home.close_harnesses();
    home.set_up(engine::setup::SetupChoice {
        kind: ResourceKind::Skill,
        slug: domain::resource::slugify("deploy"),
        chosen: engine::setup::SetupChosen::Use {
            path: Some(
                home.home
                    .join(".claude/skills/deploy")
                    .to_string_lossy()
                    .into_owned(),
            ),
            replaces: vec![
                home.home
                    .join(".codex/skills/deploy")
                    .to_string_lossy()
                    .into_owned(),
            ],
        },
    })?;
    assert!(!home.home.join(".codex/skills/deploy").exists());
    assert_eq!(
        std::fs::read_to_string(home.home.join(".agents/skills/deploy/SKILL.md"))?,
        DEPLOY
    );
    assert!(
        home.home.join(".Trash").read_dir()?.next().is_some(),
        "Codex's folder is in the Trash"
    );
    Ok(())
}

#[test]
fn a_preview_asks_about_another_version_in_a_folder_kitling_does_not_deliver_into() -> TestResult {
    let mut home = home_with_another_version_in_codexs_own_folder()?;
    home.close_harnesses();
    let preview = crate::setup_preview::preview_setup(
        &home.library(),
        &harnesses::inventory::HarnessEnvironment::for_home(&home.home),
        &[HarnessId::ClaudeCode, HarnessId::Codex],
    )?;
    let [question] = preview.questions.as_slice() else {
        return Err(format!("one question expected: {:?}", preview.questions).into());
    };
    assert_eq!(
        question
            .versions
            .iter()
            .map(|version| (version.harnesses.as_slice(), version.slug.as_str()))
            .collect::<Vec<_>>(),
        [
            ([HarnessId::ClaudeCode].as_slice(), "deploy"),
            ([HarnessId::Codex].as_slice(), "deploy-codex"),
        ]
    );
    Ok(())
}

#[test]
fn an_instruction_file_names_every_harness_it_was_delivered_to() -> TestResult {
    let home = PlainHome::new(&[HarnessId::ClaudeCode, HarnessId::Codex], |home| {
        write(&home.join(".claude/CLAUDE.md"), "Prefer small commits.\n")
    })?;
    home.settle()?;
    assert_eq!(
        std::fs::read_to_string(home.home.join(".codex/AGENTS.md"))?,
        "Prefer small commits.\n",
        "Codex gets the instructions"
    );
    let model = storage::library_store::LibraryStore::open(home.library())?
        .read_model(&storage::library_store::AwaitedDelivery::Nothing, None)?;
    let [entry] = model.global_instructions.as_slice() else {
        return Err(format!("one file expected: {:?}", model.global_instructions).into());
    };
    assert_eq!(entry.harnesses, [HarnessId::ClaudeCode, HarnessId::Codex]);
    assert!(
        entry
            .delivered_as
            .contains(&(HarnessId::Codex, "AGENTS.md".to_owned())),
        "{:?}",
        entry.delivered_as
    );
    Ok(())
}

#[test]
fn a_real_setup_does_what_its_preview_said() -> TestResult {
    let (mut home, preview) = clashing_home()?;
    let said = preview
        .files
        .iter()
        .map(|file| PathBuf::from(&file.path))
        .collect::<Vec<_>>();
    home.enabled = vec![HarnessId::ClaudeCode, HarnessId::Codex, HarnessId::Amp];
    home.harness.runtime.close();
    home.harness = open(&home.home, home.root.path(), &home.enabled);
    home.settle()?;
    let mut there = Vec::new();
    for folder in [".agents/skills", ".claude/skills", ".config/amp/skills"] {
        if let Ok(entries) = std::fs::read_dir(home.home.join(folder)) {
            for entry in entries {
                there.push(entry?.path());
            }
        }
    }
    there.sort();
    assert_eq!(there, said);
    Ok(())
}

#[test]
fn the_version_chosen_in_setup_is_the_item_and_the_other_is_kept_in_history() -> TestResult {
    for (version, chosen, other) in [(0, MY_REVIEW, OTHER_REVIEW), (1, OTHER_REVIEW, MY_REVIEW)] {
        let (mut home, preview) = clashing_home()?;
        let before = contents(&home)?;
        let choice = preview.questions[0]
            .use_version(version)
            .ok_or("a version")?;
        home.set_up(choice)?;
        assert_eq!(
            home.snapshot()?.resources.len(),
            2,
            "one review, one deploy"
        );
        assert_eq!(home.review(".claude/skills")?, chosen, "version {version}");
        assert_eq!(home.review(".agents/skills")?, chosen, "version {version}");
        assert!(home.versions("review")?.iter().any(|text| text == other));

        home.close_harnesses();
        assert_eq!(home.undo()?, Vec::<String>::new());
        assert_eq!(contents(&home)?, before, "version {version}");
    }
    Ok(())
}

#[test]
fn keeping_both_versions_in_setup_touches_neither_and_gives_each_harness_both() -> TestResult {
    let (mut home, preview) = clashing_home()?;
    let choice = preview.questions[0].keep_all();
    home.set_up(choice)?;
    let mut slugs = home
        .snapshot()?
        .resources
        .iter()
        .map(|resource| resource.slug.to_string())
        .collect::<Vec<_>>();
    slugs.sort();
    assert_eq!(slugs, ["deploy", "review", "review-codex"]);
    assert_eq!(home.review(".claude/skills")?, MY_REVIEW);
    assert_eq!(home.review(".agents/skills")?, OTHER_REVIEW);
    let delivered =
        std::fs::read_to_string(home.home.join(".claude/skills/review-codex/SKILL.md"))?;
    assert!(
        delivered.contains("name: review-codex") && delivered.contains("Mine for Codex."),
        "{delivered}"
    );
    Ok(())
}

/// The files under `folder`, with their modes.
fn files_in(folder: &Path) -> TestResult<BTreeMap<PathBuf, (Vec<u8>, u32)>> {
    Ok(tree(folder)?
        .into_iter()
        .filter_map(|(path, entry)| match entry {
            Entry::File { bytes, mode, .. } => Some((path, (bytes, mode))),
            _ => None,
        })
        .collect())
}

#[test]
fn a_replaced_original_whose_copy_was_edited_is_kept_exactly_and_named() -> TestResult {
    let (mut home, before) = set_up_home()?;
    let copy = home.home.join(".agents/skills/review");
    let original = before
        .iter()
        .filter_map(
            |(path, entry)| match (path.strip_prefix(".agents/skills/review"), entry) {
                (Ok(path), Entry::File { bytes, mode, .. }) => {
                    Some((path.to_path_buf(), (bytes.clone(), *mode)))
                }
                _ => None,
            },
        )
        .collect::<BTreeMap<_, _>>();
    assert!(original.contains_key(Path::new(".private")));
    std::fs::write(copy.join("SKILL.md"), "Edited since.\n")?;

    let undone = home.undone()?;
    let [kept] = undone.kept.as_slice() else {
        return Err(format!("{undone:?}").into());
    };
    assert_eq!(Path::new(&kept.path), copy);
    assert_eq!(
        std::fs::read_to_string(copy.join("SKILL.md"))?,
        "Edited since.\n"
    );
    let first = PathBuf::from(kept.original.as_ref().ok_or("where the original is")?);
    assert_eq!(files_in(&first)?, original);

    // Set up again, where that same path is replaced, edited and undone once more.
    let second_original = files_in(&copy)?;
    home.harness.runtime.close();
    home.enabled = vec![HarnessId::ClaudeCode, HarnessId::Codex, HarnessId::Amp];
    home.harness = open(&home.home, home.root.path(), &home.enabled);
    std::fs::write(
        copy.join("SKILL.md"),
        "---\nname: review\ndescription: Reviews.\n---\nAnother.\n",
    )?;
    let second_original = {
        let mut files = second_original;
        files.insert(
            "SKILL.md".into(),
            files_in(&copy)?["SKILL.md".as_ref() as &Path].clone(),
        );
        files
    };
    home.settle()?;
    let review = home
        .snapshot()?
        .resources
        .into_iter()
        .find(|resource| resource.slug.as_str() == "review")
        .ok_or("review")?;
    let codex = home.target(HarnessId::Codex)?;
    mutate(
        &home.harness,
        engine::mutations::LibraryMutation::SyncCopies {
            resource_id: review.id.clone(),
            target_ids: vec![codex],
        },
    )?;
    home.close_harnesses();
    std::fs::write(copy.join("SKILL.md"), "Edited again.\n")?;
    let undone = home.undone()?;
    let second = undone
        .kept
        .iter()
        .find(|kept| Path::new(&kept.path) == copy)
        .and_then(|kept| kept.original.clone())
        .ok_or("where the second original is")?;
    assert_ne!(Path::new(&second), first);
    assert_eq!(files_in(Path::new(&second))?, second_original);
    assert_eq!(files_in(&first)?, original, "the first one is as it was");
    Ok(())
}

#[test]
fn the_original_of_the_persons_own_folder_edited_since_is_kept_too() -> TestResult {
    let mut home = PlainHome::new(&[HarnessId::ClaudeCode, HarnessId::Codex], |home| {
        write(&home.join(".claude/skills/deploy/SKILL.md"), DEPLOY)
    })?;
    let own = home.home.join(".claude/skills/deploy");
    let original = files_in(&own)?;
    home.settle()?;
    std::fs::write(
        home.home.join(".agents/skills/deploy/SKILL.md"),
        format!("{DEPLOY}Edited in Codex.\n"),
    )?;
    home.settle()?;
    assert_ne!(files_in(&own)?, original, "Kitling brought the edit here");
    home.close_harnesses();
    std::fs::write(own.join("SKILL.md"), "Mine again.\n")?;
    let undone = home.undone()?;
    let kept = undone
        .kept
        .iter()
        .find(|kept| Path::new(&kept.path) == own)
        .and_then(|kept| kept.original.clone())
        .ok_or("where the original is")?;
    assert_eq!(files_in(Path::new(&kept))?, original);
    assert_eq!(
        std::fs::read_to_string(own.join("SKILL.md"))?,
        "Mine again.\n"
    );
    Ok(())
}

/// An earlier Kitling moved the person's folders to the Trash and recorded no original, so
/// undoing can only take its own copies away, and says no more than that.
#[test]
fn undoing_a_library_from_an_earlier_kitling_only_takes_its_copies_away() -> TestResult {
    let mut home = delivered_with_prefix("kitling")?;
    home.settle()?;
    home.close_harnesses();
    let undone = home.undone()?;
    assert_eq!((undone.restored, undone.kept.len()), (0, 0));
    assert_eq!(undone.removed, 2);
    assert!(!home.home.join(".claude/skills/deploy").exists());
    assert_eq!(home.snapshot()?.resources.len(), 1, "the item stays");
    assert!(home.versions("deploy")?[0].contains("Run the script."));
    Ok(())
}

const DEPLOY_COMMAND: &str = "---\ndescription: Ships it.\n---\nShip the release.\n";
const ONE_NAME: [HarnessId; 3] = [HarnessId::ClaudeCode, HarnessId::Codex, HarnessId::Cursor];

/// What Kitling writes for Claude Code when Cursor has the command `name`: a skill.
fn command_as_claude_code_gets_it(name: &str, command: &str) -> TestResult<String> {
    let home = PlainHome::new(&[HarnessId::ClaudeCode, HarnessId::Cursor], |home| {
        write(&home.join(format!(".cursor/commands/{name}.md")), command)
    })?;
    home.settle()?;
    Ok(std::fs::read_to_string(
        home.home.join(format!(".claude/skills/{name}/SKILL.md")),
    )?)
}

/// A skill and a command both named `deploy`, and in `~/.claude/skills/deploy` the command as an
/// earlier Library wrote it.
fn home_with_a_skill_and_a_command_of_one_name() -> TestResult<PlainHome> {
    let rendered = command_as_claude_code_gets_it("deploy", DEPLOY_COMMAND)?;
    let mut home = PlainHome::new(&ONE_NAME, |home| {
        write(&home.join(".agents/skills/deploy/SKILL.md"), DEPLOY)?;
        write(&home.join(".cursor/commands/deploy.md"), DEPLOY_COMMAND)?;
        write(&home.join(".claude/skills/deploy/SKILL.md"), &rendered)
    })?;
    home.close_harnesses();
    Ok(home)
}

impl PlainHome {
    fn preview(&self, chosen: &[HarnessId]) -> TestResult<engine::setup::SetupPreview> {
        Ok(crate::setup_preview::preview_setup(
            &self.library(),
            &harnesses::inventory::HarnessEnvironment::for_home(&self.home),
            chosen,
        )?)
    }

    fn path(&self, relative: &str) -> String {
        self.home.join(relative).to_string_lossy().into_owned()
    }

    fn unsettled(&self) -> TestResult<Vec<engine::setup::UnsettledChoice>> {
        match self
            .harness
            .runtime
            .execute(LibraryCommand::ReadUnsettledChoices {
                generation: self.harness.coordinator().current_generation()?,
            }) {
            Ok(CommandResult::UnsettledChoices { choices }) => Ok(choices),
            Ok(_) => Err("read returned another result".into()),
            Err(failure) => Err(failure.detail.into()),
        }
    }

    /// Every item as `kind slug`, with the folders and files it was found in.
    fn items(&self) -> TestResult<BTreeMap<String, Vec<String>>> {
        Ok(self
            .snapshot()?
            .resources
            .into_iter()
            .map(|resource| {
                let mut places = resource
                    .sources
                    .iter()
                    .filter_map(|source| {
                        Path::new(&source.logical_path)
                            .strip_prefix(&self.home)
                            .ok()
                            .map(|path| path.to_string_lossy().into_owned())
                    })
                    .collect::<Vec<_>>();
                places.sort();
                places.dedup();
                (
                    format!("{} {}", resource.kind.wire_value(), resource.slug),
                    places,
                )
            })
            .collect())
    }
}

#[test]
fn a_preview_offers_no_folder_another_item_has_as_a_version() -> TestResult {
    let home = home_with_a_skill_and_a_command_of_one_name()?;
    let before = tree(&home.home)?;
    let preview = home.preview(&ONE_NAME)?;
    assert_eq!(preview.questions, [], "the folder is the command's");
    assert_eq!(tree(&home.home)?, before, "a preview writes nothing");
    Ok(())
}

/// An answer recorded by an earlier Kitling, whose Review offered the command's folder.
#[test]
fn a_version_another_item_has_is_refused_and_said_so() -> TestResult {
    let mut home = home_with_a_skill_and_a_command_of_one_name()?;
    let commands = home.home.join(".claude/skills/deploy/SKILL.md");
    let rendered = std::fs::read_to_string(&commands)?;
    home.set_up_on(
        &ONE_NAME,
        engine::setup::SetupChoice {
            kind: ResourceKind::Skill,
            slug: domain::resource::slugify("deploy"),
            chosen: engine::setup::SetupChosen::Use {
                path: Some(home.path(".claude/skills/deploy")),
                replaces: vec![home.path(".agents/skills/deploy")],
            },
        },
    )?;
    assert_eq!(
        home.unsettled()?,
        [engine::setup::UnsettledChoice {
            kind: ResourceKind::Skill,
            slug: domain::resource::slugify("deploy"),
            refused: true,
        }],
        "{:?}",
        home.items()?
    );
    let store = storage::library_store::LibraryStore::open(home.library())?;
    assert_eq!(store.setup_choices()?, [], "it is not tried forever");
    assert_eq!(std::fs::read_to_string(&commands)?, rendered);
    assert_eq!(
        std::fs::read_to_string(home.home.join(".agents/skills/deploy/SKILL.md"))?,
        DEPLOY
    );
    Ok(())
}

#[test]
fn a_kept_version_that_reads_as_a_commands_copy_stays_the_persons() -> TestResult {
    let mut home = home_with_a_skill_and_a_command_of_one_name()?;
    let kept = home.home.join(".claude/skills/deploy");
    let before = files_in(&kept)?;
    home.set_up_on(
        &ONE_NAME,
        engine::setup::SetupChoice {
            kind: ResourceKind::Skill,
            slug: domain::resource::slugify("deploy"),
            chosen: engine::setup::SetupChosen::KeepAll {
                others: vec![engine::setup::KeptVersion {
                    paths: vec![home.path(".claude/skills/deploy")],
                    slug: domain::resource::slugify("deploy-claude-code"),
                }],
            },
        },
    )?;
    for _ in 0..3 {
        home.settle()?;
    }
    assert_eq!(
        home.items()?.get("skill deploy-claude-code"),
        Some(&vec![".claude/skills/deploy".to_owned()]),
        "{:?}",
        home.items()?
    );
    assert_eq!(files_in(&kept)?, before);
    let command = home
        .snapshot()?
        .resources
        .into_iter()
        .find(|resource| resource.kind == ResourceKind::Command)
        .ok_or("no command")?;
    assert!(
        home.snapshot()?
            .installation_receipts
            .iter()
            .all(|receipt| receipt.resource_id != command.id
                || Path::new(&receipt.artifact_root) != kept),
        "the command is not delivered over the kept skill"
    );
    assert_eq!(home.unsettled()?, []);
    Ok(())
}

#[test]
fn undoing_setup_gives_back_an_original_that_went_to_the_trash() -> TestResult {
    use std::os::unix::fs::PermissionsExt as _;
    let mut home = home_with_another_version_in_codexs_own_folder()?;
    home.close_harnesses();
    let codexs = home.home.join(".codex/skills/deploy");
    write(&codexs.join(".private"), "never adopted\n")?;
    std::fs::set_permissions(
        codexs.join("SKILL.md"),
        std::fs::Permissions::from_mode(0o600),
    )?;
    let outside_trash = |home: &PlainHome| -> TestResult<BTreeMap<PathBuf, Entry>> {
        let mut entries = contents(home)?;
        entries.retain(|path, _| !path.starts_with(".Trash"));
        Ok(entries)
    };
    let before = outside_trash(&home)?;
    let preview = home.preview(&[HarnessId::ClaudeCode, HarnessId::Codex])?;
    home.set_up(preview.questions[0].use_version(0).ok_or("a version")?)?;
    assert!(!codexs.exists(), "the choice replaced it");
    home.close_harnesses();
    assert_eq!(home.undo()?, Vec::<String>::new());
    assert_eq!(outside_trash(&home)?, before);
    Ok(())
}

/// Copies an earlier Library delivered for a plugin, one of them in the folder an earlier Kitling
/// used for a command, leave the Library in the preview as they do in Setup.
#[test]
fn a_preview_counts_without_the_copies_setup_recognises_as_kitlings() -> TestResult {
    const SHIP: &str = "---\ndescription: Ship the release\n---\n\nShip it.\n";
    let enabled = [HarnessId::ClaudeCode, HarnessId::Codex, HarnessId::Cursor];
    let mut home = PlainHome::new(&enabled, |home| {
        bring_in_plugins(home, true)?;
        write_deploy_plugin(home, "ops")?;
        write(
            &home.join(".claude/plugins/cache/acme/ops/f8c5e7a/commands/ship.md"),
            SHIP,
        )
    })?;
    home.settle()?;
    let marked = command_as_claude_code_gets_it("ship", SHIP)?.replacen(
        "---\n",
        "---\ndisable-model-invocation: true\n",
        1,
    );
    let loose = home.home.join(".agents/skills/ship");
    write(&loose.join("SKILL.md"), &marked)?;
    write(
        &loose.join("agents/openai.yaml"),
        "policy:\n  allow_implicit_invocation: false\n",
    )?;

    home.harness.runtime.close();
    std::fs::remove_dir_all(home.library())?;
    std::fs::create_dir_all(home.library())?;
    home.harness = open(&home.home, home.root.path(), &[]);
    let before = tree(&home.home)?;
    let preview = home.preview(&enabled)?;
    assert_eq!(tree(&home.home)?, before, "a preview writes nothing");

    home.harness.runtime.close();
    bring_in_plugins(&home.home, false)?;
    home.harness = open(&home.home, home.root.path(), &enabled);
    adopt_then_bring_plugins_in(&home)?;
    home.settle()?;
    assert!(!loose.exists(), "Setup moves the old copy away");
    let listed = home.harness.coordinator().read_model()?.resource_count;
    assert_eq!(listed, 2, "{:?}", home.items()?);
    assert_eq!(preview.library_items, listed);
    Ok(())
}

/// The folder an earlier Kitling wrote the person's command into, for Codex, with no plugin
/// coming in.
#[test]
fn a_preview_counts_a_command_and_its_old_copy_as_one_item() -> TestResult {
    let marked = command_as_claude_code_gets_it("deploy", DEPLOY_COMMAND)?.replacen(
        "---\n",
        "---\ndisable-model-invocation: true\n",
        1,
    );
    let mut home = PlainHome::new(&ONE_NAME, |home| {
        write(&home.join(".cursor/commands/deploy.md"), DEPLOY_COMMAND)?;
        write(&home.join(".agents/skills/deploy/SKILL.md"), &marked)?;
        write(
            &home.join(".agents/skills/deploy/agents/openai.yaml"),
            "policy:\n  allow_implicit_invocation: false\n",
        )
    })?;
    home.close_harnesses();
    let before = tree(&home.home)?;
    let preview = home.preview(&ONE_NAME)?;
    assert_eq!(tree(&home.home)?, before, "a preview writes nothing");

    home.harness.runtime.close();
    home.harness = open(&home.home, home.root.path(), &ONE_NAME);
    for _ in 0..3 {
        home.settle()?;
    }
    let listed = home.harness.coordinator().read_model()?.resource_count;
    assert_eq!(listed, 1, "{:?}", home.items()?);
    assert_eq!(preview.library_items, listed);
    let copy = home.home.join(".agents/skills/deploy");
    home.close_harnesses();
    home.undo()?;
    assert!(
        copy.join("agents/openai.yaml").is_file(),
        "Undo gives it back"
    );
    Ok(())
}

/// The plugin is in the Library already when copies an earlier Library delivered for it turn up.
#[test]
fn adoption_names_no_item_it_removed_again() -> TestResult {
    let enabled = [HarnessId::ClaudeCode, HarnessId::Codex, HarnessId::Cursor];
    let mut home = PlainHome::new(&enabled, |home| {
        bring_in_plugins(home, true)?;
        write_deploy_plugin(home, "ops")?;
        write(
            &home.join(".claude/plugins/cache/acme/ops/f8c5e7a/commands/ship.md"),
            "---\ndescription: Ship it\nallowed-tools: Bash\n---\n\nShip it.\n",
        )
    })?;
    home.settle()?;
    assert!(home.home.join(".cursor/commands/ops-ship.md").is_file());
    home.reopen(|_, snapshot| {
        snapshot.installation_receipts.clear();
        Ok(())
    })?;
    let coordinator = home.harness.coordinator();
    let CommandResult::SourceRefresh { result, .. } =
        coordinator.execute(LibraryCommand::ObserveSources {
            generation: coordinator.current_generation()?,
            request: engine::library_runtime::SourceRefreshRequest::full_scan(),
        })?
    else {
        return Err("source observation returned another result".into());
    };
    let candidates = result
        .candidates
        .into_iter()
        .map(|candidate| candidate.candidate)
        .collect::<Vec<_>>();
    let outcome = mutate(
        &home.harness,
        engine::mutations::LibraryMutation::AdoptNativeResources {
            candidates: candidates.into_boxed_slice(),
        },
    )?;
    let engine::mutations::MutationOutcome::Adoption { resource_ids, .. } = outcome else {
        return Err("adoption returned another outcome".into());
    };
    let kept = home
        .snapshot()?
        .resources
        .into_iter()
        .map(|resource| resource.id.clone())
        .collect::<Vec<_>>();
    assert_eq!(kept.len(), 2, "the copies are the plugin's");
    assert!(
        resource_ids.iter().all(|id| kept.contains(id)),
        "{resource_ids:?} are not all in {kept:?}"
    );
    Ok(())
}

const EVERY_READER: [HarnessId; 5] = [
    HarnessId::ClaudeCode,
    HarnessId::Codex,
    HarnessId::Cursor,
    HarnessId::Omp,
    HarnessId::Antigravity,
];
const PERSONS_FOLDERS: [&str; 4] = [
    ".agents/skills",
    ".claude/skills",
    ".cursor/skills",
    ".gemini/config/skills",
];
/// [`EVERY_READER`] in the order lists name them.
const EVERY_READER_LISTED: [HarnessId; 5] = [
    HarnessId::ClaudeCode,
    HarnessId::Codex,
    HarnessId::Cursor,
    HarnessId::Antigravity,
    HarnessId::Omp,
];

/// The Library's `deploy` beside another version of it, the same in each of `folders`, which
/// Kitling delivered into none of.
fn home_with_another_version_in(folders: &[&str]) -> TestResult<PlainHome> {
    let home = PlainHome::new(&EVERY_READER, |home| {
        for folder in folders {
            write(&home.join(folder).join("deploy/SKILL.md"), CODEX_DEPLOY)?;
        }
        Ok(())
    })?;
    home.create(ResourceKind::Skill, "deploy", DEPLOY)?;
    home.settle()?;
    Ok(home)
}

#[test]
fn list_and_detail_name_the_same_harnesses_whichever_read_ran_last() -> TestResult {
    for detail_first in [false, true] {
        let home = home_with_another_version_in(&PERSONS_FOLDERS)?;
        if detail_first {
            home.detail(ResourceKind::Skill)?;
            home.settle()?;
        }
        assert_eq!(
            home.name_taken_in(ResourceKind::Skill)?,
            EVERY_READER_LISTED,
            "after a delivery pass, detail first: {detail_first}"
        );
        let detail = home.detail(ResourceKind::Skill)?;
        assert_eq!(
            home.name_taken_in(ResourceKind::Skill)?,
            EVERY_READER_LISTED,
            "after the detail, detail first: {detail_first}"
        );
        let [copy] = detail.taken_copies.as_slice() else {
            return Err(format!("one difference, one line: {:#?}", detail.taken_copies).into());
        };
        let mut named = detail
            .targets
            .iter()
            .filter(|target| copy.target_ids.contains(&target.id.to_string()))
            .map(|target| target.harness)
            .collect::<Vec<_>>();
        named.sort_unstable();
        assert_eq!(named, EVERY_READER_LISTED);
    }
    Ok(())
}

fn use_harness_copy(home: &PlainHome) -> TestResult<engine::mutations::LibraryMutation> {
    let detail = home.detail(ResourceKind::Skill)?;
    let copy = detail.taken_copies.first().ok_or("no copy differs")?;
    let version = copy.version.as_ref().ok_or("the copy has no version")?;
    assert!(version.can_use);
    Ok(engine::mutations::LibraryMutation::UseHarnessCopy {
        resource_id: detail.resource.id.clone(),
        target_id: copy.target_ids[0].clone(),
        digest: version.digest.clone(),
        expected_head_revision_id: detail.head_revision_id.clone(),
    })
}

#[test]
fn using_the_harness_version_makes_it_the_librarys_everywhere() -> TestResult {
    // Antigravity has the Library's version, for the new one to arrive in.
    let home = home_with_another_version_in(&PERSONS_FOLDERS[..3])?;
    let before = home.detail(ResourceKind::Skill)?;
    mutate(&home.harness, use_harness_copy(&home)?)?;
    home.settle()?;
    home.settle()?;

    let detail = home.detail(ResourceKind::Skill)?;
    assert_ne!(detail.head_revision_id, before.head_revision_id);
    assert_eq!(detail.resource.entrypoint_content, CODEX_DEPLOY);
    assert!(
        home.versions("deploy")?
            .iter()
            .any(|version| version == DEPLOY),
        "the earlier version is kept in Version history"
    );
    for folder in PERSONS_FOLDERS {
        let copy = std::fs::read_to_string(home.home.join(folder).join("deploy/SKILL.md"))?;
        assert!(copy.ends_with("\nAsk me first.\n"), "{folder}: {copy}");
    }
    assert!(detail.taken_copies.is_empty(), "{:#?}", detail.taken_copies);
    assert_eq!(
        home.name_taken_in(ResourceKind::Skill)?,
        [] as [HarnessId; 0]
    );
    Ok(())
}

#[test]
fn a_harness_version_that_changed_since_it_was_compared_is_not_taken() -> TestResult {
    let home = home_with_another_version_in_codexs_own_folder()?;
    home.settle()?;
    let reviewed = use_harness_copy(&home)?;
    let before = home.detail(ResourceKind::Skill)?;
    write(
        &home.home.join(".codex/skills/deploy/SKILL.md"),
        &CODEX_DEPLOY.replace("first", "twice"),
    )?;
    let refused = mutate(&home.harness, reviewed);
    assert!(
        matches!(&refused, Err(error) if error.to_string().contains("changed since it was compared")),
        "{refused:?}"
    );
    let after = home.detail(ResourceKind::Skill)?;
    assert_eq!(after.head_revision_id, before.head_revision_id);
    Ok(())
}

/// Antigravity's own AGENTS.md, over which Claude Code's CLAUDE.md was then put: both items have
/// a record of the one file.
fn home_with_one_file_under_two_instructions() -> TestResult<PlainHome> {
    let home = PlainHome::new(&[HarnessId::ClaudeCode, HarnessId::Antigravity], |home| {
        write(&home.join(".claude/CLAUDE.md"), "# Team rules\n")?;
        write(&home.join(".gemini/config/AGENTS.md"), "# My notes\n")
    })?;
    home.settle()?;
    let claudes = home.instruction_from(".claude/CLAUDE.md")?;
    mutate(
        &home.harness,
        engine::mutations::LibraryMutation::ReplaceInstructionFile {
            resource_id: claudes,
            target_id: "antigravity:user:user".to_owned(),
        },
    )?;
    Ok(home)
}

impl PlainHome {
    /// The Instruction Kitling found at `path`.
    fn instruction_from(&self, path: &str) -> TestResult<domain::identifiers::ResourceId> {
        let path = self.home.join(path);
        Ok(self
            .snapshot()?
            .resources
            .into_iter()
            .find(|resource| {
                resource.kind == ResourceKind::Instruction
                    && resource.sources.iter().any(|source| {
                        source.status != domain::resource::SourceStatus::Missing
                            && Path::new(&source.real_path) == path
                    })
            })
            .ok_or_else(|| format!("no Instruction found at {}", path.display()))?
            .id
            .clone())
    }

    /// The Instructions the status and Usage list under `harness`.
    fn instructions_in(&self, harness: HarnessId) -> TestResult<(Vec<String>, Vec<String>)> {
        let mut store = storage::library_store::LibraryStore::open(self.library())?;
        let listed = store
            .read_model(&storage::library_store::AwaitedDelivery::default(), None)?
            .global_instructions
            .iter()
            .filter(|entry| entry.harnesses.contains(&harness))
            .map(|entry| entry.id.clone())
            .collect();
        let used = store
            .usage_evidence(
                engine::insights::activity::ActivityWindow::Days30,
                1_800_000_000_000,
            )?
            .resources
            .iter()
            .filter(|resource| {
                resource
                    .deliveries
                    .iter()
                    .any(|delivery| delivery.harness == harness)
            })
            .map(|resource| resource.resource_id.to_string())
            .collect();
        Ok((listed, used))
    }
}

#[test]
fn one_file_under_two_instructions_counts_once_for_the_one_it_holds() -> TestResult {
    let home = home_with_one_file_under_two_instructions()?;
    let file = home.home.join(".gemini/config/AGENTS.md");
    let claudes = home.instruction_from(".claude/CLAUDE.md")?.to_string();
    let antigravitys = home
        .instruction_from(".gemini/config/AGENTS.md")?
        .to_string();
    assert_ne!(claudes, antigravitys, "both have a record of the file");
    let only = |id: &String| (vec![id.clone()], vec![id.clone()]);

    assert_eq!(
        home.instructions_in(HarnessId::Antigravity)?,
        only(&claudes)
    );

    // Whatever was recorded last, the file says whose it is.
    std::fs::write(&file, "# My notes\n")?;
    assert_eq!(
        home.instructions_in(HarnessId::Antigravity)?,
        only(&antigravitys)
    );
    Ok(())
}

const OWN_HEADING: &str = "# How to deploy\n\nRun the script.\n";

fn with_two_headings(entrypoint: &str) -> String {
    entrypoint.replace("# How to deploy", "# deploy\n\n# How to deploy")
}

/// `deploy`, whose Library text starts with its own heading, delivered to two harnesses by an
/// earlier Kitling with its name as another heading above that one.
fn home_with_two_headings(receipts: bool) -> TestResult<PlainHome> {
    let mut home = PlainHome::new(&[HarnessId::ClaudeCode, HarnessId::Antigravity], |_| Ok(()))?;
    home.create(ResourceKind::Skill, "deploy", OWN_HEADING)?;
    home.reopen(|_, snapshot| {
        assert_eq!(snapshot.installation_receipts.len(), 2);
        for receipt in &mut snapshot.installation_receipts {
            assert!(receipt.linked_alias.is_none(), "{receipt:?}");
            let folder = PathBuf::from(&receipt.artifact_root);
            rewrite_delivered(receipt, &folder, with_two_headings)?;
        }
        if !receipts {
            snapshot.installation_receipts.clear();
        }
        Ok(())
    })?;
    Ok(home)
}

fn deployed_copies(home: &PlainHome) -> TestResult<Vec<String>> {
    [".claude/skills", ".gemini/config/skills"]
        .iter()
        .map(|folder| {
            Ok(std::fs::read_to_string(
                home.home.join(folder).join("deploy/SKILL.md"),
            )?)
        })
        .collect()
}

fn assert_no_attention(home: &PlainHome) -> TestResult {
    let detail = home.detail(ResourceKind::Skill)?;
    assert!(detail.taken_copies.is_empty(), "{:#?}", detail.taken_copies);
    for receipt in &detail.installation_receipts {
        assert_eq!(
            receipt.status,
            domain::installation::InstallationStatus::InSync
        );
    }
    assert_eq!(
        home.name_taken_in(ResourceKind::Skill)?,
        [] as [HarnessId; 0]
    );
    let status = home.harness.coordinator().read_model()?;
    assert_eq!(status.attention_count, 0, "{:?}", status.attention_names);
    Ok(())
}

#[test]
fn a_copy_with_two_headings_is_rewritten_once_and_quietly() -> TestResult {
    for receipts in [true, false] {
        let home = home_with_two_headings(receipts)?;
        for copy in deployed_copies(&home)? {
            assert!(copy.contains("# deploy\n\n# How to deploy"), "{copy}");
        }
        let versions = home.versions("deploy")?;
        assert_no_attention(&home)?;

        home.settle()?;
        for copy in deployed_copies(&home)? {
            assert_eq!(copy.matches("\n# ").count(), 1, "{receipts}: {copy}");
        }
        assert_no_attention(&home)?;
        let copies = tree(&home.home)?;
        home.settle()?;
        assert_eq!(tree(&home.home)?, copies, "nothing is written again");
        assert_eq!(
            home.versions("deploy")?,
            versions,
            "no version is added, receipts: {receipts}"
        );
    }
    Ok(())
}

/// A skill Claude Code takes through a link into `notes`, which no Project has, beside one of its
/// own.
fn home_with_a_linked_skill() -> TestResult<(PlainHome, PathBuf)> {
    let mut notes = PathBuf::new();
    let home = PlainHome::new(&[HarnessId::ClaudeCode], |home| {
        notes = home.join("notes");
        write(&notes.join("deploy/SKILL.md"), DEPLOY)?;
        write(&home.join(".claude/skills/review/SKILL.md"), MY_REVIEW)?;
        std::os::unix::fs::symlink(notes.join("deploy"), home.join(".claude/skills/deploy"))
    })?;
    Ok((home, notes))
}

fn slugs(home: &PlainHome) -> TestResult<Vec<String>> {
    let mut slugs = home
        .snapshot()?
        .resources
        .iter()
        .map(|resource| resource.slug.to_string())
        .collect::<Vec<_>>();
    slugs.sort();
    Ok(slugs)
}

#[test]
fn a_linked_folder_that_waits_is_skipped_quietly_and_read_once_it_opens() -> TestResult {
    let (home, notes) = home_with_a_linked_skill()?;
    let held = engine::folder_access::hold_linked(&notes);
    let scan = || -> TestResult<Vec<domain::discovery::DiscoveryDiagnostic>> {
        let CommandResult::SourceRefresh { result, .. } =
            home.harness
                .coordinator()
                .execute(LibraryCommand::ObserveSources {
                    generation: home.harness.coordinator().current_generation()?,
                    request: SourceRefreshRequest::full_scan(),
                })?
        else {
            return Err("source observation returned another result".into());
        };
        Ok(result.report.diagnostics)
    };
    assert_eq!(scan()?, [], "nothing is wrong with the folder");
    home.settle()?;
    assert_eq!(slugs(&home)?, ["review"], "the rest is read meanwhile");

    home.harness.runtime.run_until_idle();
    held.answer();
    let mut scans = 0;
    while let Some(work) = home
        .harness
        .scheduler()
        .take_next_scheduled(LibraryExecutionClass::Maintenance)
    {
        if let ScheduledLibraryWork::Maintenance(BackgroundLibraryMaintenance::Reconcile(request)) =
            work
        {
            scans += usize::from(request.sources.is_some());
        }
    }
    assert_eq!(scans, 1, "its folder is scanned once it opens");
    home.settle()?;
    assert_eq!(slugs(&home)?, ["deploy", "review"]);
    Ok(())
}

#[test]
fn a_tracked_skill_whose_linked_folder_waits_is_never_missing() -> TestResult {
    let (home, notes) = home_with_a_linked_skill()?;
    home.settle()?;
    let source = || -> TestResult<domain::resource::SourceStatus> {
        Ok(home
            .snapshot()?
            .resources
            .iter()
            .find(|resource| resource.slug.as_str() == "deploy")
            .and_then(|resource| resource.sources.first())
            .ok_or("the linked skill is not tracked")?
            .status)
    };
    let before = source()?;
    let held = engine::folder_access::hold_linked(&notes);
    home.settle()?;
    assert_eq!(source()?, before);
    assert_eq!(slugs(&home)?, ["deploy", "review"]);
    held.answer();
    Ok(())
}

#[test]
fn an_edit_in_one_harness_reaches_the_others_by_itself() -> TestResult {
    let home = PlainHome::new(&[HarnessId::ClaudeCode, HarnessId::Antigravity], |_| Ok(()))?;
    home.create(ResourceKind::Skill, "deploy", OWN_HEADING)?;
    home.settle()?;
    let edited = home.home.join(".gemini/config/skills/deploy/SKILL.md");
    let other = home.home.join(".claude/skills/deploy/SKILL.md");
    let content = std::fs::read_to_string(&edited)?.replace("Run the script.", "Run it twice.");
    std::fs::write(&edited, &content)?;

    let runtime = &home.harness.runtime;
    let scheduler = home.harness.scheduler();
    assert!(scheduler.enqueue_reconcile(
        engine::library_runtime::ReconcileRequest::refresh_and_sources(
            SourceRefreshRequest::full_scan(),
        )
    ));
    let work = scheduler
        .take_next_scheduled(LibraryExecutionClass::Maintenance)
        .ok_or("the observation was not queued")?;
    let ExecutionOutcome::Maintenance(MaintenanceOutcome::Reconciled {
        read_model: Some(crate::outcomes::LibraryStatusUpdate::Updated(status)),
        ..
    }) = runtime.execute_scheduled(LibraryExecutionClass::Maintenance, work, false)
    else {
        return Err("the observation did not complete".into());
    };
    assert!(home.versions("deploy")?[0].contains("Run it twice."));
    assert!(!std::fs::read_to_string(&other)?.contains("Run it twice."));
    assert_eq!(
        (status.attention_count, status.awaiting_delivery_count),
        (0, 1),
        "a copy about to be updated is nothing to fix: {:?}",
        status.attention_names
    );

    runtime.run_until_idle();
    assert!(std::fs::read_to_string(&other)?.contains("Run it twice."));
    assert_no_attention(&home)
}

/// One observation as the watcher asks for it, and whatever it queues.
fn observe_alone(home: &PlainHome) {
    assert!(home.harness.scheduler().enqueue_reconcile(
        engine::library_runtime::ReconcileRequest::refresh_and_sources(
            SourceRefreshRequest::full_scan(),
        )
    ));
    home.harness.runtime.run_until_idle();
}

fn edit(path: &Path, from: &str, to: &str) -> TestResult {
    let content = std::fs::read_to_string(path)?;
    assert!(content.contains(from), "{content}");
    std::fs::write(path, content.replace(from, to))?;
    Ok(())
}

#[test]
fn an_edit_to_a_found_skill_another_harness_links_to_reaches_every_harness() -> TestResult {
    let home = PlainHome::new(
        &[
            HarnessId::Codex,
            HarnessId::ClaudeCode,
            HarnessId::Antigravity,
        ],
        |home| write(&home.join(".agents/skills/deploy/SKILL.md"), DEPLOY),
    )?;
    home.settle()?;
    home.settle()?;
    let found = home.home.join(".agents/skills/deploy/SKILL.md");
    let other = home.home.join(".gemini/config/skills/deploy/SKILL.md");
    let link = home.home.join(".claude/skills/deploy");
    assert!(std::fs::symlink_metadata(&link)?.is_symlink());
    for (from, to) in [
        ("Run the script.", "Run it twice."),
        ("Run it twice.", "Run it once more."),
    ] {
        edit(&found, from, to)?;
        observe_alone(&home);
        assert!(home.versions("deploy")?[0].contains(to));
        assert!(std::fs::read_to_string(&other)?.contains(to));
        assert!(std::fs::read_to_string(&found)?.contains(to));
        assert!(std::fs::symlink_metadata(&link)?.is_symlink());
        assert_no_attention(&home)?;
    }
    Ok(())
}

#[test]
fn an_edit_taken_in_from_a_folder_kitling_cannot_write_reaches_the_others() -> TestResult {
    use std::os::unix::fs::PermissionsExt as _;
    let home = PlainHome::new(&[HarnessId::ClaudeCode, HarnessId::Antigravity], |_| Ok(()))?;
    home.create(ResourceKind::Skill, "deploy", OWN_HEADING)?;
    home.settle()?;
    let folder = home.home.join(".gemini/config/skills/deploy");
    let other = home.home.join(".claude/skills/deploy/SKILL.md");
    // Delivery trims the blank lines, so it writes the edited copy again and can't.
    edit(
        &folder.join("SKILL.md"),
        "Run the script.\n",
        "Run it twice.\n\n\n\n",
    )?;
    let skills = home.home.join(".gemini/config/skills");
    for folder in [&folder, &skills] {
        std::fs::set_permissions(folder, std::fs::Permissions::from_mode(0o555))?;
    }
    observe_alone(&home);
    for folder in [&skills, &folder] {
        std::fs::set_permissions(folder, std::fs::Permissions::from_mode(0o755))?;
    }
    assert!(home.versions("deploy")?[0].contains("Run it twice."));
    assert!(std::fs::read_to_string(&other)?.contains("Run it twice."));
    Ok(())
}

#[test]
fn two_harnesses_rewriting_each_others_copy_stop_adding_versions() -> TestResult {
    let home = PlainHome::new(&[HarnessId::ClaudeCode, HarnessId::Antigravity], |_| Ok(()))?;
    home.create(ResourceKind::Skill, "deploy", OWN_HEADING)?;
    home.settle()?;
    let copies = [
        home.home.join(".claude/skills/deploy/SKILL.md"),
        home.home.join(".gemini/config/skills/deploy/SKILL.md"),
    ];
    let mut versions = Vec::new();
    for round in 0..12 {
        let form = format!("As harness {} writes it.\n", round % 2);
        let content = std::fs::read_to_string(&copies[round % 2])?;
        // A tool puts back its own form, and leaves a copy that has it alone.
        if !content.ends_with(&form) {
            let content = content.split("As harness").next().unwrap_or_default();
            std::fs::write(&copies[round % 2], format!("{content}{form}"))?;
        }
        observe_alone(&home);
        versions.push(home.versions("deploy")?.len());
    }
    assert_eq!(versions[..7], [2, 3, 4, 5, 6, 7, 8], "a few are taken in");
    assert_eq!(versions[7..], [8; 5], "then none: {versions:?}");
    for (index, copy) in copies.iter().enumerate() {
        let content = std::fs::read_to_string(copy)?;
        assert!(
            content.ends_with(&format!("As harness {index} writes it.\n")),
            "it stays"
        );
    }
    let detail = home.detail(ResourceKind::Skill)?;
    assert!(
        detail.taken_copies.iter().any(|copy| matches!(
            &copy.reason,
            TakenCopyReason::CouldntUpdate(reason) if reason == "Antigravity keeps changing its copy"
        )),
        "{:?}",
        detail.taken_copies
    );
    Ok(())
}

#[test]
fn a_person_editing_one_harness_often_is_never_held_back() -> TestResult {
    let home = PlainHome::new(&[HarnessId::ClaudeCode, HarnessId::Antigravity], |_| Ok(()))?;
    home.create(ResourceKind::Skill, "deploy", "Step 0.\n")?;
    home.settle()?;
    let edited = home.home.join(".gemini/config/skills/deploy/SKILL.md");
    for step in 0..10 {
        edit(
            &edited,
            &format!("Step {step}."),
            &format!("Step {}.", step + 1),
        )?;
        observe_alone(&home);
    }
    let other = std::fs::read_to_string(home.home.join(".claude/skills/deploy/SKILL.md"))?;
    assert!(other.contains("Step 10."), "{other}");
    assert_no_attention(&home)
}

#[test]
fn edits_answering_each_other_never_hold_back_an_edit_in_kitling() -> TestResult {
    let home = PlainHome::new(&[HarnessId::ClaudeCode, HarnessId::Antigravity], |_| Ok(()))?;
    home.create(ResourceKind::Skill, "deploy", OWN_HEADING)?;
    home.settle()?;
    let copies = [
        home.home.join(".claude/skills/deploy/SKILL.md"),
        home.home.join(".gemini/config/skills/deploy/SKILL.md"),
    ];
    for round in 0..7 {
        let content = std::fs::read_to_string(&copies[round % 2])?;
        std::fs::write(&copies[round % 2], format!("{content}Round {round}.\n"))?;
        observe_alone(&home);
        for copy in &copies {
            let content = std::fs::read_to_string(copy)?;
            assert!(content.contains(&format!("Round {round}.")), "{content}");
        }
    }
    home.edit_skill("# How to deploy\n\nSaid in Kitling.\n")?;
    home.harness.runtime.run_until_idle();
    for copy in &copies {
        assert!(std::fs::read_to_string(copy)?.contains("Said in Kitling."));
    }
    assert_no_attention(&home)
}

const NO_FRONTMATTER: &str = "Just do it.\n";

#[test]
fn an_edit_to_a_found_skill_edited_in_kitling_before_is_taken_in() -> TestResult {
    let home = PlainHome::new(&[HarnessId::Codex, HarnessId::Antigravity], |home| {
        write(&home.join(".agents/skills/deploy/SKILL.md"), NO_FRONTMATTER)
    })?;
    home.settle()?;
    home.settle()?;
    let found = home.home.join(".agents/skills/deploy/SKILL.md");
    let other = home.home.join(".gemini/config/skills/deploy/SKILL.md");
    home.edit_skill("Just do it in Kitling.\n")?;
    home.harness.runtime.run_until_idle();
    assert!(std::fs::read_to_string(&found)?.contains("in Kitling"));
    for (from, to) in [("in Kitling.", "outside."), ("outside.", "outside again.")] {
        edit(&found, from, to)?;
        observe_alone(&home);
        for copy in [&found, &other] {
            let content = std::fs::read_to_string(copy)?;
            assert!(content.contains(to), "{}: {content}", copy.display());
        }
        assert_eq!(
            home.versions("deploy")?[0].trim(),
            format!("Just do it {to}")
        );
        assert_no_attention(&home)?;
    }
    Ok(())
}

#[test]
fn edits_to_one_of_two_found_folders_are_each_taken_in() -> TestResult {
    let home = PlainHome::new(
        &[
            HarnessId::Codex,
            HarnessId::ClaudeCode,
            HarnessId::Antigravity,
        ],
        |home| {
            write(&home.join(".agents/skills/deploy/SKILL.md"), DEPLOY)?;
            write(&home.join(".claude/skills/deploy/SKILL.md"), DEPLOY)
        },
    )?;
    home.settle()?;
    home.settle()?;
    let copies = [".agents/skills", ".claude/skills", ".gemini/config/skills"]
        .map(|folder| home.home.join(folder).join("deploy/SKILL.md"));
    for (from, to) in [
        ("the script.", "it once."),
        ("it once.", "it twice."),
        ("it twice.", "it again."),
    ] {
        edit(&copies[0], from, to)?;
        observe_alone(&home);
        observe_alone(&home);
        for copy in &copies {
            let content = std::fs::read_to_string(copy)?;
            assert!(content.contains(to), "{}: {content}", copy.display());
        }
        assert_no_attention(&home)?;
    }
    Ok(())
}

/// A skill Codex had without a header, which Kitling has written over in its own form since.
fn home_with_a_rewritten_found_skill() -> TestResult<PlainHome> {
    let home = PlainHome::new(&[HarnessId::Codex, HarnessId::Antigravity], |home| {
        write(&home.join(".agents/skills/deploy/SKILL.md"), NO_FRONTMATTER)
    })?;
    home.settle()?;
    home.edit_skill("Just do it in Kitling.\n")?;
    Ok(home)
}

#[test]
fn an_edit_to_an_excluded_found_copy_is_left_there() -> TestResult {
    let rewritten = home_with_a_rewritten_found_skill()?;
    let linked = PlainHome::new(
        &[
            HarnessId::Codex,
            HarnessId::ClaudeCode,
            HarnessId::Antigravity,
        ],
        |home| write(&home.join(".agents/skills/deploy/SKILL.md"), DEPLOY),
    )?;
    linked.settle()?;
    linked.settle()?;
    for (home, from) in [(rewritten, "in Kitling."), (linked, "Run the script.")] {
        mutate(
            &home.harness,
            engine::mutations::LibraryMutation::ExcludeTarget {
                resource_id: home.detail(ResourceKind::Skill)?.resource.id.clone(),
                target_id: "codex:user:user".into(),
            },
        )?;
        home.harness.runtime.run_until_idle();
        let found = home.home.join(".agents/skills/deploy/SKILL.md");
        let other = home.home.join(".gemini/config/skills/deploy/SKILL.md");
        let versions = home.versions("deploy")?;
        edit(&found, from, "Mine alone.")?;
        observe_alone(&home);
        observe_alone(&home);
        assert_eq!(home.versions("deploy")?[0], versions[0]);
        assert!(!std::fs::read_to_string(&other)?.contains("Mine alone."));
        assert!(std::fs::read_to_string(&found)?.contains("Mine alone."));
    }
    Ok(())
}

#[test]
fn edits_after_a_change_to_a_found_skills_header_are_taken_in() -> TestResult {
    for (from, to) in [
        ("name: deploy\n", "name: deploy\nlicense: MIT\n"),
        ("description: Ships it.\n", "description: Ships it all.\n"),
        ("# deploy\n\n", ""),
    ] {
        let home = home_with_a_rewritten_found_skill()?;
        let found = home.home.join(".agents/skills/deploy/SKILL.md");
        let other = home.home.join(".gemini/config/skills/deploy/SKILL.md");
        edit(&found, from, to)?;
        observe_alone(&home);
        for (from, to) in [("in Kitling.", "outside."), ("outside.", "outside again.")] {
            edit(&found, from, to)?;
            observe_alone(&home);
            for copy in [&found, &other] {
                let content = std::fs::read_to_string(copy)?;
                assert!(content.contains(to), "{}: {content}", copy.display());
            }
            assert_no_attention(&home)?;
        }
    }
    Ok(())
}

#[test]
fn taking_out_what_kitling_added_to_a_found_skill_is_kept_as_a_version() -> TestResult {
    let home = home_with_a_rewritten_found_skill()?;
    let found = home.home.join(".agents/skills/deploy/SKILL.md");
    edit(&found, "description: Ships it.\n", "")?;
    let removed = std::fs::read_to_string(&found)?;
    observe_alone(&home);
    assert!(home.versions("deploy")?.contains(&removed));
    home.edit_skill("Said in Kitling.\n")?;
    assert!(std::fs::read_to_string(&found)?.contains("Said in Kitling."));
    assert_no_attention(&home)
}

#[test]
fn while_a_found_copy_waits_an_edit_elsewhere_stays_where_it_is() -> TestResult {
    let home = home_with_a_rewritten_found_skill()?;
    let found = home.home.join(".agents/skills/deploy/SKILL.md");
    let other = home.home.join(".gemini/config/skills/deploy/SKILL.md");
    let write_round = |copy: &Path, round: usize| -> TestResult {
        let content = std::fs::read_to_string(copy)?;
        let content = content.split("Just").next().unwrap_or_default();
        std::fs::write(copy, format!("{content}Just round {round}.\n"))?;
        observe_alone(&home);
        Ok(())
    };
    for round in 0..8 {
        write_round(if round % 2 == 0 { &other } else { &found }, round)?;
    }
    assert_eq!(home.versions("deploy")?[0].trim(), "Just round 6.");
    write_round(&other, 8)?;
    assert!(std::fs::read_to_string(&found)?.contains("Just round 7."));
    assert!(std::fs::read_to_string(&other)?.contains("Just round 8."));
    let detail = home.detail(ResourceKind::Skill)?;
    assert!(
        detail.taken_copies.iter().any(|copy| matches!(
            &copy.reason,
            TakenCopyReason::CouldntUpdate(reason) if reason == "Codex keeps changing its copy"
        )),
        "{:?}",
        detail.taken_copies
    );
    Ok(())
}

#[test]
fn an_edit_to_a_found_copy_beside_the_plugins_own_is_left_there() -> TestResult {
    let home = PlainHome::new(&[HarnessId::ClaudeCode, HarnessId::Codex], |home| {
        bring_in_plugins(home, false)?;
        write(&home.join(".claude/skills/deploy/SKILL.md"), DEPLOY)
    })?;
    home.settle()?;
    home.settle()?;
    write_deploy_plugin(&home.home, "ops")?;
    home.harness.runtime.request_plugin_observation();
    home.harness.runtime.run_until_idle();
    observe_alone(&home);
    let detail = home.detail(ResourceKind::Skill)?;
    assert!(detail.plugin_providing("claude-code:user:user").is_some());
    assert!(!detail.resource.sources.is_empty());
    let found = home.home.join(".claude/skills/deploy/SKILL.md");
    edit(&found, "Run the script.", "Mine alone.")?;
    observe_alone(&home);
    observe_alone(&home);
    let detail = home.detail(ResourceKind::Skill)?;
    assert!(
        !home.versions("deploy")?[0].contains("Mine alone."),
        "{:?}",
        detail.resource.sources
    );
    assert!(std::fs::read_to_string(&found)?.contains("Mine alone."));
    Ok(())
}

/// Deletes the one Skill, as the Delete sheet does, and returns what the sheet listed.
fn delete_skill(home: &PlainHome) -> TestResult<Vec<String>> {
    let detail = home.detail(ResourceKind::Skill)?;
    let coordinator = home.harness.coordinator();
    let CommandResult::ResourceDeletionPlan { plan, .. } =
        coordinator.execute(LibraryCommand::PrepareResourceDeletion {
            generation: coordinator.current_generation()?,
            resource_id: detail.resource.id.clone(),
            precondition: detail.precondition(),
        })?
    else {
        return Err("deletion preparation returned another result".into());
    };
    let listed = plan
        .artifacts
        .iter()
        .flat_map(|artifact| {
            std::iter::once(artifact.display_path.clone()).chain(artifact.source_paths.clone())
        })
        .collect();
    mutate(
        &home.harness,
        engine::mutations::LibraryMutation::DeleteResource {
            plan: Box::new(plan),
        },
    )?;
    Ok(listed)
}

#[test]
fn deleting_a_skill_removes_the_copies_kitling_lost_track_of() -> TestResult {
    let all = [
        HarnessId::ClaudeCode,
        HarnessId::Codex,
        HarnessId::Omp,
        HarnessId::Antigravity,
    ];
    let mut home = PlainHome::new(&all, |home| {
        write(&home.join(".agents/skills/deploy/SKILL.md"), DEPLOY)?;
        write(&home.join(".omp/agent/skills/deploy/SKILL.md"), DEPLOY)?;
        write(
            &home.join(".config/opencode/skills/deploy/SKILL.md"),
            DEPLOY,
        )?;
        std::fs::create_dir_all(home.join(".claude/skills"))?;
        std::os::unix::fs::symlink(
            "../../.agents/skills/deploy",
            home.join(".claude/skills/deploy"),
        )
    })?;
    home.settle()?;
    // Undoing Setup forgets every copy, and the next Setup delivers before it has scanned.
    home.close_harnesses();
    home.undo()?;
    home.harness.runtime.close();
    home.enabled = all.to_vec();
    home.harness = open(&home.home, home.root.path(), &all);
    assert!(home.harness.scheduler().enqueue_refresh());
    reconcile_everything(&home.harness);
    home.settle()?;
    let detail = home.detail(ResourceKind::Skill)?;
    assert!(detail.resource.sources.is_empty());
    let coordinator = home.harness.coordinator();
    let CommandResult::ResourceDeletionPlan { plan, .. } =
        coordinator.execute(LibraryCommand::PrepareResourceDeletion {
            generation: coordinator.current_generation()?,
            resource_id: detail.resource.id.clone(),
            precondition: detail.precondition(),
        })?
    else {
        return Err("deletion preparation returned another result".into());
    };
    // Taking it out of one harness is still about that harness's recorded copy alone.
    for receipt in &detail.installation_receipts {
        let removal = plan
            .receipt_removal(receipt.id.as_str())
            .ok_or("no removal of a recorded copy")?;
        assert!(removal.artifact.source_ids.is_empty());
    }

    let listed = delete_skill(&home)?;
    for copy in [".agents", ".claude", ".omp/agent", ".gemini/config"] {
        let copy = home.home.join(copy).join("skills/deploy");
        assert_eq!(
            std::fs::symlink_metadata(&copy)
                .map_err(|error| error.kind())
                .err(),
            Some(std::io::ErrorKind::NotFound),
            "{}",
            copy.display()
        );
        assert!(
            listed.contains(&copy.display().to_string()),
            "{} in {listed:?}",
            copy.display()
        );
    }
    // Not a harness that is on.
    assert!(home.home.join(".config/opencode/skills/deploy").exists());
    home.settle()?;
    assert!(home.snapshot()?.resources.is_empty());
    Ok(())
}

#[test]
fn deleting_a_skill_leaves_another_version_under_its_name() -> TestResult {
    let home = PlainHome::new(&[HarnessId::Codex, HarnessId::Omp], |_| Ok(()))?;
    home.create(ResourceKind::Skill, "deploy", "Run the script.\n")?;
    let mine = home.home.join(".omp/agent/skills/deploy/SKILL.md");
    write(
        &mine,
        "---\nname: deploy\ndescription: Mine.\n---\n\nMine.\n",
    )?;
    let listed = delete_skill(&home)?;
    assert!(!home.home.join(".agents/skills/deploy").exists());
    assert!(mine.exists(), "{listed:?}");
    Ok(())
}

/// `~/.agents/skills/<folder>` holds a found `deploy`, and `extra` adds to the home before Setup.
fn home_with_found_deploy(
    folder: &str,
    enabled: &[HarnessId],
    extra: impl FnOnce(&Path) -> std::io::Result<()>,
) -> TestResult<PlainHome> {
    let home = PlainHome::new(enabled, |home| {
        write(
            &home.join(".agents/skills").join(folder).join("SKILL.md"),
            DEPLOY,
        )?;
        extra(home)
    })?;
    home.settle()?;
    home.settle()?;
    Ok(home)
}

fn link(at: &Path, to: &Path) -> std::io::Result<()> {
    std::fs::create_dir_all(at.parent().unwrap_or(at))?;
    std::os::unix::fs::symlink(to, at)
}

#[test]
fn deleting_a_skill_whose_folder_is_spelled_in_another_case_lists_each_copy_once() -> TestResult {
    let enabled = [
        HarnessId::Codex,
        HarnessId::ClaudeCode,
        HarnessId::Antigravity,
    ];
    let home = home_with_found_deploy("Deploy", &enabled, |_| Ok(()))?;
    let detail = home.detail(ResourceKind::Skill)?;
    let coordinator = home.harness.coordinator();
    let CommandResult::ResourceDeletionPlan { plan, .. } =
        coordinator.execute(LibraryCommand::PrepareResourceDeletion {
            generation: coordinator.current_generation()?,
            resource_id: detail.resource.id.clone(),
            precondition: detail.precondition(),
        })?
    else {
        return Err("deletion preparation returned another result".into());
    };
    assert!(plan.is_executable(), "{plan:?}");
    assert!(
        plan.artifacts
            .iter()
            .flat_map(|artifact| &artifact.source_ids)
            .all(|id| !id.starts_with(engine::insights::deletion::UNRECORDED_SOURCE)),
        "{plan:?}"
    );
    delete_skill(&home)?;
    assert!(home.snapshot()?.resources.is_empty());
    assert!(!home.home.join(".agents/skills/Deploy").exists());
    Ok(())
}

#[test]
fn a_link_to_a_link_never_keeps_a_skill_from_being_deleted() -> TestResult {
    let enabled = [HarnessId::Codex, HarnessId::ClaudeCode];
    for through in [".claude/skills/deploy", "dotfiles/deploy"] {
        let home = home_with_found_deploy("deploy", &enabled, |home| {
            if through.starts_with("dotfiles") {
                link(&home.join(through), &home.join(".agents/skills/deploy"))?;
            }
            Ok(())
        })?;
        link(
            &home.home.join(".codex/skills/deploy"),
            &home.home.join(through),
        )?;
        delete_skill(&home)?;
        assert!(home.snapshot()?.resources.is_empty(), "{through}");
        assert!(!home.home.join(".agents/skills/deploy").exists());
    }
    Ok(())
}

#[test]
fn deleting_a_skill_never_follows_a_link_to_a_folder_it_would_not_look_in() -> TestResult {
    let enabled = [HarnessId::Codex, HarnessId::ClaudeCode];
    for target in [
        ".omp/agent/skills/deploy",
        ".agents/skills/mine",
        "notes/deploy",
    ] {
        let home = home_with_found_deploy("deploy", &enabled, |_| Ok(()))?;
        let kept = home.home.join(target).join("SKILL.md");
        write(&kept, DEPLOY)?;
        link(
            &home.home.join(".codex/skills/deploy"),
            &home.home.join(target),
        )?;
        delete_skill(&home)?;
        assert!(home.snapshot()?.resources.is_empty(), "{target}");
        assert_eq!(std::fs::read_to_string(&kept)?, DEPLOY, "{target}");
    }
    Ok(())
}

#[test]
fn deleting_a_projects_skill_leaves_the_persons_own_copy() -> TestResult {
    let fixture = trust_fixture()?;
    trust(&fixture)?;
    observe_and_adopt(&fixture.harness)?;
    let project_copy = fixture.project.join(".claude/skills/deploy");
    let own = fixture.home.join(".claude/skills/deploy");
    write(
        &own.join("SKILL.md"),
        &std::fs::read_to_string(project_copy.join("SKILL.md"))?,
    )?;
    std::fs::create_dir_all(own.join("scripts"))?;
    std::fs::copy(
        project_copy.join("scripts/run.sh"),
        own.join("scripts/run.sh"),
    )?;
    let coordinator = fixture.harness.coordinator();
    let snapshot = storage::library_store::LibraryStore::open(&fixture.library)?
        .authoritative_metadata_snapshot()?;
    let resource = snapshot
        .resources
        .iter()
        .find(|resource| resource.slug.as_str() == "deploy")
        .ok_or("the Project's Skill was not taken in")?;
    let CommandResult::Resource { detail, .. } =
        coordinator.execute(LibraryCommand::ReadResourceReview {
            generation: coordinator.current_generation()?,
            resource_id: resource.id.clone(),
        })?
    else {
        return Err("read returned another result".into());
    };
    let CommandResult::ResourceDeletionPlan { plan, .. } =
        coordinator.execute(LibraryCommand::PrepareResourceDeletion {
            generation: coordinator.current_generation()?,
            resource_id: resource.id.clone(),
            precondition: detail.precondition(),
        })?
    else {
        return Err("deletion preparation returned another result".into());
    };
    assert!(!plan.artifacts.is_empty());
    for artifact in &plan.artifacts {
        assert_eq!(artifact.scopes, [Scope::Project], "{artifact:?}");
    }
    Ok(())
}

#[test]
fn a_link_nothing_records_says_nothing_about_the_copy_it_leads_to() -> TestResult {
    const LIMITED: &str =
        "---\nname: deploy\ndescription: Ships it.\nallowed-tools: Read\n---\n\nRun it.\n";
    let enabled = [
        HarnessId::ClaudeCode,
        HarnessId::Codex,
        HarnessId::Antigravity,
    ];
    for content in ["Run it.\n", LIMITED] {
        for target in [".agents/skills/deploy", ".gemini/config/skills/deploy"] {
            for is_changed in [false, true] {
                let home = PlainHome::new(&enabled, |_| Ok(()))?;
                home.create(ResourceKind::Skill, "deploy", content)?;
                let copy = home.home.join(target);
                link(&home.home.join(".codex/skills/deploy"), &copy)?;
                if is_changed {
                    edit(&copy.join("SKILL.md"), "Run it.", "Mine.")?;
                }
                let detail = home.detail(ResourceKind::Skill)?;
                let coordinator = home.harness.coordinator();
                let CommandResult::ResourceDeletionPlan { plan, .. } =
                    coordinator.execute(LibraryCommand::PrepareResourceDeletion {
                        generation: coordinator.current_generation()?,
                        resource_id: detail.resource.id.clone(),
                        precondition: detail.precondition(),
                    })?
                else {
                    return Err("deletion preparation returned another result".into());
                };
                assert_eq!(plan.is_executable(), !is_changed, "{target}: {plan:?}");
                if !is_changed {
                    delete_skill(&home)?;
                    assert!(home.snapshot()?.resources.is_empty());
                    assert!(!copy.exists());
                    assert!(!home.home.join(".codex/skills/deploy").is_symlink());
                }
            }
        }
    }
    Ok(())
}

/// What the Library's page of Resources that wait says about each, by slug.
fn clashes(home: &PlainHome) -> TestResult<Vec<(String, Vec<engine::read_models::NameClash>)>> {
    let request = engine::queries::ResourcePageRequest::new(0, 25, "", Some(ResourceKind::Skill))
        .with_not_synced(true);
    let CommandResult::Page { page, .. } = home
        .harness
        .runtime
        .execute(LibraryCommand::ReadResourcePage {
            generation: home.harness.coordinator().current_generation()?,
            request,
        })
        .map_err(|failure| failure.detail)?
    else {
        return Err("read returned another result".into());
    };
    Ok(page
        .entries
        .into_iter()
        .map(|entry| (entry.slug.to_string(), entry.name_clashes))
        .collect())
}

/// A plugin's skill, and the same one in Codex's folder under the name an earlier Kitling gave
/// it, without the files the plugin has since added.
#[test]
#[expect(
    clippy::too_many_lines,
    reason = "one table of what makes another a duplicate"
)]
fn a_skill_waiting_on_the_same_one_under_an_older_name_says_so() -> TestResult {
    for (case, is_duplicate) in [
        ("same", true),
        ("changed", false),
        ("tagged", false),
        ("had another version", false),
        ("excluded", false),
    ] {
        let home = PlainHome::new(
            &[
                HarnessId::ClaudeCode,
                HarnessId::Codex,
                HarnessId::Antigravity,
            ],
            |home| {
                bring_in_plugins(home, false)?;
                let mut old = DEPLOY.replace("name: deploy", "name: tools-deploy");
                if case == "changed" {
                    old.push_str("\nAnd mine.\n");
                }
                write(&home.join(".agents/skills/tools-deploy/SKILL.md"), &old)
            },
        )?;
        home.settle()?;
        if case == "tagged" || case == "had another version" {
            let detail = home.detail(ResourceKind::Skill)?;
            let save = |content: &str, tags: Vec<String>| {
                let detail = home.detail(ResourceKind::Skill)?;
                mutate(
                    &home.harness,
                    engine::mutations::LibraryMutation::UpdateResource {
                        input: domain::inputs::UpdateResourceInput {
                            id: detail.resource.id.clone(),
                            name: detail.resource.name.clone(),
                            description: detail.resource.description.clone(),
                            content: content.into(),
                            tags,
                            invocation_policy: detail.resource.invocation_policy,
                        },
                        precondition: domain::lineage::Precondition::Head(
                            detail.head_revision_id.clone(),
                        ),
                    },
                )
            };
            let content = detail.resource.entrypoint_content.clone();
            if case == "tagged" {
                save(&content, vec!["mine".into()])?;
            } else {
                save("My old work.\n", Vec::new())?;
                save(&content, Vec::new())?;
            }
            home.settle()?;
        }
        write_deploy_plugin(&home.home, "tools")?;
        bring_in_plugins(&home.home, true)?;
        home.settle()?;
        home.settle()?;
        if case == "excluded" {
            let waiting = home
                .snapshot()?
                .resources
                .iter()
                .find(|resource| resource.slug.as_str() == "deploy")
                .ok_or("no plugin skill")?
                .id
                .clone();
            mutate(
                &home.harness,
                engine::mutations::LibraryMutation::ExcludeTarget {
                    resource_id: waiting,
                    target_id: "antigravity:user:user".into(),
                },
            )?;
        }
        let all = clashes(&home)?;
        let [(slug, found)] = all.as_slice() else {
            return Err(format!("{all:?}").into());
        };
        assert_eq!(slug, "deploy");
        let [clash] = found.as_slice() else {
            return Err(format!("{found:?}").into());
        };
        assert!(clash.harnesses.contains(&HarnessId::Codex), "{clash:?}");
        assert!(
            matches!(
                &clash.copy.reason,
                TakenCopyReason::NameInUse(other)
                    if other.name == "tools-deploy" && other.is_duplicate == is_duplicate
            ),
            "{clash:?}"
        );
        let TakenCopyReason::NameInUse(other) = &clash.copy.reason else {
            return Err("it is another item".into());
        };
        if is_duplicate {
            delete_by_id(&home, &other.resource_id)?;
            home.settle()?;
            assert_eq!(clashes(&home)?, Vec::new());
            let delivered = home.home.join(".agents/skills/tools-deploy/SKILL.md");
            assert!(std::fs::read_to_string(delivered)?.contains("Run the script."));
            assert_eq!(home.snapshot()?.resources.len(), 1);
        }
    }
    Ok(())
}

fn delete_by_id(home: &PlainHome, resource_id: &domain::identifiers::ResourceId) -> TestResult {
    let coordinator = home.harness.coordinator();
    let CommandResult::Resource { detail, .. } =
        coordinator.execute(LibraryCommand::ReadResourceReview {
            generation: coordinator.current_generation()?,
            resource_id: resource_id.clone(),
        })?
    else {
        return Err("read returned another result".into());
    };
    let CommandResult::ResourceDeletionPlan { plan, .. } =
        coordinator.execute(LibraryCommand::PrepareResourceDeletion {
            generation: coordinator.current_generation()?,
            resource_id: resource_id.clone(),
            precondition: detail.precondition(),
        })?
    else {
        return Err("deletion preparation returned another result".into());
    };
    mutate(
        &home.harness,
        engine::mutations::LibraryMutation::DeleteResource {
            plan: Box::new(plan),
        },
    )?;
    Ok(())
}

/// What needs a decision is what has the name, not every trouble a copy has.
#[test]
fn a_broken_link_elsewhere_is_no_second_thing_with_the_name() -> TestResult {
    let home = PlainHome::new(&[HarnessId::Codex, HarnessId::Antigravity], |_| Ok(()))?;
    write(
        &home.home.join(".agents/skills/deploy/SKILL.md"),
        "---\nname: deploy\ndescription: Mine.\n---\n\nMine.\n",
    )?;
    link(
        &home.home.join(".gemini/config/skills/deploy"),
        Path::new("/nowhere/deploy"),
    )?;
    home.create(ResourceKind::Skill, "deploy", "Run the script.\n")?;
    let detail = home.detail(ResourceKind::Skill)?;
    assert!(
        detail
            .taken_copies
            .iter()
            .any(|copy| matches!(copy.reason, TakenCopyReason::BrokenLink { .. })),
        "{:?}",
        detail.taken_copies
    );
    let all = clashes(&home)?;
    let [(_, found)] = all.as_slice() else {
        return Err(format!("{all:?}").into());
    };
    assert!(
        matches!(found.as_slice(), [clash] if matches!(clash.copy.reason, TakenCopyReason::NameTaken { .. })),
        "{found:?}"
    );
    Ok(())
}

/// Two of the same skill, each delivered where the other waits: one may go, never both.
#[test]
fn of_two_duplicates_waiting_for_each_other_one_is_offered() -> TestResult {
    let all = [HarnessId::ClaudeCode, HarnessId::Codex];
    let named = |name: &str| DEPLOY.replace("name: deploy", &format!("name: {name}"));
    let home = PlainHome::new(&all, |home| {
        write(&home.join(".claude/skills/beta/SKILL.md"), &named("alpha"))?;
        write(&home.join(".agents/skills/alpha/SKILL.md"), &named("beta"))
    })?;
    home.settle()?;
    home.settle()?;
    let duplicates = clashes(&home)?
        .into_iter()
        .filter(|(_, found)| {
            found.iter().any(|clash| {
                matches!(&clash.copy.reason, TakenCopyReason::NameInUse(other) if other.is_duplicate)
            })
        })
        .count();
    assert_eq!(duplicates, 1);
    Ok(())
}
