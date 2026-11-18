#!/usr/bin/env bash
# Dry-run harness for deploy/ribs02/flow-posv3-build (radiance-flow#26), run on ribs02 as an ordinary user (radmin), never
# on the laptop. Both "users" are the same account with different folders, and the remote is a local bare repo, so it
# needs no users, no token and no GitHub:
#
#   POS_SRC=<a radiance-pos clone with origin/main and origin/deploy> D=<scratch dir> PHPUNIT=<phpunit-11.phar> \
#       bash deploy/ribs02/test-flow-posv3-build.sh ci|release|guards|version|notes
#
#   ci       fetch-ci -> ci of the commit that origin/main points to (the whole check run)
#   release  fetch-release -> build -> push to the local bare origin, then the same tree compared with GitHub's last
#            deploy commit; "skip" runs for a commit older than the release on deploy. Also the version (radiance-flow#32):
#            assigned by push from fake tags in the origin, VERSION in the pushed tree and nothing else added to the
#            build's tree, and the Release request that push makes (to a local stub, FLOW_POSV3_TEST_API, which also
#            tags the origin as GitHub does) with its notes checked against git
#   version  (fast, no build; crafted bundles) the version assigned by push: the race of two merges fetched before either
#            push (a), a failed Release POST and the next push (b), the tree = bundle + VERSION (c), the same tree again
#            (d), a new day (e)
#   notes   (fast, no build) the release notes and JSON of posv3-backfill-releases.sh on a synthetic repo with known
#            merges, its real POST against the stub (201, then 422 already exists), and the four live backfill lines
#   guards   (needs the release scenario's bundle) the checks of `push`: a release with a parent, a wrong message, a
#            wrong author, a bundle with another ref, and a destination other than refs/heads/deploy are all refused with
#            nothing pushed; then deploy moves under it and the good bundle still goes on top of the moved tip (+ VERSION,
#            and a Release). Also: a test API on a real remote is refused, and a 422 already_exists is refused clearly
#            (deploy already pushed)
# FLOW_POSV3_SKIP_MUSL=1 is set when musl-gcc is missing (a glibc rpos-report stands in).
set -Eeuo pipefail
: "${D:?}"
SCEN="${1:?ci|release|guards|version|notes}"
if [[ "$SCEN" != notes ]]; then : "${POS_SRC:?}"; fi
if [[ "$SCEN" == ci || "$SCEN" == release ]]; then : "${PHPUNIT:?}"; fi
: "${POS_SRC:=}" "${PHPUNIT:=}"
mkdir -p "$D"
SELF_DIR="$(cd "$(dirname "$0")" && pwd)"
WRAP="$SELF_DIR/flow-posv3-build"
ORIGIN="$D/origin.git"
export GIT_CONFIG_COUNT=1 GIT_CONFIG_KEY_0=safe.directory GIT_CONFIG_VALUE_0='*'
me="$(id -un)"
export FLOW_POSV3_REPO_URL="file://$ORIGIN" FLOW_POSV3_GIT_USER="$me" FLOW_POSV3_CI_USER="$me"
export FLOW_POSV3_GIT_ROOT="$D/git-root" FLOW_POSV3_CI_ROOT="$D/ci-root" FLOW_POSV3_OUT="$D/out"
export FLOW_POSV3_GIT_HOME="$D/git-home" FLOW_POSV3_CI_HOME="${FLOW_POSV3_CI_HOME:-$HOME}" POSV3_PHPUNIT_PHAR="$PHPUNIT"
[[ -z "${MUSL_MISSING:-}" ]] || export FLOW_POSV3_SKIP_MUSL=1

ok() { echo "PASS: $*"; }
fail() { echo "FAIL: $*" >&2; exit 1; }
run() { local m="$1" s="$2"; shift 2; : > "$D/out-$m.txt"; env FLOW_PARAM_SHA="$s" FLOW_OUTPUT="$D/out-$m.txt" "$@" bash "$WRAP" "$m"; }
out_val() { grep "^$2=" "$D/out-$1.txt" | tail -1 | cut -d= -f2-; }   # <mode> <name>
today() { date -u -d '+8 hours' +%Y.%m.%d; }   # Asia/Manila
BACKFILL="$SELF_DIR/posv3-backfill-releases.sh"

