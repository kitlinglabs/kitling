# Desktop release: the first public release of the Mac app plan

Drafted 2026-11-23. This plan lists everything needed to ship the first public release of the
Kitling desktop app, and the order to do it in. It does not repeat the feature plans; it says
which of their phases ship in the first release, and adds the release work no feature plan owns:
signing, notarization, update trust, database migrations, legal files and the download.

The rule it follows ([personal-sync-plan.md](personal-sync-plan.md), Releasing without the
service): **the desktop app ships on its own.** No part of the first release needs the sync service,
sync or the organisation service.

## Status (2026-11-23)

R3's upgrade framework is built (2026-11-23); nothing else in this plan is. What already
exists, from a survey of the repository:

- **Packaging:** `cargo xtask macos bundle | verify | package` (`xtask/src/commands/macos/`)
  builds `Kitling.app`, a ZIP, a DMG and a dSYM, from `apps/desktop/macos/` (`Info.plist`,
  `Kitling.entitlements`, icons). Minimum macOS 13; bundle id `ai.kitling.desktop`, or `.dev`
  unless `KITLING_BUNDLE_IDENTITY=production`; version from the workspace `Cargo.toml` (`0.1.0`).
- **Signing:** Developer ID signing with the hardened runtime is coded (`macos/bundle.rs`) and
  runs when `KITLING_SIGNING_IDENTITY` is set; the bundled `kitling` CLI is signed too.
- **Release workflow:** `.github/workflows/release.yml` ("Tester Release") builds on a `v*` tag,
  checks the tag against the Cargo version, packages, writes `SHA256SUMS`, keeps the dSYM as a
  90-day artifact and publishes a GitHub Release to the public `kitling/releases` with the
  `RELEASES_TOKEN` secret (a fine-grained token with Contents read and write on that repository
  only; changed 2026-11-25). It builds **unsigned** (`KITLING_SKIP_CODESIGN=1`) and ARM64 only.
- **Updater:** `gpui-updater-pre` with GitHub Releases on `kitling/releases` as the feed
  (`RELEASE_OWNER`/`RELEASE_REPOSITORY` in `apps/desktop/src/infrastructure/releases.rs`, set
  2026-11-25; a test holds them to the repository `release.yml` publishes to), choosing an asset
  containing `macos` and `.dmg` and checking it against `SHA256SUMS` (`Verification::Checksum`
  in `crates/desktop-app/src/updater.rs`). Settings names a failure by phase and cause: an
  unreachable feed, a missing download, rate limiting, a release that can't be installed on this
  Mac, failed verification, a failed install, or the connection. Tester builds made before
  2026-11-25 read `adamthewilliam/comfyai` and never see a new release; testers reinstall once.
- **CLI:** shipped inside the app at `Kitling.app/Contents/Helpers/kitling` and linked to
  `/usr/local/bin/kitling` from Settings.
- **Sign-in:** against `https://kitling.app/api/auth/…` (`DEFAULT_ACCOUNT_API_BASE` in
  `hosted_account.rs`), served by the Kitling service.
- **Logs:** local only (`~/Library/Logs/Kitling`, [observability.md](observability.md)); no crash
  reporting or telemetry.

What is missing for a public release:

- **Notarization:** not implemented; `notarytool` and `stapler` appear only in comments and in
  README.md's "Release signing" steps. Unsigned, unnotarized builds are blocked by Gatekeeper.
- **Update trust:** downloads are verified by checksum only, from the same release that serves
  them. Both the versioned DMG and the `Kitling-macos-<arch>.dmg` copy match the asset filter.
- **Release fixture:** the upgrade framework (R3) is built, but there is no Library from a
  released build to test it against until the first tag.
- **Names:** the tester install script and the website's download link point at
  `github.com/kitling/releases` (2026-11-25), which must exist and be public before the next tag
  (R0); the website's repository link points at the private `github.com/kitlinglabs/kitling`, to
  be confirmed before launch. Tester builds before 2026-11-25 sign in at `kitling.com`, which
  does not serve sign-in.
