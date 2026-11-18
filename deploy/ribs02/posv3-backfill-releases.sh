#!/usr/bin/env bash
# Backfill GitHub Releases for POS v3 builds that were made before Flow numbered them (radiance-flow#32). Run once, by
# hand, by the orchestrator after the owner's dialog. It makes the same Release, with the same notes, as `push` of
# deploy/ribs02/flow-posv3-build (docs/POSV3-CI.md): POST /repos/Radiance-Philippines/radiance-pos/releases with
# tag_name v<version>, target_commitish <deploy commit>, name "POS v3 <version>" and the notes of the PRs merged on main
# between the previous release's main commit (exclusive) and this one's (inclusive).
#
#   posv3-backfill-releases.sh [--dry-run] [--repo <radiance-pos clone or bare repo>] --token-file <file> < lines
#
# Each stdin line is `<version> <deploy_commit> <main_sha> <prev_main_sha|->` (any git revision: abbreviated shas are
# resolved to full ones here; `-` means no previous release, so no PR list). Blank lines and # comments are skipped.
# --repo defaults to the current directory; it needs origin/main and origin/deploy fetched (git fetch origin main deploy).
# --dry-run prints each request and sends nothing (no token file needed). A tag that already exists is reported and the
# run goes on with the next line; the exit status is 1 if any line failed. The token goes to curl only through `-K -`
# (stdin), never argv or env. Create the lines oldest first: GitHub marks the newest created as "latest".
#
#   posv3-backfill-releases.sh --dry-run --repo ~/Github/radiance-pos <<'EOF'
#   2026.11.18.1 2120a9b fa692e9 -
#   2026.11.18.2 6db7256 81ef22f fa692e9
#   2026.11.18.3 177c509 31d7ecb 81ef22f
#   2026.11.18.4 f8e289e 1a25279 31d7ecb
#   EOF
set -Eeuo pipefail

API="${FLOW_POSV3_BACKFILL_API:-https://api.github.com}"   # a test points it at a local stub
REPO_PATH="."
TOKEN_FILE=""
DRY=""
while [[ $# -gt 0 ]]; do
    case "$1" in
        --dry-run) DRY=1; shift ;;
        --repo) REPO_PATH="${2:?--repo needs a path}"; shift 2 ;;
        --token-file) TOKEN_FILE="${2:?--token-file needs a file}"; shift 2 ;;
        *) echo "usage: $0 [--dry-run] [--repo <path>] --token-file <file> < '<version> <deploy_commit> <main_sha> <prev_main_sha|->' lines" >&2; exit 2 ;;
    esac
