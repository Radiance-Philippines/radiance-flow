#!/usr/bin/env bash
# Dry-run harness for deploy/ribs02/flow-posv3-build (radiance-flow#26), run on ribs02 as an ordinary user (radmin), never
# on the laptop. Both "users" are the same account with different folders, and the remote is a local bare repo, so it
# needs no users, no token and no GitHub:
#
#   POS_SRC=<a radiance-pos clone with origin/main and origin/deploy> D=<scratch dir> PHPUNIT=<phpunit-11.phar> \
#       bash deploy/ribs02/test-flow-posv3-build.sh ci|release|guards
#
#   ci       fetch-ci -> ci of the commit that origin/main points to (the whole check run)
#   release  fetch-release -> build -> push to the local bare origin, then the same tree compared with GitHub's last
#            deploy commit; "skip" runs for a commit older than the release on deploy
#   guards   (needs the release scenario's bundle) the bundle checks of `push`: a wrong parent, two commits, a wrong
#            message, a wrong author, and a destination other than refs/heads/deploy are all refused with nothing pushed;
#            then the good bundle is pushed
# FLOW_POSV3_SKIP_MUSL=1 is set when musl-gcc is missing (a glibc rpos-report stands in).
set -Eeuo pipefail
: "${POS_SRC:?}" "${D:?}" "${PHPUNIT:?}"
SCEN="${1:?ci|release|guards}"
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
run() { local m="$1" s="$2"; shift 2; env FLOW_PARAM_SHA="$s" FLOW_OUTPUT="$D/out-$m.txt" "$@" bash "$WRAP" "$m"; }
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
    sha="$(main_sha)"
    old_deploy="$(deploy_sha)"
    run fetch-release "$sha"
    grep -qx 'skip=false' "$D/out-fetch-release.txt" || fail "fetch-release should not skip"
    run build "$sha"
    grep -qx 'changed=true' "$D/out-build.txt" || fail "build should report changed=true: $(cat "$D/out-build.txt")"
    [[ -s "$D/out/$sha.bundle" && "$(cat "$D/out/$sha.status")" == "changed=true" ]] || fail "no bundle and status in $D/out"
    cp "$D/out/$sha.bundle" "$D/good.bundle"
    run push "$sha"
    new_deploy="$(deploy_sha)"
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
    if diff <(cut -f2 "$D/gh-tree.txt" | sort) <(cut -f2 "$D/our-tree.txt" | sort); then ok "same file names"; else fail "file names differ"; fi
    echo "content differences (path):"
    diff <(sort -t$'\t' -k2 "$D/gh-tree.txt") <(sort -t$'\t' -k2 "$D/our-tree.txt") | grep '^>' | cut -f2 || true
    # a commit older than the release on deploy: fetch-release marks it, build and push do nothing
    older="$(git --git-dir="$ORIGIN" rev-parse "refs/heads/main~1")"
    run fetch-release "$older"
    grep -qx 'skip=true' "$D/out-fetch-release.txt" || fail "an older commit should be skipped"
    run build "$older"
    run push "$older"
    [[ "$(deploy_sha)" == "$new_deploy" ]] || fail "deploy moved for an older commit"
    ok "older commit ${older:0:7}: skipped, deploy unchanged"
    ;;
