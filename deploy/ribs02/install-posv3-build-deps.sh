#!/usr/bin/env bash
# Installs what POS v3's Flow CI and release build needs on ribs02 (radiance-flow#26, docs/POSV3-CI.md):
#
#   users posv3git, posv3ci      system users, nologin. posv3git only runs git and curl (its job brings the App token);
#                                posv3ci runs the repo's code (PHPUnit, npm, cargo) and never sees the token
#   /var/lib/posv3git            posv3git's home (700), for git; it holds no secret (the job's GitHub App token comes from Flow)
#   /srv/build/flow-posv3        posv3git:posv3ci 2750: the bare mirror of radiance-pos (posv3ci reads it by group)
#   /srv/build/flow-posv3-ci     posv3ci 750: work folders and the build lock; its home is flow-posv3-ci/home (700)
#   /srv/build/flow-posv3-out    posv3ci:posv3git 2750: the build's bundle and status per commit (posv3git reads them)
#   rust for posv3ci             ghrunner's ~/.rustup and ~/.cargo/bin copied (no new trust root), then
#                                `rustup target add x86_64-unknown-linux-musl` as posv3ci
#   musl-gcc, musl-libc-static   Fedora 44 packages: the static rpos-report build (musl-gcc is the compiler wrapper,
#                                musl-libc-static has libc.a, musl-devel comes with it)
#   /opt/flow-tools/phpunit/phpunit-11.phar   PHPUnit 11, one pinned release, sha256 checked (root, 755)
#
# Run it as root on ribs02:  sudo bash deploy/ribs02/install-posv3-build-deps.sh
# No GitHub token is installed for either user: each git job gets its own short-lived GitHub App token from Flow.
#
# What makes it safe: the phar is downloaded from phar.phpunit.de over HTTPS and checked against the sha256 WRITTEN IN
# THIS SCRIPT before it is installed (a mismatch installs nothing). It is idempotent: users, folders and the rust copy
# are left alone when they are there, a phar that already has the pinned sha256 is left alone, dnf and rustup do nothing
# when the target is there. It prints what it did.
#
# How the pinned PHPUnit was checked (2026-11-18): 11.5.58 is the newest 11.x on phar.phpunit.de (11.5.59 and 11.6.0 are
# 404). phar.phpunit.de publishes a sha256 only for the single newest release (13.x), so for 11.5.58 the sha256 below was
# computed from the downloaded phar, and the phar was verified with its detached signature phpunit-11.5.58.phar.asc:
# gpg "Good signature from Sebastian Bergmann <sb@sebastian-bergmann.de>", key D840 6D0D 8294 7747 2937 7831 4AA3 9408
# 6372 C20A (rsa4096, fetched from keys.openpgp.org by that fingerprint). `php phpunit-11.5.58.phar --version` prints
# "PHPUnit 11.5.58". To move to a newer 11.x: download the phar and its .asc, gpg --verify, sha256sum, change the two lines.
set -euo pipefail

PHPUNIT_VERSION=11.5.58
PHPUNIT_URL="https://phar.phpunit.de/phpunit-${PHPUNIT_VERSION}.phar"
PHPUNIT_SHA256=9d488cd5e62b8eea20dd50ea1e2b65ff6e3837183922f152c7264407f82c368e
TOOLS=/opt/flow-tools
PHAR="$TOOLS/phpunit/phpunit-11.phar"

GIT_HOME=/var/lib/posv3git
GIT_ROOT=/srv/build/flow-posv3
CI_ROOT=/srv/build/flow-posv3-ci
CI_HOME="$CI_ROOT/home"
OUT_DIR=/srv/build/flow-posv3-out
GHRUNNER_HOME=/srv/build/runners/home

die() { echo "install-posv3-build-deps: $*" >&2; exit 1; }
[ "$(id -u)" -eq 0 ] || die "run as root"
[ "$(uname -s)" = Linux ] && [ "$(uname -m)" = x86_64 ] || die "this is for ribs02 (linux x86_64)"
for c in curl sha256sum install mktemp dnf runuser php useradd cp chown; do command -v "$c" > /dev/null || die "$c is needed"; done
id ghrunner > /dev/null 2>&1 || die "no ghrunner user (its rust is copied for posv3ci)"
[ -x "$GHRUNNER_HOME/.cargo/bin/rustup" ] && [ -d "$GHRUNNER_HOME/.rustup" ] || die "no rust under $GHRUNNER_HOME"

sha_of() { sha256sum "$1" | cut -d' ' -f1; }

# 1. musl
if rpm -q musl-gcc musl-libc-static > /dev/null 2>&1; then
    echo "musl-gcc, musl-libc-static: already installed"
else
    echo "musl-gcc, musl-libc-static: installing"
    dnf install -y musl-gcc musl-libc-static
fi
command -v musl-gcc > /dev/null || die "musl-gcc is not on the PATH after the install"

