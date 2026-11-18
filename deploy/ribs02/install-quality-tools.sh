#!/usr/bin/env bash
# Installs the compiled scanners the Flow quality steps run (radiance-flow#23) into /opt/flow-tools on ribs02:
#
#   /opt/flow-tools/bin/gitleaks        scan-secrets   (Go, MIT)
#   /opt/flow-tools/bin/osv-scanner     scan-deps      (Go, Apache-2.0)
#   /opt/flow-tools/bin/opengrep        sast           (OCaml, LGPL-2.1)
#   /opt/flow-tools/rules/opengrep-rules  the rules Opengrep reads (LGPL-2.1), a pinned commit
#
# Run it as root:  sudo bash deploy/ribs02/install-quality-tools.sh   (or `pkexec bash ...` on the laptop for ssh'd root)
#
# What it does, and what makes it safe:
#   * Every download is from the project's own GitHub release (or git commit) at a PINNED version.
#   * Every download is checked against a sha256 that is WRITTEN IN THIS SCRIPT before anything is installed;
#     a mismatch stops the script and installs nothing.
#   * The directories are root-owned, 755; the binaries are root-owned, 755. The Flow script user can run them, not change them.
#   * It is idempotent: a tool whose installed binary already has the pinned sha256 is left alone.
#   * It prints the versions at the end.
#
# How the pinned values were checked (2026-11-18):
#   gitleaks 8.30.1     the archive's sha256 equals the line for it in the release's own gitleaks_8.30.1_checksums.txt;
#                       the binary's sha256 was taken from that verified archive.
#   osv-scanner 2.7.1   the binary's sha256 equals the line in the release's own osv-scanner_SHA256SUMS.
#   opengrep v2.0.0     the release has NO checksums file. The sha256 below was computed from the downloaded asset
#                       (trust on first use over HTTPS from github.com/opengrep/opengrep). The release also ships a
#                       sigstore .sig/.cert per asset; cosign was not available here, so that signature was NOT verified.
#   opengrep-rules      pinned to a git commit (content-addressed); the script checks `git rev-parse HEAD` equals it.
set -euo pipefail

PREFIX=/opt/flow-tools

GITLEAKS_VERSION=8.30.1
GITLEAKS_URL="https://github.com/gitleaks/gitleaks/releases/download/v${GITLEAKS_VERSION}/gitleaks_${GITLEAKS_VERSION}_linux_x64.tar.gz"
GITLEAKS_ARCHIVE_SHA256=551f6fc83ea457d62a0d98237cbad105af8d557003051f41f3e7ca7b3f2470eb
GITLEAKS_BIN_SHA256=88f91962aa2f93ac6ab281d553b9e125f5197bbbce38f9f2437f7299c32e5509

OSV_VERSION=2.7.1
OSV_URL="https://github.com/google/osv-scanner/releases/download/v${OSV_VERSION}/osv-scanner_linux_amd64"
OSV_BIN_SHA256=fb7dab19a8bd9bbe5c3189f09d4b7ee1820c9553a23bac202648a56efd2f6ee8

OPENGREP_VERSION=2.0.0
OPENGREP_URL="https://github.com/opengrep/opengrep/releases/download/v${OPENGREP_VERSION}/opengrep_linux_x86"
OPENGREP_BIN_SHA256=37e93f4da5fd04a18c5c1febbdd12f7e98dfccd4d0c9cf2593bcb25eeb462da0

RULES_REPO="https://github.com/opengrep/opengrep-rules.git"
RULES_COMMIT=f1d2b562b414783763fd02a6ed2736eaed622efa

die() { echo "install-quality-tools: $*" >&2; exit 1; }

[ "$(id -u)" -eq 0 ] || die "run as root"
[ "$(uname -s)" = Linux ] && [ "$(uname -m)" = x86_64 ] || die "this script pins linux x86_64 builds"
for c in curl sha256sum tar git install mktemp; do command -v "$c" >/dev/null || die "$c is needed"; done

sha_of() { sha256sum "$1" | cut -d' ' -f1; }

# the scratch folder is under /var/tmp, root-only, and removed on exit
work=$(mktemp -d /var/tmp/flow-tools.XXXXXX)
chmod 700 "$work"
trap 'rm -rf "$work"' EXIT

install -d -o root -g root -m 755 "$PREFIX" "$PREFIX/bin" "$PREFIX/rules"

