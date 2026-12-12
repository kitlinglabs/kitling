# Kitling documentation

## Using Kitling

- [README](../README.md) — Overview, supported harnesses, install, and quickstart
- [Product vision](../vision.md) — What Kitling is for, ownership model, and non-goals
- [CLI & MCP reference](../apps/cli/README.md) — `kitling` commands, JSON envelope, agent write policy, and `kitling mcp`
- [Security policy](../SECURITY.md) — Trust boundaries and private vulnerability reporting

## Internals (in reading order)

Internal docs record durable ownership boundaries, invariants, and cross-cutting traps that source code alone does not make obvious.

- [00 · Glossary](./internals/00-glossary.md) — Shared domain vocabulary and naming rules
- [01 · Architecture](./internals/01-architecture.md) — Product model, crate boundaries, process model, and durability invariants
- [02 · Storage and schema](./internals/02-storage-and-schema.md) — SQLite authority, content identity, migrations, and portable packages
- [03 · Delivery and harnesses](./internals/03-delivery-and-harnesses.md) — Harness specs, two-phase delivery, receipts, watching, and plugins
- [04 · Sources and trust](./internals/04-sources-and-trust.md) — Git/marketplace sources, catalog/directory, approvals, and trust gates
- [05 · Evals](./internals/05-evals.md) — Headless trial isolation, grading, and scoring invariants
- [Design system](./internals/design-system.md) — Brand tokens, typography, component roles, and accessibility rules
- [Desktop components](../crates/desktop-ui/README.md) — GPUI component layers and accessibility contracts
- [Desktop app notes](../apps/desktop/README.md) — App binary details, Metal shader modes, and `dev-fps`

## Development and operations

- [Development guide](./development.md) — Local setup, fixtures, validation checks, MCP dev setup, and build caches
- [Release guide](./release.md) — macOS bundling, signing, notarization, minisign, and cutting releases
- [Testing guide](./testing.md) — Test rules, route transition tests, and keeping the suite fast
- [Agent verification](./agent-verification.md) — Sandboxed `cargo xtask verify` scenarios, screenshots, and faults
- [Performance workflow](./performance.md) — Fixture-based `cargo xtask perf` benchmarks and binary size checks
- [Developer observability](./observability.md) — Span ownership, logging levels, and redaction rules

## Planned work

Unbuilt plans tracking active roadmap items (each includes a dated Status section):

- [Desktop release plan](./desktop-release-plan.md)
- [Personal sync plan](./personal-sync-plan.md)
- [Directory refresh plan](./directory-refresh-plan.md)