guards)
    # the release scenario left origin with a moved deploy: reset it to the tip the good bundle was built on
    sha="$(main_sha)"
    base="$(git --git-dir="$ORIGIN" bundle verify "$D/good.bundle" 2>&1 | awk '/requires this ref/{getline; print $1}')"
    [[ "$base" =~ ^[0-9a-f]{40}$ ]] || fail "cannot read the good bundle's prerequisite"
    git --git-dir="$ORIGIN" update-ref refs/heads/deploy "$base"
    tip="$base"
    run fetch-release "$sha"
    scratch="$D/scratch"; rm -rf "$scratch"; git init -q "$scratch"; cd "$scratch"
    git fetch -q --depth 1 "file://$ORIGIN" refs/heads/deploy:refs/heads/deploy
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

    # a bundle needs refs/heads/deploy: point that branch at the commit for a moment, then back at the tip
    mkbundle() {   # <commit> <out> [more bundle args]
        local commit="$1" out="$2"; shift 2
        git update-ref refs/heads/deploy "$commit"; git bundle create -q "$out" refs/heads/deploy "$@"; git update-ref refs/heads/deploy "$tip"
    }
    git checkout -q --detach "$tip"

    # 1. a wrong parent: one commit on an unrelated root
    git checkout -q --orphan other && git rm -rq -f . 2> /dev/null || true
    echo x > f && git add f && git "${bot[@]}" commit -q -m "root"
    echo y > f && git "${bot[@]}" commit -qam "$want"
    mkbundle "$(git rev-parse HEAD)" "$D/wrongparent.bundle"
    install_bundle "$D/wrongparent.bundle"; expect_refused "a wrong parent" "deploy moved"

    # 2. two commits on the tip
    git checkout -q --detach "$tip"
    echo 1 > extra1 && git add extra1 && git "${bot[@]}" commit -q -m "one"
    echo 2 > extra2 && git add extra2 && git "${bot[@]}" commit -q -m "$want"
    mkbundle "$(git rev-parse HEAD)" "$D/two.bundle" "^$tip"
    install_bundle "$D/two.bundle"; expect_refused "two commits" "exactly one new commit"

    # 3. one commit, a wrong message
    git checkout -q --detach "$tip"
    echo 3 > extra3 && git add extra3 && git "${bot[@]}" commit -q -m "Release deadbee: not the one"
    mkbundle "$(git rev-parse HEAD)" "$D/badmsg.bundle" "^$tip"
    install_bundle "$D/badmsg.bundle"; expect_refused "a wrong message" "message is not"

    # 4. one commit, the right message, someone else as author
    git checkout -q --detach "$tip"
    echo 4 > extra4 && git add extra4 && git -c user.name="github-actions[bot]" -c user.email=x@y commit -q -m "$want"
    mkbundle "$(git rev-parse HEAD)" "$D/badauthor.bundle" "^$tip"
    install_bundle "$D/badauthor.bundle"; expect_refused "a wrong author" "author or committer"

    # 5. a bundle that carries another ref
    git checkout -q --detach "$tip"
    echo 5 > extra5 && git add extra5 && git "${bot[@]}" commit -q -m "$want"
    git branch -f extraref HEAD
    mkbundle "$(git rev-parse HEAD)" "$D/extraref.bundle" extraref "^$tip"
    install_bundle "$D/extraref.bundle"; expect_refused "a bundle with another ref" "exactly refs/heads/deploy"

    # 6. the good bundle, but the destination is not refs/heads/deploy (a branch, a tag, a forced refspec)
    install_bundle "$D/good.bundle"
    for dest in refs/heads/main refs/tags/v1 +refs/heads/deploy refs/heads/deploy:refs/heads/main; do
        export FLOW_POSV3_TEST_PUSH_DEST="$dest"
        expect_refused "destination '$dest'" "refusing to push"
    done
    unset FLOW_POSV3_TEST_PUSH_DEST
    # 7. finally the good bundle goes through
    run push "$sha"
    [[ "$(git --git-dir="$ORIGIN" rev-parse "refs/heads/deploy^")" == "$tip" ]] || fail "the good bundle was not pushed"
    [[ "$(git --git-dir="$ORIGIN" rev-parse refs/heads/main)" == "$sha" ]] || fail "main moved"
    [[ -z "$(git --git-dir="$ORIGIN" tag)" ]] || fail "a tag appeared"
    ok "the good bundle: pushed, only refs/heads/deploy moved"
    ;;
*) fail "ci, release or guards" ;;
esac