# A stand-in for api.github.com on this machine: records every POST in $D/api (req-N.json body, req-N.headers) and
# answers 201, or 422 already_exists for a tag listed in $D/api/exists.
STUB_PID=""
start_stub() {
    rm -rf "$D/api"; mkdir -p "$D/api"
    cat > "$D/stub.py" << 'PYEOF'
import http.server, json, os, subprocess, sys
d = sys.argv[1]
origin = sys.argv[2] if len(sys.argv) > 2 else ''   # a bare repo: a created Release makes its tag there, as GitHub does
def git(*a):
    return subprocess.run(['git', '--git-dir=' + origin] + list(a), capture_output=True, text=True)
class H(http.server.BaseHTTPRequestHandler):
    def log_message(self, *a):
        pass
    def do_POST(self):
        body = self.rfile.read(int(self.headers.get('Content-Length', 0)))
        k = len([f for f in os.listdir(d) if f.startswith('req-') and f.endswith('.json')]) + 1
        open('%s/req-%d.json' % (d, k), 'wb').write(body)
        open('%s/req-%d.headers' % (d, k), 'w').write(self.requestline + '\n' + str(self.headers))
        req = json.loads(body)
        tag = req['tag_name']
        exists = open(d + '/exists').read().split() if os.path.exists(d + '/exists') else []
        if origin and git('rev-parse', '-q', '--verify', 'refs/tags/' + tag).returncode == 0:
            exists.append(tag)
        if self.path != '/repos/Radiance-Philippines/radiance-pos/releases':
            code, out = 404, {'message': 'Not Found'}
        elif os.path.exists(d + '/fail500'):
            os.remove(d + '/fail500')
            code, out = 500, {'message': 'Server Error'}
        elif tag in exists:
            code, out = 422, {'message': 'Validation Failed', 'errors': [{'resource': 'Release', 'code': 'already_exists', 'field': 'tag_name'}]}
        else:
            if origin:
                git('tag', tag, req['target_commitish'])
            u = 'https://github.com/Radiance-Philippines/radiance-pos/releases/tag/' + tag
            code, out = 201, {'url': 'https://api.github.com/x', 'html_url': u, 'id': 1, 'tag_name': tag, 'author': {'html_url': 'https://github.com/someone'}}
        data = json.dumps(out, separators=(',', ':')).encode()
        self.send_response(code)
        self.send_header('Content-Type', 'application/json')
        self.send_header('Content-Length', str(len(data)))
        self.end_headers()
        self.wfile.write(data)
s = http.server.ThreadingHTTPServer(('127.0.0.1', 0), H)
open(d + '/port.tmp', 'w').write(str(s.server_address[1]))
os.rename(d + '/port.tmp', d + '/port')
s.serve_forever()
PYEOF
    python3 "$D/stub.py" "$D/api" "$([[ -d "$ORIGIN" ]] && echo "$ORIGIN")" &
    STUB_PID=$!
    trap 'kill "$STUB_PID" 2> /dev/null || true' EXIT
    for _ in $(seq 50); do [[ -s "$D/api/port" ]] && break; sleep 0.1; done
    [[ -s "$D/api/port" ]] || fail "the API stub did not start"
    STUB_BASE="http://127.0.0.1:$(cat "$D/api/port")"
    export FLOW_POSV3_TEST_API="$STUB_BASE"
    echo 'dummy-token-1234' > "$D/token"; chmod 600 "$D/token"
    export FLOW_POSV3_TOKEN_FILE="$D/token"
}
reqs() { find "$D/api" -name 'req-*.json' | wc -l; }

# the PRs git says were merged on main in (prev, sha]: "#N" per line, oldest first
git_prs() { git --git-dir="$ORIGIN" log --first-parent --reverse --format=%s "$1..$2" | sed -nE 's/^Merge pull request (#[0-9]+) from .*/\1/p'; }
main_sha() { git --git-dir="$ORIGIN" rev-parse refs/heads/main; }
deploy_sha() { git --git-dir="$ORIGIN" rev-parse refs/heads/deploy; }

setup_origin() {
    rm -rf "$ORIGIN" "$D/git-root" "$D/ci-root" "$D/out" "$D/git-home"
    git clone -q --bare "$POS_SRC" "$ORIGIN"
    git --git-dir="$ORIGIN" update-ref refs/heads/main "$(git -C "$POS_SRC" rev-parse origin/main)"
    git --git-dir="$ORIGIN" update-ref refs/heads/deploy "$(git -C "$POS_SRC" rev-parse origin/deploy)"
    git --git-dir="$ORIGIN" config uploadpack.allowAnySHA1InWant true
}

case "$SCEN" in
ci)
    setup_origin
    sha="$(main_sha)"
    : > "$D/out-fetch-ci.txt"
    run fetch-ci "$sha"
    run ci "$sha"
    cat "$D/out-ci.txt"
    grep -qx 'ok=true' "$D/out-ci.txt" || fail "ci did not report ok=true"
    ok "ci of ${sha:0:7}: $(grep '^tests=' "$D/out-ci.txt")"
    ;;
