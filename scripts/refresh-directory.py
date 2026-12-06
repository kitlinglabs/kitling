#!/usr/bin/env python3
"""Rebuilds the Kitling directory: crates/runtime/catalog/kitling-directory.json.

Run it by hand, commit the file, and ship a release; the app never asks skills.sh or GitHub for
these numbers. Needs `gh auth login`. Takes a few minutes.

    python3 scripts/refresh-directory.py

Four sources, each checked the same way:
- The public skills.sh leaderboard page, for skills and their install counts. It is a web page, not
  an API, so a change to the site can break this script but not the app.
- MAKERS, hand-kept below: what the "From the makers" sort lists.
- LISTED, hand-kept below: repositories always listed, though not as makers.
- GitHub search, for popular skill repositories and marketplaces with no install count. A repository
  must be about skills (see about_skills); one that only has a skill tucked inside stays out.

Listing rules are in docs/sources-plan.md, Phase 11. The limits below match what Kitling can fetch
(MAX_BUNDLE_* in crates/harnesses/src/bundle_entries.rs, MAX_TREE_ENTRIES in crates/runtime/src/git.rs),
so a listed entry can always be read. Everything read from a repository is display text, nothing more.
"""

import base64
import datetime as dt
import json
import pathlib
import re
import subprocess
import sys
import time
import urllib.request
from concurrent.futures import ThreadPoolExecutor

OUTPUT = pathlib.Path(__file__).parent.parent / "crates/runtime/catalog/kitling-directory.json"
LEADERBOARD = "https://skills.sh/"

MIN_STARS = 100
MAX_AGE_DAYS = 365
ACTIVE_WEEKS = 26
MAX_LEADERBOARD_ROWS = 600
MAX_SKILLS = 200
MAX_MARKETPLACES = 100
MAX_REPOSITORIES = 500
MAX_DESCRIPTION = 240

MAX_FILES = 1_000
MAX_FILE_BYTES = 10 * 1024 * 1024
MAX_TOTAL_BYTES = 50 * 1024 * 1024
MAX_TREE_ENTRIES = 5_000
# Most Resources one source may hold (enforced by the Library when it installs a source).
MAX_SKILLS_PER_SOURCE = 200

# The catalog files Kitling reads (CATALOG_FILES in crates/harnesses/src/marketplace/catalog.rs).
CATALOGS = (".claude-plugin/marketplace.json", ".agents/plugins/marketplace.json")
# A folder holding one of these is a plugin, which Kitling won't read as loose skills
# (HARNESS_PLUGIN_MANIFESTS in crates/harnesses/src/marketplace/plugin.rs).
PLUGIN_MANIFESTS = (".claude-plugin/plugin.json", ".codex-plugin/plugin.json")

# Listed under "From the makers". Stars count the whole repository, so one whose stars are for
# something else (anthropics/claude-code, for the tool itself) is left out.
MAKERS = (
    "anthropics/claude-plugins-official",
    "anthropics/knowledge-work-plugins",
    "anthropics/skills",
    "openai/plugins",
    "openai/skills",
    "google/skills",
    "google-gemini/gemini-skills",
    "microsoft/skills",
    "microsoft/azure-skills",
    "cursor/plugins",
    "huggingface/skills",
)

# Always listed, whatever search finds, but not under "From the makers". Each must be listable
# the same way a maker's is.
LISTED = ("janestreet/agent_skills",)

# Never listed, whatever the numbers say: an owner's request, abuse, or a product that passes
# about_skills but isn't a collection of skills. Lowercase.
DROPPED = {
    "dreammis/social-auto-upload",
    "gosom/google-maps-scraper",
    "htmlstreamofficial/preline",
    "kubesphere/kubesphere",
}

REPOSITORY_SEARCHES = (
    "topic:agent-skills",
    "topic:claude-skills",
    "topic:codex-skills",
    "agent skills in:name,description",
)
MARKETPLACE_SEARCHES = (
    "topic:claude-code-plugin",
    "topic:claude-code-plugins",
    "claude code plugins marketplace in:name,description",
    "codex plugins marketplace in:name,description",
)


