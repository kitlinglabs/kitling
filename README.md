<p align="center">
  <a href="https://kitling.app">
    <img src="./apps/desktop/brand/kitling-app-icon.png" width="84" height="84" alt="Kitling app icon" />
  </a>
</p>

<h1 align="center">Kitling</h1>

<p align="center">Your AI kit, everywhere.</p>

<p align="center">
  <a href="https://github.com/kitlinglabs/kitling/releases/latest"><strong>Download for Mac (Apple Silicon)</strong></a> ·
  <a href="https://kitling.app">Website</a> ·
  <a href="./docs/README.md">Docs</a> ·
  <a href="./apps/cli/README.md">CLI &amp; MCP</a> ·
  <a href="https://github.com/kitlinglabs/kitling/discussions">Discussions</a>
</p>

<p align="center">
  <a href="https://kitling.app">
    <picture>
      <source media="(prefers-color-scheme: dark)" srcset="./.github/readme/hero-dark.webp" />
      <source media="(prefers-color-scheme: light)" srcset="./.github/readme/hero-light.webp" />
      <img src="./.github/readme/hero-light.webp" width="100%" alt="Kitling desktop app with the Code Review skill open in the Library, its details panel showing it delivered to Claude Code and Codex with the command that runs it in each" />
    </picture>
  </a>
</p>

Kitling is a local-first native macOS app—written in Rust with GPUI—and companion CLI/MCP server for managing your reusable AI **skills**, **agents**, **commands**, **instructions**, **prompts**, and **contexts** across every coding harness you use.

Keep one Library on your Mac, and Kitling delivers native files straight into each harness's own folders so switching tools never means rebuilding your setup.

## Why Kitling

Every AI coding harness expects different folders, frontmatter fields, and plugin layouts. If you use more than one—say Claude Code, Codex, and Cursor—you end up copying files by hand, forgetting which copy is newest, and losing track of what is actually loaded into every session.

Kitling solves this without inserting itself between you and your tools:

- **Native files, not side channels.** Each harness loads Kitling resources through its own native loader, exactly as if you wrote the files by hand.
- **One canonical Library with version history.** Edit in Kitling (or in a harness folder), compare versions, undo changes, or turn a skill off across every harness in one click.
- **No silent overwrites.** Your own skills keep their names and their folders. Setup shows every file it would add before it writes anything, and can be undone. Kitling tracks only what it writes via verified receipts, and each resource's details panel shows which harnesses have it and the command that runs it in each.

## What you get

- **Multi-harness delivery.** Full support (skills, agents, commands, instructions) for **Claude Code**, **Codex**, **Cursor**, **OpenCode**, and **omp**; skills, commands, and instructions for **DeepSeek** and **Pi**; skills, agents, and instructions for **Antigravity**; skills delivery for **Gemini CLI**, **GitHub Copilot**, **Cline**, **Kiro**, and **Amp**; plus custom harnesses via **Settings › Harnesses › Custom harness** or user TOML specs.
- **Follow sources & share with teams.** Install from local folders, git repositories pinned to a commit, marketplace plugins, or curated picks—and publish skills back into your team's git marketplace repository.
- **Built-in safety gates.** Heuristic trust flags highlight scripts, hidden instructions, or lookalike names. Capability fields that grant tool permissions stay off until you explicitly approve them.
- **Usage & cross-harness evals.** See what your skills cost in idle context tokens, which ones go unused, and run repeatable trigger and task evals across harnesses before accepting an edit or update.
- **CLI & MCP server.** Drive your Library from scripts or coding agents with `kitling` and `kitling mcp`, governed by a configurable agent write policy.
- **Local-first, zero lock-in.** Works completely offline with no account and no git required. Export your entire Library as a portable `.kitling-library` archive anytime.

## Install

### Desktop app (macOS, Apple Silicon)

Download the signed, notarized DMG from [GitHub Releases](https://github.com/kitlinglabs/kitling/releases/latest) (macOS 13+, Apple Silicon).

On first launch, Kitling adopts your existing harness resources into your local Library (`~/Library/Application Support/Kitling/Library`) and keeps them in sync across your enabled harnesses.

### Command-line tool & MCP server

The desktop bundle includes the `kitling` binary. Link it into `/usr/local/bin/kitling` from **Settings › Agent access › Command-line tool**, or install it from source:

```sh
cargo install --path apps/cli --locked
```

Connect your agents over MCP (see [apps/cli/README.md](./apps/cli/README.md) for full CLI commands and write-policy details):

```sh
# Claude Code
claude mcp add --scope user kitling -- kitling mcp --agent claude-code
```

```toml
# Codex (~/.codex/config.toml)
[mcp_servers.kitling]
command = "kitling"
args = ["mcp", "--agent", "codex"]
```

### Build from source

Requires macOS and the Rust toolchain pinned in [rust-toolchain.toml](./rust-toolchain.toml) (`rustup` installs it automatically):

```sh
mkdir -p /tmp/kitling-library /tmp/kitling-harness-home
KITLING_HARNESS_HOME=/tmp/kitling-harness-home \
  cargo run --locked -p kitling -- --data-dir /tmp/kitling-library
```

Always set `KITLING_HARNESS_HOME` when testing locally so a scratch Library never writes into your real `~/.claude` or `~/.codex` folders. See the [development guide](./docs/development.md) for fixtures, validation, MCP dev setup, and packaging.

## Documentation

- [Documentation index](./docs/README.md)
- [Product vision & non-goals](./vision.md)
- [CLI & MCP reference](./apps/cli/README.md)
- [Architecture overview](./docs/internals/01-architecture.md) and [Glossary](./docs/internals/00-glossary.md)
- [Design system](./docs/internals/design-system.md)
- [Development guide](./docs/development.md) and [Release guide](./docs/release.md)

## Contributing

Bug reports, focused fixes, documentation improvements, and new harness specs are welcome.

- Read [CONTRIBUTING.md](./CONTRIBUTING.md) before opening a pull request.
- Report bugs in [Issues](https://github.com/kitlinglabs/kitling/issues) and share feature ideas or harness requests in [Discussions](https://github.com/kitlinglabs/kitling/discussions).
- Report security issues privately via [SECURITY.md](./SECURITY.md).

## License

The source code in this repository is licensed under the [MIT License](./LICENSE).

## Trademarks and forks

The MIT License covers **only the source code**. It does not grant rights to the **Kitling** name, wordmark, orange fox mascot, or application icon. If you fork or redistribute Kitling, replace the branding with your own and make it clear that your build is unofficial. See [TRADEMARK.md](./TRADEMARK.md) for details.