done
die() { echo "✗ $*" >&2; exit 2; }
# the token only ever goes to GitHub, or to a stub on this machine (the harness)
[[ "$API" == "https://api.github.com" || "$API" =~ ^http://127\.0\.0\.1:[0-9]+$ ]] || die "FLOW_POSV3_BACKFILL_API must be https://api.github.com or http://127.0.0.1:<port>"
for c in git curl grep sed sort tr; do command -v "$c" > /dev/null || die "$c is not installed"; done
if [[ -z "$DRY" ]]; then [[ -s "$TOKEN_FILE" ]] || die "--token-file is required (and must not be empty) unless --dry-run"; fi
export GIT_TERMINAL_PROMPT=0 GIT_CONFIG_GLOBAL=/dev/null GIT_CONFIG_SYSTEM=/dev/null LANG=C.UTF-8 LC_ALL=C.UTF-8
export GIT_CONFIG_COUNT=1 GIT_CONFIG_KEY_0=safe.directory GIT_CONFIG_VALUE_0='*'
if [[ -d "$REPO_PATH/.git" ]]; then g() { git -C "$REPO_PATH" "$@"; }; else g() { git --git-dir="$REPO_PATH" "$@"; }; fi
g rev-parse --git-dir > /dev/null 2>&1 || die "$REPO_PATH is not a git repository"
work="$(mktemp -d)"
trap 'rm -rf -- "$work"' EXIT

json_str() {   # the inside of a JSON string: control characters dropped but tab, newline and return; then escaped
    local s
    s="$(printf '%s' "$1" | tr -d '\000-\010\013\014\016-\037')"
    s="${s//\\/\\\\}"; s="${s//\"/\\\"}"; s="${s//$'\n'/\\n}"; s="${s//$'\t'/\\t}"; s="${s//$'\r'/\\r}"
    printf '%s' "$s"
}
# the same function as `release_notes` in flow-posv3-build (the harness compares the two)
release_notes() {   # <sha> <prev sha or empty>
    local s="$1" prev="$2" rec subj body title lines="" issues n
    printf 'Built from %s (main)\n' "${s:0:7}"
    [[ -n "$prev" ]] || return 0
    while IFS= read -r -d $'\x1e' rec; do
        rec="${rec#$'\n'}"
        subj="${rec%%$'\x1f'*}"; body="${rec#*$'\x1f'}"
        title="$(sed -n '/./{p;q}' <<< "$body")"
        if [[ "$subj" =~ ^Merge\ pull\ request\ \#([0-9]+)\ from\ (.*)$ ]]; then
            lines+="- #${BASH_REMATCH[1]} ${title:-${BASH_REMATCH[2]}}"$'\n'
        elif [[ "$subj" =~ ^(.*)\ \(\#([0-9]+)\)$ ]]; then
            lines+="- #${BASH_REMATCH[2]} ${BASH_REMATCH[1]}"$'\n'
        fi
    done < <(g log --first-parent --reverse --format='%s%x1f%b%x1e' "$prev..$s")
    [[ -z "$lines" ]] || printf '\n%s' "$lines"
    issues="$(g log --format=%B "$prev..$s" | grep -ioE '\b(close[sd]?|fix(es|ed)?|resolve[sd]?)[: ]+#[0-9]+' | grep -oE '[0-9]+$' | sort -un || true)"
    if [[ -n "$issues" ]]; then
        printf '\n'
        while read -r n; do printf 'Closes #%s\n' "$n"; done <<< "$issues"
    fi
}

resolve() { g rev-parse -q --verify "$1^{commit}" 2> /dev/null || return 1; }

failed=0
n=0
while read -r version deploy_rev main_rev prev_rev extra; do
    [[ -n "${version:-}" && "$version" != \#* ]] || continue
    n=$((n + 1))
    if [[ -z "$deploy_rev" || -z "$main_rev" || -z "$prev_rev" || -n "$extra" ]]; then echo "✗ line '$version ...': need <version> <deploy_commit> <main_sha> <prev_main_sha|->" >&2; failed=1; continue; fi
    if ! [[ "$version" =~ ^[0-9]{4}\.[0-9]{2}\.[0-9]{2}\.[0-9]{1,3}$ ]]; then echo "✗ $version: not a version like 2026.11.18.1" >&2; failed=1; continue; fi
    deploy="$(resolve "$deploy_rev")" || { echo "✗ $version: cannot resolve deploy commit $deploy_rev" >&2; failed=1; continue; }
    main="$(resolve "$main_rev")" || { echo "✗ $version: cannot resolve main commit $main_rev" >&2; failed=1; continue; }
    prev=""
    if [[ "$prev_rev" != "-" ]]; then
        prev="$(resolve "$prev_rev")" || { echo "✗ $version: cannot resolve previous main commit $prev_rev" >&2; failed=1; continue; }
    fi
    tag="v$version"
    notes="$(release_notes "$main" "$prev")"
    json="{\"tag_name\":\"$(json_str "$tag")\",\"target_commitish\":\"$deploy\",\"name\":\"$(json_str "POS v3 $version")\",\"body\":\"$(json_str "$notes")\"}"
    url="$API/repos/Radiance-Philippines/radiance-pos/releases"
    if [[ -n "$DRY" ]]; then
        echo "--- $tag (deploy ${deploy:0:7}, main ${main:0:7}, previous ${prev:0:7}${prev:+ main})"
        echo "POST $url"
        echo "notes:"
        # shellcheck disable=SC2001
        sed 's/^/    /' <<< "$notes"
        echo "body: $json"
        continue
    fi
    printf '%s' "$json" > "$work/release.json"
    rc=0
    code="$(printf 'header = "Authorization: Bearer %s"\n' "$(tr -d '[:space:]' < "$TOKEN_FILE")" \
        | curl -sS -K - -X POST --max-time 60 -A radiance-flow -H 'Accept: application/vnd.github+json' \
            -H 'X-GitHub-Api-Version: 2026-03-10' -H 'Content-Type: application/json' --data-binary "@$work/release.json" \
            -o "$work/resp.json" -w '%{http_code}' "$url")" || rc=$?
    if [[ "$rc" -ne 0 ]]; then echo "✗ $tag: could not reach the GitHub API (curl exit $rc)" >&2; failed=1; continue; fi
    if [[ "$code" == 422 ]] && grep -Eq '"code": *"already_exists"' "$work/resp.json"; then
        echo "✗ $tag already exists: skipped" >&2; failed=1; continue
    fi
    if [[ "$code" != 201 ]]; then echo "✗ $tag: GitHub answered $code: $(head -c 300 "$work/resp.json" | tr '\n' ' ')" >&2; failed=1; continue; fi
    html="$(grep -oE '"html_url": *"[^"]*"' "$work/resp.json" | head -n1 | sed -E 's/.*: *"(.*)"/\1/' || true)"
    echo "✓ $tag -> ${html:-https://github.com/Radiance-Philippines/radiance-pos/releases/tag/$tag}"
done
[[ "$n" -gt 0 ]] || die "no lines on stdin"
exit "$failed"