# What a search result must mention, and where its skills must mostly live.
RELEVANT_WORDS = re.compile(r"skill|plugin|claude|codex|cursor")
SKILL_HOMES = ("skills",)
DOT_SKILL_HOMES = (".claude/skills/", ".agents/skills/", ".codex/skills/", ".cursor/skills/")


def api(path):
    """A GET through `gh`, or None when GitHub says no. GitHub answers an empty body while it
    computes something, so that is retried."""
    for attempt in range(4):
        result = subprocess.run(["gh", "api", path], capture_output=True, text=True, check=False)
        if result.returncode == 0 and result.stdout.strip():
            return json.loads(result.stdout)
        if "rate limit" in result.stderr.lower():
            time.sleep(60)
        elif result.returncode:
            return None
        else:
            time.sleep(2 * (attempt + 1))
    return None


def clean(text, limit=MAX_DESCRIPTION):
    text = "".join(ch for ch in re.sub(r"\s+", " ", text or "").strip() if ch.isprintable())
    return text if len(text) <= limit else text[: limit - 1].rsplit(" ", 1)[0] + "…"


def frontmatter(markdown):
    """`name` and `description` from a SKILL.md's frontmatter, folded lines included."""
    match = re.match(r"---\s*\n(.*?)\n---", markdown, re.S)
    if not match:
        return {}
    fields, current = {}, None
    for line in match.group(1).split("\n"):
        field = re.match(r"^(name|description):\s*(.*)$", line)
        if field:
            current = field.group(1)
            fields[current] = field.group(2).strip()
        elif re.match(r"^\w[\w-]*:", line):
            current = None
        elif current and line.startswith((" ", "\t")):
            fields[current] = f"{fields[current]} {line.strip()}".strip()
    return {
        key: "" if value in (">", "|", ">-", "|-") else value.lstrip(">|- ").strip().strip("\"'")
        for key, value in fields.items()
    }


def leaderboard_rows():
    request = urllib.request.Request(LEADERBOARD, headers={"User-Agent": "kitling-directory-refresh"})
    with urllib.request.urlopen(request, timeout=60) as response:
        page = response.read().decode("utf-8", "ignore")
    start = page.index("initialSkills")
    payload = page[start:]
    payload = payload[payload.index("[") :].replace('\\"', '"').replace("\\\\", "\\")
    rows, _ = json.JSONDecoder().raw_decode(payload)
    return rows[:MAX_LEADERBOARD_ROWS]


def listable(repo, today):
    return (
        repo
        and not repo["fork"]
        and not repo["archived"]
        and not repo["private"]
        and repo["full_name"].lower() not in DROPPED
        and (today - dt.date.fromisoformat(repo["pushed_at"][:10])).days <= MAX_AGE_DAYS
    )


def tree_of(repo):
    """Every path in `repo` with its size in bytes (None for a folder), or None if GitHub cut the
    listing short."""
    tree = api(f"repos/{repo['full_name']}/git/trees/{repo['default_branch']}?recursive=1")
    if not tree or tree.get("truncated"):
        return None
    return {entry["path"]: entry.get("size") for entry in tree["tree"]}


def fits(tree, folder):
    """Whether Kitling can fetch `folder` of `tree` (the repository's root when None)."""
    prefix = f"{folder}/" if folder else ""
    under = [size for path, size in tree.items() if path.startswith(prefix)]
    files = [size for size in under if size is not None]
    return (
        len(under) <= MAX_TREE_ENTRIES
        and len(files) <= MAX_FILES
        and sum(files) <= MAX_TOTAL_BYTES
        and all(size <= MAX_FILE_BYTES for size in files)
    )


def is_plugin(tree, folder):
    """Whether Kitling reads `folder` of `tree` (the root when empty) as a plugin or marketplace."""
    prefix = f"{folder}/" if folder else ""
    return any(f"{prefix}{name}" in tree for name in PLUGIN_MANIFESTS + CATALOGS)


def skill_folders(tree):
    """The outermost folders holding a SKILL.md, as Kitling counts them; "" is the root."""
    folders = sorted(
        path.rpartition("/")[0] for path in tree if path.rpartition("/")[2].lower() == "skill.md"
    )
    outermost = [
        folder
        for folder in folders
        if folder == "" or not any(other == "" or folder.startswith(f"{other}/") for other in folders)
    ]
    return [""] if "" in outermost else outermost


