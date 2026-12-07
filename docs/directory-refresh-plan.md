# Directory refresh: the Kitling directory without a release plan

Drafted 2026-12-06. Today the Kitling directory (Discover's Popular list, and the website's
`/skills` pages) is one file, `crates/runtime/catalog/kitling-directory.json`, compiled into the
app. A new listing reaches people only with a desktop release, and the website only after
`bun run sync:kitling` and a deploy. This plan has the app fetch a signed directory from
kitling.app, keeping the bundled file as a snapshot for first launch and offline use.

The directory is built and published by the Kitling service (the private `cloud` repository, its
`docs/directory-publishing-plan.md`). This document holds only what the desktop relies on: the
contract below, and the desktop's own work.

## Status (2026-12-06)

Not started. `scripts/refresh-directory.py` still builds the bundled file; `LISTED` (always
listed, not as a maker) was added to it on 2026-12-06 for `janestreet/agent_skills`.

## Decisions

- **One published file.** The app and the website read the same signed directory. Neither keeps
  its own list.
- **Snapshot kept.** Every release still bundles a directory, so a first launch with no network
  shows Popular. It is the floor: a saved or fetched directory is used only when newer.
- **Signed, with its own keys.** The directory is published by an automated job, so it cannot use
  the picks' keys, which never leave offline storage (`PRODUCTION_CATALOG_KEYS`). It gets a
  primary key (held by the publishing job) and an offline backup. A stolen directory key can
  change what is listed, never what is installed: every install still goes through the install
  preview.
- **Search stays local.** The app downloads the whole file; nothing typed leaves the Mac. The
  request carries no credentials, cookies, or identifiers.
- **Public by design.** Anyone can download the file. It holds only public GitHub and skills.sh
  facts; never put anything in it that could not go on the website.
- **Checked every 6 hours at most** (decided 2026-12-06): when Discover opens and the last check
  is older than that, and in the daily pass. The service publishes once a day, so a new listing
  reaches the app the same day.

## Contract

- **URL:** `https://kitling.app/api/v1/directory`. HTTPS only, no redirects (the existing
  `HttpsTransport`). The `v1` changes only with an incompatible envelope; the service keeps
  serving `v1` while released apps read it.
- **Conditional requests:** the server sends an `ETag`; the app sends `If-None-Match` and treats
  `304` as Unchanged.
- **Envelope:** the catalog's envelope shape with its own format string, so a signature over one
  never verifies as the other:

  ```json
  {"format":"kitling-directory-signed/1","payload":"<directory JSON>","signature":"<hex>"}
  ```

  The signature is Ed25519 over `format`, a newline, then the payload bytes (the catalog's
  `signed_message`, with the format as a parameter). Hex, 64 bytes.
- **Payload:** today's `kitling-directory/1` file plus `"sequence": <u64>`, which only grows.
  Unknown fields are ignored, so the service can add fields without a release.
- **Size cap:** 2 MiB for the envelope (`MAX_DIRECTORY_BYTES`). Today's file is 366 KB.
- **Acceptance:** under the cap, signed by either built-in directory key, the payload parses, and
  `sequence` is above every sequence this machine accepted (a high-water mark saved beside the
  copy, as for the catalog). Anything else is ignored and the current directory stays.

## Phase 1: domain

1. `crates/domain/src/sources/catalog.rs`: `signed_message(format, payload)`; split the envelope
   check out of `verify_catalog` into `verify_envelope(bytes, format, max_bytes, keys) ->
   Result<String, CatalogError>` (the payload). `verify_catalog` and `sign_catalog` keep their
   behaviour and tests.
2. Add `sign_envelope(format, payload, seed)` for tests and the snapshot task. No production
   private key is ever stored in this repository.
3. Tests: a directory envelope fails as a catalog and the reverse; a tampered payload fails; the
   backup key verifies.

## Phase 2: runtime

1. `crates/runtime/src/discovery.rs`:
   - `DIRECTORY_URL`, `PRODUCTION_DIRECTORY_KEYS` (placeholders until the keys exist, like
     `PRODUCTION_CATALOG_KEYS`), `MAX_DIRECTORY_BYTES`, `DIRECTORY_ENVELOPE_FORMAT`.
   - `parse_directory` reads `sequence` (default 0 for the old unsigned file during the switch).
   - `KitlingDirectory { open, current, refresh }`, shaped like `KitlingCatalog`: open the
     bundled snapshot and the saved copy (`<data-dir>/catalog/kitling-directory.json`, high-water
     in `<data-dir>/catalog/directory-high-water`), never touching the network; `refresh` returns
     `Updated`, `Unchanged` or `Ignored`, and saves only what it accepts.
   - `bundled_directory()` stays for code that needs only the snapshot, and reads the envelope.
2. `CatalogTransport::open` gains an optional `If-None-Match` and returns the `ETag` (or a sibling
   method, if that reads better at the call sites). The ETag is saved beside the copy.
3. `release_problems` also refuses a placeholder directory URL or missing directory keys.
4. Tests through the fake transport: offline open, newer accepted and saved, older and equal
   ignored, bad signature ignored, over the cap ignored unread, `304` is Unchanged, a damaged
   saved copy falls back to the snapshot, the high-water mark survives a deleted copy.

## Phase 3: desktop

1. `crates/desktop-app/src/catalog.rs`: `CatalogService` holds one `KitlingDirectory` per data
   folder beside the catalog, with `directory(data_root)` and `refresh_directory(data_root)`.
2. `discover_controller.rs`: `show_discover` reads `service.directory(...)` instead of
   `runtime::discovery::bundled_directory()`; `refresh_picks` refreshes the catalog and the
   directory together and hands each result to `DiscoverPicks` (`receive_directory`,
   `receive_refresh`). A failed directory refresh never empties Popular.
3. Refresh when Discover opens and the last check was more than 6 hours ago, and in the daily
   pass (`supervisor/sources.rs`, beside `refresh_catalog`). The time of the last check is saved
   beside the copy (`<data-dir>/catalog/directory-checked`), so restarting the app does not
   trigger a check. A link miss (item 4) ignores the 6 hours.
4. A link from the website that misses (`DiscoverLinkMissed`) forces one directory refresh, then
   retries the link once.
5. `setup_sources_view.rs` reads the current directory, not the snapshot.
6. `verify_faults.rs`: a `refresh_directory` fault. Verify scenarios stay offline and show the
   snapshot, so screenshots change only when the snapshot does.

## Phase 4: retire the script here

1. Delete `scripts/refresh-directory.py` once the service publishes (its lists move with it).
2. Add `cargo xtask directory snapshot`: download `DIRECTORY_URL`, verify it against
   `PRODUCTION_DIRECTORY_KEYS`, write `crates/runtime/catalog/kitling-directory.json`. Add it to
   the release steps in `desktop-release-plan.md`.
3. The website no longer syncs the directory from here except as its own fallback (the service's
   plan).

## Phase 5: documents

1. `architecture.md` (Discovery) and the `discovery.rs` module docs: the directory is fetched
   from kitling.app, signed, with the bundled snapshot as the floor; search stays local.
2. `glossary.md`, **Kitling directory**: "shipped with each release" becomes "published by
   Kitling and refreshed by the app; each release bundles a snapshot".
3. The privacy note (`website-release-plan.md` in the service repository) names this request.

## Ground rules

- Nothing typed in Discover is sent. The request has no credentials, cookies, or identifiers.
- A refresh never blanks or shrinks what is shown on failure.
- Every text field stays remote text: sanitised for display, lookalike flags computed here.
- Tests never reach the network.

## Open questions

- Whether to show "Updated <date>" from the payload's `collected` in Popular.
