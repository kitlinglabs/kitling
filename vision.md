# Kitling vision

This page says what Kitling is for. It marks what is not built yet as **(planned)** or
**(later)**. For how the built parts work, read [architecture.md](architecture.md); for the
words, [glossary.md](glossary.md); for planned work, the plans in [docs/](docs/). Plans that
were removed are only in git history: never cite them as current.

A one-page overview with diagrams: [How Kitling Works](https://claude.ai/artifact/7Aj8jSi999vVC8E55NfjCD).
It summarises these docs; when they disagree, the docs win.

Kitling is a local-first desktop app for people who use more than one AI coding harness. They keep their skills, agents, commands, and instructions in one Library, and Kitling delivers them to Claude Code, Codex, Cursor, OpenCode, DeepSeek, and Pi in each tool's native format, and skills to Gemini CLI, GitHub Copilot, Cline, Kiro, and Amp, so switching tools does not mean rebuilding a setup.

The user owns the resources. Kitling never silently overwrites user files, never claims an incompatible resource is identical, and does not require users to learn each harness's directory layout.

## The whole picture

The Library on each device is the one true copy. Skills come in from the left, go out to each harness on the right, and leave through two doors: a marketplace repository the user pushes, and encrypted sync to the user's other devices. Solid lines are built, dashed lines **(planned)**, dotted lines **(later)**.

```mermaid
flowchart LR
  subgraph service["Kitling service · Kitling cloud or self-hosted"]
    sync["Personal sync (planned)<br/>end-to-end encrypted"]
    ctrl["Control plane (later)<br/>who gets what · policy · approval"]
    store["Content store (later)<br/>org skills, if the org chooses it"]
  end
  devices["Your other devices (planned)<br/>each with its own full Library"]

  subgraph from["Where skills come from"]
    folders["Your harness folders<br/>~/.claude/skills · ~/.agents/skills · projects"]
    followed["Followed sources<br/>git repos and marketplaces"]
    discover["Discover<br/>Kitling picks · plugins from another harness"]
  end

  lib["Library on this device<br/>one copy of each skill · every version · undo<br/>works offline · no account · no git"]

  subgraph to["Each harness, its own format"]
    claude["Claude Code<br/>~/.claude/skills/kitling/"]
    codex["Codex<br/>~/.agents/skills"]
    deepseek["DeepSeek<br/>~/.dsh/skills (+ ~/.agents)"]
    cursor["Cursor<br/>~/.cursor/skills"]
    opencode["OpenCode<br/>~/.config/opencode/skills"]
    pi["Pi<br/>~/.pi/agent/skills"]
  end

  market["Marketplace repo<br/>your local clone · you commit and push"]

  folders -->|adopted| lib
  followed -->|followed| lib
  discover -->|installed| lib
  lib --> claude & codex & deepseek & cursor & opencode & pi
  devices <-.-> sync
  sync <-.-> lib
  ctrl -. "signed list of versions" .-> lib
  store -. "org versions" .-> lib
  lib -->|"Share → Add to a marketplace"| market
  market -->|"others follow it"| followed

  classDef planned stroke-dasharray: 6 4
  classDef later stroke-dasharray: 2 3
  class sync,devices planned
  class ctrl,store later
```

Mermaid draws both the planned and the later links as dashed; the labels in each box say which is which.

## Where Kitling fits

Package managers for agent context install one repository's dependencies. Kitling looks after a person's whole setup: their user-level resources and every Project, in every harness they use, including whatever was there before Kitling. On first start it adopts the user's existing files into the Library, grouping copies with the same name, and from then on it owns only what it writes. In Claude Code, the only harness that loads a plugin from a folder with no install step, that is one Kitling plugin, and the user's loose copies are removed once the plugin's copies match. In every other harness it is the files Kitling writes into that harness's own folders (DeepSeek also gets a "Shared Agents" copy in `~/.agents/skills`, the folder Codex uses, when that folder exists), where the user's existing copies stay and are managed in place. What a team owns (committed Project files) Kitling only reads and mirrors to the user's other harnesses. Plugins come from marketplaces their owners host; Kitling installs, pins, updates and delivers their skills, agents and commands to every harness, and only a plugin with parts Kitling does not support stays with the harness that installed it. It works offline and without an account.

The default path needs no git, no account and no marketplace: install Kitling, see your skills in every harness, edit them, and undo. Export Library and Share → Export a copy need nothing extra either. Git, marketplaces and accounts are extras for people who want sharing or more than one device, and their words (commit, push, marketplace) appear only once the user opts in.

Resources reach each harness through that harness's own loader, as native files, so the model picks a Kitling resource exactly as it picks one the user wrote by hand. Kitling does not route resources through tool calls or other side channels that make a model less likely to use them. **(Later)** When a harness can load skills natively from an MCP server, Kitling could serve them that way instead.

## Sources

Kitling is not a place to publish public resources to. It works with the places they already live: teams already have plugins, marketplaces, and skill repositories, and Kitling works with them instead of asking anyone to move.

A Library resource comes from one source: a local file, the Kitling catalog, a git repository pinned to a commit, or a marketplace plugin. **(Later)** A registry such as Tessl, or an organisation's library (see Longer term). Kitling pins each resource to a version of its source, and when the source changes the update applies on its own. Nothing runs or gains permissions without the user's approval, and a resource the user has edited keeps those edits until the user chooses the update.

Kitling also helps people find new resources, starting with the Kitling catalog: a small collection chosen and reviewed by people at Kitling, so someone who is not technical can find useful resources and install them in one step. Each entry points at its author's original source, pinned to the version that was reviewed, and Kitling offers an update only after reviewing it too. The catalog is there from the first launch and needs no setup or developer tools.

Beyond the catalog, the Kitling directory ranks public skills and plugins Kitling can install from, by install count, GitHub stars, and how often they are updated, so people can see what is popular. Discovery also searches the marketplaces and git repositories Kitling knows about. Kitling lists those results but does not host them or vouch for them. Every result shows where it comes from and what will not come across. Installing, from the catalog or anywhere else, is one step; a script or tool permission it brings stays off until the user allows it on that resource. There is no separate Approvals page: a resource's own requests show on its row and in its details, a proposed source in Settings › Sources, and a command-line trust request in Settings › Agents.

Cross-harness delivery is the point. A harness's own marketplace serves that harness, and at most the few harnesses that read its format. Kitling makes the same skills work in every other harness and says plainly how well each one carries over: exact, mapped, lossy, or unsupported. A plugin brings its skills, agents, and commands. Its hooks and servers run code and stay with the harness they were built for, and Kitling says what will not come across before anything is installed.

When a resource already reaches a harness through that harness's own plugin or marketplace, Kitling shows it there and delivers it only to the other harnesses. It never installs a second copy next to the original. Plugins the user already installed in Claude Code or Codex come into the Library on their own, read where it can from the files that harness already has rather than the network, and stay installed in the harness, which keeps their hooks and servers. Deleting or turning off one of their resources asks the harness, through its own tools, to stop loading just that resource where it can (Codex, Gemini CLI for its extensions, and Copilot CLI); where it can't (Claude Code), Kitling says so, and the user can uninstall the whole plugin with the harness's own command, from the resource's details or the Delete sheet.

## Teams

Teams already share agent setups through their repositories and their own plugin marketplaces. Kitling reads what a repository commits, including the plugins its Claude Code settings enable, and gives each teammate the same setup in whichever harnesses they use, locally. A team's marketplace stays an ordinary git repository: Kitling follows it, offers its new plugins, and delivers them to every harness.

People publish through Kitling into a git marketplace, their team's or their own. Kitling writes the files into the user's local clone; the user commits and pushes, and Kitling never runs a git command that writes. A marketplace Kitling starts is one repository in a layout every harness with git marketplaces can install from (Claude Code, Codex, Cursor, and Pi through its `package.json`); in someone else's marketplace Kitling follows the layout it finds. Publishing again updates the skill there, and the skill shows where it was published and whether that copy waits to be committed, is behind, or was changed there ([marketplace-publishing-plan.md](docs/marketplace-publishing-plan.md)). Sharing goes through the repository and the original sources, not through a Kitling service; **(later)** an organisation may choose to keep its skills in one (see Longer term).

There are three ways to work with a marketplace, and one person often uses all three: **follow** one someone else maintains; **publish into** one the user or their team maintains, where the team's review stays in the repository; and **(later)** publish the user's whole Library as a marketplace of their own. Someone without a marketplace shares a skill with **Share → Export a copy**.

## Your devices

**(Planned)** A Kitling account adds sync across the user's own devices ([personal-sync-plan.md](docs/personal-sync-plan.md)). Every device keeps its own complete Library and works offline; the Kitling service is an encrypted mailbox and backup between them, encrypted end to end so Kitling cannot read the skills. Sync carries the user's own versions, their follow list, the version each source is pinned to, and each device's usage and eval results (eval transcripts stay on the device that ran them); followed content is fetched again on each device from its source. A new, empty device signs in and gets the whole Library, history included. The desktop app ships on its own: no release depends on the service, and sync appears only once the service offers it. Without an account, Export Library and Import Library move a Library to another device once, sources included.

## Non-goals

- Sharing one person's Library with other people through sync. An account syncs a Library only between that person's own devices; sharing goes through marketplaces and, later, an organisation's library.
- Selling resources, or hosting public ones. Discovery and the catalog point at the original source, and publishing writes into the user's own repository. Kitling stores a person's synced Library only end-to-end encrypted, and **(later)** an organisation's skills only when the organisation chooses Kitling to hold them.
- Automated quality scoring of resources. The catalog is chosen by people. The directory sorts by public numbers, shown with where they came from, and never blends them into one score. People decide what to install and promote.
- A platform for plugins or memory. Team policy belongs only to the longer-term direction below.
- Translating model, permission, tool, hook, or secret settings between harnesses.

## Longer term

Kitling may become an organisation's shared, evaluated library of skills. **(Later)** One Kitling service, run by Kitling or self-hosted by the organisation, would hold what git cannot: who gets which versions, policy (required, blocked, allowed sources and publish destinations), approval, revocation, and audit. It sends each desktop a signed list of versions, and the desktop keeps working offline from what it has. People, not evaluations, would decide promotion. The same service could also serve a Library to agent sessions that run without a desktop (Claude Code on the web, Codex cloud, CI), once harnesses load skills from MCP servers.

The organisation chooses where its skills live:

| Option | Skills live in | Approval |
|---|---|---|
| Bring your own git | The organisation's GitHub or GitLab | A merged pull request, recorded by the service |
| Kitling-hosted | Kitling's content store, encrypted at rest, optionally with the organisation's own keys | In the app, by people with that role |
| Self-hosted | The organisation's own Kitling service | In the app |

Approval belongs to the service in every option, and content is identified by digest, so an organisation can move between options. A work account signs in through the company's single sign-on and has its own Library; its sync follows the organisation's policy. Organisation skills never travel through a person's end-to-end encrypted sync: each device fetches them from the organisation's source.

Not built: personal sync is planned, the rest is later. Solid arrows carry skill content; dashed arrows carry only instructions and reports.

```mermaid
flowchart LR
  subgraph service["Kitling service: Kitling cloud or self-hosted"]
    acct["Accounts and devices"]
    sync["Personal sync (planned)<br/>end-to-end encrypted"]
    ctrl["Control plane (later)<br/>who gets what · policy<br/>approval · revocation · audit"]
    store["Content store (later)<br/>Kitling-hosted option"]
  end
  orggit["Organisation's git hosting<br/>(bring-your-own-git option)"]
  subgraph desktop["Kitling desktop, each device"]
    lib["Library layers<br/>Org (locked) → Team → Personal<br/>policy applied at delivery"]
  end
  sources["Followed sources and marketplaces<br/>(git, signed archives)"]
  harnesses["Claude Code · Codex · Cursor<br/>OpenCode · DeepSeek · Pi"]

  sync <-->|"your own versions, follows, pins"| lib
  ctrl -.->|"signed list of versions and policy"| lib
  lib -.->|"usage and eval totals"| ctrl
  store -->|"org versions by digest"| lib
  orggit -->|"org versions by digest"| lib
  sources -->|"versions by digest"| lib
  lib -->|"native files"| harnesses
```