def active_weeks(repo, today):
    since = (today - dt.timedelta(weeks=ACTIVE_WEEKS)).isoformat()
    weeks = set()
    for page in range(1, 4):
        commits = api(f"repos/{repo['full_name']}/commits?since={since}T00:00:00Z&per_page=100&page={page}") or []
        for commit in commits:
            day = dt.date.fromisoformat(commit["commit"]["committer"]["date"][:10])
            weeks.add(day.isocalendar()[:2])
        if len(commits) < 100:
            break
    return min(len(weeks), ACTIVE_WEEKS)


def numbers(repo, today):
    """What every entry says about its repository."""
    owner, name = repo["full_name"].split("/")
    licence = (repo.get("license") or {}).get("spdx_id")
    return {
        "owner": owner,
        "repository": name,
        "licence": None if licence == "NOASSERTION" else licence,
        "stars": repo["stargazers_count"],
        "active_weeks": active_weeks(repo, today),
        "updated": repo["pushed_at"][:10],
        "created": repo["created_at"][:10],
    }


def about_skills(repo, folders):
    """Whether a search result is a collection of skills, not a product with one tucked inside: it
    says so, and most of its skills sit where people keep them."""
    words = " ".join([repo["name"], repo["description"] or "", *repo.get("topics", [])]).lower()
    kept = sum(
        folder == "" or "/" not in folder or folder.split("/")[0] in SKILL_HOMES or folder.startswith(DOT_SKILL_HOMES)
        for folder in folders
    )
    return bool(RELEVANT_WORDS.search(words)) and kept * 2 >= len(folders)


def common_parent(folders):
    parts = [folder.split("/") for folder in folders]
    shared = []
    for column in zip(*parts, strict=False):
        if len(set(column)) > 1:
            break
        shared.append(column[0])
    return "/".join(shared)


def whole_repository(repo, tree, today, maker=False):
    """A repository row: the root, else the folder holding its skills when the root is too big."""
    if not repo["description"]:
        return None
    folders = skill_folders(tree)
    if not folders or len(folders) > MAX_SKILLS_PER_SOURCE:
        return None
    path = "" if fits(tree, None) else common_parent(folders)
    if not fits(tree, path or None) or is_plugin(tree, path):
        return None
    entry = {
        "kind": "repository",
        "name": repo["name"],
        "description": clean(repo["description"]),
        "skills": len(folders),
        **numbers(repo, today),
    }
    if path:
        entry["path"] = path
    if maker:
        entry["maker"] = True
    return entry


def marketplace(repo, today, maker=False):
    entry = {
        "kind": "marketplace",
        "name": repo["name"],
        "description": clean(repo["description"]),
        **numbers(repo, today),
    }
    if maker:
        entry["maker"] = True
    return entry


def has_catalog(repo, tree):
    if tree is not None:
        return any(path in tree for path in CATALOGS)
    return any(api(f"repos/{repo['full_name']}/contents/{path}") for path in CATALOGS)


def skills_from_leaderboard(today):
    rows = leaderboard_rows()
    print(f"leaderboard: {len(rows)} rows")
    sources = list(dict.fromkeys(row["source"] for row in rows))

    def read(source):
        repo = api(f"repos/{source}")
        if not listable(repo, today) or repo["stargazers_count"] < MIN_STARS:
            return source, None
        # A renamed repository would be listed under a name it no longer has.
        if repo["full_name"].lower() != source.lower():
            return source, None
        tree = tree_of(repo)
        return source, (repo, tree, numbers(repo, today)) if tree else None

    with ThreadPoolExecutor(8) as pool:
        repositories = dict(pool.map(read, sources))

    def entry(row):
        known = repositories.get(row["source"])
        if not known:
            return None
        repo, tree, facts = known
        paths = sorted(
            (path for path in tree if path.endswith("/SKILL.md") and path.split("/")[-2] == row["skillId"]),
            key=len,
        )
        folder = paths[0].rpartition("/")[0] if paths else ""
        if not paths or not fits(tree, folder) or is_plugin(tree, folder):
            return None
        file = api(f"repos/{repo['full_name']}/contents/{paths[0]}")
        if not file or "content" not in file:
            return None
        fields = frontmatter(base64.b64decode(file["content"]).decode("utf-8", "ignore"))
        if not fields.get("description"):
            return None
        return {
            "kind": "skill",
            "name": clean(fields.get("name") or row["name"], 60),
            "path": paths[0].rpartition("/")[0],
            "description": clean(fields["description"]),
            "installs": row["installs"],
            **facts,
        }

    with ThreadPoolExecutor(8) as pool:
        return [found for found in pool.map(entry, rows) if found][:MAX_SKILLS]


