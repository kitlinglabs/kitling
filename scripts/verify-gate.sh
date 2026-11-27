#!/bin/sh
# Claude Code hooks for the verify Stop gate (crates/gpui-verify-xtask/src/gate.rs).
#
#   verify-gate.sh edited       PostToolUse Edit|Write|MultiEdit|NotebookEdit
#   verify-gate.sh before-bash  PreToolUse Bash
#   verify-gate.sh after-bash   PostToolUse Bash
#   verify-gate.sh stop         Stop (the default)
#
# The recording events mark a session that changed apps/desktop/ or crates/ itself. `stop`
# blocks (exit 2, reason on stderr) only such a session, until a passing gated
# `cargo xtask verify` covers the tree, and lets it stop with a warning after 3 consecutive
# blocks on an unchanged tree. Other sessions sharing the tree never block this one.
#
# The `verify-gate` binary depends on no app crate, so deciding never compiles the code under
# review.
set -u

event=${1:-stop}
input=$(cat)
cd "$(dirname "$0")/.." || exit 0
binary="${CARGO_TARGET_DIR:-target}/debug/verify-gate"

gate() {
    printf '%s' "$input" | "$@" --watch apps/desktop --watch crates --command "cargo xtask verify"
}

if [ "$event" != stop ]; then
    # Never fail a tool call. The built binary keeps this to one git status per call; the first
    # call builds it, and `stop` rebuilds it whenever its sources change.
    [ -x "$binary" ] || cargo --quiet build --locked -p gpui-verify-xtask --bin verify-gate >/dev/null 2>&1
    [ -x "$binary" ] && gate "$binary" "$event" >/dev/null 2>&1
    exit 0
fi

gate cargo --quiet run --locked -p gpui-verify-xtask --bin verify-gate -- stop
status=$?
case $status in
    0 | 2) exit "$status" ;;
esac

# The gate itself could not run (it does not build, cargo is missing). Block once, but never
# loop on a broken gate.
if printf '%s' "$input" | grep -Eq '"stop_hook_active"[[:space:]]*:[[:space:]]*true'; then
    echo "verify-gate: WARNING: the gate failed (exit $status); stopping with UNVERIFIED changes." >&2
    exit 0
fi
echo "verify-gate: the gate failed (exit $status); fix it, then run \`cargo xtask verify --changed\`." >&2
exit 2