release)
    setup_origin
    start_stub
    sha="$(main_sha)"
    # the deploy tip is made to say its release was main~12 (same tree), so the notes have a real range of PRs to list
    base="$(git --git-dir="$ORIGIN" rev-parse refs/heads/main~12)"
    git --git-dir="$ORIGIN" update-ref refs/heads/deploy "$(git --git-dir="$ORIGIN" -c user.name=x -c user.email=x@y commit-tree \
        "$(git --git-dir="$ORIGIN" rev-parse 'refs/heads/deploy^{tree}')" -p refs/heads/deploy -m "Release ${base:0:7}: an earlier build")"
    [[ -n "$(git_prs "$base" "$sha")" ]] || fail "main~12..main has no merged PR: pick another base"
    old_deploy="$(deploy_sha)"
    day="$(today)"
    # fake tags of today: the version push assigns is 1 + the highest (a tag of another day, a non-numeric tail and the
    # peeled line of an annotated tag do not count). The deploy tip has no VERSION file yet.
    git --git-dir="$ORIGIN" tag "v$day.1" "$sha"
    git --git-dir="$ORIGIN" -c user.name=x -c user.email=x@y tag -a -m annotated "v$day.2" "$sha"
    git --git-dir="$ORIGIN" tag "v$day.3" "$sha"
    git --git-dir="$ORIGIN" tag "v$day.x" "$sha"
    git --git-dir="$ORIGIN" tag "v$(date -u -d '+8 hours -1 day' +%Y.%m.%d).9" "$sha"
    ver="$day.4"
    run fetch-release "$sha"
    grep -qx 'skip=false' "$D/out-fetch-release.txt" || fail "fetch-release should not skip"
    ! grep -q '^version=\|^prev_sha=' "$D/out-fetch-release.txt" || fail "fetch-release must not assign a version: $(cat "$D/out-fetch-release.txt")"
    # prev: the main commit of the release now on deploy (the tip's "Release <sha7>:" subject)
    prev7="$(git --git-dir="$ORIGIN" log -1 --format=%s "$old_deploy" | sed -nE 's/^Release ([0-9a-f]{7,40}):.*/\1/p')"
    prev="$(git --git-dir="$ORIGIN" rev-parse "$prev7^{commit}")"
    run build "$sha"
    grep -qx 'changed=true' "$D/out-build.txt" || fail "build should report changed=true: $(cat "$D/out-build.txt")"
    ! grep -q '^version=' "$D/out-build.txt" || fail "build must not output a version"
    [[ -s "$D/out/$sha.bundle" && "$(cat "$D/out/$sha.status")" == "changed=true" ]] || fail "no bundle and status in $D/out"
    cp "$D/out/$sha.bundle" "$D/good.bundle"
    [[ "$(reqs)" -eq 0 ]] || fail "a Release request before the push"
    run push "$sha"
    new_deploy="$(deploy_sha)"
    # VERSION is in the pushed tree, and is the only difference to the build's tree (c); build.txt is the old two fields
    [[ "$(git --git-dir="$ORIGIN" show "$new_deploy:VERSION")" == "$ver" ]] || fail "VERSION at the tree's root is not $ver (tags .1 .2 .3 exist): $(git --git-dir="$ORIGIN" show "$new_deploy:VERSION")"
    [[ "$(git --git-dir="$ORIGIN" show "$new_deploy:public/build.txt" | awk '{print NF, $1}')" == "2 ${sha:0:7}" ]] || fail "public/build.txt is not '<sha7> <utc time>'"
    ok "version $ver assigned by push from the remote tags of $day (.1 .2(annotated) .3; junk .x and yesterday's .9 ignored); VERSION in the tree, build.txt unchanged"
    cscratch="$D/cscratch"; rm -rf "$cscratch"; git init -q "$cscratch"
    git -C "$cscratch" fetch -q "$D/good.bundle" "+refs/flow/release:refs/flow/good"
    git -C "$cscratch" fetch -q "file://$ORIGIN" "+refs/heads/deploy:refs/heads/dep"
    [[ "$(git -C "$cscratch" diff-tree -r --name-status refs/flow/good refs/heads/dep)" == $'A\tVERSION' ]] || fail "the pushed tree differs from the build's by more than VERSION: $(git -C "$cscratch" diff-tree -r --name-status refs/flow/good refs/heads/dep)"
    ok "(c) the pushed tree is the bundle's tree plus exactly one file, VERSION (git diff-tree)"
    # the Release request
    [[ "$(reqs)" -eq 1 ]] || fail "expected one Release request, got $(reqs)"
    req="$D/api/req-1.json"
    [[ "$(jq -r .tag_name "$req")" == "v$ver" && "$(jq -r .target_commitish "$req")" == "$new_deploy" && "$(jq -r .name "$req")" == "POS v3 $ver" ]] || fail "wrong tag_name, target_commitish or name: $(cat "$req")"
    [[ "$(jq -r 'keys|join(",")' "$req")" == "body,name,tag_name,target_commitish" ]] || fail "unexpected request fields"
    # shellcheck disable=SC2015
    grep -qi '^authorization: Bearer dummy-token-1234' "$D/api/req-1.headers" && grep -qi '^user-agent: radiance-flow' "$D/api/req-1.headers" \
        && grep -qi '^x-github-api-version: 2026-03-10' "$D/api/req-1.headers" && grep -q '^POST /repos/Radiance-Philippines/radiance-pos/releases ' "$D/api/req-1.headers" || fail "wrong headers: $(cat "$D/api/req-1.headers")"
    [[ "$(out_val push version)" == "$ver" && "$(out_val push release_url)" == "https://github.com/Radiance-Philippines/radiance-pos/releases/tag/v$ver" ]] || fail "push outputs: $(cat "$D/out-push.txt")"
    [[ "$(git --git-dir="$ORIGIN" rev-parse "refs/tags/v$ver")" == "$new_deploy" ]] || fail "the stub (GitHub) did not tag the new deploy commit"
    ok "Release request: tag v$ver at ${new_deploy:0:7}, Bearer token via -K -, UA radiance-flow, API version 2026-03-10, outputs version= and release_url="
    # the notes: first line, the PRs between prev (exclusive) and sha (inclusive), then the issues
    body="$(jq -r .body "$req")"
    [[ "$(head -1 <<< "$body")" == "Built from ${sha:0:7} (main)" ]] || fail "first note line: $(head -1 <<< "$body")"
    want_prs="$(git_prs "$prev" "$sha")"
    got_prs="$(grep -oE '^- #[0-9]+' <<< "$body" | cut -c3- || true)"
    [[ "$got_prs" == "$want_prs" ]] || fail "the notes list the wrong PRs: want [$(tr '\n' ' ' <<< "$want_prs")] got [$(tr '\n' ' ' <<< "$got_prs")]"
    if [[ -n "$want_prs" ]]; then
        first="$(head -1 <<< "$want_prs")"
        mc="$(git --git-dir="$ORIGIN" log --first-parent --reverse --format='%H %s' "$prev..$sha" | grep -m1 " Merge pull request $first from " | cut -d' ' -f1)"
        title="$(git --git-dir="$ORIGIN" log -1 --format=%b "$mc" | sed -n '/./{p;q}')"
        grep -qxF -- "- $first $title" <<< "$body" || fail "no line '- $first $title' in the notes"
    fi
    ok "notes: $(grep -c . <<< "$want_prs") PR line(s) between ${prev:0:7} and ${sha:0:7}, $(grep -c '^Closes #' <<< "$body" || true) Closes line(s)"
    # the backfill script's notes and body are the same text (the function is carried twice)
    parity="$(bash "$BACKFILL" --dry-run --repo "$ORIGIN" <<< "$ver $new_deploy $sha $prev" | sed -n 's/^body: //p')"
    [[ "$parity" == "$(cat "$req")" ]] || fail "backfill's body differs from push's: $parity"
    ok "posv3-backfill-releases.sh --dry-run builds byte-identical request body"
    [[ "$new_deploy" != "$old_deploy" ]] || fail "deploy did not move"
    [[ "$(git --git-dir="$ORIGIN" rev-parse "$new_deploy^")" == "$old_deploy" ]] || fail "the new deploy commit is not on the old tip"
    [[ "$(git --git-dir="$ORIGIN" log -1 --format='%an <%ae>|%s' "$new_deploy")" == "Radiance Flow <flow@radianceph.com>|Release ${sha:0:7}: $(git --git-dir="$ORIGIN" log -1 --format=%s "$sha")" ]] || fail "wrong author or message"
    [[ "$(git --git-dir="$ORIGIN" rev-parse refs/heads/main)" == "$sha" ]] || fail "main moved"
    ok "release ${sha:0:7}: fetch -> build -> push made ${new_deploy:0:7} on ${old_deploy:0:7}"
    cat "$D/out-push.txt"
    # the same tree as GitHub's last deploy commit (old_deploy), but for the files that are made per build
    git --git-dir="$ORIGIN" ls-tree -r "$old_deploy" > "$D/gh-tree.txt"
    git --git-dir="$ORIGIN" ls-tree -r "$new_deploy" > "$D/our-tree.txt"
    echo "files: GitHub $(wc -l < "$D/gh-tree.txt"), ours $(wc -l < "$D/our-tree.txt")"
    if diff <(cut -f2 "$D/gh-tree.txt" | sort | grep -vx VERSION) <(cut -f2 "$D/our-tree.txt" | sort | grep -vx VERSION); then ok "same file names (but the new VERSION)"; else fail "file names differ"; fi
    echo "content differences (path):"
    diff <(sort -t$'\t' -k2 "$D/gh-tree.txt") <(sort -t$'\t' -k2 "$D/our-tree.txt") | grep '^>' | cut -f2 || true
    # a commit older than the release on deploy: fetch-release marks it, build and push do nothing
    older="$(git --git-dir="$ORIGIN" rev-parse "refs/heads/main~1")"
    run fetch-release "$older"
    grep -qx 'skip=true' "$D/out-fetch-release.txt" || fail "an older commit should be skipped"
    run build "$older"
    run push "$older"
    [[ "$(deploy_sha)" == "$new_deploy" ]] || fail "deploy moved for an older commit"
    [[ "$(reqs)" -eq 1 ]] || fail "a Release was made for a push that changed nothing"
    grep -qx 'version=' "$D/out-push.txt" && grep -qx 'release_url=' "$D/out-push.txt" && grep -qx 'changed=false' "$D/out-push.txt" || fail "a push that did nothing must emit empty version= and release_url=: $(cat "$D/out-push.txt")"
    ok "older commit ${older:0:7}: skipped, deploy unchanged, no Release request, push emits empty version= and release_url="
    ;;
