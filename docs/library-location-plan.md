# The Library on this Mac plan

Drafted and built 2026-11-29. Nobody chooses, moves or finds a Library folder: every window and
the CLI open the Library on this Mac (`~/Library/Application Support/Kitling/Library`), and
other Macs get it through sync ([personal-sync-plan.md](personal-sync-plan.md)), never a shared
folder. A Library that can't be opened replaces the window with one screen per cause.
Wireframes: [design/library-location/wireframes.html](../design/library-location/wireframes.html)
(W1–W8).

## Status (2026-11-29)

Built, uncommitted.

- **No folder to choose.** `runtime::preferences::library_on_this_mac` replaced
  `startup_library` and the `last-library` preference (`save_last_library`, its reader and
  `is_temporary_folder` are gone). File › Choose Library, the `ChooseLibrary` action, its
  picker (`KitlingDesktop::choose_library`), the Prompts, Contexts, Usage and Evals "Choose a
  Library" states (`choose_library_empty_state`) and `Recovery::ChooseLibrary` are removed.
  Discover's Install before the Library opens says "Your Library isn’t open yet. Try again in a
  moment." with Try again. `--data-dir` (desktop) and `--library` (CLI) still name another
  folder.
- **Synced folders refused.** `prepare_root` refuses a folder under
  `~/Library/Mobile Documents`, `~/Library/CloudStorage` or `~/Dropbox`
  (`preferences::is_synced_folder`) with `SupervisorError::SyncedFolder`, before anything is
  written there.
- **Typed causes.** `LibraryError::NewerVersion { version }` (same text as before) becomes
  `SupervisorError::NewerLibrary`; both block the Library (`blocks_the_library`).
- **One screen** (`features/library_unavailable.rs`, W3–W7) replaces the sidebar and every page
  but Settings, in Setup's frame. `UnavailableScreen::of` picks Open elsewhere (waits; the
  window opens it again after 1 s, doubling to 30 s), Update Kitling (Check for updates), a
  synced folder, or Couldn't open (Try again, Start a new Library…, Show details with Copy
  details and Show in Finder). An open past 400 ms shows "Opening your Library…"; a retry keeps
  the screen it retries, so nothing flashes. `LibraryErrorPage` is gone. Focus goes to the main
  button, or Show details.
- **Start a new Library** asks first, renames the folder to
  `<name> (couldn't open YYYY-MM-DD)` beside it (`runtime::library_folder`), switches the window
  to an empty Library in the same folder and opens Setup. Nothing is deleted.
- **Settings › General** (W2): the Library row says "Kept on this Mac." with Show in Finder, and
  a status line only while a refresh failed (with Try again). The path, Copy path and "Watching
  folder" are gone.
- **Menu bar** (W8): while its open fails, the icon carries a dot, the cause is the menu's first
  entry and the tooltip; a cause other than Open elsewhere posts one notification while no
  window is open. With no window, the menu bar opens a Library owned elsewhere again every 10 s.
- Verify scenarios `resources/library-couldnt-open`, `-details` and `resources/library-start-new`
  (seed `DamagedLibrary`); `usage/no-library`, `evals/no-library` and `prompts/no-library` are
  removed, and `discover/install-failed` and `settings/general` follow the new copy.

Not done:

- The CLI and MCP report the storage error an open returned, as before; only the
  missing-Library message changed ("no Library on this Mac: HOME is not set").
- Open elsewhere can't say who holds the Library: the owner lock records only its path.
- No scenario shows Open elsewhere (its retries never settle a frame) or Update Kitling (the
  verify app has no way to write a newer schema marker); unit tests cover both.
- The confirmation is the app's in-window prompt, where Return picks Start a new Library.
