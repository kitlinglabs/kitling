# Personal sync: one Library across a person's devices plan

Drafted 2026-11-23; security model added 2026-11-25. A Kitling account adds sync between the
user's own devices. Every device keeps its own complete Library and works offline; the Kitling
service is an end-to-end encrypted mailbox and backup between them, so Kitling cannot read the
user's skills, names or usage. A new, empty device signs in, is approved, and gets the whole
Library, history included. People without an account can move a Library to another device once
with **Export Library** and **Import Library**.

Sync is not sharing. It never reaches another person: sharing goes through marketplaces
([marketplace-publishing-plan.md](marketplace-publishing-plan.md)) and, later, an organisation's
library ([vision.md](../vision.md), Longer term). Git is never part of sync.

## Status (2026-11-25)

Phase 1 (the one-time move) is built; nothing of sync is. What exists:

- **Export Library and Import Library** (Phase 1, built 2026-11-23). Settings › General › Library
  has a **Move to another Mac** row with **Export Library** (a save panel) and **Import
  Library…** (an open panel); the first Setup step offers **Import a Library file** on a first
  run, above the harness note, with a line saying where the file comes from (Settings › General
  › Export Library on the other Mac); once an import succeeds, only its status line stays. The
  CLI has `kitling library export <file>` and `kitling library import <file>`. Both run
  `LibraryMutation::ExportPortablePackage` / `ImportPortablePackage`
  (`crates/library-backend/src/library_file.rs`, `crates/storage/src/authoring/library_transfer.rs`).
  - The **Library file** (`.kitling-library`) is a gzipped tar of one portable package folder.
    It is read with the Kitling picks archive rules (`harnesses::upstream_archive::read_library_archive`):
    a link, special file, `..` or absolute path, or oversized entry refuses the whole file, and
    nothing is written.
  - **Package version 6** carries every Resource's current bundle, every published Revision with
    its bytes and origin, each Resource's head, every source with its Pin, members and baselines,
    and the followed marketplaces. Version-5 packages still import (each Resource starts a new
    history); a newer version is refused ("This Library file was made by a newer version of
    Kitling…"). Older Revisions whose provenance holds an absolute path are sealed again with the
    portable form (`without_machine_paths` in
    `crates/storage/src/library_store/portable_history.rs`), so the file names no machine.
    Targets, receipts, Projects, approvals, Project trust, usage, eval runs, update checks, paths
    and secrets stay behind. Portable settings are not carried yet.
  - Import goes only into a Library with no Resources and no sources, in one authoring
    transaction ("This Library already has skills. Import into a new Library."). Imported sources
    have no update check, so the next automatic pass fetches them; an offline check is retried on
    the next hourly pass and never fails the import.
- **Account sign-in:** Settings › Account signs in through the system browser with OAuth 2.0
  authorization code, PKCE (S256) and a `127.0.0.1` loopback redirect (RFC 8252)
  (`apps/desktop/src/infrastructure/hosted_account.rs`, `crates/desktop-app/src/account*.rs`).
  Access tokens last an hour; refresh tokens last 30 days and are single-use. The bearer token is
  kept in the login keychain (`keychain_credentials.rs`, `set_generic_password`). A guest identity
  is possible (`HostedIdentity.is_anonymous`). Nothing uses the account for data yet.
- **Revisions:** identity (`RevisionHashV1`, `crates/domain/src/library/revision.rs`) covers the
  content, provenance, `createdAt`, the writing device's `deviceId` and the parents. Deletes are
  tombstone Revisions. Origins `RevisionOrigin::ReceivedFromSync` and `RevisionOrigin::Merged`
  exist; only history labels use them.
- **Three-way comparison:** `domain::three_way` (`plan_three_way`, `resolve_three_way`) compares a
  baseline with two file lists, today for upstream sources.
- **No sync storage.** The sync tables of schema v11–v19 (scope bindings, outbox, cursors,
  applied operations, conflicts) were removed on 2026-11-21 (`545fbf72`).
- **No sync service** anywhere in this repository, and no cryptography beyond `ring`'s SHA-256.

## Decisions

### Product (2026-11-23)

- **Usage and eval results sync too.** Each device's Usage and eval results become records
  tagged with the device that observed them, so the Usage and Evals pages can show every
  device's numbers. Eval transcripts stay on the device that ran them
  ([evals-plan.md](evals-plan.md): transcripts are never synced).
- **The sync service is separate from the desktop,** and the account and sign-in server becomes
  part of it. How the service is built and run is planned with the service;
  [The service](#the-service) is the contract the desktop relies on.
- **The desktop app ships on its own.** Every desktop release works fully without the sync service,
  sync or the organisation service. See
  [Releasing without the service](#releasing-without-the-service).
- **Free account limits:** 3 Macs, 1 GB of encrypted storage (every version included), 50 MiB for
  one Revision's files (the existing bundle limit), 120 requests a minute per device, and the
  server copy kept for 12 months after the last device synced, with an email at 11 months. A paid
  plan will come later and raise devices and storage.
- **Version history is never trimmed automatically.** When storage is full, sync pauses ("Sync
  paused: storage full"), new changes wait on the Mac, and nothing is deleted until the user
  chooses **Free up space**, which removes the whole history of deleted Resources from the server
  copy, those deleted longest ago first (a version is stored as a change against its parent, so a
  history is removed whole or not at all); every Mac keeps its own. A fourth Mac is refused: the
  approving Mac says "This account is on 3 Macs. Remove one to add MacBook Air." and lists the
  Macs to remove (wireframe Y8). A Revision over 50 MiB stays on the Mac and its row says "Too
  large to sync".
- **macOS only for now.**
- **A Kitling account is required for sync, and for nothing else.** Without one, the Library,
  delivery, edits, undo and Export Library work exactly as today.
- **Each device has a complete Library.** The service is a mailbox and backup, never where the
  Library lives. Signing out, or the service going away, leaves every device with everything it
  has.
- **Sync carries only what cannot be fetched again** (see [What syncs](#what-syncs)). Followed
  and organisation content are fetched again on each device from their source.
- **Conflicts become merged Revisions.** Two Macs that changed one Resource offline show
  "Changed on two Macs" on it; the user keeps one, and the other stays in its history.
- **Deletes sync** as a tombstone Revision, so the Resource can be restored on any device.
- **Git is never involved**, and no git word appears on any sync screen.

### Security and privacy (2026-11-25)

- **The service is untrusted for content.** It stores ciphertext, and every guarantee in
  [Threat model](#threat-model) holds even if the service, its database or its operator is
  hostile. The service is trusted only to stay available.
- **One fixed cryptographic suite, versioned** (`kitling-sync-v1`), built from standard
  constructions and audited Rust crates. No home-made primitives, no options, no negotiation. A
  later suite is a new version, and every record names its version.
- **Every record is encrypted and signed on the device.** Encryption hides it from the service;
  the signature proves which of the user's Macs wrote it.
- **The device list is end-to-end protected.** Only a Mac already on it, or the recovery key, can
  add a Mac. The service and someone who takes over the account cannot.
- **The recovery key is shown once and never stored.** It can be replaced, never shown again.
- **Sync needs a full account with a verified email.** A guest account is upgraded first.
- **Turning on sync makes old history portable once** (see
  [Old Revisions with machine paths](#old-revisions-with-machine-paths)). This changes
  architecture.md's "never rewritten" rule for that one case.
- **Synced content never skips approval.** File approvals, declines and Project trust stay
  machine-local, so an executable file or tool permission that arrives by sync waits for approval
  on each Mac, like any other new content.

## What syncs

| Item | Syncs | Notes |
|---|---|---|
| Revisions of Skills, Agents, Commands, Instructions, Prompts, Contexts | ✅ | The point of sync |
| Heads (the current Revision of each Resource), including tombstones | ✅ | |
| Which harnesses each Resource goes to | ✅ | By harness id, never by folder path |
| Follow list, followed marketplaces, Pins | ✅ | Content is fetched again from the source |
| Plugin name and other portable settings | ✅ | Each setting is classified portable or machine-local when added |
| Usage (which Resources each harness offered, and when) | ✅ | One record per device per day |
| Eval runs, arms, trials' results and checks | ✅ | Tagged with the device that ran them |
| File approvals, declines, Project trust | ❌ | Machine-local: each device asks again |
| Eval transcripts | ❌ | Large and private; stay on the device that ran them |
| Drafts, attempts, Targets, receipts, paths, secrets, transcripts, capsules, native caches | ❌ | Machine-local |
| Known members of a source (`upstream_known_members`) | ❌ | Recorded by the first check on each device, as Import Library does |
| Keys | ❌ | Never leave a device except wrapped to another device or to the recovery key |

## Threat model

What each party can and cannot do once the plan is built. Every "cannot" has a test.

| Who | Can | Cannot |
|---|---|---|
| **The Kitling service**, or anyone who breaches it | See the account's email, how many Macs it has, when each Mac connects and from which IP, and the padded size and time of each record. Delay, withhold or delete records, or refuse service. | Read any name, file, setting, usage or eval result. Change or forge a record. Move a head backwards. Add a Mac or learn any key. |
| **Someone who takes over the Kitling account** (has its password, has no Mac and no recovery key) | What the service can see. Ask to add a Mac, which a Mac must approve. Ask to delete the server copy, which waits 7 days and is shown on every Mac. | Read anything. Add a Mac. Remove a Mac from the device list. |
| **A removed Mac** | Keep everything it had when it was removed. | Read anything written after it was removed. Send anything other Macs accept. |
| **A Mac on the account that is compromised** | Everything the user can: read the Library and change it on every Mac. Removing that Mac stops it. | Approve executable files, tool permissions or Project trust on another Mac. |
| **Someone who has the recovery key** and signs in to the account | Everything a Mac can. | — |
| **The network** | See that a Mac talks to `kitling.app` (TLS). | Anything else. |

Out of scope, guarded elsewhere:

- **A tampered Kitling app** sees everything in plaintext. Release signing, notarization and
  signed updates ([desktop-release-plan.md](desktop-release-plan.md), R1) are its guard.
- **The Library on disk** stays unencrypted, as today; FileVault protects it at rest.
- **No forward secrecy.** A thief with a Mac's keys and a copy of the server's records can read
  past records. Removing the Mac and replacing the key protects everything after.
- **Withholding the newest records** is noticed only when a later record from the same Mac
  arrives (a gap), or from "Synced yesterday" times in Settings › Sync › Macs.

## Records and encryption

### Records

Everything a device sends is a **record**. Its kind and contents are inside the encryption; the
service sees only the outer header.

| Record | Holds |
|---|---|
| `Revision` | One version: its metadata, its full file list (path, digest, size, mode), parents, the sender's origin, and the bytes of only the files that changed since its first parent (see [Version records](#version-records)) |
| `Head` | Resource id and its head Revision id (a tombstone when deleted) |
| `Delivery` | Resource id and the harness ids it goes to |
| `Follow` | One source or marketplace, its Pin, and the members followed |
| `Setting` | One portable setting |
| `UsageDay` | One device's Usage for one day: harness, session start times, the Resources offered |
| `EvalRun` | One eval run's results: Resource, Revision, arms, trial outcomes and checks, the device; no transcript |
| `Clear` | Clear history (Usage) or Clear eval results, for every device |
| `Devices` | The device list: each Mac's id, name, public keys and who added it; removed Macs with their last counter; the recovery public key |

`Delivery`, `Follow` and `Setting` are last-writer-wins per key in the service's order, so every
Mac reaches the same result.

### Version records

A `Revision` record describes a whole snapshot but carries only what changed, as a git push sends
only the objects a commit adds (decided 2026-11-25):

- **The first version** of a Resource carries all its files.
- **Every later version** carries its metadata, its full file list, and the bytes of only the files
  that are new or changed against its first parent (same path, different digest, or a new path).
  Unchanged files are named by path and digest only.
- **The receiving Mac** takes unchanged files from the parent it already holds in `revisions/`
  (parents are always sent and applied before their children), checks every file digest, the
  bundle digest and the Revision id with `domain`, and writes the version in one authoring
  transaction. A version whose parent has not arrived waits in `sync_pending`.
- **A merge** is encoded against its first parent; files that came from its second parent travel
  in the record.
- **Every record id is random.** Nothing is addressed by content, so the service cannot match
  content across records, Resources or accounts.
- **What it gives up:** a file shared by two different Resources is sent twice, and a changed file
  is sent whole (no chunking inside a file, at most 10 MiB per file).

**Why** (measured 2026-11-25 on two real Libraries of 150 Resources, with 183 and 370 versions,
sealed and padded as above): this design stored 3.8 and 4.6 MiB in 333 and 520 objects, and a
median edit sent 2 KiB (8 KiB at p95). One record per file stored about the same but needed 1,427
and 1,629 objects and dependencies between them. One record per whole version stored 14.2 MiB for
the longer history and sent 256 KiB for one edit in twenty. The skills had a median size of 7.7
KiB and two files; the largest had 321 files and 1.4 MiB; no file was over 237 KiB, so splitting
out large files would change nothing.

**Inside the encryption,** every record is:

```text
kind (1 byte) · flags (1 byte; bit 0: compressed) · body length (4 bytes) · body · zero padding
```

The body is zstd-compressed when that is smaller. A `Revision` body is its metadata as JSON (the
existing `ResourceRevision` and `RevisionOrigin` types, plus the offset and length of each
changed file), followed by the changed files' bytes back to back. Other kinds are JSON of the
existing types where one exists (`PortableSource`, `PortableMarketplace`). Phase 0 fixes the exact
encoding with test vectors.

### Cryptography (`kitling-sync-v1`)

| Use | Construction |
|---|---|
| Record contents | XChaCha20-Poly1305, a 256-bit record key, a random 192-bit nonce |
| Record sender | Ed25519 signature by the sending Mac over the header and the ciphertext |
| Record key per Library key version | HKDF-SHA256 from the Library key |
| Record id | 128 random bits |
| Key ring to a Mac | HPKE (RFC 9180) base mode: DHKEM(X25519, HKDF-SHA256), HKDF-SHA256, ChaCha20-Poly1305 |
| Recovery key | 12 words from the BIP-39 English list (128 bits, with its checksum). HKDF-SHA256 derives a recovery X25519 key (the key ring is wrapped to it) and a recovery Ed25519 key (it can sign the device list) |
| Adding a Mac | A short authentication string: the new Mac commits to an ephemeral X25519 key before it sees the other's; both derive 6 digits with HKDF from the shared secret and both public keys. The new Mac shows them, the user types them on the approving Mac, and it adds the Mac only if they equal its own |
| Requests to the service | The OAuth access token, plus an Ed25519 signature by the Mac over method, path, body digest and time |
| Padding | Plaintext padded to the next size bucket: powers of two up to 1 MiB, then whole MiB |

Phase 0 picks the crates (RustCrypto `chacha20poly1305`, `hkdf`, `sha2`; `zstd`;
`ed25519-dalek`, `x25519-dalek`; an RFC 9180 HPKE crate; a BIP-39 word list) by audit status, and
pins test vectors. `ring` stays for the existing digests.

### The envelope

```text
header  = format version · suite · key version · record id · sender device id · sender counter
AAD     = "kitling-sync-v1" · account id · header
body    = XChaCha20-Poly1305(record key, nonce, padded record, AAD)
record  = header · nonce · body · Ed25519(sender signing key, AAD · nonce · body)
```

- **Binding:** the AAD ties a ciphertext to its account, record id, key version and sender, so
  the service cannot move it to another id, account or sender.
- **Sender counter:** each Mac numbers its records 1, 2, 3…. A receiving Mac refuses a counter it
  has already applied, and a gap means a record is missing ("Waiting for changes from MacBook
  Air").
- **On receipt, in order:** check the sender is on the device list and, if removed, that the
  counter is at or below its last counter; check the key version is one the sender may use; check
  the signature; decrypt; decode with bounded, strict decoders (`deny_unknown_fields`, the
  Library file's path rules: no link, `..`, absolute path or oversized entry); rebuild a version's
  unchanged files from its parent; recompute every file digest and the Revision id with `domain`.
  Any failure refuses that record, logs its id and kind, and never writes.

### What the service sees

The account (id and email), each Mac's id, public keys and last-seen time, each record's id,
sequence number, sender, padded size and arrival time, and the IP address of each request. Never
a name, a digest, a file, a record kind, a device name or a usage number.

## Device identity

A **device** is one Mac's sync key pair, not its hardware and not its Library.

- **Sync device id:** the first 16 bytes of SHA-256 of the Mac's Ed25519 public key, in hex.
  The service cannot pair an id with someone else's key, and nothing about the hardware is in it.
- **Not the Library's `device_id`.** That id (`device-<uuid>`, made with the Library database in
  `crates/storage/src/library_store/schema.rs`) is copied with the database by Migration
  Assistant, Time Machine or a copied folder, so two Macs could share it. It stays what it is
  today: a field of Revision identity, carried only inside encrypted records.
- **A copied Library is a new Mac.** Sync keys are Keychain items marked this-device-only, which
  a backup or a migration never moves. A Library that says sync is on but finds no keys in this
  Mac's Keychain stops syncing and says "This Library was copied from another Mac. Sync is off
  here." in Settings › Sync, with **Add this Mac** (wireframes Y4, Y5). A reinstalled Mac is a new Mac in the same way;
  its old entry shows "Synced in May" and can be removed.
- **What a Mac tells the others**, inside the encrypted `Devices` record only: its name (the
  Sharing name from System Settings, kept up to date by that Mac), its kind (MacBook, iMac, Mac
  mini, Mac Studio, Mac Pro; mapped on the Mac from the model identifier, which itself is never
  sent), its Kitling version, and when and by what it was added.
- **What the service learns about a Mac:** its sync id, its public keys, when it registered and
  when it last synced. Its requests carry an IP address and the user agent `Kitling Desktop`.
- **Never read:** the serial number, the hardware UUID, network hardware addresses, the macOS
  user name or home folder. Today the app reads none of these (only the verify runner reads the
  chip name, for screenshots).
- **Sign-in sessions** already store each session's IP address and user agent, for account
  security and rate limiting. They leave with the session and are in the privacy policy.

## Keys and devices

- **Device keys:** each Mac has an X25519 key (to receive the key ring) and an Ed25519 key (to
  sign records, the device list and requests). Its id comes from the Ed25519 key (see
  [Device identity](#device-identity)).
- **Library key ring:** every Library key version, created on the first Mac when sync is turned
  on and on each Mac removal. It is stored on the service wrapped with HPKE to each Mac and to the
  recovery key; the service cannot open it.
- **Where keys live:** device keys and the unwrapped key ring live only in the data-protection
  Keychain, this-device-only (`kSecAttrAccessibleAfterFirstUnlockThisDeviceOnly`), never
  synchronizable with iCloud, in the signed app's own access group. They are never in the
  Library database, a log, a crash report or the CLI. The CLI only writes outbox rows; the
  desktop app seals and sends them.
- **Turning on sync** (first Mac): create device keys, the key ring, the recovery key and the
  first `Devices` record (signed by this Mac and listing the recovery public key). Show the
  recovery key once, then ask for two of its words back. Upload every record.
- **Adding a Mac:** the new Mac signs in, registers its public keys and shows a 6-digit code. A
  Mac on the account asks "Add a Mac to sync", quoting the name the new Mac gave, and the user
  types the code there. Typing, rather than comparing two codes, makes the user look at the new
  Mac, so nobody approves by habit. When the code matches and the user confirms with Touch ID or
  the Mac password (LocalAuthentication), the approving Mac signs a new `Devices` record and
  wraps the key ring to the new Mac. The service relays both and learns nothing. Three wrong
  codes cancel the request; a request expires after 10 minutes; at most one is open per account.
- **With the recovery key instead:** the new Mac derives the recovery keys from the words, opens
  the key ring, and signs a `Devices` record that adds itself with the recovery Ed25519 key. Every
  other Mac shows "MacBook Air joined with the recovery key", with **Remove**.
- **Removing a Mac** (Settings › Sync › Macs › **Remove** on its row, with Touch ID or the Mac password): sign
  a `Devices` record that removes it and records its last counter, create a new Library key
  version, and wrap the key ring to the remaining Macs and the recovery key. New records use the
  new version. Every Mac refuses anything from the removed Mac above its last counter, so the old
  key gives it no way back in; a remaining Mac that was offline may still send under the old
  version until it has the new one. The service stops serving the removed Mac. The screen says it
  keeps what it already has.
- **Replacing the recovery key** (Settings › Sync › **Make new key**, with Touch ID
  or the Mac password): new words, shown once; the key ring is wrapped to them, a `Devices` record
  lists the new recovery public key, and the old wrapping is deleted. There is no "show".
- **Turning off sync** on a Mac: remove it as above, then delete its keys from the Keychain. Its
  Library stays exactly as it is.
- **Lost every Mac and the recovery key:** the synced Library cannot be recovered; the recovery
  key screen says so plainly. **Start over** deletes the server copy (after 7 days) and turns on
  sync again from the Mac the user is on.

## Old Revisions with machine paths

Revision identity covers provenance, and Revisions written before portable provenance may hold an
absolute path. Sending them as they are would leak machine paths; resealing them on the fly would
give the sending Mac and the others different ids for one Revision, and history would split.

So turning on sync first makes the local history portable, once, in one authoring transaction:
each Revision whose provenance or origin holds an absolute path is sealed again with
`without_machine_paths` (as Export Library does), its descendants are sealed again with the new
parents, and every row that names a rewritten id (heads, parents, attempts, eval checks) is
updated. After that the Library holds only portable Revisions, and a Library that has never had
an absolute path is unchanged.

## The service

The service is built and run separately from this repository. This section is the contract the
desktop relies on.

**What it serves**, transport-neutral like `kitling.cli/1`:

- **Accounts and sign-in:** the `https://kitling.app/api/auth/…` endpoints the desktop already
  calls (see [Releasing without the service](#releasing-without-the-service)).
- **Capabilities:** whether sync is on, and the suites and record versions accepted.
- **Push** records (idempotent by record id). **Pull** records after a sequence number.
- **Devices:** register, list, remove; one mailbox per Mac for its wrapped key ring and for
  approval messages.
- **Limits** per account (see [Decisions](#decisions)), and deletion of records or the whole
  server copy.

**What the desktop can rely on:**

- **Every request is scoped** to the account of the token and the Mac of the request signature.
  One account can never read, write, list or delete another's records.
- **A sync request needs both** a valid access token and a signature by an active Mac on that
  account, within 5 minutes of the service's clock. A stolen token alone pulls nothing and pushes
  nothing.
- **It never decrypts.** It checks only sizes, rates, the header's format, that the sender id is
  the signing Mac, and idempotency by record id.
- **Its logs** never hold a body, a token, a record id list or an IP address.
- **Deleting** the server copy or the account waits 7 days, is shown on every Mac with
  **Cancel**, and then deletes everything stored for it. Backups may keep it for up to 30 days;
  the privacy policy says so.
- **Free up space** deletes only the record ids a Mac names in a signed request: whole histories
  of deleted Resources, never part of one.
- **Retention:** a server copy no Mac has synced for 12 months is deleted, after an email at 11.

The same service later carries the organisation control plane and content store
([vision.md](../vision.md), Longer term), Kitling-run or self-hosted, with the service's address
kept per account.

## Desktop

### Storage

Added to `crates/storage/src/library_store/schema.sql` in place (no migrations before the first
release). No key or ciphertext is stored here.

- `sync_account`: the account, this Mac's id, the server address, the current key version.
- `sync_outbox`: what waits to be sent, in order, as references to Library rows; sealed only when
  sent. Written in the same authoring transaction as the change, so CLI and agent changes queue
  too.
- `sync_cursor`: the last sequence number received.
- `sync_counters`: for each Mac, the highest counter applied in order, and this Mac's next one.
- `sync_applied`: record ids already applied, so nothing applies twice.
- `sync_pending`: received records waiting for a record they depend on (a `Revision` before its
  parent, a `Head` before its `Revision`).
- `sync_conflict`: Resources changed on two devices and not yet resolved.
- `usage_sessions` and `eval_runs` gain the device that observed them.

### Applying what arrives

The sync worker pulls, applies, then pushes, on launch, when the app comes to the front, after a
local change, and every 15 minutes.

1. A `Revision` record is verified (above) and written through the authoring journal with
   `RevisionOrigin::ReceivedFromSync`, naming the sending Mac.
2. A `Head` record for head `H` against the local head `L`:
   - `H` descends from `L`: move to `H`.
   - `L` descends from `H`, or they are equal: nothing. A replayed old head never moves a head
     back.
   - Both moved: three-way with `plan_three_way`, using their nearest common ancestor as the
     baseline. A file or field changed on one side takes that side; the result is a Revision
     with both parents and `RevisionOrigin::Merged`. A file or field changed differently on both
     sides, an edit against a tombstone, or no single nearest common ancestor makes a
     `sync_conflict` row instead, and the local head stays delivered.
   - Two heads with the same content (same bundle digest and metadata), such as two Macs
     merging the same pair at once: the lower Revision id wins on every Mac, with no new
     Revision, so merges never ping-pong.
3. **Keep this Mac's** or **Keep Studio's** on a conflict writes a Revision with both heads as parents, so every Mac
   fast-forwards to it.
4. Delivery then runs as usual, and new executable files and tool permissions wait for approval
   on this Mac. Sync never writes harness folders itself.

### Screens

Wireframes: [design/sync/wireframes.html](../design/sync/wireframes.html) (ids Y1–Y13), drawn on
the shipped app: `theme.json` tokens, the Settings group and row style, the Setup screens, the
in-app dialog and the decision card on a Resource page. Copy follows the simple, answer-first rule
and DESIGN.md, and says "Mac", never "device".

- **Turn on sync** (Y1–Y3): a Settings › Sync page, shown only when sync is offered, with one
  row and one button, **Turn on sync**, in every state (signed out or on a guest account it signs
  in through the browser first), and a second row saying what syncs. Then one sheet in two steps:
  the recovery key once (Print, no Copy; hidden from screenshots and screen sharing), and two
  words typed back.
- **Settings › Sync, on** (Y4): one status row ("Up to date", "Sending 4 changes", "Offline · 4
  changes waiting", "Waiting for changes from Studio", "Sync paused: storage full", "Signed out",
  "Sync is off on this Mac" for a copied Library, a Mac that joined with the recovery key, a
  pending deletion) with storage used; **Macs** (name, kind, "This Mac" or when it last synced,
  **Remove**); **Recovery key** with **Make new key**; **Stop syncing** with **Turn off sync** and
  **Delete server copy**.
- **Sync needs you** (Y5): a sync mark beside Settings and Help at the foot of the Library
  sidebar, shown only while the user must act (signed out, storage full, a copied Library, a Mac
  that joined with the recovery key, a pending deletion); its tooltip says what, and it opens
  Settings › Sync. Never shown for normal syncing, offline, or a conflict.
- **Adding a Mac:** on the new Mac, Setup's step 1 gains **Sync from another Mac** beside
  **Import a Library file** (Y6), then the code (Y7), the recovery key instead (Y10) and the
  download (Y11), after which Setup carries on. On the approving Mac, a system notification only
  when Kitling isn't the front app, the **Add a Mac to sync** dialog where the code is typed, and
  Touch ID (Y8, Y9).
- **Changed on two Macs** (Y12): the row's mark says so, and the Resource page shows the decision
  card with **Keep this Mac's**, **Keep Studio's** and **Compare**.
- **Confirmations** (Y13): the app's dialog for Remove, Turn off sync, Delete server copy and
  Make new key; red only where data goes away, and Return never confirms a red button.
- No notification for each synced change.

## Adding a device

Sync is a full copy first, then changes. Turning on sync uploads the whole Library once; from
then on each Mac sends only what changed. The server copy is the complete record log, each
version holding only what changed since its parent, so a new Mac never needs another Mac to be
online except to approve it.

- **Upload order:** a Mac pushes a Resource's versions parents first, and a `Revision` before the
  `Head` that names it, so a Mac pulling in sequence order rarely has to hold a record in
  `sync_pending`.
- **Empty device:** after approval (or the recovery key) it pulls from sequence 0: the whole
  Library, with history. Progress is shown in bytes ("48 MB of 120 MB"), the only total the
  service can give before the records are opened. Follows and Pins arrive, and each source is
  fetched again at its Pin, its first check recording known members as Import Library does;
  delivery runs to the harnesses installed on this device. A Resource for a harness that is not
  installed waits until it is.
- **Device that already has harness skills:** after the download it adopts its own harness
  folders, grouping copies by name. A copy that differs from the synced Resource is kept as the
  user's copy, as first start does today.
- **A Mac that is offline during the download** resumes from its cursor; nothing is applied twice
  (`sync_applied`).

## One-time move without an account

Built (Phase 1). Left: carry portable settings in the package (Phase 2, with their
classification). The Library file is not encrypted; the Export Library save panel says so
("Anyone with this file can read your skills").

## Work accounts (later)

A work account signs in through the company's single sign-on and has its own Library; a device
can hold a personal Library and a work Library side by side, and nothing moves between them
except by publishing. Its sync follows the organisation's policy: to the organisation's own
service, to Kitling's, or off. Organisation skills never enter a person's end-to-end encrypted
sync.

## Phases

### Phase 0: security design and a record format spike

This plan's [Threat model](#threat-model) and [Records and encryption](#records-and-encryption)
are the design. Pick the crates; write test vectors for the envelope, the record body, the HPKE
wrap, the recovery key derivation and the short authentication string; seal and open a first
version and a later version against its parent and check both with `domain`; measure a large
Library's records and upload size against the figures in [Version records](#version-records).
Book the external review that gates Phase 4.

### Phase 1: the one-time move

Built 2026-11-23 (see Status).

### Phase 2: the sync engine against a fake service

The storage above, the outbox, applying records, merges and conflicts, tombstones, `Delivery`,
`Follow`, `Setting`, `UsageDay`, `EvalRun` and `Clear` records, settings classified portable or
machine-local and carried in the Library file, and making old history portable. The `eval_runs`
comment in `schema.sql` ("never exported or synced") changes to say results sync and transcripts
do not. `RevisionOrigin::Merged`'s doc covers sync merges, and `ReceivedFromSync` names the
sending device.

Records here are signed and encrypted with fixed test keys through the Phase 0 envelope code, so
the fake service never holds plaintext. Two Libraries in one test exchange records through an
in-process fake service with a fake clock. Tests: an edit on one appears on the other, and its
record carries only the changed files; a version whose parent has not arrived waits, then
applies; offline edits and CLI edits queue and send; the same record twice applies once; edits on
both sides merge, or make a conflict when one file changed on both; two Macs merging at once
converge; a replayed old head changes nothing; a delete restores on the other side; Free up space
removes a deleted Resource's whole history and nothing another Resource needs; a Library with
absolute paths is made portable once and syncs with no path in any record.

### Phase 3: keys and devices

Device keys in the Keychain, the key ring, the recovery key, adding a Mac both ways, removing a
Mac and replacing the key, replacing the recovery key, turning off sync, all against the fake
service. Keychain storage in the data-protection keychain needs the signed app and its access
group ([desktop-release-plan.md](desktop-release-plan.md), R1).

Tests, each against a fake service that can act hostile:

- Everything the fake service stored contains none of the Library's names, file text, device
  names or usage, and no key.
- A flipped bit, a swapped record id, another account's record, a wrong key version, a bad
  signature, an unknown sender, and a removed Mac's record above its last counter are each
  refused and write nothing.
- A service that swaps in its own key during approval makes the typed code fail, and three wrong
  codes cancel the request.
- A `Devices` record signed by no listed Mac and not by the recovery key is refused.
- After a Mac is removed, it cannot open records written afterwards.
- A Library copied to a Mac without its Keychain keys sends nothing and shows Y10.
- Nothing sent contains the serial number, hardware UUID, model identifier or user name.

### Phase 4: the service

The service gains sync, planned with the service. Sign-in moves into it with no change the
desktop can see: the same accounts, OAuth clients and sign-in address, proved by the desktop's
existing sign-in tests against staging. The privacy policy is updated (what the service sees,
retention, deletion, backups; [desktop-release-plan.md](desktop-release-plan.md), R4). An
external review of the protocol and the service must pass before capabilities turn sync on in
production. An end-to-end test runs two Libraries against staging.

### Phase 5: desktop

Build the screens in [design/sync/wireframes.html](../design/sync/wireframes.html) (Y1–Y13; see
[Screens](#screens)): Settings › Sync, the sidebar mark, Setup's **Sync from another Mac**, adding
a Mac (both sides and with the recovery key), the recovery key, the conflict card. Verify
scenarios for each state: signed out, up to date, waiting to send, waiting for another Mac,
storage full, adding a Mac (both sides), a conflict, removing a Mac, turning sync off. Run the
ui-ux-review audit on each, comparing the rendered screen with its wireframe.

### Phase 6: documents

architecture.md (Local and cloud: the security model, and that turning on sync makes old
history portable once), glossary.md (Personal sync, Device, Recovery key), vision.md (remove
**(planned)** from what shipped), a short public security page drawn from this plan's
[Threat model](#threat-model) and [Records and encryption](#records-and-encryption), and this
plan's Status.

## Ground rules

- No plaintext name, content, setting, usage, device name or key leaves the device. A test
  searches everything the fake service stored and finds none.
- Every received record is checked (sender, counter, key version, signature, decryption, strict
  decoding, digests) before anything is written, and a refused record writes nothing.
- Heads only move forward. Sync never writes harness folders; delivery does, after records
  apply, and approvals stay per Mac.
- Keys live only in the Keychain, this-device-only, and appear in no log, database or crash
  report.
- No cryptographic option, fallback or downgrade: one suite per format version.
- Tests use a fake service and a fake clock and never wait in real time (docs/testing.md).
- Finish with `cargo xtask verify --changed` and `cargo build --workspace`.

## Later

- Work accounts and organisation policy.
- Importing into a Library that is not empty, with merging.
- Platforms other than macOS (device keys in each platform's credential store).

## Releasing without the service

The desktop app must be releasable while sync, its service and the organisation service are still
being built:

- **Nothing in the desktop needs the service.** Without an account, or without a reachable
  service, the Library, delivery, sources, publishing, Export Library and Import Library all
  work.
- **Sync appears only when the service offers it.** The desktop asks the capabilities endpoint;
  until it answers that sync is on, Settings shows no Sync page and Setup offers only **Import a
  Library file**. Phases 2 and 3 can merge into releases with sync switched off.
- **Sign-in keeps its address.** Released desktops call `https://kitling.app/api/auth/…`
  (`sign-in/anonymous`, `get-session`, `sign-out`, and `oauth2/authorize`, `token`, `userinfo`,
  `revoke`). `DEFAULT_ACCOUNT_API_BASE` in `apps/desktop/src/infrastructure/hosted_account.rs`
  is that address. When sign-in moves into the sync service, `kitling.app/api/*` keeps the same
  paths, so no released desktop breaks.
- **Old desktops keep working.** The service never requires a newer desktop to sign in; record
  and device formats carry a version, and the service accepts every version a supported release
  sends.

## Open questions

None. Decided 2026-11-23: macOS only for now; a separate sync service that also takes over
sign-in; usage and eval results sync, transcripts do not; the free limits and no
automatic trimming above; the desktop ships on its own. Decided 2026-11-25: the security model,
the `kitling-sync-v1` suite, the device list and recovery key rules, full accounts only,
making old history portable once, and version records that carry only the files changed since
their parent.
