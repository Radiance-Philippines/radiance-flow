#!/usr/bin/env bash
# Installs what POS v3's Flow CI and release build needs on ribs02 (radiance-flow#26, docs/POSV3-CI.md):
#
#   musl-gcc, musl-libc-static   Fedora 44 packages: the static rpos-report build (musl-gcc is the compiler wrapper,
#                                musl-libc-static has libc.a, musl-devel comes with it)
#   rustup target x86_64-unknown-linux-musl   in ghrunner's rust (HOME /srv/build/runners/home)
#   /opt/flow-tools/phpunit/phpunit-11.phar   PHPUnit 11, one pinned release, sha256 checked (root, 755)
#   /srv/build/flow-posv3        the build's work folder (ghrunner, 750)
#
# Run it as root on ribs02:  sudo bash deploy/ribs02/install-posv3-build-deps.sh
#
# What makes it safe: the phar is downloaded from phar.phpunit.de over HTTPS and checked against the sha256 WRITTEN IN
# THIS SCRIPT before it is installed (a mismatch installs nothing). It is idempotent: a phar that already has the pinned
# sha256 is left alone, dnf and rustup do nothing when the target is there. It prints what it did.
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

GHRUNNER_HOME=/srv/build/runners/home
WORK=/srv/build/flow-posv3

die() { echo "install-posv3-build-deps: $*" >&2; exit 1; }
[ "$(id -u)" -eq 0 ] || die "run as root"
[ "$(uname -s)" = Linux ] && [ "$(uname -m)" = x86_64 ] || die "this is for ribs02 (linux x86_64)"
for c in curl sha256sum install mktemp dnf runuser php; do command -v "$c" > /dev/null || die "$c is needed"; done
id ghrunner > /dev/null 2>&1 || die "no ghrunner user"

sha_of() { sha256sum "$1" | cut -d' ' -f1; }

# 1. musl
if rpm -q musl-gcc musl-libc-static > /dev/null 2>&1; then
    echo "musl-gcc, musl-libc-static: already installed"
else
    echo "musl-gcc, musl-libc-static: installing"
    dnf install -y musl-gcc musl-libc-static
fi
command -v musl-gcc > /dev/null || die "musl-gcc is not on the PATH after the install"

# 2. the rust target, in ghrunner's rust
gr() { runuser -u ghrunner -- env HOME="$GHRUNNER_HOME" PATH="$GHRUNNER_HOME/.cargo/bin:/usr/bin:/bin" RUSTUP_HOME="$GHRUNNER_HOME/.rustup" CARGO_HOME="$GHRUNNER_HOME/.cargo" "$@"; }
if gr rustup target list --installed | grep -qx x86_64-unknown-linux-musl; then
    echo "rust target x86_64-unknown-linux-musl: already installed for ghrunner"
else
    echo "rust target x86_64-unknown-linux-musl: installing for ghrunner"
    gr rustup target add x86_64-unknown-linux-musl
fi

# 3. PHPUnit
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

# 4. the work folder
install -d -o ghrunner -g ghrunner -m 750 "$WORK"
echo "work folder: $WORK (ghrunner, 750)"

echo
echo "installed:"
rpm -q musl-gcc musl-libc-static | sed 's/^/  /'
echo "  rust musl target: $(gr rustup target list --installed | grep musl)"
echo "  $(php "$PHAR" --version | head -1)  ($PHAR, sha256 $(sha_of "$PHAR"))"
stat -c '  %n  %U:%G  %a' "$WORK"
