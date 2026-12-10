#!/usr/bin/env python3
"""Validate local Markdown links and image paths across repository documentation."""

from __future__ import annotations

import json
import re
import subprocess
import sys
from pathlib import Path
from urllib.parse import unquote, urlsplit


# Matches regular links `[text](target)`, images `![alt](target)`, and HTML src/srcset.
MARKDOWN_LINK = re.compile(r"!?\[[^\]]*\]\(([^)\n]+)\)")
HTML_ASSET = re.compile(r"""(?:src|srcset)=["']([^"']+)["']""")
FENCED_CODE = re.compile(r"(?ms)^```.*?^```")


def git(root: Path, *args: str) -> str:
    result = subprocess.run(
        ["git", "-C", str(root), *args],
        check=True,
        capture_output=True,
        text=True,
    )
    return result.stdout


def repository_root(cwd: Path) -> Path:
    return Path(git(cwd, "rev-parse", "--show-toplevel").strip())


def markdown_files(root: Path) -> list[Path]:
    listed = git(
        root,
        "ls-files",
        "--cached",
        "--others",
        "--exclude-standard",
        "--",
        "*.md",
        # Vendored upstream crates and third-party test fixture skills keep their own links.
        ":(exclude)patches/**",
        ":(exclude)crates/harnesses/tests/fixtures/**",
        ":(exclude).claude/skills/kitling-gpui/references/upstream/**",
    )
    return sorted({root / line for line in listed.splitlines() if line and (root / line).exists()})


def strip_fenced_blocks(text: str) -> str:
    return FENCED_CODE.sub("", text)


def local_link_target(source: Path, raw_target: str) -> Path | None:
    target = raw_target.strip()
    if target.startswith("<") and ">" in target:
        target = target[1 : target.index(">")]
    else:
        target = target.split(maxsplit=1)[0]

    parsed = urlsplit(target)
    if parsed.scheme or parsed.netloc or not parsed.path:
        return None
    if parsed.path.startswith("/"):
        return None
    return (source.parent / unquote(parsed.path)).resolve()


def check_markdown_links(root: Path, files: list[Path]) -> list[str]:
    issues: list[str] = []
    for source in files:
        text = strip_fenced_blocks(source.read_text(encoding="utf-8"))
        targets = [m.group(1) for m in MARKDOWN_LINK.finditer(text)]
        targets.extend(m.group(1) for m in HTML_ASSET.finditer(text))
        for raw_target in targets:
            target = local_link_target(source, raw_target)
            if target is None:
                continue
            try:
                target.relative_to(root)
            except ValueError:
                issues.append(
                    f"{source.relative_to(root)} links outside the repository: {raw_target}"
                )
                continue
            if not target.exists():
                issues.append(
                    f"{source.relative_to(root)} links to missing file: {raw_target}"
                )
    return issues


def check(root: Path) -> list[str]:
    return check_markdown_links(root, markdown_files(root))


def check_mode(root: Path) -> int:
    issues = check(root)
    if issues:
        print("Documentation drift detected:")
        for issue in issues:
            print(f"- {issue}")
        return 1
    print("Documentation drift check passed.")
    return 0


def hook_mode(payload: dict[str, object]) -> int:
    cwd = Path(str(payload.get("cwd") or Path.cwd()))
    root = repository_root(cwd)
    issues = check(root)
    if not issues:
        print("{}")
        return 0

    reason = "Documentation drift check failed:\n" + "\n".join(f"- {issue}" for issue in issues)
    if payload.get("stop_hook_active"):
        print(json.dumps({"continue": False, "stopReason": reason}))
    else:
        print(json.dumps({"decision": "block", "reason": reason}))
    return 0


def main() -> int:
    if len(sys.argv) == 2 and sys.argv[1] == "--check":
        return check_mode(repository_root(Path.cwd()))
    try:
        payload = json.load(sys.stdin)
    except json.JSONDecodeError as error:
        print(f"invalid Codex hook input: {error}", file=sys.stderr)
        return 2
    return hook_mode(payload)


if __name__ == "__main__":
    raise SystemExit(main())
