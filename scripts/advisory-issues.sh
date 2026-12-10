#!/usr/bin/env bash
# SPDX-FileCopyrightText: Copyright (c) 2026 Contributors to the Eclipse Foundation
# SPDX-License-Identifier: Apache-2.0
#
# Run the advisories task and keep one GitHub issue labeled `advisory` open per
# finding: open an issue for a new finding, reopen a closed one that is reported
# again and close an open one that is no longer reported. A hidden key in the
# issue body ties it to its finding.
#
# Usage:
#   GH_REPO=OWNER/REPO RUN_URL=URL scripts/advisory-issues.sh
#
#   GH_REPO   repository holding the issues
#   RUN_URL   link added to the reopen and close comments

set -euo pipefail

: "${GH_REPO:?}" "${RUN_URL:?}"

tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT

# The scan runs without the token.
env -u GH_TOKEN mise run advisories --format json 2> "$tmp/deny.jsonl" || true
jq -cR 'fromjson?' "$tmp/deny.jsonl" > "$tmp/deny.json"
# Without a summary, or with the crates index unread, the scan is incomplete.
jq -se '
  any(.type == "summary")
  and all(.fields.code | IN("index-failure", "index-cache-load-failure") | not)
' "$tmp/deny.json" > /dev/null || { cat "$tmp/deny.jsonl" >&2; exit 1; }

jq -s '
  # Keeps the advisory text from notifying users and linking issues.
  def inert: gsub("(?<![\\w/])@(?=[A-Za-z0-9])"; "@&#8203;") | gsub("(?<![\\w/&])#(?=[0-9])"; "#&#8203;");
  map(select(.type == "diagnostic" and .fields.severity == "error") | .fields
    | (.graphs[0].Krate // error(.message)) as $crate
    | (.advisory.id // "\($crate.name)@\($crate.version)") as $key
    | {
        key: $key,
        title: "fix(deps): \($key) \(if .advisory then "\($crate.name): \(.advisory.title)" else "is yanked" end)",
        notes: [.notes[]? | inert],
        users: [.graphs[].parents[]?.Krate | "`\(.name) \(.version)`"]
      })
  | group_by(.key)
  | map({
      key: .[0].key,
      title: .[0].title,
      body: (.[0].notes + [
        "Used by \(map(.users[]) | unique | join(", ")).",
        "Update or replace the dependency, or add an ignore with a reason to `deny.toml`.",
        "<!-- advisory-key: \(.[0].key) -->"
      ] | join("\n\n"))
    })
' "$tmp/deny.json" > "$tmp/findings.json"

gh api "repos/$GH_REPO/labels/advisory" --silent \
  || gh label create advisory --color B60205 --description "Unsound, unmaintained or yanked crate reported by cargo-deny"
gh issue list --label advisory --state all --limit 1000 --json number,state,title,body > "$tmp/issues.json"

jq -nc --slurpfile findings "$tmp/findings.json" --slurpfile issues "$tmp/issues.json" '
  $findings[0] as $findings
  | [$issues[0][] | . + {key: (.body | capture("<!-- advisory-key: (?<key>\\S+) -->").key)}] as $issues
  | ($findings[] | . as $finding | [$issues[] | select(.key == $finding.key)] as $matches
      | if any($matches[]; .state == "OPEN") then empty
        elif $matches == [] then {action: "create", title, body}
        else {action: "reopen", number: ($matches | max_by(.number).number), key}
        end),
    ($issues[] | select(.state == "OPEN" and (.key | IN($findings[].key) | not)) | {action: "close", number})
' > "$tmp/actions.jsonl"

failed=0
while read -r -u 3 action; do
  number=$(jq -r '.number // empty' <<< "$action")
  case $(jq -r .action <<< "$action") in
    create)
      jq -r .body <<< "$action" > "$tmp/body.md"
      gh issue create --label advisory --title "$(jq -r .title <<< "$action")" --body-file "$tmp/body.md" || failed=1
      ;;
    reopen)
      gh issue reopen "$number" --comment "cargo-deny reports this again: $RUN_URL. To keep it closed, add \`$(jq -r .key <<< "$action")\` with a reason to the advisories ignore list in \`deny.toml\`." \
        || failed=1
      ;;
    close) gh issue close "$number" --reason completed --comment "cargo-deny no longer reports this: $RUN_URL" || failed=1 ;;
  esac
done 3< "$tmp/actions.jsonl"
exit "$failed"