fetch() { # url dest expected-sha256
    curl --fail --silent --show-error --location --proto '=https' --tlsv1.2 --retry 3 -o "$2" "$1"
    local got
    got=$(sha_of "$2")
    [ "$got" = "$3" ] || die "sha256 mismatch for $1: expected $3, got $got (nothing installed)"
}

put() { # file name
    install -o root -g root -m 755 "$1" "$PREFIX/bin/.$2.new"
    mv -f "$PREFIX/bin/.$2.new" "$PREFIX/bin/$2"
}

have() { # name expected-binary-sha256
    [ -f "$PREFIX/bin/$1" ] && [ "$(sha_of "$PREFIX/bin/$1")" = "$2" ]
}

if have gitleaks "$GITLEAKS_BIN_SHA256"; then
    echo "gitleaks $GITLEAKS_VERSION: already installed"
else
    echo "gitleaks $GITLEAKS_VERSION: installing"
    fetch "$GITLEAKS_URL" "$work/gitleaks.tar.gz" "$GITLEAKS_ARCHIVE_SHA256"
    mkdir "$work/gl"
    tar -xzf "$work/gitleaks.tar.gz" -C "$work/gl" gitleaks
    [ "$(sha_of "$work/gl/gitleaks")" = "$GITLEAKS_BIN_SHA256" ] || die "the gitleaks binary in the archive is not the pinned one"
    put "$work/gl/gitleaks" gitleaks
fi

if have osv-scanner "$OSV_BIN_SHA256"; then
    echo "osv-scanner $OSV_VERSION: already installed"
else
    echo "osv-scanner $OSV_VERSION: installing"
    fetch "$OSV_URL" "$work/osv-scanner" "$OSV_BIN_SHA256"
    put "$work/osv-scanner" osv-scanner
fi

# SKIP_OPENGREP=1: gitleaks and osv-scanner only. Opengrep's release has no checksums file (trust on first use);
# the owner's 2026-11-18 dialog installed the two with published checksums first, Opengrep waits for its sigstore check.
rules="$PREFIX/rules/opengrep-rules"
if [ -z "${SKIP_OPENGREP:-}" ]; then
    if have opengrep "$OPENGREP_BIN_SHA256"; then
        echo "opengrep $OPENGREP_VERSION: already installed"
    else
        echo "opengrep $OPENGREP_VERSION: installing"
        fetch "$OPENGREP_URL" "$work/opengrep" "$OPENGREP_BIN_SHA256"
        put "$work/opengrep" opengrep
    fi

    if [ -d "$rules/.git" ] && [ "$(git -C "$rules" rev-parse HEAD 2>/dev/null)" = "$RULES_COMMIT" ] && [ -z "$(git -C "$rules" status --porcelain)" ]; then
        echo "opengrep-rules ${RULES_COMMIT:0:12}: already installed"
    else
        echo "opengrep-rules ${RULES_COMMIT:0:12}: installing"
        git clone --quiet --no-checkout "$RULES_REPO" "$work/rules"
        git -C "$work/rules" checkout --quiet --detach "$RULES_COMMIT"
        [ "$(git -C "$work/rules" rev-parse HEAD)" = "$RULES_COMMIT" ] || die "the rules checkout is not the pinned commit"
        rm -rf "$rules.new"
        mv "$work/rules" "$rules.new"
        chown -R root:root "$rules.new"
        chmod -R go-w,a+rX "$rules.new"
        rm -rf "$rules.old"
        [ -e "$rules" ] && mv "$rules" "$rules.old"
        mv "$rules.new" "$rules"
        rm -rf "$rules.old"
    fi

fi

chown root:root "$PREFIX" "$PREFIX/bin" "$PREFIX/rules"
chmod 755 "$PREFIX" "$PREFIX/bin" "$PREFIX/rules"

echo
echo "installed in $PREFIX:"
"$PREFIX/bin/gitleaks" version 2>&1 | head -1 | sed 's/^/  gitleaks     /'
"$PREFIX/bin/osv-scanner" --version 2>&1 | head -1 | sed 's/^/  osv-scanner  /'
if [ -z "${SKIP_OPENGREP:-}" ]; then
    "$PREFIX/bin/opengrep" --version 2>&1 | head -1 | sed 's/^/  opengrep     /'
    echo "  rules        opengrep-rules @ $(git -C "$rules" rev-parse --short=12 HEAD)"
else
    echo "  opengrep     skipped (SKIP_OPENGREP=1)"
fi
ls -l "$PREFIX/bin"
