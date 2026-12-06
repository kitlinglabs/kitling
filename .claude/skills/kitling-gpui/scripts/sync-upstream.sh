#!/usr/bin/env bash
# Copies GPUI Kit's own agent skill (`skills/gpui-kit` of longbridge/gpui-kit), at the
# revision Kitling pins in the root Cargo.toml, into ../references/upstream, unchanged.
# Run it after bumping gpui-component; `cargo xtask skills` (a verify gate) fails until it has run.
#
# Reads the source from Cargo's git checkout of that revision when it exists, else fetches it.
set -euo pipefail

skill_dir=$(cd "$(dirname "$0")/.." && pwd -P)
repo=$(git -C "$skill_dir" rev-parse --show-toplevel)
dest="$skill_dir/references/upstream"

rev=$(grep -m1 -o '^gpui-component = { git = "https://github.com/longbridge/gpui-kit", rev = "[0-9a-f]\{40\}"' "$repo/Cargo.toml" |
	grep -o '[0-9a-f]\{40\}') || {
	echo "no gpui-component git rev in $repo/Cargo.toml" >&2
	exit 2
}

src=""
for candidate in "${CARGO_HOME:-$HOME/.cargo}"/git/checkouts/gpui-kit-*/"${rev:0:7}"; do
	if [[ -f "$candidate/skills/gpui-kit/SKILL.md" ]]; then
		src=$candidate
		break
	fi
done
if [[ -z "$src" ]]; then
	work=$(mktemp -d)
	trap 'rm -rf "$work"' EXIT
	git -C "$work" init --quiet
	git -C "$work" fetch --quiet --depth 1 https://github.com/longbridge/gpui-kit "$rev"
	git -C "$work" checkout --quiet FETCH_HEAD
	src=$work
fi

rm -rf "$dest"
mkdir -p "$dest"
# Renamed so no skill loader discovers a second, umbrella-crate `gpui-kit` skill here.
cp "$src/skills/gpui-kit/SKILL.md" "$dest/UPSTREAM-SKILL.md"
cp -R "$src/skills/gpui-kit/references" "$dest/references"
cp "$src/LICENSE-APACHE" "$dest/LICENSE-APACHE"
echo "$rev" >"$dest/REVISION"
echo "Copied skills/gpui-kit at $rev from $src"