- **Legal:** `Cargo.toml` says MIT, but there is no `LICENSE` file, no third-party notices, and no
  privacy note on the website.
- **Product work** this plan schedules: the marketplace publishing plan and sync Phase 1.

## Decisions

Proposed 2026-11-23. The ones marked **(you)** need an answer before Phase R1 can finish.

1. **Scope of the first release:** everything built today, plus
   [marketplace-publishing-plan.md](marketplace-publishing-plan.md) Phases 0–5, plus
   [personal-sync-plan.md](personal-sync-plan.md) Phase 1 (Export Library and Import Library).
   Sync Phases 2–6 and their service, the "fewest copies" delivery change and the organisation work
   come after.
2. **The cut line**, if time runs short: the release must include the safety fix for today's
   share (no silent marketplace creation in any git repository; marketplace plan Phase 1's
   stricter folder check) and the **Share** menu with **Export a copy**. The rest of publishing
   (publication records, Update it there, Cursor catalogs) may follow in 1.1 without a migration
   problem only if its table lands before the schema freeze (decision 4).
3. **Every release is signed with Developer ID, notarized and stapled**, built in CI. No
   unsigned build is published again.
4. **Schema freeze:** every table the first release needs lands in `schema.sql` in place before
   the first published tag, including `marketplace_publications`. From that tag on,
   `DATABASE_SCHEMA_VERSION` only changes through a numbered migration, and CLAUDE.md's
   "Library database" rule switches to migrations the same day.
5. **Update trust:** `SHA256SUMS` and the assets are signed with minisign, the public key is in
   the app, and the updater uses `Verification::Strict`. Only one DMG name matches the updater's
   filter.
6. **No crash reporting or telemetry in the first release.** Logs stay local, as
   observability.md says; the dSYM is kept for symbolicating reports people send.
7. **Public name: Kitling; production domain `kitling.app`** (decided 2026-11-23). The website,
   sign-in and the future sync service all live at `kitling.app`. Released desktops sign in at
   `https://kitling.app/api/auth/…`, an address that can never change afterwards without a
   redirect. `DEFAULT_ACCOUNT_API_BASE` in `apps/desktop/src/infrastructure/hosted_account.rs`
   is `https://kitling.app` (changed 2026-11-25), and so is the website's `siteUrl`. Tester builds
   that call `kitling.com` keep working only if that domain redirects to `kitling.app`.
   - **A `kitling` GitHub organisation owns everything** (decided 2026-11-23). Before the release,
     the code repository moves from `adamthewilliam/comfyai` to `kitling/kitling` and stays
     private while open source is undecided. GitHub redirects the old address, but the git
     remote, CI secrets and any links are updated to the new one.
   - **Releases are published from a separate public repository, `kitling/releases`**, holding
     only release files. The updater reads GitHub Releases, which public users cannot reach on a
     private repository; a separate repository works whether or not the code is ever opened.
     `RELEASE_OWNER = "kitling"` and `RELEASE_REPOSITORY = "releases"` in `releases.rs` are fixed
     in every released app from then on.
   - **Open source is undecided (you, later).** Until it is decided, nothing claims a licence the
     code does not have: `license = "MIT"` in `Cargo.toml` and `licenseName = "MIT"` on the
     website are removed or made neutral in R4. Opening the code later stays possible; if it
     happens, the source-available Functional Source License (Apache 2.0 after two years) is the
     option to weigh against MIT.
8. **ARM64 only** (decided 2026-11-23), as the release workflow builds today; no Intel or
   universal build. The website's download button says it needs a Mac with Apple silicon.

## Phases

Two tracks run side by side: release engineering (R1, R3) touches CI, the xtask, the updater and
the website; product work (R2) touches the desktop crates. Code-changing agents run one after
another in this tree (CLAUDE.md), never in parallel worktrees.

### R0: decisions

Create the `kitling` organisation, move the code repository to `kitling/kitling`, and create the
public `kitling/releases`. Confirm the scope and cut line (decisions 1 and 2).

### R1: signing, notarization and update trust

