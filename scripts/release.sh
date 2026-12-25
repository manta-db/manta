#!/usr/bin/env bash
# Cut a release: scripts/release.sh X.Y.Z[-rc.N]
# Bumps crate versions, Cargo.lock, RELEASE_DATE and CHANGELOG, then commits and tags.
# It does not push; it prints the push command.
set -euo pipefail

V="${1:-}"
if ! [[ "$V" =~ ^[0-9]+\.[0-9]+\.[0-9]+(-rc\.[0-9]+)?$ ]]; then
  echo "usage: $0 X.Y.Z[-rc.N]" >&2
  exit 1
fi

cd "$(git rev-parse --show-toplevel)"

if [ "$(git rev-parse --abbrev-ref HEAD)" != "main" ]; then
  echo "error: not on main" >&2
  exit 1
fi
if ! git diff --quiet || ! git diff --cached --quiet; then
  echo "error: tracked changes in the working tree; commit or stash first" >&2
  exit 1
fi
if git rev-parse -q --verify "refs/tags/v$V" >/dev/null; then
  echo "error: tag v$V already exists" >&2
  exit 1
fi

TODAY="$(date +%F)"
BASE="${V%%-*}"

# Fail before touching anything if the changelog has no Unreleased heading.
if ! grep -q $'^## \\[.*\\] - Unreleased\r\\?$' CHANGELOG.md; then
  echo "error: CHANGELOG.md has no '## [..] - Unreleased' heading" >&2
  exit 1
fi

# First `version = ` line in each crate manifest.
for f in crates/*/Cargo.toml; do
  NEW="$V" perl -i -pe 'if (!$d && s/^version = ".*"/version = "$ENV{NEW}"/) { $d = 1 }' "$f"
done
cargo update --workspace --offline || cargo update --workspace

NEW="$TODAY" perl -i -pe 's/(RELEASE_DATE: &str = ")[0-9-]+(")/$1$ENV{NEW}$2/' crates/manta-app/src/license/mod.rs

# First Unreleased heading: stable dates it; rc keeps a fresh Unreleased above the rc heading.
V="$V" BASE="$BASE" TODAY="$TODAY" perl -i -pe '
  if (!$d && /^## \[.*\] - Unreleased(\r?\n)$/) {
    $d = 1;
    my $nl = $1;
    $_ = ($ENV{V} eq $ENV{BASE})
      ? "## [$ENV{V}] - $ENV{TODAY}$nl"
      : "## [$ENV{BASE}] - Unreleased$nl$nl## [$ENV{V}] - $ENV{TODAY}$nl";
  }' CHANGELOG.md

git commit -am "release: v$V"
git tag -a "v$V" -m "v$V"

echo
echo "Release v$V committed and tagged. Push main first:"
echo "  git push origin main"
echo "Then, once CI is green on main (the release then skips its own CI run):"
echo "  git push origin v$V"
