#!/usr/bin/env python3
"""Validate the repository facts that technical documentation depends on."""

from __future__ import annotations

import json
import re
import subprocess
import sys
from pathlib import Path
from urllib.parse import unquote, urlsplit


MARKDOWN_LINK = re.compile(r"(?<!!)\[[^\]]+\]\(([^)\n]+)\)")
PORTABLE_SCHEMA = re.compile(
    r"pub const CURRENT_PORTABLE_PACKAGE_VERSION:\s*u8\s*=\s*(\d+)"
)
DATABASE_SCHEMA = re.compile(r"const DATABASE_SCHEMA_VERSION:\s*u32\s*=\s*(\d+)")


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
        # Vendored upstream crates keep their own READMEs, links and all.
        ":(exclude)patches/**",
    )
    return sorted({root / line for line in listed.splitlines() if line})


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
        text = source.read_text(encoding="utf-8")
        for match in MARKDOWN_LINK.finditer(text):
            target = local_link_target(source, match.group(1))
            if target is None:
                continue
            try:
                target.relative_to(root)
            except ValueError:
                issues.append(f"{source.relative_to(root)} links outside the repository: {match.group(1)}")
                continue
            if not target.exists():
                issues.append(f"{source.relative_to(root)} links to missing file: {match.group(1)}")
    return issues


def source_versions(root: Path) -> tuple[str, str] | None:
    models = (root / "crates/domain/src/library.rs").read_text(encoding="utf-8")
    schema = (root / "crates/storage/src/library_store/schema.rs").read_text(encoding="utf-8")
    portable = PORTABLE_SCHEMA.search(models)
    database = DATABASE_SCHEMA.search(schema)
    if portable is None or database is None:
        return None
    return portable.group(1), database.group(1)


def check_schema_contract(root: Path) -> list[str]:
    versions = source_versions(root)
    if versions is None:
        return ["could not read the portable/database schema version constants"]

    portable, database = versions
    required_docs = [root / "README.md", root / "architecture.md", root / "apps/desktop/README.md"]
    issues: list[str] = []
    for path in required_docs:
        text = path.read_text(encoding="utf-8")
        relative = path.relative_to(root)
        if f"schema-v{portable}" not in text:
            issues.append(f"{relative} does not name portable schema-v{portable}")
        if f"database-schema-v{database}" not in text:
            issues.append(f"{relative} does not name local database-schema-v{database}")
        for line_number, line in enumerate(text.splitlines(), start=1):
            portable_reference = re.search(rf"schema(?:-| )v{portable}\b[^.\n]{{0,80}}", line, re.IGNORECASE)
            if portable_reference and re.search(
                r"SQLite|database|authoritative|authority|index|workspace\.db|local",
                portable_reference.group(0),
                re.IGNORECASE,
            ):
                issues.append(
                    f"{relative}:{line_number} couples portable schema-v{portable} to local SQLite/database state"
                )
    return issues


def check(root: Path) -> list[str]:
    files = markdown_files(root)
    return check_markdown_links(root, files) + check_schema_contract(root)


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