# 2. the two users: posv3git (token, git only) and posv3ci (repo code, no token)
nologin=/usr/sbin/nologin
[ -x "$nologin" ] || nologin=/sbin/nologin
if id posv3git > /dev/null 2>&1; then
    echo "user posv3git: already there"
else
    useradd --system --user-group --no-create-home --home-dir "$GIT_HOME" --shell "$nologin" --comment "POS v3 CI: git and curl only" posv3git
    echo "user posv3git: created"
fi
if id posv3ci > /dev/null 2>&1; then
    echo "user posv3ci: already there"
else
    useradd --system --user-group --no-create-home --home-dir "$CI_HOME" --shell "$nologin" --comment "POS v3 CI: runs the repo's code, no token" posv3ci
    echo "user posv3ci: created"
fi
# the worker starts each job with its user's primary group only: posv3ci's group (posv3ci) reads the mirror, posv3git's
# group (posv3git) reads the bundles. Neither user is a member of the other's group.

# 3. the folders (the setgid bit makes new files take the folder's group: the mirror's are posv3ci's, the bundles posv3git's)
install -d -o posv3git -g posv3git -m 700 "$GIT_HOME"
install -d -o posv3git -g posv3ci -m 2750 "$GIT_ROOT"
install -d -o posv3ci -g posv3ci -m 750 "$CI_ROOT"
install -d -o posv3ci -g posv3ci -m 700 "$CI_HOME"
install -d -o posv3ci -g posv3git -m 2750 "$OUT_DIR"
echo "folders: $GIT_HOME (posv3git 700), $GIT_ROOT (posv3git:posv3ci 2750), $CI_ROOT (posv3ci 750), $CI_HOME (700), $OUT_DIR (posv3ci:posv3git 2750)"

# 4. rust for posv3ci: ghrunner's toolchains, copied once (no new trust root), then the musl target
if [ -x "$CI_HOME/.cargo/bin/rustup" ] && [ -d "$CI_HOME/.rustup" ]; then
    echo "rust for posv3ci: already copied"
else
    echo "rust for posv3ci: copying ghrunner's .rustup and .cargo/bin"
    rm -rf "$CI_HOME/.rustup" "$CI_HOME/.cargo"
    mkdir -p "$CI_HOME/.cargo"
    cp -a "$GHRUNNER_HOME/.rustup" "$CI_HOME/.rustup"
    cp -a "$GHRUNNER_HOME/.cargo/bin" "$CI_HOME/.cargo/bin"
    chown -R posv3ci:posv3ci "$CI_HOME/.rustup" "$CI_HOME/.cargo"
fi
pc() { runuser -u posv3ci -- env HOME="$CI_HOME" PATH="$CI_HOME/.cargo/bin:/usr/bin:/bin" RUSTUP_HOME="$CI_HOME/.rustup" CARGO_HOME="$CI_HOME/.cargo" "$@"; }
if pc rustup target list --installed | grep -qx x86_64-unknown-linux-musl; then
    echo "rust target x86_64-unknown-linux-musl: already installed for posv3ci"
else
    echo "rust target x86_64-unknown-linux-musl: installing for posv3ci"
    pc rustup target add x86_64-unknown-linux-musl
fi

# 5. PHPUnit
install -d -o root -g root -m 755 "$TOOLS" "$TOOLS/phpunit"
if [ -f "$PHAR" ] && [ "$(sha_of "$PHAR")" = "$PHPUNIT_SHA256" ]; then
    echo "phpunit $PHPUNIT_VERSION: already installed"
else
    echo "phpunit $PHPUNIT_VERSION: installing"
    work=$(mktemp -d /var/tmp/flow-phpunit.XXXXXX)
    chmod 700 "$work"
    trap 'rm -rf "$work"' EXIT
    curl --fail --silent --show-error --location --proto '=https' --tlsv1.2 --retry 3 -o "$work/phpunit.phar" "$PHPUNIT_URL"
    got=$(sha_of "$work/phpunit.phar")
    [ "$got" = "$PHPUNIT_SHA256" ] || die "sha256 mismatch for $PHPUNIT_URL: expected $PHPUNIT_SHA256, got $got (nothing installed)"
    install -o root -g root -m 755 "$work/phpunit.phar" "$TOOLS/phpunit/.phpunit-11.phar.new"
    mv -f "$TOOLS/phpunit/.phpunit-11.phar.new" "$PHAR"
fi
chown root:root "$TOOLS" "$TOOLS/phpunit"
chmod 755 "$TOOLS" "$TOOLS/phpunit"

echo
echo "installed:"
rpm -q musl-gcc musl-libc-static | sed 's/^/  /'
id posv3git | sed 's/^/  /'
id posv3ci | sed 's/^/  /'
echo "  rust musl target (posv3ci): $(pc rustup target list --installed | grep musl)"
echo "  $(php "$PHAR" --version | head -1)  ($PHAR, sha256 $(sha_of "$PHAR"))"
stat -c '  %n  %U:%G  %a' "$GIT_HOME" "$GIT_ROOT" "$CI_ROOT" "$CI_HOME" "$OUT_DIR"
