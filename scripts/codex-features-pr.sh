#!/usr/bin/env bash
# Open a pull request that classifies Codex features zenbot doesn't know yet, for the owner to
# review. Called by update-engines.sh when `zen-engine codex-features` names features on by default
# in a Codex release that are in neither DISABLED nor REVIEWED (crates/zen-engine/src/codex.rs);
# safe to run by hand.
#
#   scripts/codex-features-pr.sh VERSION FEATURE...
#
# 1. Skips when a PR for VERSION was already opened (open, merged or closed: a closed one is the
#    owner's no) or when origin/main already lists every FEATURE (merged, not yet installed).
# 2. Gathers the evidence from Codex's own source at rust-vVERSION: each feature's spec, its doc
#    comment and where the code reads it (app server, TUI, core…).
# 3. Asks one model to classify each feature, through `zen-engine complete`: a completion with no
#    tools, so whatever the Codex source says can only change the proposal, never act. Anything
#    that gives the model a tool, acts outside zen's tools or is unclear goes in DISABLED.
# 4. Adds the features to the two lists in a temporary worktree of origin/main, builds zen-engine,
#    runs its unit tests and `codex-features` against Codex VERSION (installed under a temporary
#    npm prefix, the live Codex untouched), and opens the PR only if all pass.
# 5. Pushes branch auto/codex-features-VERSION and opens the PR without auto-merge: the owner
#    reviews and merges. Older open auto/codex-features-* PRs are closed as superseded.
#
# Prints one line with the result; exits 1 if it couldn't open the PR. ZEN_CODEX_PR=0 turns it off;
# ZEN_CODEX_PR_MODEL picks the model (default claude/claude-opus-5-5); ZEN_CODEX_PR_DRY=1 does
# everything but push and open the PR. ZEN_CODEX_PR_BASE (default origin/main) is the commit to start
# from, for testing.
set -uo pipefail
REPO="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
export PATH="$HOME/.local/bin:$HOME/.local/node/bin:$HOME/.cargo/bin:/usr/local/bin:/usr/bin:/bin:$PATH"
GH_REPO=Zegoverno/zenbot
FILE=crates/zen-engine/src/codex.rs
MODEL=${ZEN_CODEX_PR_MODEL:-claude/claude-opus-5-5}
BASE=${ZEN_CODEX_PR_BASE:-origin/main}

