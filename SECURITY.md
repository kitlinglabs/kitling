# Security Policy

## Reporting a vulnerability

Report security vulnerabilities privately through [GitHub Security Advisories](https://github.com/kitlinglabs/kitling/security/advisories/new). Please do not open a public GitHub issue for a security bug before we have had a chance to investigate and fix it.

Include:

- A clear description of the issue and the affected component (desktop app, `kitling` CLI / MCP server, harness delivery, git/marketplace import, or updater)
- Minimal steps to reproduce or a proof of concept
- Your Kitling version, macOS version, and affected AI harness if relevant

## Security model

Kitling is a local-first macOS app that owns one local Library (`~/Library/Application Support/Kitling/Library`) and compiles Resources into native files inside enabled AI harness folders.

### Trust boundaries (in scope)

A report that crosses any of these boundaries is a real security issue:

- **Filesystem confinement and receipt authority:** Writing, modifying, or removing files outside an approved Library or Harness root, following unexpected symlinks (bypassing `openat`/`O_NOFOLLOW`), or deleting/overwriting untracked user files without a verified Installation receipt.
- **Capability and trust gates (`Access::Trust`):** Bypassing file capability-field approvals, untrusted Project withholding, or the `agent:*` write policy through the CLI, Unix socket, MCP server, or `kitling://approval/` URLs.
- **Git and archive ingestion:** Command injection, protocol/remote-helper escape (`GIT_ALLOW_PROTOCOL=https:ssh`), path traversal, zip-slip, or resource-limit bypasses when fetching git repositories, reading marketplaces, importing folders, or importing `.kitling-library` archives.
- **Credentials and local secrets:** Leaking Keychain account tokens, logging credentials or resource contents, or exposing the Unix IPC socket (`0600` inside a `0700` directory) to other local users.
- **Update verification:** Bypassing `minisign` / `SHA256SUMS` strict verification in the desktop updater.

### Intended behavior (not vulnerabilities)

- **Same-user local access:** Any process already running as your macOS user account can read or modify the Library, harness directories, and preferences directly. The `agent:*` write policy protects against well-behaved agents and MCP clients; it is not an OS sandbox.
- **Trust flags are review aids:** Heuristic trust flags highlight scripts, hidden comments, confusable names, or suspicious patterns for human review. "No flags" never guarantees a third-party skill is safe.
- **Executable scripts in skills:** Kitling delivers skill files inertly and never executes them. Running a script inside a harness remains governed by that harness's own permission prompts.