guards)
    # the release scenario pushed the good bundle; put deploy back one commit, then move it with an unrelated commit
    # (another release landing while this one waited): the good bundle must still go on top of the moved tip
    sha="$(main_sha)"
    start_stub
    git --git-dir="$ORIGIN" update-ref refs/heads/deploy "$(git --git-dir="$ORIGIN" rev-parse refs/heads/deploy^)"
    run fetch-release "$sha"
    scratch="$D/scratch"; rm -rf "$scratch"; git init -q "$scratch"; cd "$scratch"
    git fetch -q --depth 1 "file://$ORIGIN" refs/heads/deploy:refs/heads/deploy
    tip="$(git rev-parse refs/heads/deploy)"
    mkdir -p "$D/out"
    want="Release ${sha:0:7}: $(git --git-dir="$ORIGIN" log -1 --format=%s "$sha")"
    bot=(-c user.name="Radiance Flow" -c user.email=flow@radianceph.com)
    expect_refused() {   # <label> <expected text>
        local before after
        before="$(git --git-dir="$ORIGIN" for-each-ref | sha256sum)"
        if run push "$sha" > "$D/guard.log" 2>&1; then cat "$D/guard.log"; fail "$1: push was NOT refused"; fi
        grep -q "$2" "$D/guard.log" || { cat "$D/guard.log"; fail "$1: refused, but not with '$2'"; }
        after="$(git --git-dir="$ORIGIN" for-each-ref | sha256sum)"
        [[ "$before" == "$after" ]] || fail "$1: origin's refs changed"
        ok "$1: refused ($(grep '✗' "$D/guard.log" | head -1 | cut -c1-110)), nothing pushed"
    }
    install_bundle() { cp "$1" "$D/out/$sha.bundle"; echo 'changed=true' > "$D/out/$sha.status"; }
    mkbundle() {   # <commit> <out> [more bundle args]
        local commit="$1" out="$2"; shift 2
        git update-ref refs/flow/release "$commit"; git bundle create -q "$out" refs/flow/release "$@"
    }
    tree1="$(printf 'one\n' | git hash-object -w --stdin)"
    mktree() { printf '100644 blob %s\tf\n' "$tree1" | git mktree; }

    # 1. a release WITH a parent (on the tip): the build only ever hands over a parentless commit
    git checkout -q --detach "$tip"
    echo 1 > extra1 && git add extra1 && git "${bot[@]}" commit -q -m "$want"
    mkbundle "$(git rev-parse HEAD)" "$D/parent.bundle" "^$tip"
    install_bundle "$D/parent.bundle"; expect_refused "a release with a parent" "no parent"

    # 2. parentless, a wrong message
    mkbundle "$(git "${bot[@]}" commit-tree "$(mktree)" -m "Release deadbee: not the one")" "$D/badmsg.bundle"
    install_bundle "$D/badmsg.bundle"; expect_refused "a wrong message" "message is not"

    # 3. parentless, the right message, someone else as author
    mkbundle "$(git -c user.name="github-actions[bot]" -c user.email=x@y commit-tree "$(mktree)" -m "$want")" "$D/badauthor.bundle"
    install_bundle "$D/badauthor.bundle"; expect_refused "a wrong author" "author or committer"

    # 4. a bundle that carries another ref
    c="$(git "${bot[@]}" commit-tree "$(mktree)" -m "$want")"
    git branch -f extraref "$c"
    mkbundle "$c" "$D/extraref.bundle" extraref
    install_bundle "$D/extraref.bundle"; expect_refused "a bundle with another ref" "exactly refs/flow/release"

    # 5. the good bundle, but the destination is not refs/heads/deploy (a branch, a tag, a forced refspec)
    install_bundle "$D/good.bundle"
    for dest in refs/heads/main refs/tags/v1 +refs/heads/deploy refs/heads/deploy:refs/heads/main; do
        export FLOW_POSV3_TEST_PUSH_DEST="$dest"
        expect_refused "destination '$dest'" "refusing to push"
    done
    unset FLOW_POSV3_TEST_PUSH_DEST

    # 5b. a version that is not YYYY.MM.DD.N is refused by build and push before anything happens; a test API base on a
    # real (https) remote is refused too
    install_bundle "$D/good.bundle"
    if env -i PATH="$PATH" FLOW_POSV3_REPO_URL=https://example.invalid/r.git FLOW_POSV3_TEST_API=http://127.0.0.1:1 FLOW_PARAM_SHA="$sha" bash "$WRAP" push > "$D/guard.log" 2>&1; then fail "FLOW_POSV3_TEST_API accepted on a https remote"; fi
    grep -q 'FLOW_POSV3_TEST_API is for a test against a file:// remote only' "$D/guard.log" || { cat "$D/guard.log"; fail "the test API switch is not refused on a https remote"; }
    ok "FLOW_POSV3_TEST_API is refused unless the remote is file://"

    # 6. deploy MOVES before the push (another release landed): the good release still goes on top of the new tip
    git --git-dir="$ORIGIN" update-ref refs/heads/deploy "$(git --git-dir="$ORIGIN" -c user.name=x -c user.email=x@y commit-tree "$(git --git-dir="$ORIGIN" rev-parse "$tip^{tree}")" -p "$tip" -m "Release 0000000: landed meanwhile")"
    moved="$(git --git-dir="$ORIGIN" rev-parse refs/heads/deploy)"
    run push "$sha"
    [[ "$(git --git-dir="$ORIGIN" rev-parse "refs/heads/deploy^")" == "$moved" ]] || fail "the release is not on the moved tip"
    git -C "$scratch" fetch -q "$D/good.bundle" "+refs/flow/release:refs/flow/good"
    good_tree="$(git -C "$scratch" rev-parse "refs/flow/good^{tree}")"
    # the pushed tree is the build's tree plus the one VERSION file
    git -C "$scratch" fetch -q "file://$ORIGIN" "+refs/heads/deploy:refs/heads/dep"
    [[ "$(git -C "$scratch" diff-tree -r --name-status refs/flow/good refs/heads/dep)" == $'A\tVERSION' ]] || fail "the pushed tree is not the build's plus VERSION"
    [[ "$(git --git-dir="$ORIGIN" log -1 --format=%B refs/heads/deploy)" == "$want" ]] || fail "wrong message on deploy"
    [[ "$(git --git-dir="$ORIGIN" rev-parse refs/heads/main)" == "$sha" ]] || fail "main moved"
    [[ -n "$good_tree" && "$(reqs)" -eq 1 ]] || fail "expected the one Release request"
    gver="$(git --git-dir="$ORIGIN" show refs/heads/deploy:VERSION)"
    [[ "$(jq -r .tag_name "$D/api/req-1.json")" == "v$gver" && "$(jq -r .target_commitish "$D/api/req-1.json")" == "$(deploy_sha)" ]] || fail "the Release is not v$gver at the new deploy commit"
    [[ "$(jq -r .body "$D/api/req-1.json")" == "Built from ${sha:0:7} (main)" ]] || fail "notes without a previous release: $(jq -r .body "$D/api/req-1.json")"
    ok "deploy moved under it: the release went on top of the new tip (+ VERSION $gver), only refs/heads/deploy moved, Release v$gver made"

    # 8. the tag already exists (422 already_exists): refused clearly, and the message says deploy is already pushed.
    # The stub knows v<next> already (a Release that git's tags do not show)
    git --git-dir="$ORIGIN" update-ref refs/heads/deploy "$moved"
    nextv="${gver%.*}.$(( ${gver##*.} + 1 ))"   # moved has no VERSION and the tags hold $gver: the next number is that
    echo "v$nextv" > "$D/api/exists"
    if run push "$sha" > "$D/guard.log" 2>&1; then cat "$D/guard.log"; fail "a 422 already_exists was not refused"; fi
    grep -q "v$nextv already exists: deploy is already pushed" "$D/guard.log" || { cat "$D/guard.log"; fail "422 refused, but not with 'v$nextv already exists: deploy is already pushed'"; }
    [[ "$(deploy_sha)" != "$moved" && "$(reqs)" -eq 2 ]] || fail "expected deploy pushed and a second request"
    [[ -z "$(out_val push release_url)" ]] || fail "release_url output after a refused Release"
    ok "422 already_exists: refused ($(grep '✗' "$D/guard.log" | head -1 | cut -c1-120))"
    ;;