fail() { echo "codex features PR: $*"; exit 1; }
[ "${ZEN_CODEX_PR:-1}" != 0 ] || { echo "codex features PR: off (ZEN_CODEX_PR=0)"; exit 0; }
[ $# -ge 2 ] || { echo "usage: $0 VERSION FEATURE..." >&2; exit 2; }
VER=$1; shift
[[ "$VER" =~ ^[0-9]+\.[0-9]+\.[0-9]+([.-][0-9A-Za-z.-]+)?$ ]] || fail "not a version: $VER"
FEATURES=()
for f in "$@"; do
  f=${f%,}
  [[ "$f" =~ ^[a-z0-9_]+$ ]] || fail "not a feature name: $f"
  FEATURES+=("$f")
done
for c in git gh jq cargo npm perl; do command -v "$c" >/dev/null || fail "needs $c"; done
BRANCH="auto/codex-features-$VER"

# ---- 1. already done? ----
prev=$(gh pr list --repo "$GH_REPO" --head "$BRANCH" --state all --json number,state --jq '.[0] | select(.) | "#\(.number) \(.state)"' 2>/dev/null) \
  || fail "can't list pull requests (gh signed in?)"
if [ -n "$prev" ]; then
  echo "codex features PR: $prev already proposes Codex $VER's features (${prev#* } — merge it, then upgrade zenbot)"
  exit 0
fi
git -C "$REPO" fetch -q origin main || fail "can't fetch origin main"
missing=()
main_src=$(git -C "$REPO" show "$BASE:$FILE") || fail "no $FILE on $BASE"
for f in "${FEATURES[@]}"; do grep -q "\"$f\"" <<<"$main_src" || missing+=("$f"); done
if [ ${#missing[@]} -eq 0 ]; then
  echo "codex features PR: main already classifies ${FEATURES[*]}; upgrade zenbot so the engines job can install Codex $VER"
  exit 0
fi
FEATURES=("${missing[@]}")

TMP=$(mktemp -d)
WT="$TMP/zenbot"
cleanup() { git -C "$REPO" worktree remove --force "$WT" >/dev/null 2>&1; rm -rf "$TMP"; }
trap cleanup EXIT

# ---- 2. evidence from Codex's source ----
git clone -q --depth 1 --branch "rust-v$VER" https://github.com/openai/codex "$TMP/codex" 2>/dev/null || fail "can't clone openai/codex at rust-v$VER"
RS="$TMP/codex/codex-rs"
SPECS="$RS/features/src/lib.rs"
[ -f "$SPECS" ] || fail "no codex-rs/features/src/lib.rs at rust-v$VER (layout changed: classify by hand)"
evidence() {
  local f=$1 variant
  # The FeatureSpec whose key is the feature, and the variant on its `id:` line.
  variant=$(grep -B3 "key: \"$f\"," "$SPECS" | grep -o 'Feature::[A-Za-z0-9]*' | tail -1 | cut -d: -f3)
  echo "### $f"
  [ -n "$variant" ] || { echo "(no FeatureSpec with this key found)"; return; }
  echo "Variant: Feature::$variant"
  echo "Doc comment:"
  awk -v v="$variant" '/^ *\/\/\//{doc=doc $0 "\n"; next} $1 == v"," {printf "%s", doc; exit} {doc=""}' "$SPECS"
  echo "Spec:"
  grep -B2 -A3 "key: \"$f\"," "$SPECS"
  echo "Read in (path:line, tests excluded):"
  ( cd "$RS" && grep -rn --include='*.rs' -e "Feature::$variant\b" -e "\"$f\"" . \
      | grep -v -e '^./features/src/lib.rs' -e '_tests\.rs:' -e '/tests/' -e '/test_' | head -12 ) || true
  echo "Context of the first reads:"
  ( cd "$RS" && grep -rln --include='*.rs' "Feature::$variant\b" . | grep -v -e '^./features/' -e '_tests\.rs' -e '/tests/' | head -4 \
      | while read -r p; do echo "--- $p"; grep -n -B6 -A10 "Feature::$variant\b" "$p" | head -40; done ) || true
}
EVID="$TMP/evidence.md"
for f in "${FEATURES[@]}"; do evidence "$f"; echo; done > "$EVID"
EVID_TEXT=$(head -c 60000 "$EVID")

# ---- 3. the classification ----
LISTS=$(awk '/^\/\/\/ Codex features zen turns off/{on=1} on{print} on && /^\];/{n++; if(n==2) exit}' <<<"$main_src")
SYSTEM="You review Codex CLI features for zenbot, a harness that drives \`codex app-server\` with Codex's own tools off: every action must go through zenbot's own tools so its kernel records it. Answer with one JSON object and nothing else."
PROMPT=$(cat <<EOF
Codex $VER turns these features on by default and zenbot has not classified them: ${FEATURES[*]}.

Put each in one list:
- DISABLED: it gives the model a tool or capability of its own, acts outside zenbot's tools (files, shell, network, MCP, plugins, skills, memory, other agents' data), changes what the model sees in a way zenbot doesn't control (zen keeps a fixed prefix of instructions and tools), or you can't tell from the evidence. When in doubt, DISABLED: turning a feature off is safe.
- REVIEWED: it gives the model nothing to act with and stays outside the app server's behaviour towards the model: transport, pacing, compaction, Codex's own TUI or daemon (zen never runs the TUI), telemetry.

The lists as they are today, with the comments explaining past choices (follow their style):
\`\`\`rust
$LISTS
\`\`\`

Evidence from Codex's source at rust-v$VER:
$EVID_TEXT

Reply with exactly this JSON (no code fence):
{"features":[{"name":"<feature>","list":"DISABLED"|"REVIEWED","confidence":"high"|"low","why":"<one sentence, citing the code paths that decide it>"}],
 "disabled_comment":"<the comment for the features you put in DISABLED, one paragraph in the lists' style, starting with \"$VER: \"; empty if none>",
 "reviewed_comment":"<the same for REVIEWED; empty if none>"}
EOF
)
REQ=$(jq -nc --arg m "$MODEL" --arg s "$SYSTEM" --arg p "$PROMPT" '{jsonrpc:"2.0",id:1,method:"complete",params:{model:$m,system:$s,prompt:$p}}')
ENGINE=""
for b in "$HOME/.zenbot/bin/zen-engine" "$REPO/target/release/zen-engine"; do [ -x "$b" ] && { ENGINE=$b; break; }; done
[ -n "$ENGINE" ] || fail "no zen-engine binary"
RES=$(cd "$TMP" && echo "$REQ" | timeout 600 "$ENGINE" 2>/dev/null | head -1)
TEXT=$(jq -r '.result.text // empty' <<<"$RES" 2>/dev/null)
[ -n "$TEXT" ] || fail "the model gave no answer: $(jq -r '.result.error // .error.message // "nothing"' <<<"$RES" 2>/dev/null | head -c 300)"
# The JSON object: from the first { to the last }, whatever surrounds it.
ANSWER=$(perl -0ne 'print $1 if /(\{.*\})/s' <<<"$TEXT")
jq -e . >/dev/null 2>&1 <<<"$ANSWER" || fail "the model's answer isn't JSON: $(head -c 300 <<<"$TEXT")"
# Exactly the features asked about, each in one of the two lists.
got=$(jq -r '[.features[] | select(.list == "DISABLED" or .list == "REVIEWED") | .name] | sort | join(" ")' <<<"$ANSWER")
want=$(printf '%s\n' "${FEATURES[@]}" | sort | paste -sd' ')
[ "$got" = "$want" ] || fail "the model classified [$got], expected [$want]"

# ---- 4. apply, build, check ----
git -C "$REPO" worktree add -q --detach "$WT" "$BASE" || fail "can't create a worktree"
# comment_lines TEXT: the paragraph as `    // ` lines of at most ~100 columns, one line of text
# only (no newlines or control characters from the model).
comment_lines() { printf '%s\n' "$(tr -d '\000-\037' <<<"$1" | fold -s -w 92)" | sed 's/ *$//; s/^/    \/\/ /'; }
names_line() { jq -r --arg l "$1" '[.features[] | select(.list == $l) | "\"\(.name)\""] | join(", ")' <<<"$ANSWER"; }
block() {
  local list=$1 key=$2 names comment
  names=$(names_line "$list")
  [ -n "$names" ] || return 0
  comment=$(jq -r --arg k "$key" '.[$k] // ""' <<<"$ANSWER")
  [ -n "$comment" ] || comment="$VER: classified by the engines job; see the pull request."
  comment_lines "$comment"
  echo "    $names,"
}
DBLOCK=$(block DISABLED disabled_comment) RBLOCK=$(block REVIEWED reviewed_comment)
export DBLOCK RBLOCK
# Insert each block before the `];` that closes its list.
perl -0pi -e '
  s/(const DISABLED: &\[&str\] = &\[\n.*?)(\n\];)/$1 . ($ENV{DBLOCK} ne "" ? "\n$ENV{DBLOCK}" : "") . $2/se;
  s/(const REVIEWED: &\[&str\] = &\[\n.*?)(\n\];)/$1 . ($ENV{RBLOCK} ne "" ? "\n$ENV{RBLOCK}" : "") . $2/se;
' "$WT/$FILE"
for f in "${FEATURES[@]}"; do grep -q "\"$f\"" "$WT/$FILE" || fail "couldn't add $f to $FILE"; done

export CARGO_TARGET_DIR="$REPO/target"
( cd "$WT" && cargo build -q -p zen-engine ) >"$TMP/build.log" 2>&1 || fail "zen-engine doesn't build: $(tail -3 "$TMP/build.log")"
( cd "$WT" && cargo test -q -p zen-engine ) >"$TMP/test.log" 2>&1 || fail "zen-engine's tests fail: $(grep -m3 -E 'panicked|FAILED' "$TMP/test.log")"
npm install -q --no-audit --no-fund --prefix "$TMP/codex-$VER" "@openai/codex@$VER" >/dev/null 2>&1 || fail "can't install Codex $VER to test with"
CHECK=$(PATH="$TMP/codex-$VER/node_modules/.bin:$PATH" timeout 120 "$CARGO_TARGET_DIR/debug/zen-engine" codex-features 2>&1)
[[ "$CHECK" == "codex features: every feature"* ]] || fail "the check still fails on Codex $VER: $CHECK"

# ---- 5. the pull request ----
TABLE=$(jq -r '.features[] | "| `\(.name)` | \(.list) | \(.confidence // "?") | \(.why | gsub("[|\n]"; " ")) |"' <<<"$ANSWER")
LOW=$(jq -r '[.features[] | select(.confidence != "high") | .name] | join(", ")' <<<"$ANSWER")
BODY=$(cat <<EOF
The engines job rolled Codex $VER back because it turns on features zenbot hasn't classified. This PR proposes a list for each one, drafted by \`$MODEL\` from Codex's source at \`rust-v$VER\` (a completion with no tools). **Review each line before merging**: DISABLED turns the feature off in every zen thread; REVIEWED leaves it on.

| Feature | List | Confidence | Why |
|---|---|---|---|
$TABLE
${LOW:+
Low confidence, read the evidence: $LOW
}
Checked on the VM: zen-engine builds, its unit tests pass, and \`zen-engine codex-features\` against Codex $VER says: \`$CHECK\`

After merging, upgrade zenbot; the next engines run (or \`zen jobs run engines\`) installs Codex $VER.

<details><summary>Evidence given to the model</summary>

\`\`\`
$(head -c 40000 "$EVID")
\`\`\`
</details>

Opened by \`scripts/codex-features-pr.sh\` (engines job). Not set to auto-merge.
EOF
)
MSG="codex: classify the $VER default-on features (proposed)

The engines job rolled Codex $VER back: ${FEATURES[*]} are on by default and in
neither DISABLED nor REVIEWED. Proposed by $MODEL from Codex's source; zen-engine's
tests and codex-features pass on $VER. For the owner's review."
if [ -n "${ZEN_CODEX_PR_DRY:-}" ]; then
  echo "codex features PR (dry run): would open $BRANCH:"
  git -C "$WT" diff
  echo "$BODY"
  exit 0
fi
git -C "$WT" checkout -q -b "$BRANCH" || fail "can't create branch $BRANCH"
git -C "$WT" commit -q -am "$MSG" || fail "can't commit"
git -C "$WT" push -q origin "$BRANCH" 2>"$TMP/push.log" || fail "can't push: $(tail -1 "$TMP/push.log")"
URL=$(gh pr create --repo "$GH_REPO" --head "$BRANCH" --base main --title "codex: classify the $VER default-on features (proposed)" --body "$BODY" 2>&1) \
  || fail "can't open the PR: $URL"
num=${URL##*/}
# Older proposals are superseded: this one starts from main and covers every feature still unknown.
gh pr list --repo "$GH_REPO" --state open --json number,headRefName \
  --jq ".[] | select(.headRefName | startswith(\"auto/codex-features-\")) | select(.number != $num) | .number" 2>/dev/null \
  | while read -r old; do gh pr close "$old" --repo "$GH_REPO" --delete-branch --comment "Superseded by #$num." >/dev/null 2>&1; done
echo "codex features PR: opened $URL classifying ${FEATURES[*]} for your review"
