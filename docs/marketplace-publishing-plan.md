# Marketplace publishing: one repository for every harness plan

Drafted 2026-11-23. Replace "Share to team marketplace" with **Share** (Export a copy, or Add to a marketplace), and give
Kitling one repository layout that it writes, reads and follows, and that every supported harness
can install from. The wireframe is the "Share with team flow" Design artifact
(https://claude.ai/artifact/MrNjvHTN8xerPH7SV1E8mK): the skill menu, the marketplace sheet, the
"isn't a marketplace yet" state, the Done step, the Marketplace row on a skill, and the
changed-in-the-marketplace dialog.

Today a Skill can be copied once into a folder the user picks, as a plugin of its own, and the
user is told to commit. It cannot be updated there, the folder check accepts any git clone, Cursor
gets no catalog, and a binary file stops the share. This plan makes publishing a lasting
relationship between a Skill and a marketplace repository, with one layout that also shapes how
Kitling reads and follows marketplaces.

## Status (2026-11-23)

Phases 1 to 5 built, except the Cursor check by hand (Phase 0) and the wireframe's update to
**Share** and a Start a new marketplace board. Decisions settled 2026-11-23; the self-follow
rule and the enterprise seams were added after a first-principles review the same day.

- **Phase 1:** `crates/harnesses/src/marketplace_publish.rs` replaces `marketplace_share.rs`:
  `layout_of`, `plan_publish`, `apply`, `create_bundle`, `folder_digest`, `git_status_of`,
  `origin_identity`, `git_user_name`, and `can_make_marketplace` (the Make it a marketplace
  rule). Binary files are published as bytes: `RevisionFileContent::Binary` now carries them, and
  the supervisor no longer refuses them.
- **Phase 2:** Cursor's catalog is read (`CATALOG_FILES`, `catalog_harness`, and
  `parse_catalog_for`, where a Cursor catalog takes a bare name as a folder); `"./"`, `"."` and
  the `url` and `local` forms of them are the bundle's own root; `.cursor-plugin/plugin.json`
  joins the manifest lookup after Claude Code's and Codex's. Fixtures for a bundle, a
  plugin-per-folder marketplace and a Cursor-only marketplace are in
  `crates/harnesses/src/marketplace/tests.rs`.
- **Phase 3:** `marketplace_publications` in `schema.sql` (machine-local), with `Publication`,
  `publication_state` and `OnChangedThere` in `crates/engine/src/sources/publication.rs`, the
  app-only commands `RecordPublication` and `ForgetPublication`, and `UpstreamQuery::Publications`.
  `runtime::marketplace_publish::{candidates, publish, create, state, forget}` replace the share
  adapter; a candidate carries a `CandidateStatus` (Marketplace, Not a marketplace yet, Has other
  code, Unsupported) rather than the harness layout. `ApplicationSupervisor` has
  `publish_candidates`, `publish_skill`, `make_marketplace`, `publication_states` and
  `forget_publication`. The current Share item still opens the folder picker, now through
  `share_to_folder`, so it records a publication and sharing again updates the Skill there.
- **The author's own skills:** a followed source's member at a published folder of the same
  repository is listed in `UpstreamInstallPreview::yours` with its Resource, never in `members`,
  and is never new in an update.
- **Machine-local:** publications, known members and a check's new members are never exported or
  synced.
- **New members (Phase 0 item 5):** the update plan names them
  (`UpstreamUpdatePlan::new_members`, with install previews), leaving out every folder this
  machine answered (`upstream_known_members`: installed or skipped at install, added, skipped).
  A check records them (`upstream_check_new_members`), and they alone offer an update, which
  Update automatically never applies (`offered_changes`). Add is
  `LibraryMutation::AddUpstreamMembers` (runtime `sources::new_members::add_new_members`, which
  resolves the update that brought them first); Skip is `UpdateCheckWrite::SkipNewMembers`. A
  source imported from a Library file arrives with no known members; its first successful check
  reads its own pin and records every member folder there as known
  (`UpdateCheckWrite::FoldersAtPin`), so only a Skill added after that pin is new.
