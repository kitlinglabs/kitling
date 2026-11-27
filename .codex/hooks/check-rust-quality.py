#!/usr/bin/env python3
"""Run Kitling's fast and full Rust quality gates from Codex hooks."""

from __future__ import annotations

import json
import subprocess
import sys
from pathlib import Path
from typing import Any


Command = tuple[str, ...]

FAST_COMMANDS: tuple[Command, ...] = (
    ("git", "diff", "--check"),
    ("cargo", "fmt", "--all", "--", "--check"),
    ("cargo", "check", "--locked", "--workspace", "--all-targets"),
)

FULL_COMMANDS: tuple[Command, ...] = (
    *FAST_COMMANDS,
    ("cargo", "test", "--locked", "--workspace", "--all-targets"),
    ("cargo", "clippy", "--locked", "--workspace", "--all-targets", "--", "-D", "warnings"),
)


def repository_root(cwd: Path) -> Path:
    result = subprocess.run(
        ["git", "-C", str(cwd), "rev-parse", "--show-toplevel"],
        check=True,
        capture_output=True,
        text=True,
    )
    return Path(result.stdout.strip())


def display_command(command: Command) -> str:
    return " ".join(command)


def compact_output(output: str, *, max_lines: int = 80, max_chars: int = 8_000) -> str:
    lines = output.strip().splitlines()
    if len(lines) > max_lines:
        lines = [*lines[: max_lines // 2], "... output truncated ...", *lines[-max_lines // 2 :]]
    compacted = "\n".join(lines)
    if len(compacted) > max_chars:
        compacted = f"{compacted[: max_chars // 2]}\n... output truncated ...\n{compacted[-max_chars // 2 :]}"
    return compacted


def run_commands(root: Path, commands: tuple[Command, ...]) -> list[str]:
    failures: list[str] = []
    for command in commands:
        try:
            result = subprocess.run(
                list(command),
                cwd=root,
                capture_output=True,
                text=True,
                timeout=540,
            )
        except FileNotFoundError as error:
            failures.append(f"{display_command(command)}\n{error}")
            continue
        except subprocess.TimeoutExpired:
            failures.append(f"{display_command(command)}\ntimed out after 540 seconds")
            continue

        if result.returncode == 0:
            continue

        output = compact_output("\n".join(part for part in (result.stdout, result.stderr) if part))
        output_suffix = f":\n{output}" if output else ""
        failures.append(
            f"{display_command(command)}\n"
            f"exit status {result.returncode}"
            f"{output_suffix}"
        )
    return failures


def hook_result(payload: dict[str, Any], failures: list[str]) -> int:
    if not failures:
        print("{}")
        return 0

    phase = "full Rust quality gate" if payload.get("hook_event_name") == "Stop" else "Rust check"
    reason = f"{phase} failed:\n\n" + "\n\n".join(failures)
    if payload.get("hook_event_name") == "Stop" and payload.get("stop_hook_active"):
        print(json.dumps({"continue": False, "stopReason": reason}))
    else:
        print(json.dumps({"decision": "block", "reason": reason}))
    return 0


def main() -> int:
    if len(sys.argv) == 2 and sys.argv[1] == "--check":
        root = repository_root(Path.cwd())
        failures = run_commands(root, FULL_COMMANDS)
        if failures:
            print("Rust quality gate failed:\n\n" + "\n\n".join(failures))
            return 1
        print("Rust quality gate passed.")
        return 0

    try:
        payload = json.load(sys.stdin)
    except json.JSONDecodeError as error:
        print(f"invalid Codex hook input: {error}", file=sys.stderr)
        return 2

    cwd = Path(str(payload.get("cwd") or Path.cwd()))
    root = repository_root(cwd)
    commands = FULL_COMMANDS if payload.get("hook_event_name") == "Stop" else FAST_COMMANDS
    return hook_result(payload, run_commands(root, commands))


if __name__ == "__main__":
    raise SystemExit(main())