version)
    # the version is assigned by push (radiance-flow#32), no build: crafted bundles stand in for the build's output
    setup_origin
    start_stub
    day="$(today)"
    mkdir -p "$D/out"
    sha_b="$(main_sha)"; sha_a="$(git --git-dir="$ORIGIN" rev-parse refs/heads/main~1)"
    vs="$D/vscratch"; rm -rf "$vs"; git init -q "$vs"
    bot=(-c user.name="Radiance Flow" -c user.email=flow@radianceph.com)
    mkrel() {   # <sha> <contents of the one file f>: the bundle and status the build would leave for <sha>; prints the commit
        local s="$1" blob tree orphan
        blob="$(printf '%s\n' "$2" | git -C "$vs" hash-object -w --stdin)"
        tree="$(printf '100644 blob %s\tf\n' "$blob" | git -C "$vs" mktree)"
        orphan="$(git -C "$vs" "${bot[@]}" commit-tree "$tree" -m "Release ${s:0:7}: $(git --git-dir="$ORIGIN" log -1 --format=%s "$s")")"
        git -C "$vs" update-ref refs/flow/release "$orphan"
        git -C "$vs" bundle create -q "$D/out/$s.bundle" refs/flow/release
        echo 'changed=true' > "$D/out/$s.status"
        echo "$orphan"
    }
    tag_exists() { git --git-dir="$ORIGIN" rev-parse -q --verify "refs/tags/v$1" > /dev/null; }
    # the deploy tip says its VERSION is of another day (2000.01.01.7)
    old_tip="$(deploy_sha)"
    vb="$(printf '2000.01.01.7\n' | git --git-dir="$ORIGIN" hash-object -w --stdin)"
    ttree="$(export GIT_INDEX_FILE="$D/idx"; rm -f "$GIT_INDEX_FILE"; git --git-dir="$ORIGIN" read-tree "$old_tip^{tree}"
        git --git-dir="$ORIGIN" update-index --add --cacheinfo "100644,$vb,VERSION"; git --git-dir="$ORIGIN" write-tree)"
    git --git-dir="$ORIGIN" update-ref refs/heads/deploy "$(git --git-dir="$ORIGIN" -c user.name=x -c user.email=x@y commit-tree "$ttree" -p "$old_tip" -m "Release 0000000: an earlier day")"

    # (a) THE RACE: both fetch-releases run before either push. The version is assigned by push, so the two get .1 and .2
    run fetch-release "$sha_a"; grep -qx 'skip=false' "$D/out-fetch-release.txt" || fail "A should not skip"
    run fetch-release "$sha_b"; grep -qx 'skip=false' "$D/out-fetch-release.txt" || fail "B should not skip"
    ! grep -q '^version=\|^prev_sha=' "$D/out-fetch-release.txt" || fail "fetch-release must not assign a version"
    orph_a="$(mkrel "$sha_a" one)"
    run push "$sha_a"
    v1="$(out_val push version)"
    [[ "$v1" == "$day.1" && "$(out_val push release_url)" == "https://github.com/Radiance-Philippines/radiance-pos/releases/tag/v$day.1" ]] || fail "A: expected $day.1, push outputs: $(cat "$D/out-push.txt")"
    ok "(e) a push on a new day starts at .1: A got $v1 (the tip's VERSION was 2000.01.01.7, no tag of today)"
    orph_b="$(mkrel "$sha_b" two)"
    run push "$sha_b"
    v2="$(out_val push version)"
    [[ "$v2" == "$day.2" ]] || fail "B: expected $day.2, push outputs: $(cat "$D/out-push.txt")"
    [[ "$(reqs)" -eq 2 && "$(jq -r .tag_name "$D/api/req-1.json")" == "v$v1" && "$(jq -r .tag_name "$D/api/req-2.json")" == "v$v2" ]] || fail "the two Releases do not have distinct tags v$v1 and v$v2"
    tag_exists "$v1" && tag_exists "$v2" || fail "the stub did not create both tags"
    [[ "$(jq -r .target_commitish "$D/api/req-1.json")" == "$(git --git-dir="$ORIGIN" rev-parse refs/heads/deploy^)" && "$(jq -r .target_commitish "$D/api/req-2.json")" == "$(deploy_sha)" ]] || fail "a Release does not target its own deploy commit"
    ok "(a) the race: both fetched first, then A pushed v$v1 and B pushed v$v2 (distinct tags, each Release at its own deploy commit)"

    # (c) the pushed tree is the bundle's tree plus exactly VERSION
    git -C "$vs" fetch -q "file://$ORIGIN" "+refs/heads/deploy:refs/heads/dep"
    [[ "$(git -C "$vs" diff-tree -r --name-status "$orph_b" refs/heads/dep)" == $'A\tVERSION' && "$(git -C "$vs" diff-tree -r --name-status "$orph_a" refs/heads/dep^)" == $'A\tVERSION' ]] \
        || fail "the pushed trees differ from the bundles' by more than VERSION"
    [[ "$(git -C "$vs" show refs/heads/dep:VERSION)" == "$v2" && "$(git -C "$vs" show refs/heads/dep^:VERSION)" == "$v1" ]] || fail "VERSION files are not v1 and v2"
    ok "(c) each pushed tree = the bundle's tree + exactly one path, VERSION (git diff-tree: A VERSION)"

    # (d) the same tree again (the tip's tree minus VERSION): nothing to push, empty outputs, no request
    before="$(deploy_sha)"
    mkrel "$sha_b" two > /dev/null
    run push "$sha_b"
    [[ "$(deploy_sha)" == "$before" && "$(reqs)" -eq 2 ]] || fail "(d) the same tree moved deploy or made a Release"
    grep -qx 'changed=false' "$D/out-push.txt" && grep -qx 'version=' "$D/out-push.txt" && grep -qx 'release_url=' "$D/out-push.txt" || fail "(d) outputs: $(cat "$D/out-push.txt")"
    ok "(d) the same tree (tip minus VERSION): nothing to push, changed=false, empty version= and release_url=, no request"

    # (b) the Release POST fails (500) after the deploy push: the next push reads that VERSION from the tip and goes on
    mkrel "$sha_b" three > /dev/null
    echo > "$D/api/fail500"
    if run push "$sha_b" > "$D/guard.log" 2>&1; then cat "$D/guard.log"; fail "(b) a 500 from the Release API was not a failure"; fi
    grep -q 'GitHub answered 500.*deploy is already pushed' "$D/guard.log" || { cat "$D/guard.log"; fail "(b) the 500 is not reported clearly"; }
    [[ "$(deploy_sha)" != "$before" && "$(git --git-dir="$ORIGIN" show refs/heads/deploy:VERSION)" == "$day.3" ]] || fail "(b) deploy should be pushed with VERSION $day.3"
    ! tag_exists "$day.3" || fail "(b) v$day.3 has a tag but its Release failed"
    mkrel "$sha_b" four > /dev/null
    run push "$sha_b"
    [[ "$(out_val push version)" == "$day.4" && "$(git --git-dir="$ORIGIN" show refs/heads/deploy:VERSION)" == "$day.4" ]] || fail "(b) the next push should be $day.4: $(cat "$D/out-push.txt")"
    [[ "$(git --git-dir="$ORIGIN" show refs/heads/deploy^:VERSION)" == "$day.3" ]] && tag_exists "$day.4" && ! tag_exists "$day.3" || fail "(b) tags or tip VERSIONs are off"
    ok "(b) the Release POST failed with 500 after deploy was pushed (VERSION $day.3 on the tip, no tag); the next push read it and got $day.4"
    ;;