1. **CI signing:** import a Developer ID Application certificate from CI secrets into a temporary
   keychain; build with `KITLING_SIGNING_IDENTITY` and `KITLING_BUNDLE_IDENTITY=production`;
   remove `KITLING_SKIP_CODESIGN=1` from `release.yml`.
2. **Notarization:** add `cargo xtask macos notarize` (or a step in `package`) that runs
   `xcrun notarytool submit --wait` with App Store Connect API credentials from CI secrets, then
   `xcrun stapler staple`, before checksums are computed. A local run without credentials says
   so and stops.
3. **Verification in CI:** after stapling, `spctl --assess --type open --context
   context:primary-signature` on the DMG and `codesign --verify --deep --strict` on the app must
   pass, or the release fails.
4. **Update trust:** sign `SHA256SUMS` and the assets with minisign in CI; embed the public key;
   switch `updater.rs` to `Verification::Strict`. Publish one DMG name the updater matches
   (`Kitling-<version>-macos-<arch>.dmg`) and give the "latest" copy a name it does not match,
   or drop it and link the website to the release page.
5. **Names:** publishing to `kitling/releases` from `release.yml` (the `RELEASES_TOKEN` secret),
   `RELEASE_OWNER` and `RELEASE_REPOSITORY` in `releases.rs`, the website's download link and the
   tester install script are done (2026-11-25); set `DEFAULT_ACCOUNT_API_BASE` to
   `https://kitling.app`; set the website's address and repository link; route
   `kitling.app` (and `kitling.app/api/*` for sign-in) to the website; redirect
   `kitling.com` if it is kept. The desktop's sign-in tests run against `kitling.app` staging.
6. **Tests:** the updater's existing sandboxed source (`SandboxedSource`) covers choosing the one
   matching asset and refusing a bad signature; no test reaches the network.

### R2: product work

In this order, each finished with `cargo xtask verify --changed`:

1. **Marketplace Phase 0** (no code): the harness checks, including Cursor by hand.
2. **Sync Phase 1:** Export Library and Import Library in Settings, on the welcome screen
   ("Import a Library file") and in the CLI, with followed sources and Pins in the package.
3. **Marketplace Phases 1–4:** the one-repository layout and the stricter folder check; reading
   Cursor catalogs and `"./"` sources; publication records and the self-follow rule; the
   **Share** sheet with **Export a copy**, the marketplace sheet, the Marketplace row and
   dialogs. The `marketplace_publications` table lands here, before the freeze.
4. **Marketplace Phase 5 and sync Phase 1's documents.**

Nothing in R2 calls the sync service. The desktop shows no Sync section in this release.

### R3: the migration framework and the schema freeze

Built 2026-11-23 except the first fixture, which comes with R5. The freeze started early, on
2026-11-30 (item 4).

1. **Upgrades on open** (built): `crates/storage/src/library_store/migrations.rs`. A Library
   from a released version older than this build (`FIRST_RELEASED_SCHEMA_VERSION` = 31 onward)
   runs one `MIGRATIONS` step per version, all in one IMMEDIATE transaction, so it is either
   fully upgraded or left as it was. Foreign keys are off during the steps (so a step can
   rebuild a table) and `PRAGMA foreign_key_check` runs before commit. The database is first
   copied to `workspace.before-upgrade.db`. A newer, pre-release (below 31) or unknown version
   still fails closed with `unsupported_schema_version`; opening never downgrades. A
   compile-time check fails the build if `DATABASE_SCHEMA_VERSION` moves without a step.
   The first step, 31 → 32, was added on 2026-11-30.
2. **Release fixtures** (harness built): each published release adds a Library it created to
   `crates/storage/tests/fixtures/libraries/` (the README there says how). A test opens every
   fixture with the current build, checks its Resources and Revisions survive, and compares its
   schema with a new Library's. The first fixture is made from the first published tag (R5).
3. **Portable packages** (built): a version-5 Library file still imports into version 6; a newer
   one is refused with a plain message.
