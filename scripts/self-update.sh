#!/usr/bin/env bash
# Update zenbot to the latest main and apply it: fetch origin/main into the install checkout, then
# its scripts/upgrade.sh (build there, restart once no session is working). Used by `zen upgrade`,
# /upgrade and the update notice; safe to run by hand.
#
# The install checkout (ZEN_INSTALL_SRC, default ~/.local/src/zenbot) is a git worktree of ZEN_REPO
# kept detached at origin/main and owned by this script, so the development checkout (ZEN_REPO, any
# branch, any local changes) is never touched or in the way. It shares ZEN_REPO's Rust build folders,
# so updates stay incremental. The kernel runs origin/main's copy of this script, not the
# working copy's.
set -euo pipefail
REPO=${ZEN_REPO:-$(cd "$(dirname "${BASH_SOURCE[0]:-.}")/.." && pwd)}
SRC=${ZEN_INSTALL_SRC:-$HOME/.local/src/zenbot}

echo "== fetch"
git -C "$REPO" fetch -q origin main || { echo "Not updating: could not fetch origin/main."; exit 2; }
if ! git -C "$SRC" rev-parse --is-inside-work-tree >/dev/null 2>&1; then
  if [ -e "$SRC" ] && [ -n "$(ls -A "$SRC" 2>/dev/null)" ]; then
    echo "Not updating: $SRC exists and is not a git checkout; move it or set ZEN_INSTALL_SRC."; exit 2
  fi
  git -C "$REPO" worktree prune
  mkdir -p "$(dirname "$SRC")"
  git -C "$REPO" worktree add -q --detach "$SRC" origin/main
fi
# This checkout is the script's own: whatever is in it gives way to origin/main.
git -C "$SRC" checkout -q --force --detach origin/main
git -C "$SRC" clean -qfd
for t in target crates/zen-matrix/target; do
  [ -e "$SRC/$t" ] || [ ! -d "$REPO/$t" ] || ln -s "$REPO/$t" "$SRC/$t"
done
echo "now at $(git -C "$SRC" log -1 --format='%h %s')"
exec "$SRC/scripts/upgrade.sh"