notes)
    # the notes and JSON of the backfill script on a synthetic repo with known merges, no build
    rm -rf "$ORIGIN"   # (no stale origin for the stub to tag in)
    r="$D/notes-repo"; rm -rf "$r"; git init -q -b main "$r"; cd "$r"
    export GIT_AUTHOR_NAME=t GIT_AUTHOR_EMAIL=t@t GIT_COMMITTER_NAME=t GIT_COMMITTER_EMAIL=t@t
    git commit -q --allow-empty -m "start"; a="$(git rev-parse HEAD)"
    git checkout -q -b pr1; git commit -q --allow-empty -m "Add x" -m "Closes #11, closes #12"
    git checkout -q main; git merge -q --no-ff pr1 -m "Merge pull request #101 from Radiance-Philippines/feat-x" -m "Add the x thing"
    git commit -q --allow-empty -m "Direct fix" -m "Fixes #13"
    git checkout -q -b pr2; git commit -q --allow-empty -m "Second" -m "Part of #14, prefix #15"
    git checkout -q main; git merge -q --no-ff pr2 -m "Merge pull request #102 from Radiance-Philippines/feat-y" -m 'Second "quoted" title \ backslash'
    git commit -q --allow-empty -m "Third change (#103)"
    git checkout -q -b pr3; git commit -q --allow-empty -m "Resolves #16"
    git checkout -q main; git merge -q --no-ff pr3 -m "Merge pull request #104 from Radiance-Philippines/no-title"
    s="$(git rev-parse HEAD)"; cd "$D"
    out="$(bash "$BACKFILL" --dry-run --repo "$r" <<< "2026.11.18.9 $s $s $a")"
    want="$(printf 'Built from %s (main)\n\n- #101 Add the x thing\n- #102 Second "quoted" title \\ backslash\n- #103 Third change\n- #104 Radiance-Philippines/no-title\n\nCloses #11\nCloses #12\nCloses #13\nCloses #16' "${s:0:7}")"
    got="$(sed -n '/^notes:$/,/^body: /{/^notes:$/d;/^body: /d;s/^    //;p}' <<< "$out")"
    [[ "$got" == "$want" ]] || { echo "--- want"; echo "$want"; echo "--- got"; echo "$got"; fail "the notes are not what the merges say"; }
    body_json="$(sed -n 's/^body: //p' <<< "$out")"
    [[ "$(jq -r .body <<< "$body_json")" == "$want" && "$(jq -r .name <<< "$body_json")" == "POS v3 2026.11.18.9" && "$(jq -r .tag_name <<< "$body_json")" == "v2026.11.18.9" && "$(jq -r .target_commitish <<< "$body_json")" == "$s" ]] || fail "the JSON body is wrong: $body_json"
    ok "notes: merges #101 #102 #103 #104 (titles with a quote and a backslash survive JSON), Closes #11 #12 #13 #16; not '#14' (Part of) or '#15' (prefix)"
    out="$(bash "$BACKFILL" --dry-run --repo "$r" <<< "2026.11.18.8 ${s:0:7} ${s:0:7} -")"
    [[ "$(sed -n 's/^body: //p' <<< "$out" | jq -r .body)" == "Built from ${s:0:7} (main)" ]] || fail "a '-' previous release should list no PRs"
    ok "previous '-': only the Built-from line; abbreviated shas resolved to full ones"
    if bash "$BACKFILL" --repo "$r" <<< "2026.11.18.9 $s $s $a" > "$D/guard.log" 2>&1; then fail "no --token-file and no --dry-run was accepted"; fi
    ok "without --dry-run a token file is required"
    # the real POST against the stub: 201, then 422 already_exists is reported and exits 1
    start_stub
    printf '2026.11.18.1 %s %s %s\n2026.11.18.2 %s %s %s\n' "$s" "$s" "$a" "$s" "$s" "$a" > "$D/lines.txt"
    FLOW_POSV3_BACKFILL_API="$STUB_BASE" bash "$BACKFILL" --repo "$r" --token-file "$D/token" < "$D/lines.txt" | tee "$D/backfill.log"
    # shellcheck disable=SC2015
    [[ "$(reqs)" -eq 2 ]] && grep -qi '^authorization: Bearer dummy-token-1234' "$D/api/req-1.headers" && grep -qi '^x-github-api-version: 2026-03-10' "$D/api/req-2.headers" || fail "the backfill did not POST twice with the token"
    grep -q 'v2026.11.18.2 ->' "$D/backfill.log" || fail "no success line"
    echo "v2026.11.18.2" > "$D/api/exists"
    rc=0; FLOW_POSV3_BACKFILL_API="$STUB_BASE" bash "$BACKFILL" --repo "$r" --token-file "$D/token" < "$D/lines.txt" > "$D/backfill.log" 2>&1 || rc=$?
    # shellcheck disable=SC2015
    [[ "$rc" -eq 1 ]] && grep -q 'v2026.11.18.2 already exists' "$D/backfill.log" && grep -q 'v2026.11.18.1 ->' "$D/backfill.log" || { cat "$D/backfill.log"; fail "an existing tag should be reported, the others created, exit 1 (got $rc)"; }
    ok "backfill POSTs with the token (-K -); an existing tag is reported and the run exits 1"
    if FLOW_POSV3_BACKFILL_API=https://evil.example bash "$BACKFILL" --dry-run --repo "$r" <<< "x" > "$D/guard.log" 2>&1; then fail "a foreign API base was accepted"; fi
    ok "the API base is GitHub or 127.0.0.1 only"
    # the four live builds (needs them in POS_SRC's clone)
    if [[ -n "$POS_SRC" ]] && git -C "$POS_SRC" rev-parse -q --verify '1a25279^{commit}' > /dev/null 2>&1; then
        live="$(bash "$BACKFILL" --dry-run --repo "$POS_SRC" << 'EOF'
2026.11.18.1 2120a9b fa692e9 -
2026.11.18.2 6db7256 81ef22f fa692e9
2026.11.18.3 177c509 31d7ecb 81ef22f
2026.11.18.4 f8e289e 1a25279 31d7ecb
EOF
        )" || fail "the four live lines do not resolve in $POS_SRC"
        echo "$live" | grep -E '^(---|    )'
        ok "the four live backfill lines resolve and make notes"
    else
        echo "SKIP: the four live lines (POS_SRC is not set or lacks 1a25279)"
    fi
    ;;
*) fail "ci, release, guards, version or notes" ;;
esac
