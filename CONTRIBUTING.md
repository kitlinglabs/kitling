# Contributing

Setup, validation and packaging are in the [README](./README.md#run-locally). Agent verification is
in [docs/agent-verification.md](./docs/agent-verification.md), and test conventions are in
[docs/testing.md](./docs/testing.md).

## Test the MCP server against a dev build

Agents reach Kitling through `kitling mcp`, which is the CLI in the `kitling-cli` package. Without
`--library`, it uses the Library last selected in the app, or
`~/Library/Application Support/Kitling/Library` when none is saved. It does not use the dev app's
`--data-dir`. When the running app doesn't serve that Library, the CLI opens the Library in its own
process instead. So a dev session can quietly read and write your real Library, and fail on its
schema version.

1. Run the dev app on a fixed Library path:

   ```console
   KITLING_GITHUB_CLIENT_ID=Iv23liI7aWxnqYBIhdVX KITLING_GITHUB_APP_SLUG=kitling-dev \
     cargo run -p kitling --bin kitling-desktop -- --data-dir /tmp/kitling-dev
   ```

   For a fresh Library, run `rm -rf /tmp/kitling-dev` first.

2. Build the CLI from the same tree. `cargo run -p kitling` builds only the app, so the CLI
   can fall behind the app's schema:

   ```console
   cargo build -p kitling-cli
   ```

3. From the repository root, register a dev MCP server that targets the dev Library:

   ```console
   claude mcp add kitling-dev -- "$PWD/target/debug/kitling" --library /tmp/kitling-dev --require-app mcp
   ```

   With `--require-app`, the server fails with "app unavailable" when the dev app isn't running,
   instead of opening the Library itself. Disable any other `kitling` MCP server in `/mcp` while
   you test.

4. Start a new agent session (MCP servers load at startup) and call the tools.

The dev app and an installed Kitling use the same socket,
`~/Library/Application Support/Kitling/run/kitling.sock`. Run only one of them at a time.