4. **Freeze** (started 2026-11-30, ahead of the first tag, so Libraries already made by version
   31 builds stay supported): `schema.sql` never changes in place. Every change bumps
   `DATABASE_SCHEMA_VERSION` and adds a step that starts from the frozen previous version. Version
   31 is kept as `crates/storage/tests/fixtures/schemas/v31.sql`, which the upgrade tests build
   from until the first release fixture exists. CLAUDE.md and architecture.md describe the rule.

### R4: legal and the website

1. Licence statements match decision 7: while open source is undecided, remove `license = "MIT"`
   from `Cargo.toml` (or set `publish = false` with no licence claim) and the website's MIT
   line, and ship an end-user licence in the app instead. If the code is opened, add the chosen
   `LICENSE` at the root and in the app.
2. Third-party notices generated from the dependency tree (for example `cargo about`, within the
   licences `deny.toml` allows), shipped in the app (Settings › About › Acknowledgements) and in
   the repository.
3. The website, planned with the website: a privacy note (Kitling keeps your Library on your
   Mac, logs stay local, sign-in is optional, and nothing else is sent), and a download button
   that points at the published DMG.

### R5: quiet release

There is no release-candidate tag. The first build is a normal release that nobody is pointed
at until it has passed the checks below. Every installed copy keeps the feed address, sign-in
address and update key it shipped with, so **all of R1 is finished before the first tag**.

1. `cargo xtask verify --full` passes in CI.
2. Bump the workspace version and tag `v<version>`. The release workflow builds, signs,
   notarizes and publishes it to `kitling/releases`. The website's download link does not
   change yet.
3. The schema freeze (R3.4) starts at this tag, and CLAUDE.md's "Library database" rule
   switches to migrations the same day. Make the first release fixture (R3.2) from this build.
4. Manual checks on a Mac that has never run Kitling, using the DMG downloaded from the
   release, written down with the date:
   - the DMG opens without a Gatekeeper warning, and the app opens from `/Applications`;
   - first start adopts skills from each installed harness and delivers to each;
   - Share → Export a copy, Export Library, and Import Library into a new Library;
   - publishing to a test marketplace repository, and following it from a second Library;
   - Settings links the `kitling` CLI, and `kitling` runs from a terminal;
   - signing in and out works against the production sign-in address, and the app works with the
     network off.
5. Tag the next patch version (`v<version+0.0.1>`) with any small change, and update to it
   through the app's updater from the build in step 2. The updater must find, verify and
   install it.
6. If any check fails, fix it, tag the next patch version and repeat from step 4. Nobody outside
   has been pointed at the broken build.

### R6: announce

Once a build has passed R5 and has updated to the one after it, switch the website's download
link to the release (R4.3) and announce it.

## After the first release

In order, each in its own plan: sync Phases 2–3 behind the off switch, then the sync service and sync
Phases 4–6 ([personal-sync-plan.md](personal-sync-plan.md)); the "fewest copies" delivery change
and the one-rendering check (marketplace plan, Later); the organisation work
([vision.md](../vision.md), Longer term). Every schema change from here is a numbered migration
with a fixture test.

## Other plans to settle before the first tag

These belong to other plans; this plan only needs their answer by R5:

- [mcp-agent-ux-plan.md](mcp-agent-ux-plan.md): its tool surface "may break" before the first
  release; any breaking change must land before R5.
- [evals-plan.md](evals-plan.md): which of its not-yet-built parts, if any, are in the first
  release.
- [native-release-test-plan.md](native-release-test-plan.md): its Phase 1 (Claude's synced
  skills deleted, description edits not delivered, adopted copies never updated, plugin skill
  uses not counted, the launch-time CPU burst) blocks R5; Phase 2 should land before testers.

## Ground rules

- The release workflow fails rather than publish anything unsigned, unnotarized or unverified.
- No release step reaches the sync service; the first release works with the network off.
- Secrets live only in CI secrets and a temporary keychain that is deleted after the job.
- Tests use the sandboxed update source and fixture Libraries; none reaches the network or the
  real `HOME` (`confined_home`).
