# Kitling vision

Kitling is a local-first desktop app for people who use more than one AI coding harness. You keep your skills, agents, commands, and instructions in one Library, and Kitling delivers them natively to Claude Code, Codex, Cursor, OpenCode, DeepSeek, Pi, and omp—and skills to Gemini CLI, GitHub Copilot, Cline, Kiro, and Amp, plus custom harnesses—so switching tools never means rebuilding your setup.

You own your resources. Kitling never silently overwrites user files, never claims an incompatible resource is identical, and does not require you to memorize each harness's folder layout.

> Unbuilt direction is marked **(planned)** or **(later)**. For how the built system works, see [architecture](./docs/internals/01-architecture.md) and the [glossary](./docs/internals/00-glossary.md).

## The whole picture

The Library on your Mac is the single source of truth. Resources come in from existing harness folders, followed git sources, or Discover; compile out into native files for each harness; and leave through git marketplaces or **(planned)** encrypted personal sync.

```mermaid
flowchart LR
  subgraph from["Where resources come from"]
    folders["Your harness folders<br/>~/.claude · ~/.agents · projects"]
    followed["Followed sources<br/>git repos and marketplaces"]
    discover["Discover<br/>Kitling picks &amp; directory"]
  end

  lib["Library on this Mac<br/>canonical copy · versions · undo<br/>works offline · no account · no git"]

  subgraph to["Each harness, native files"]
    harnesses["Claude Code · Codex · Cursor<br/>OpenCode · DeepSeek · Pi · omp<br/>+ skills-only &amp; custom harnesses"]
  end

  market["Marketplace repo<br/>your local clone · you commit &amp; push"]
  sync["Personal sync (planned)<br/>end-to-end encrypted"]
  devices["Your other Macs (planned)<br/>each with its own full Library"]

  folders -->|adopted| lib
  followed -->|followed| lib
  discover -->|installed| lib
  lib --> harnesses
  lib -->|"Share → Add to a marketplace"| market
  market -.->|"others follow it"| followed
  lib <-.-> sync
  sync <-.-> devices

  classDef planned stroke-dasharray: 6 4
  class sync,devices planned
```

## Where Kitling fits

Package managers for agent context install one repository's dependencies. Kitling manages a person's entire setup—user-level resources and registered Projects across every harness they use—starting by adopting existing files on first launch and tracking only what it writes thereafter.

- **Zero ceremony by default.** The core workflow needs no git, no account, and no marketplace: install Kitling, see your setup across harnesses, edit, evaluate, and undo. Export Library and Share → Export a copy work offline with nothing extra. Git, marketplaces, and accounts appear only when you opt in.
- **Native loader delivery.** Resources reach each harness as native files through its own loader so models pick them up identically to hand-authored files, rather than hiding them behind tool calls. *(Later: native MCP skill loading once harnesses support it.)*
- **Honest cross-harness compatibility.** Every target states plainly how faithfully a resource carries over (`exact`, `mapped`, `lossy`, or `unsupported`). Hooks and MCP servers that run code stay with the harness they were built for, and Kitling tells you what will not transfer before installation.

## Sources and discovery

Kitling does not host public resources. It works with the repositories, plugins, and marketplaces teams already maintain:

- **Pinned provenance.** Every upstream resource is pinned to a commit and content digest. Updates apply automatically when clean, while local edits are preserved until you choose how to reconcile them.
- **Safety by default.** Installing is one step, while capability fields that grant extra tool permissions stay off until you explicitly allow them. Heuristic trust flags highlight scripts, hidden instructions, or lookalike names for review.
- **No duplicate copies.** When a resource already reaches a harness through that harness's own installed plugin, Kitling adopts it into the Library, delivers it only to your other harnesses, and never installs a conflicting copy alongside the original.
- **Curated picks and public directory.** Kitling ships a small human-reviewed catalog pinned to reviewed commits alongside a locally searched public directory sorted transparently by public signals—never blended into an opaque score.

## Teams and sharing

Teams already share agent setups through git repositories and plugin marketplaces. Kitling reads what a repository commits and gives every teammate the same setup in whichever harnesses they prefer.

When sharing back, **Share → Add to a marketplace** writes into your local git clone using its layout (or initializes a cross-harness layout for Claude Code, Codex, Cursor, and Pi). You commit and push—Kitling never runs git commands that write, and review stays in your repository's normal pull-request workflow.

## Non-goals

- **Sharing your personal Library through sync.** Personal sync is strictly between your own Macs; sharing with others goes through git marketplaces (and later, an organisation library).
- **Selling or hosting public skills.** Discovery and the catalog point at original upstream sources; publishing writes to your own repository.
- **Automated quality scores.** Picks are chosen by people; the directory displays public metrics with their origin and never merges them into a composite score.
- **Translating runtime policy across harnesses.** Model selection, permissions, hooks, MCP servers, and other settings stay harness-native: Kitling never delivers one harness's settings to another, and secrets never leave the Mac.

## Roadmap

- **Personal sync (planned):** Optional end-to-end encrypted sync of your revisions, follow list, pins, usage totals, and eval results across your own Macs ([personal-sync-plan.md](./docs/personal-sync-plan.md)). Every Mac keeps a full offline Library; desktop releases never depend on the service.
- **Organisation library (later):** A Kitling-hosted or self-hosted control plane for organisations that need role-based approval, policy (required/blocked sources), revocation, audit trails, and optional cloud MCP delivery for headless/CI sessions—supporting bring-your-own-git, hosted, or self-hosted content storage identified by digest.
