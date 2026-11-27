# Sources: UI and UX design

The UI the [sources plan](../../docs/sources-plan.md) needs, plus the Kitling catalog from
[vision.md](../../vision.md) (Sources). Wireframes: [wireframes.html](wireframes.html) (toggle
light and dark at the top). Screen ids (S1, S2a, …) match. Follows
[DESIGN.md](../../DESIGN.md): sentence case, plain verbs, no ellipses in actions or status text,
persimmon leads action, teal only as a small signal.

> **Superseded in part (2026-11-17)** by the approvals plan:
> installing is one click (S2 opens only for folder import and command-line trust requests),
> updates apply on their own, and the S5 review screens are gone. What still needs a person waits
> in **Approvals** (formerly Review): scripts and permissions (Allow / Don't allow), name clashes
> (Keep yours / Use theirs / Keep both), "You edited it" (Use update / Keep mine), "Update
> available · Update" when Update automatically is off, proposals and command-line requests.
> Sections below that describe the old flow are marked.

## Density rules

1. **One of each.** Each screen has one short heading, at most one sentence of body text, and
   one primary action.
2. **Decisions only.** The default view shows only what the user must decide. Everything else
   (files, flags, licence, source details, targets, timestamps, diffs) goes behind a single
   **Show details**. If a section is rarely needed, remove it instead of hiding it.
3. **Few elements.** Generous spacing (sheet padding 28, gaps 16 to 18, rows 12 high padding).
   No tables or multi-column metadata in primary views. At most about 5 visible items in a list
   without grouping or scrolling.
4. **Icon plus a few words** for status, never a sentence. Reasons go in tooltips.
5. **Short copy.** At most 8 words per label or line. No qualifiers or reassurance unless it
   changes a decision. Honesty rules still apply ("never safe or verified") but are worded once,
   in Show details: "Flags are hints. Read what you install."
6. **Security stays, presented small.** Unanswered Allow / Don't allow rows for scripts and
   permissions; no trust grant on a bare Return (⌘Return only); the real source address is one
   muted line, or in Show details for Kitling picks.
7. **States replace a line, they don't add a screen.** Loading, error and partial states swap
   one line or block in place; the layout does not grow.

## States

One rule set for every screen. Indicators use the pinned gpui-component:
`skeleton::Skeleton`, `spinner::Spinner` (muted, everywhere),
`progress::Progress` (bar, `value` or `loading`), `progress::ProgressCircle`, and
`Button::loading(true)` for a busy control. Nothing custom is needed. One gap: `Skeleton` pulses
its opacity without checking Reduce Motion. Patch it in the vendored crate to read
`gpui_base::reduce_motion` and hold still, as the components README requires for missing
behaviour.

| Situation | Indicator |
|---|---|
| Under about 300 ms | Nothing |
| First load, known layout, noticeable wait (Kitling picks, Discover results, install preview, Review list, folder list) | `Skeleton` shaped like the real content; still under Reduce Motion |
| Short work tied to one control or row (Check for updates, getting files in Add from git, one update applying) | Inline `Spinner` beside the label, or `Button::loading`, shown after 300 ms. Label stays a plain word: "Checking", "Getting files", "Updating" (no ellipsis) |
| Long work with a known count or size (install to N harnesses, a large fetch that reports size) | `Progress` with "2 of 5" or "12 of 40 MB", plus Cancel when it can exceed a few seconds |
| Refreshing content already shown | Small inline `Spinner`; the content stays. Never swap it for a skeleton |

**Partial results.** Show what worked and name what didn't, with a retry for that item only:
"Cursor failed · Retry"; "old/skills unavailable" in Review while other updates list;
"GitHub paused · 4 min" as one quiet row among results from other sources.

**Offline.** Show the last good data with a muted "Offline" or "Checked 2h ago". Never blank a
screen. Kitling picks fall back to the catalog bundled with the app.

**Errors.** Inline, next to the cause, with one recovery action (Retry, Change URL, Open
settings). Keep the user's input. Plain words; raw git output only under Show details. Native
alerts only when work cannot continue. As `architecture.md` says: if a refresh fails, the last
good view stays visible and a retry is offered.

**Empty.** Three kinds, one short line each:
- First run: one line plus one action ("No sources yet" + "Add from git").
- No results for a query: "No matches", once GitHub has answered too.
- Filtered or category empty: "Nothing here yet".

**Trust grants are never optimistic.** Install, Trust, Use the update and approving a request
show a busy button and change the view only after the result comes back.

**Coverage.** Every screen in the wireframes shows its applicable states as small dashed
variants. Not applicable, by design: offline for S1 (local scan) and S4b (local delivery
state); empty and partial for S3, S5a/b and S6a; all data states for A1 (navigation).

## 1. Information architecture

```
[Project ▾]  menu: Trust project · Record sources in kitling.toml · Open project folder
  All resources   ⌘1
  Prompts         ⌘2
  Contexts        ⌘3
  Discover        ⌘4   new, always shown
  Review    (4)   ⌘5   replaces Proposals; shown only when something waits
AI harnesses …
```

| Decision | Why |
|---|---|
| **Discover** is the only new permanent item. | It's where people find new resources, and it opens on Kitling picks, which need no setup. |
| **Review** merges updates, agent proposals and command line requests into one item, replacing Proposals. | One "waiting for you" place instead of two items; it stays hidden when empty. |
| **Add from Git** accepts any repository. A marketplace repository opens Discover scoped to it. | Removes a separate Add Marketplace sheet and menu item. |
| **Settings → Sources** is a single switch plus a list. | Frequency picker, notification switch and GitHub row removed: daily is the plan's cap, macOS already controls notifications, and Connect GitHub isn't shipping yet. |
| **Project settings** (Trust project, kitling.toml) live in the project menu. | Close to the project; Settings stays short. |
| Sheets for tasks, native alerts only for confirmations, no toasts. | macOS norms. At most one system notification per source per day. |

**Menus:** File gains Add from Git (⌥⌘I) and Check Sources for Updates (⌥⌘R; it doesn't
collide with the app's own "Check for Updates"). View gains Discover (⌘4) and Review (⌘5).

## 2. Shared patterns

- **Sheet:** gpui-component `Dialog` attached below the title bar, width 480. Title, one line,
  content, footer. Multi-step flows replace the body; never stack a second sheet.
- **Decision row:** heading with a flag icon, then a `gpui_base::RadioGroup` of `choice` tiles,
  nothing preselected. The primary stays disabled until all rows are answered; its tooltip names
  how many remain.
- **Trust keys:** trust grants activate by click, Space on focus, or ⌘Return. Escape cancels.
  Sheets that only fetch keep Return.
- **Show details:** one `Collapsible`. Its label carries a flag count ("Show details · 2
  flags"). Inside: a segmented `TabBar` (Where it goes, Flags, Files; updates add Changes), raw
  text with invisible characters shown as `⟦U+200B⟧`, licence, commit, and the honesty line.
- **Source address:** one mono line (`github.com/acme/agent-skills`); short owner/repo
  in status lines and lists. Catalog names never replace it. On a Discover detail it is a link
  that opens the source in the browser (a skill's own folder on GitHub), the way to read more:
  descriptions stay verbatim, with no summaries written by Kitling.

## 3. Screens

Each screen: purpose, primitives, copy, states, keys. Copy is exact.

**A1/A2 Navigation.** `SidebarMenuItem`, `DropdownMenu`, native menus. States: Review hidden
when empty; "Checking sources" with a spinner in the menu while a check runs.

**S1 Trust project (sheet).** Asked once when an added Project has harness files.
- Copy: "Trust comfy-app?" / "Copy its files to your other harnesses." / "4 skills · 1 agent ·
  ⚑ 2 scripts" / Show details / "Not now" (tooltip "Files stay put. Nothing is copied.") /
  "Trust" ⌘↩.
- States: loading spinner "Looking at comfy-app"; partial "3 files unreadable"; error "Couldn't
  read comfy-app" + Try again; busy "Trusting". No sheet when there's nothing to trust.

**S2 Install (sheet, shared by every way in).** *Superseded: now used only for folder import and
command-line trust requests; every other install is one click, and name clashes are settled in
Approvals.* Cancel and Install are the dialog's footer, so they
stay visible however long the body is.
- Copy: "Install grill-me" (a repository: "Install openai/skills"; the title names the thing, never a
  count) / muted address / "Adds to Claude Code and Codex" + **Change** (checkboxes per harness inline;
  all off keeps it in the Library only) / "They can read and run these files." / decision rows "Runs as a
  script" and "Runs git push without asking", each Allow / Don't allow / Show details / "Cancel", "Install"
  ⌘↩ (its tooltip names the key; what still needs answering shows beside it, in words: "1 question left",
  counting a grouped row once until Review each opens it).
- S2d several skills: "44 skills · Adds to Claude Code and Codex" + **Change**, then at most two grouped
  questions, each a single row:
  - "7 can run scripts or add tools", Allow / Don't allow (one answer for all, nothing preselected,
    still required) + **Review each** (today's per-skill rows). Every skill installs either way: Don't
    allow delivers its scripts non-executable. Install never leaves a skill out for what it contains. A
    skipped skill is not counted or asked about.
  - "7 have names you already use, skipped" + **Change** (the per-skill Link / Rename / Skip rows; two
    skills sharing a name show their folders). Skip is preselected here because it changes nothing and
    grants nothing. The primary counts what installs: "Install 37 skills". `kitling.toml` keeps per-source
    rows (S8b), which already say which skills it lists.
- No decisions: the rows are simply absent.
- S2b details: Flags, Files, raw text, "MIT · commit 8b04e7d · Flags are hints. Read what you install."
- S2c cases (each replaces one line): one skill's name taken "release-notes already exists" Link / Rename /
  Skip, nothing preselected; "Source changed. Nothing installed." + Review again; "Requested from the
  command line" + Decline; "Kitling pick" marker for catalog installs.
- States: loading skeleton (title and two rows); installing `Progress` "Installing · 2 of 3" +
  Cancel; partial "Cursor failed" + Retry; error "Couldn't install. Nothing changed." + Retry;
  offline "Offline" + Retry; empty "Nothing to install here".

**S3 Add from git (sheet).**
- Copy: "Add from git" / field "Repository URL" / disclosure "Branch and folder" / "Cancel",
  "Continue" ↩.
- States: busy button "Getting files"; large fetch `Progress` "12 of 40 MB" + Cancel; error under
  the field with input kept; offline + Retry.
- Errors (≤ 8 words, under the field): "Enter an https, ssh, or git@ URL" · "Remove the
  password or token" · "Not a branch or tag name" · "Couldn't sign in to github.com" ·
  "Repository not found" · "No branch or tag “mian”" · "No folder “skils” here" · "Nothing
  to add here" · "Needs git" + Install tools · "Needs a newer git" · "Too large: over 200 MB" ·
  "Over 1,000 files" · "Took over a minute" + Retry · "Offline" + Retry. Raw output: Show
  details.

**S4 Resource page.**
- S4a status line, icon plus a few words, one action: "✓ acme/agent-skills · Up to date";
  "Update available" + **Update** (page primary while shown; was Review update); "⚑ Unavailable" + Try
  again; "⚑ Folder moved" + Change source folder; "Updates stopped"; also "Checking" (spinner),
  "Updates paused", "From plugin acme-tools", "Kitling pick · Up to date". Offline: "Checked 2h
  ago".
- S4b installed-in rows: "Provided by plugin", "Without tool permissions", "Partly works", each
  with an ⓘ tooltip reason ("Loaded from its own plugin, acme-tools.", "Codex asks you
  instead.", "Uses files from its plugin."). The ⓘ takes keyboard focus; the row's name does
  not repeat the reason. Partial: "Couldn't install" + Retry on that harness only.
- Provided by plugin while Kitling's own copy is still there and removable on its own: a
  **Remove copy** link on that row. Native alert "Remove Kitling’s copy from Claude Code?" /
  "Claude Code loads it from acme-tools. Nothing else is removed." / Cancel, Remove. Each state
  replaces the link in place, no toasts: busy "Removing"; done "✓ Copy removed"; failed
  "⚑ Couldn't remove copy" + Try again, or "⚑ Copy changed. Nothing removed." (no retry once
  it can't succeed). Focus moves to the row's ⓘ. A copy the user edited shows "⚑ Has its own
  edits" + Review instead, never Remove copy. A Resource a plugin provides is never "Not
  installed anywhere".
- More actions adds: Check for updates, Change source folder, Show source, Stop updates.
- S4d plugin in the Library: the list stays flat. A member's row says "From plugin release-tools"
  before its description. A member opens its own page, and update and remove use the existing S5
  and S8b screens.
- S4c "Change source folder" sheet: up to 5 folders in a `List`, **Use folder** ↩, which applies
  the folder directly (an edited member keeps its copy; was "Check folder" leading into S5a). States: skeleton list; "No other folders"; "Couldn't list folders" + Retry.

**S5 Updates.** *Superseded: S5a and S5b are removed (updates apply on their own; an edited
member waits in Approvals as "You edited it · Use update / Keep mine"), and S5c is now Approvals
(groups Scripts and permissions, Name clashes, Updates, Proposals; unavailable sources moved to
Settings › Sources with Try again).*
- S5a review (detail sub-view, Back): "Update release-notes" / "The instructions changed." /
  one decision row per new or changed script, permission, or description / "Show details · 1
  flag" / "Skip this update", "Use the update" ⌘↩. States: skeleton; busy "Updating";
  "Couldn't update. Nothing changed." + Retry. Offline works, since files are saved at check
  time.
- S5b both changed: "You and the source both changed it." / Use the update · Keep my version ·
  Choose per file; per-file rows only for files changed on both sides: Keep mine / Use update /
  "Apply".
- S5c Review (route): groups "Updates" and "Proposals", up to 5 rows each; ⟳ icon button
  (Check Sources for Updates). Unflagged updates get a neutral "Use update"; flagged ones show a
  pill ("⚑ Script") and open the review. No update-all. States: skeleton; refreshing spinner
  with the list kept; partial "old/skills unavailable"; offline "Checked 2h ago"; empty "Nothing
  to review"; error "Couldn't check" + Retry with the last list kept.

**S6 Requests.**
- S6a agent proposal (sheet): "Add this source?" / "Asked by Claude Code agent" / address +
  "⚑ New host" pill / "Decline", "Review files" ↩ (only fetches; trust happens in S2). States:
  busy "Getting files"; "Couldn't reach gitlab.acme.dev" + Retry.
- S6b Touch ID / Apple Watch: the system sentence reads “kitling” is trying to install 3 skills
  from github.com/acme/agent-skills. Built only from checked values; no password fallback.
  Terminal: "Approve with Touch ID or in Kitling." Cancelled: "Waiting for approval in Kitling."

**S7 Discover.** Built from the Library's own parts, so it reads as the same app: a toolbar band with a hairline under
it (no page title; the sidebar names the page), the whole width of the page, and the same card and grid as All resources
(`selectable_surface`, three columns, two then one as the window narrows; the card is 16 taller than the Library's, for
two lines of description and a button). In the band, as in the Library: on the left the page's one sentence naming the
user's own apps ("Skills teach Claude Code and Codex new tasks."), where the Library counts its resources; on the right
the Library's sort control, then the search field, which stays put when a search hides the sort. Under it: **Kitling picks** when there are any, then **Popular**. No tabs: one scroll. Every list
uses one card: name; the description verbatim, up to two lines; then a muted owner/repository and one number, with its
control. The card opens its detail. Long descriptions clamp; the detail's source link is the way to read more, so Kitling
writes no summaries.

```
Skills teach Claude Code and Codex new tasks.      ^ Most installs  [ Search ...... ]
-------------------------------------------------------------------------------------
Popular  Not reviewed by Kitling.
+-----------------------+ +-----------------------+ +-----------------------+
| find-skills           | | mattpocock/skills     | | openai/skills         |
| Helps users discov... | | 37 skills             | | Skills Catalog for... |
|                       | |                       | |                       |
| vercel-labs · 4.3M    | | Up to 1.5M installs   | | ★ 28.6k               |
|           [Install]   | |                       | |  [Install 44 skills]  |
+-----------------------+ +-----------------------+ +-----------------------+
[Show 21 more]
```

- S7a Kitling picks: category `TabBar` (Writing, Research, Coding, Data), up to 6 cards, then
  Show more; ⟳ on its heading. Neutral "Install" (opens S2, including script and permission choices); installed
  shows "✓ Added". A card opens its detail, with a link to its source; the pinned version and licence are on the Install sheet. States: first
  launch, skeleton cards; offline, bundled picks + muted "Offline"; empty category "Nothing here yet"; refresh
  error "Couldn't refresh picks" + Retry with saved picks kept. With no picks at all the section is absent.
- S7c Popular: the Kitling directory, 21 cards at a time, one per repository. Ordered by the sort control in the band: **Most installs** (default), **Most stars**, **Most active**, or **From the makers** (a hand-kept list of
  publishers). The row's number is the one the menu sorts by. "Not reviewed by Kitling." shows once, on the heading.
  - Cards stay quiet: a name, one line that ends in "…" if it is long, who made a single skill, and one number. A
    card has a button only when it can install; clicking a card opens it, so nothing says "Open".
  - A repository with two or more listed skills is one bundle card: "37 skills", counting what the directory lists.
    Its number is its best skill's ("Up to 1.5M installs"), never a sum. A repository with its own entry (a
    marketplace, a repository of skills) stands for its skills instead, at its best skill's place and with that
    number, so the list reads in order under Most installs.
  - A bundle card shows the bundle: owner/repository with its source link and **Install all** (S2 with whatever
    the repository holds), and each skill's card with its own Install.
  - One skill: "Install". A whole repository: "Install 44 skills". A marketplace: a "Plugins" pill, no button; its card
    opens a detail whose action is **Show plugins**. Installed: "✓ Added". Flagged: "⚑ Lookalike" as in S7b.
  - Install goes straight to S2; Cancel returns to the list. Busy shows on the row, and a failure under it with one
    recovery. A card opens its detail, laid out as the Library's: the name with the source link and Install at the far edge, the description, and the owner and numbers
    ("vercel-labs · 4.3M installs · ★ 38.5k · Updated weekly", where 13+ of the last 26 weeks is "Updated weekly", 6+
    "Updated monthly", 1+ "Updated occasionally", none "Updated Mar 2026"). The source link is the GitHub mark, or an
    outward arrow elsewhere, and opens the page in the browser; its tooltip gives the address. There is no Show details
    here. A single skill on GitHub also shows **Instructions**: its `SKILL.md` without frontmatter, rendered as the Library
    renders an installed skill's. It is untrusted, so its links open only web addresses and files beside it; remote
    images never load, since the app has no HTTP client for them. Only that one file is fetched, once a session, when the detail opens, cut at
    32 KiB with "Shortened here. The source has the rest."; lines while it loads, and "Couldn't load the instructions"
    + Retry if it fails. Picks, plugins, marketplaces, and non-GitHub sources have no such section. Spoken labels use words: "48,000
    installs on skills.sh, 12,400 GitHub stars, updated weekly". ↑/↓ move between rows. The list ships with the app,
    so it has no offline, refresh, or error state.
  - Navigation is the title bar's ← and →, as on every page: each detail, bundle, and marketplace is a step in the
    app's history, so → works too. Typing a search adds no steps. Escape still leaves. No page draws its own Back.
- S7b search (the field says "Search"): the same rows, with the same controls, so a result says what it does and can
  be installed from the list. Bundles are not shown here: "tdd" finds tdd. Matching Kitling picks always lead, ranked
  among themselves (a "Kitling pick" pill under the name); the Library's
  sources and the marketplaces opened or followed come next, ranked by relevance; directory entries follow, by
  relevance. All of it is local, so nothing typed leaves the Mac. Pills ("Plugins", "✓ Added", "⚑ Lookalike" with
  its reason as the tooltip). ↑/↓ move between rows, Return in the field goes to the first, Escape clears the search.
  States: "No matches" + **Clear search**; "Close the open sheet first" when Install meets another sheet.
- S7d plugin fit, on rows, for the user's active harnesses only. Everything comes
  across: no extra line. Some parts don't: muted "Without its hooks and MCP server", a Tab stop with
  the reason as tooltip and accessible description. Nothing can: "Needs Claude Code" with **Copy
  command** in Install's place, or no button when the user doesn't have that harness. Parts not
  known yet: no line. A plugin already in a harness is not discovery, so Discover doesn't list it. Settings › Harnesses
  shows one row, "4 plugins could also work in Codex" · "In Claude Code", with **Add to other harnesses**,
  and nothing when there are none. When a harness becomes active while Kitling runs, the same picker
  opens once, titled "Bring your plugins to Cursor?". The picker lists them, all ticked, with one sentence
  ("Each goes to Codex after its usual install review."), then **Add 3 plugins**: each plugin's S2
  opens in turn, titled "… · 2 of 3", and Cancel on one moves to the next. Any whose marketplace
  can't be read end in one note: "Couldn't add a, b, c and 2 more". In S2, "Won't come across: hooks
  and MCP servers" is one line under the address. A marketplace's plugins use the same row as every
  other list.
- The marker reads "Kitling pick", never a safety claim. Updates to picks reach users only after
  Kitling reviews them, then follow S5 like any other source.

**S8 Settings and kitling.toml.**
- S8a Settings → Sources: switch "Check daily for updates"; list of sources with icon status
  (✓, "Marketplace", "⚑ Unavailable", "‖ Paused") and a row menu (Check now, Pause updates,
  Remove). Kitling picks aren't listed. States: per-row spinner; empty "No sources yet" + Add
  from git; offline "Checked 2h ago".
- S8b native alerts: "Remove acme/agent-skills?" / "Its skills stay, without updates." /
  Cancel, Remove. Turning kitling.toml recording on (every time, not only the first):
  "Save sources to kitling.toml?" / "Anyone with the project sees repository names, private
  ones included." / Cancel, Save. Off takes effect at once and keeps the file.
- S8b banner when a Project lists sources: "kitling.toml lists 3 sources." (or "kitling.toml
  changed.") + Review. The sheet names each source by host and owner/repository before
  anything is fetched; its title matches the banner. Lead: "Each one opens for review first."
  (new), "Each update waits in Review." (updates), or both. Return runs the visible primary.
  Review walks the sources one at a time, "1 of 3" (announced once per source): a new one opens
  S2 with focus on its primary and the Project in its header ("github.com/acme/skills ·
  comfy-app", or "· All projects"); a moved pin waits in Review; one another Project uses offers
  "Add to this project" (or says "Used by another project, without the skills listed here");
  one from another address is shown, never offered. Picks and plugins the file lists show as
  "From the Kitling catalog: release-notes" / "Plugin tools from github.com/acme/market", each
  with Open in Discover; they never install from the file. A skill the file does not list
  starts as Skip in S2.
- S8b sheet states: getting files (busy primary, Cancel; Escape cancels); a failure line on the
  row with focus on its action: "Not found or not public" + neutral "Sign in to github.com"
  (tooltip "Fetch it with your git sign-in."; Skip beside it as a peer; Return runs neither);
  "Needs git" + Install tools; offline + Retry; "This commit isn't on main", "This commit is
  older than yours", "Files differ from kitling.toml": Skip only, no Retry. After the last
  source, focus returns to the banner, or the list.
- S8b banner states, one at a time: outcome "1 installed · 1 update waits in Review · 1
  unavailable" (+ Retry when something was unavailable; a skipped source or a cancelled
  install is unavailable); "Couldn't save kitling.toml" + Retry (repeats the same save, reason
  as the tooltip); "⚑ kitling.toml can't be used" (reason as the tooltip; + Replace while
  recording); "Someone else changed kitling.toml." + Replace (native alert "Replace
  kitling.toml?" / "It will list this project's sources instead. Anyone with the project sees
  repository names, private ones included." / Cancel, Replace); "kitling.toml was removed." +
  Write it again; "kitling.toml leaves out 2 entries." (tooltip "Over the limit, or at a
  private network address.").

**Accessibility, all screens.** Every decision row is a group named by its heading, announced
"decision required" until answered. Status icons always pair with words. Busy controls expose
busy state; spinners and skeletons have accessible labels ("Loading picks"). Focus rings use
`ring`. Light and dark share layout.

## 4. Copy glossary

| Say | Not (Show details only) |
|---|---|
| Source | upstream source, remote, subscription |
| Kitling pick | curated, verified, official |
| Update available · Use the update · Skip this update | new commit, resolve, accept upstream |
| Keep my version (only when the user edited) | keep canonical |
| Stop updates | stop tracking, unsubscribe |
| Change source folder | re-point path |
| Unavailable · Folder moved | fetch failed, path not found |
| Script · Allow / Don't allow | executable, approve digest, 0644 |
| A plain sentence ("Runs git push without asking") | capability field, allowed-tools |
| Without tool permissions · Partly works | lossy |
| Provided by plugin | plugin-delivered target |
| Flag · Lookalike · New host | trust flag, confusable owner |
| Where it goes | Targets |
| Review | proposal inbox, pending trust grant |
| Record sources in kitling.toml | project manifest |
| Sign in to github.com · Not found or not public | use credentials, 404, auth failed |
| Add to this project · Open in Discover | attach source, install from manifest |

## 5. Suggested plan changes

1. Use "Stop updates" everywhere (the plan also says "Stop tracking").
2. "Skip this update" when the user hasn't edited; "Keep my version" only when they have.
3. Touch ID shows one sentence, so grants that add a script or permission should be approved in
   the app.
4. A freshly cloned Project's scripts weren't made by the user; consider script rows in S1.
5. "Change source folder" instead of "Re-point path".
6. Merge Proposals into a Review item that also holds updates and requests.
7. Detect marketplaces in Add from Git instead of a separate Add Marketplace flow.
8. Patch `Skeleton` to respect Reduce Motion.

## 6. Open questions

1. Is a single "Check daily for updates" switch enough, or is weekly needed?
2. Should renaming Proposals to Review ship with Sources, or earlier?
3. Should command line requests expire, and notify?
4. How often is the bundled catalog refreshed, and does an update to a Kitling pick need the
   user's review even after Kitling reviewed it? (Proposed: yes, same S5 rules.)
5. Should the per-Project kitling.toml switch stay in the project menu (proposed)?