def hand_kept(today, names, maker):
    entries, missing = [], []
    for full_name in names:
        repo = api(f"repos/{full_name}")
        tree = tree_of(repo) if listable(repo, today) else None
        if not repo or not listable(repo, today):
            missing.append(full_name)
        elif has_catalog(repo, tree):
            entries.append(marketplace(repo, today, maker=maker))
        elif tree and (found := whole_repository(repo, tree, today, maker=maker)):
            entries.append(found)
        else:
            missing.append(full_name)
    if missing:
        sys.exit(f"these can't be listed: {', '.join(missing)}. Fix MAKERS or LISTED, or the script.")
    return entries


def search(queries):
    """Repositories matching any query, most stars first. GitHub allows 30 searches a minute and
    gives at most 1,000 results for one."""
    found = {}
    for query in queries:
        for page in range(1, 11):
            url = (
                "search/repositories?per_page=100&sort=stars"
                f"&q={urllib.request.quote(f'{query} stars:>={MIN_STARS} fork:false archived:false')}&page={page}"
            )
            result = api(url)
            time.sleep(2.5)
            items = (result or {}).get("items", [])
            for repo in items:
                found[repo["full_name"].lower()] = repo
            if len(items) < 100:
                break
    return sorted(found.values(), key=lambda repo: -repo["stargazers_count"])


def from_search(today, listed):
    """Marketplaces and whole repositories nothing else lists, up to their caps, most stars first."""
    candidates = [
        repo
        for repo in search(REPOSITORY_SEARCHES + MARKETPLACE_SEARCHES)
        if listable(repo, today) and repo["full_name"].lower() not in listed
    ]
    print(f"search: {len(candidates)} candidates")

    def classify(repo):
        tree = tree_of(repo)
        if tree is None:
            return repo, None, None
        return repo, tree, has_catalog(repo, tree)

    marketplaces, repositories = [], []
    with ThreadPoolExecutor(8) as pool:
        for repo, tree, catalog in pool.map(classify, candidates):
            if tree is None:
                continue
            if catalog and repo["description"] and len(marketplaces) < MAX_MARKETPLACES:
                marketplaces.append(marketplace(repo, today))
            elif not catalog and len(repositories) < MAX_REPOSITORIES:
                found = whole_repository(repo, tree, today) if about_skills(repo, skill_folders(tree)) else None
                if found:
                    repositories.append(found)
    print(f"search: {len(marketplaces)} marketplaces, {len(repositories)} repositories")
    return marketplaces + repositories


def main():
    today = dt.date.today()
    skills = skills_from_leaderboard(today)
    print(f"skills: {len(skills)}")
    makers = hand_kept(today, MAKERS, maker=True) + hand_kept(today, LISTED, maker=False)
    print(f"makers and listed: {len(makers)}")
    listed = {f"{entry['owner']}/{entry['repository']}".lower() for entry in skills + makers}
    others = from_search(today, listed)
    entries = skills + makers + others
    if len(skills) < 50:
        sys.exit(f"only {len(skills)} skills: skills.sh may have changed. The file was not touched.")
    OUTPUT.write_text(
        json.dumps(
            {"format": "kitling-directory/1", "collected": today.isoformat(), "entries": entries},
            indent=1,
            ensure_ascii=False,
        )
        + "\n"
    )
    print(f"wrote {len(entries)} entries, {OUTPUT.stat().st_size // 1024} KiB, to {OUTPUT}")


if __name__ == "__main__":
    main()