- **Phase 4:** More actions → **Share** on a Skill opens the Share sheet
  (`routes/library/share_sheet.rs`, `share_sheet_view.rs`, `marketplace_publish_controller.rs`,
  which replaces `marketplace_share_controller.rs` and its toast). **Export a copy** saves the
  Skill's folder as one zip (`<slug>.zip`, `runtime::marketplace_publish::export_copy`, with each
  file's executable bit). **Add to a marketplace** lists the
  candidates as one radio group, with Choose another folder and Start a new marketplace (the
  system folder picker, whose New Folder makes an empty one), "N files to add" behind a
  disclosure (`preview`, the publish's own plan, nothing written), the Not a marketplace yet
  warning with **Make it a marketplace**, disabled rows that say why, errors in the sheet, and a
  Done step (`role=status`) with Show in Finder. A Skill's details show one **Shared** row per
  publication under Versions, with Update it there, Replace with yours (the changed-there
  `alertdialog`, "N files differ" behind a disclosure) and Locate, which publishes into the
  clone found and forgets the lost one; More actions also offers **Update in <name>** for a
  publication that is behind. A source whose update only brings new skills shows "2 new skills
  in acme/team-plugins" with **Add** and **Skip** on its Source line and its Settings › Sources
  row, never Update (`SourceCondition::NewMembers`). Scenarios: `resources/share*`,
  `resources/marketplace-*`, `resources/source-new-skills`, `settings/sources-new-skills*`
  (`Seed::Marketplace`).
- **Phase 5:** the research basis is recorded, dated, in each harness spec
  (`crates/harnesses/src/spec/builtin/*.toml`); architecture.md, vision.md and glossary.md describe
  what shipped.

## Decisions

- **One layout, the bundle.** A marketplace Kitling creates is one repository that is also one
  plugin: Skills live in `skills/<name>/` at the root, and each harness gets a small manifest that
  points at them (see [The bundle layout](#the-bundle-layout)). Adding a Skill adds one folder and
  never edits a manifest's contents beyond `version`. This is the layout
  [obra/superpowers](https://github.com/obra/superpowers) ships to more than ten harnesses.
- **Kitling follows the layout it finds.** Adding to an existing marketplace keeps that
  repository's layout: a bundle gets a folder under `skills/`, a plugin-per-folder marketplace
  (`./plugins/<name>`) gets a new plugin folder as today. Kitling never restructures a repository.
- **A repository without a catalog becomes a marketplace only when the user says so.** The sheet
  shows "This repo has no plugin catalog, so it isn't a marketplace yet" and the button becomes
  **Make it a marketplace**. An empty folder is offered the same way under **Start a new
  marketplace…**. Today's silent creation in any git clone is removed.
- **Kitling never runs a git command that writes** (the committed-files rule). It writes files into
  the user's clone and reads `git status` to show "waiting for you to commit". Commit, push and
  pull request stay with the user.
- **Publishing is not delivery.** The marketplace clone is never a Target. Each machine still
  gets its Skills through Kitling's per-harness folders (one Target per folder), or through the
  harness's own plugin install. A Skill that an enabled plugin already provides is not delivered
  again (architecture.md, installed plugins).
- **Kitling owns only the Skill's own folder.** Update and Replace rewrite `skills/<slug>/` (or
  `plugins/<slug>/skills/<slug>/`) and nothing else, except appending a catalog entry or setting
  `version`. Every check happens before any write, as `share_skill` does today.
- **A change made in the marketplace is never overwritten silently.** Kitling records what it last
  published. When the folder differs from that, the user sees "ui-ux-review was changed in
  team-plugins" with **Replace with yours**, and git shows the difference before they commit.
- **Skills first.** Agents, Commands, Prompts and Contexts are not published in this plan (see
  [Later](#later)). Binary files in a Skill are published as bytes.
- **Following your own marketplace never brings your skills back.** A publication marks the
  Library Resource as the origin of its published folder. When the author follows a marketplace
  they publish to (as their teammates will), a member whose folder matches a publication links to
  that Resource instead of installing a second copy, and its updates are never offered back to the
  author. The author's Resource keeps no Upstream source; the published folder is downstream of it.
- **Ships in desktop releases with no service.** Everything in this plan runs on the user's Mac and
  their git clones; nothing needs the sync service or an account, so each phase can ship in a desktop
  release on its own ([personal-sync-plan.md](personal-sync-plan.md), Releasing without the
  service).
- **Git stays optional.** Publishing is for people who use git; nobody needs git, a marketplace or
  an account to use Kitling. Sync across a person's devices is a Kitling account feature
  ([personal-sync-plan.md](personal-sync-plan.md)), not a git repository.
- **No hooks, no code plugins.** Kitling does not write hooks, MCP servers, OpenCode JavaScript
  plugins, Pi extensions or per-harness tool mappings. OpenCode and DeepSeek reach a published
  Skill through Kitling, or by the user cloning the repository.

## Research basis

Checked 2026-11-23 against each harness's docs and source, and against obra/superpowers at
`22f0b463` (2026-11-03). Recorded with the other harness formats in Phase 5.

| Harness | Native git marketplace | Catalog Kitling writes | Plugin manifest | Install without Kitling |
|---|---|---|---|---|
| Claude Code | yes | `.claude-plugin/marketplace.json` | `.claude-plugin/plugin.json` | `/plugin marketplace add owner/repo` |
| Codex | yes; also reads `.claude-plugin/` and `.cursor-plugin/` catalogs | `.agents/plugins/marketplace.json` | `.codex-plugin/plugin.json` (a root `plugin.json` counts only with the agent-plugins.org `$schema`) | `codex plugin marketplace add owner/repo` |
| Cursor | yes, imported in the dashboard or Customize; no documented CLI | `.cursor-plugin/marketplace.json` (strict: entries only `name`, `source`, `description`, `minClientVersions`; string `source`) | `.cursor-plugin/plugin.json` | Dashboard "Import from Repo" |
| OpenCode | no (npm or git code plugins; HTTP `index.json` for skills) | none | none | clone, or Kitling |
| DeepSeek (`dsh`) | no (experimental HTTPS plugin indexes) | none | none | Kitling |
| Pi | no catalog, but packages install from git | root `package.json` `"pi": {"skills": ["./skills"]}` | same file | `pi install git:github.com/owner/repo` |

What superpowers shows:

- The repository is the plugin: Claude Code `"source": "./"`, Codex
  `{"source": "url", "url": "./"}` (asserted by its `tests/codex/test-marketplace-manifest.sh`,
  although the Codex docs show `{"source": "local", "path": "./…"}`), and manifests that say
  `"skills": "./skills/"`.
- Cursor has only `.cursor-plugin/plugin.json`; Cursor users install from Cursor's own
  marketplace. Codex users mostly install from OpenAI's plugin repository, which superpowers
  updates by pull request from a script. The repository's own catalogs are named `-dev`.
- One version in twelve files is kept equal by `scripts/bump-version.sh` and `.version-bump.json`.
- Nearly all of its per-harness code (hooks in two schemas, Windows shims, the OpenCode and Pi
  code plugins, tool mappings) exists to inject one skill at session start. A Skills-only
  marketplace needs none of it.
- Its content rule carries over: a Skill names actions ("dispatch a subagent"), never a
  harness's tool names, so one `SKILL.md` works everywhere. Kitling does not translate tool names
  either.

## Current state

- `harnesses::marketplace_share::share_skill(marketplace, plugin, skill, files)` validates the
  root, refuses a folder that is neither a git clone nor has `.claude-plugin/marketplace.json`,
  writes `plugins/<plugin>/skills/<skill>/…`, `plugins/<plugin>/.claude-plugin/plugin.json` and a
  root `plugins/<plugin>/plugin.json` (no `$schema`, so Codex ignores it), and appends an entry to
  the Claude Code and Codex catalogs, creating them when missing. A file with other bytes is
  `ShareError::Taken`; the same bytes write nothing.
- The supervisor refuses a non-Skill and any binary file.
- The reader (`harnesses::marketplace::catalog`, `CATALOG_FILES`) tries `.claude-plugin` then
  `.agents/plugins`; `.cursor-plugin` is not read. `runtime::sources::find_catalog` fetches each
  folder in turn.
- `harnesses::project_ownership::changes_to_commit` reads `git status --porcelain=v1 -z` but
  ignores untracked files, so a newly added Skill folder would not show as waiting.
- `FollowedMarketplace` is keyed by the catalog's `ProposedSource` (a URL), with no local path.
- Reserved and look-alike marketplace names are already flagged by
  `engine::sources::marketplace` (name claims).

## The bundle layout

What **Start a new marketplace** and **Make it a marketplace** write, for a folder named
`team-plugins`, with `<name>` = the folder name and `<owner>` = `git config user.name` read from
the clone (the folder name when unset):

```
skills/<skill>/SKILL.md …               the Skill's files
.claude-plugin/marketplace.json         {"name":"<name>","owner":{"name":"<owner>"},
                                         "plugins":[{"name":"<name>","source":"./"}]}
.claude-plugin/plugin.json              {"name":"<name>","version":"1.0.0"}
.agents/plugins/marketplace.json        {"name":"<name>","interface":{"displayName":"<name>"},
                                         "plugins":[{"name":"<name>",
                                           "source":{"source":"url","url":"./"},
                                           "policy":{"installation":"AVAILABLE",
                                                     "authentication":"ON_INSTALL"},
                                           "category":"Productivity"}]}
.codex-plugin/plugin.json               {"name":"<name>","version":"1.0.0","skills":"./skills/"}
.cursor-plugin/marketplace.json         {"name":"<name>","plugins":[{"name":"<name>","source":"./"}]}
.cursor-plugin/plugin.json              {"name":"<name>","version":"1.0.0","skills":"./skills/"}
package.json                            {"name":"<name>","version":"1.0.0","private":true,
                                         "keywords":["pi-package"],"pi":{"skills":["./skills"]}}
```

- `package.json` is written only when the folder has none. An existing `package.json` gets no
  `pi` key; Pi then installs only through Kitling.
- Every manifest carries the same `version`. Kitling raises the patch number in all of them, in
  one write, whenever a publish changes a Skill's files (superpowers' `.version-bump.json`, done by
  Kitling). **Decided 2026-11-23:** raised on every publish, so harnesses that key their plugin
  cache on `version` (Claude Code's `cache/<marketplace>/<plugin>/<version>/`) see the update.
- The Codex source form and the Cursor `"./"` source are confirmed in Phase 0 before Phase 1
  writes them.

**Detecting a layout** (`harnesses::marketplace_publish::layout_of(root)`):

| Found | Layout | Adding a Skill writes |
|---|---|---|
| A catalog with exactly one plugin whose source is `"./"`, `"."` or the url/local form of it | `Bundle { plugin }` | `skills/<slug>/`, versions |
| A catalog whose plugins are relative folders (`./plugins/x`, or bare names with `metadata.pluginRoot`) | `PluginPerFolder { root }` | `<root>/<slug>/…`, its two manifests, an entry in each catalog that exists |
| No catalog, the folder is a git clone or empty | `None` | only after Make it a marketplace / Start a new marketplace: the bundle |
| Anything else (only remote sources, an unreadable catalog, a mix) | `Unsupported(reason)` | nothing; the sheet says why |

A catalog that exists in only some of the three formats gets the missing ones only for a bundle
Kitling created (recorded in the publication), never for someone else's repository.

## Model and storage

A **publication** records that a Skill was published to a marketplace clone, so Kitling can show
its state and update it. Added to `crates/storage/src/library_store/schema.sql` in place (no
migration before the first release):

```sql
CREATE TABLE marketplace_publications (
  resource_id      TEXT NOT NULL REFERENCES resources(id) ON DELETE CASCADE,
  clone_path       TEXT NOT NULL,   -- absolute path of the user's clone
  remote_identity  TEXT,            -- host/owner/repo from `origin`, when there is one
  skill_path       TEXT NOT NULL,   -- e.g. skills/ui-ux-review
  layout           TEXT NOT NULL,   -- bundle | plugin-per-folder
  created_by_kitling INTEGER NOT NULL,
  revision_id      TEXT NOT NULL,   -- the Revision last published
  files_digest     TEXT NOT NULL,   -- digest of the folder as Kitling wrote it
  published_at_ms  INTEGER NOT NULL,
  PRIMARY KEY (resource_id, clone_path)
);
```

Engine (`crates/engine/src/sources/publication.rs`): `Publication`, and a pure
`publication_state(publication, head_revision, folder_digest, git) -> PublicationState`:

| State | When | Skill row |
|---|---|---|
| `WaitingToCommit` | folder digest = recorded, git reports changes in the folder (untracked included) | "team-plugins · waiting for you to commit" |
| `Published` | folder digest = recorded, git clean | "team-plugins" |
| `Behind` | head Revision ≠ recorded revision | "team-plugins has an older version" + **Update it there** |
| `ChangedThere` | folder digest ≠ recorded | "team-plugins has changes made outside Kitling" + **Replace with yours** |
| `Missing` | clone path or folder gone | "Can't find team-plugins" + **Locate** |

Commands: `RecordPublication`, `ForgetPublication` (when the folder is gone and the user removes
the row). Deleting a Skill deletes its publications and never touches the clone.

## Harnesses crate

New module `crates/harnesses/src/marketplace_publish.rs`, replacing `marketplace_share.rs`
(its tests move with it):

- `layout_of(root) -> Result<Layout>`: reads the three catalogs (1 MiB cap, JSON object only),
  never through a symlink.
- `plan_publish(root, layout, skill, files, recorded: Option<Digest>) -> Result<PublishPlan>`: the
  complete list of writes and removals, computed before anything is written. Refuses
  `ChangedThere` unless `replace` is set; refuses a name that is not plain
  (`plain_name`), a path outside the clone (`safe_relative`), and a Skill folder that is a symlink.
- `apply(plan) -> Result<Vec<PathBuf>>`: atomic writes (`replace_file_atomically`), removals only
  inside the Skill's own folder, then version updates, then catalog appends.
- `create_bundle(root, name, owner) -> PublishPlan` for an empty folder or a clone with no
  catalog; refuses when any target file exists with other bytes.
- `folder_digest(path)`: the same digest the Library uses for Revision files.
- `git_status_of(root, folder) -> Vec<Change>`: a read-only variant of `changes_to_commit` that
  includes untracked files (`--untracked-files=all`).
- `origin_identity(root) -> Option<String>`: `git config --get remote.origin.url`, normalised with
  the same identity function `ProposedSource` uses.

Binary files: `SkillFile.content` is already bytes; the supervisor stops rejecting
`RevisionFileContent::Binary` and reads the bytes, within the existing bundle limits.

## Reading and following (the other half)

So a marketplace Kitling writes is one Kitling can follow, and so Cursor-only marketplaces work:

- `CATALOG_FILES` gains `(".cursor-plugin", "marketplace.json")`; `catalog_harness` gains Cursor.
  Cursor catalogs allow bare names as sources.
- `catalog_plugin` reads `{"source": "url", "url": "./"}` and `"./"` as the catalog's own
  repository root (a bundle), never as a remote fetch.
- Plugin manifests: `.cursor-plugin/plugin.json` joins the lookup, after Claude Code's and
  Codex's; a manifest `skills` of `"./skills/"` is honoured (already: a manifest `skills` adds
  folders).
- **New Skills in a followed bundle.** In a bundle, a new Skill is a new member of an existing
  plugin, not a new plugin, so `check_followed` (which offers new plugins) does not see it. Phase
  0 confirms what a source update does with a member it has not seen
  (`UpstreamInstallReview::check_members` keeps an update's members as they are). If it drops
  the member, Phase 2 adds "1 new skill in team-plugins" to the source's update, on the source's
  row, with Add and Skip, so no Approvals screen is needed.
- **The author's own skills.** Reading a followed marketplace's members, a member whose
  `(remote_identity, skill_path)` matches a publication is shown as "Yours" and links to the
  publishing Resource; the install preview never offers it, and the update check skips it. A
  teammate's Library has no publication for it, so they install it as usual.
- Fixtures: a bundle modelled on superpowers' manifests (our own names, no personal data), a
  plugin-per-folder marketplace, and a Cursor-only marketplace, in
  `crates/harnesses/src/marketplace/tests.rs`.

## Runtime and supervisor

- `runtime::marketplace_publish::{candidates, publish, create, state}` replaces
  `marketplace_follows::share_skill`.
- **Finding marketplaces for the sheet** (`candidates`), most recent first, no disk scan:
  1. clones with a publication;
  2. Projects (added or suggested from history) whose root has any of the three catalogs;
  3. Projects whose `origin_identity` matches a followed marketplace's URL identity.
  Each shows its folder name and path. **Choose another folder** is always last; **Start a new
  marketplace…** opens the system folder picker with New Folder.
- `ApplicationSupervisor::{publish_skill, publication_states}` return tasks, as
  `share_to_marketplace` does now. States are read when a Skill's details open and after each
  publish; git is never polled.

## Desktop

Matches the wireframe. Copy follows the simple, answer-first rule: one question per screen, at
most two actions.

- **Menu:** More actions → **Share** (Skills only). Decided 2026-11-23, so that people who never
  use git see no git words: the Share sheet offers **Export a copy** (the Skill's folder as one
  file) and **Add to a marketplace**, which opens the marketplace sheet below. With a publication
  that is `Behind`, More actions also shows **Update in team-plugins**. The wireframe still shows
  the earlier **Add to marketplace…** item and needs this change.
- **Sheet** "Add ui-ux-review to a marketplace": one line ("Kitling copies it into your local copy
  of the repo. Commit and push to publish it."), the candidate list as radio rows, **Choose another
  folder…**, a collapsed "N files to add", and **Cancel** / **Add to <name>**. A `None` layout shows
  the inline warning (icon and text, never colour alone) and **Make it a marketplace**. An
  `Unsupported` row is disabled and says why.
- **Done** in the sheet, as a `role=status` region: "Added to team-plugins. Next, commit and push
  the change. Anyone who follows team-plugins gets the skill after that." **Show in Finder** /
  **Done**. The toast is removed.
- **Marketplace row** in a Skill's details, from `PublicationState`, below Versions. No row
  without a publication.
- **Changed-there dialog** (`role=alertdialog`): "ui-ux-review was changed in team-plugins",
  "1 file differs" collapsed, **Cancel** / **Replace with yours**.
- Errors use the sheet, not a toast: "team-plugins has a catalog Kitling can't add to: …".
- The wireframe still needs a **Start a new marketplace** board.

## Phase 0: check each harness (no product code)

Results are recorded with the date (see Phase 5). Cursor is checked by hand by the user:
no automated test spawns `cursor-agent`.

1. Claude Code: a bundle with `"source": "./"` installs from a local path and from a git URL, and
   an update with a raised `version` is picked up.
2. Codex: `{"source": "url", "url": "./"}` versus `{"source": "local", "path": "./"}`; a
   `.codex-plugin/plugin.json` with `"skills": "./skills/"` lists every Skill.
3. Cursor (by hand): Import from Repo accepts the bundle, with and without
   `.cursor-plugin/marketplace.json`.
4. Pi: `pi install git:<file url or local path>` finds `skills/` through `package.json`.
5. Kitling: following the bundle imports every Skill; an update that adds a Skill offers it, or
   doesn't (decides the Phase 2 work).

### Phase 0 results (2026-11-23)

Run against a fixture repository in the bundle layout above, with temporary `CLAUDE_CONFIG_DIR`,
`CODEX_HOME` and `PI_CODING_AGENT_DIR`, so no real harness setup was touched.

| Check | Version | Result |
|---|---|---|
| Claude Code, local path, `"source": "./"` | 2.1.330 | ✅ `marketplace add <path>` and `plugin install` work; `plugin details` lists both Skills |
| Claude Code, `file://` git URL | 2.1.330 | Not accepted ("Try: owner/repo, https://..., or ./path"); hosted git URLs untested offline |
| Claude Code, update with a raised `version` | 2.1.330 | ✅ `plugin update` moves 1.0.0 → 1.0.1 and caches the new files. Without a raised version the cache keeps the old files: raising it on every publish is required |
| Codex, `{"source": "url", "url": "./"}` | codex-cli 0.144.5 | ✅ installs both Skills through `.codex-plugin/plugin.json` `"skills": "./skills/"` |
| Codex, `{"source": "local", "path": "./"}` | codex-cli 0.144.5 | ✅ also works. Kitling writes the `url` form, which superpowers tests |
| Pi, `pi install <path>` | installed | ✅ recorded as a package; Pi's `docs/packages.md` reads `"pi": {"skills": [...]}` from `package.json`. Skill loading itself needs a model run and was not exercised |
| Cursor | — | Not run: checked by hand by the user (no automated test spawns `cursor-agent`) |
| Kitling following a bundle | — | ✅ every Skill under `skills/` is a member, through any of the three catalogs and the `"./"`, `url` and `local` root forms (Phase 2 tests) |
| Kitling, an update that adds a Skill | — | ❌ dropped. A source's update plan covered only the members it already had, so a new skill folder (in a bundle plugin or a git source) was never offered, and an update that only added one offered no update at all (`changed_members` empty). The plan now lists it in `new_members`; Add and Skip still need a place to remember a Skip, and a member the user deleted, so neither is offered again (a decision for Phase 3) |

## Phase 1: writing the layout

`marketplace_publish` with `layout_of`, `plan_publish`, `apply`, `create_bundle`,
`folder_digest`, `git_status_of`, `origin_identity`; binary files. Tests first, in the module:
each layout detected; a bundle created with exactly the files above; adding a second Skill
changes only its folder and the versions; Update removes a file the Skill no longer has; a
changed folder is refused without `replace`; a symlinked Skill folder and `..` paths are refused;
nothing is written when any check fails; an existing `package.json` is left alone.

## Phase 2: reading and following

`.cursor-plugin` catalogs, the `"./"` and url-root sources, the Cursor manifest, the fixtures, and
new members of a followed bundle if Phase 0 says they are dropped. Linking the author's own
members needs the Phase 3 publications, so that part lands with Phase 3; its test follows a
fixture marketplace the Library has published to and asserts no second Resource and no update.

## Phase 3: publications

`marketplace_publications` in `schema.sql`, the engine state, `RecordPublication` /
`ForgetPublication`, runtime `candidates`, `publish`, `create`, `state`, and the supervisor
methods. Tests: each `PublicationState` from fixed inputs; candidates from fixture Projects and
follows, never from `$HOME` (`confined_home`).

## Phase 4: desktop

The **Share** sheet, with **Export a copy** (the Skill's folder saved as one `.zip` the user
chooses where to put) and **Add to a marketplace**; then the marketplace sheet, Done step,
Marketplace row and dialog; `marketplace_share_controller.rs`
becomes `marketplace_publish_controller.rs`. Verify scenarios under `resources/*`: sheet with
candidates, with none, `None` layout, `Unsupported`, Done, each Skill row state, the dialog, and
an error. Keyboard: the sheet's radio group, Esc to cancel, focus returns to More actions. Run
the ui-ux-review audit on every captured state.

## Phase 5: documents

the research basis above, dated, as comments in the harness specs
(`crates/harnesses/src/spec/builtin/*.toml`) beside the other per-harness facts,
architecture.md (the ownership-model sentence that says Skills are copied once into a team
marketplace, and the Organisation library bullet if publishing changed it), vision.md (remove **(planned)**
from what shipped), glossary.md (**Publication**, **Bundle layout**), and this plan's Status.

## Ground rules

- No git writes, ever. No network: publishing writes a local clone only.
- Every write is planned and checked before the first one; a failed check writes nothing.
- Only the Skill's own folder is ever replaced or emptied; catalogs and manifests are appended to
  or have `version` set, never rewritten otherwise, and a catalog that is not a JSON object is
  refused.
- Tests assert exact files and bytes, use temporary folders, and never wait in real time
  (docs/testing.md). Finish with `cargo xtask verify --changed`, plus
  `cargo build --workspace`.

## Enterprise later (not built)

The direction is in [vision.md](../vision.md), Longer term: one Kitling service, run by Kitling or
self-hosted, holds the control plane (who gets which versions, policy, approval, revocation,
audit), and each organisation chooses where its skills live: its own git hosting (**bring your
own git**, where these marketplaces are the content), a **Kitling-hosted** content store, or a
**self-hosted** service. Approval belongs to the service in every option; a merged pull request
is one way to approve. Organisation skills never travel through a person's end-to-end encrypted
sync: each device fetches them from the organisation's source.

Nothing here is built, and this plan adds no enterprise code. It keeps four seams open:

1. **Content is identified by digest.** A publication records `files_digest`, and pins carry
   `upstream_digest`, so git, signed archives and a Kitling content store are interchangeable
   ways to fetch it. Never key a publication or a follow on a path or a commit alone.
2. **Each Resource records where it came from.** Publications mark the author's origin, and
   sources mark followed content. Avoid adding assumptions that every Resource is editable or
   deletable by the user: an Org layer would add locked Resources, and an edit would become a
   personal variant.
3. **Policy is applied at one place each.** Publish destinations come only from
   `runtime::marketplace_publish::candidates` and are re-checked in `publish`, so a later policy
   ("org skills publish only to org remotes") filters there. Delivery already gates on File
   approvals; a blocked Resource would be one that is never delivered. A revocation from the
   control plane would remove a Resource with a notice, not as an undoable change.
4. **Approval is recorded by the service, not inferred from git.** Publication state reads git only
   to say "waiting for you to commit". In the bring-your-own-git option a merged pull request
   approves a version only once the service records it; nothing in this plan treats a commit or a
   merge as approval on its own.

## Later

- **Publish the whole Library as a marketplace.** A repository holding every Skill of the user's
  Library in the bundle layout, for people who want to share all of it. Not a way to sync
  devices: that is personal sync. A git-backed Library was considered on 2026-11-23 and dropped,
  because it would make git a requirement for everyone.
- **Fewest copies by default.** Deliver one copy to `~/.agents/skills` for every harness that
  reads it when their rendered bytes match (a planned linked install group), and a separate copy
  only where they differ. Today Pi, Cursor and OpenCode also read `~/.agents/skills`, where Codex's copy
  lives, beside their own folders, so they can see a Skill twice. Needs its own plan.
- **One rendering for every harness.** Check whether each harness accepts a `SKILL.md` carrying
  every harness's fields (`disable-model-invocation`, a Codex `agents/openai.yaml`). If all
  accept it, Skills need no per-harness rendering. Cursor is checked by hand.
- Agents and Commands in a bundle (`agents/`, `commands/`), read natively only by Claude Code and
  Codex; other harnesses get them through Kitling.
- Prompts and Contexts in a marketplace (no harness has a format for them).
- Copy install instructions on the Done step, per harness.
- An OpenCode `index.json` for HTTP installs, and a DeepSeek plugin index.
- Choosing which plugin of a plugin-per-folder marketplace a Skill joins.

## Open questions

None. Decided 2026-11-23:

- **Make it a marketplace** is offered only for an empty folder, or a repository holding nothing
  but `README*`, `LICENSE*`, `.gitignore`, `.github/` and Skills. Any other repository's row is
  disabled with "This repo has other code. To share skills with people working in it, add it as a
  Project instead."
- **The bundle's plugin and marketplace name** is the folder name, checked against reserved and
  look-alike names; the sheet asks for nothing.
- **`.agents/plugins/marketplace.json` is written**, in the same plan as the other catalogs, so
  they never drift through Kitling.
