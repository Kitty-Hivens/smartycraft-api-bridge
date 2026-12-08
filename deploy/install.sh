#!/usr/bin/env bash
# Installs a published release, never a local build.
#
# That is the whole point of this script. Anyone can read the source, and the release carries a
# signed statement tying its binary to the commit it was built from, but neither is worth much if
# the machine then runs something else. So the bytes that land here are the ones from the release,
# their hash is checked against the one published beside them, and the hash is then served at
# /.well-known/bridge so it can be compared from outside without asking anybody.
#
#   ./install.sh v0.1.0
#
# Needs: curl, sha256sum, and gh where the attestation is to be checked as well.
set -euo pipefail

# Resolved before the cd below, because everything this script installs beside the binary lives
# next to the script and a relative path stops meaning anything once the working directory moves.
# Invoked as ./deploy/install.sh it used to fetch the release, install the binary and then fail on
# the unit file, which left the machine on a new binary with an old service description.
HERE="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"

VERSION="${1:?usage: install.sh <tag>}"
REPO="${REPO:-Kitty-Hivens/smartycraft-api-bridge}"
BIN=smartycraft-api-bridge
BASE="https://github.com/$REPO/releases/download/$VERSION"
PUBLISHED="${PUBLISHED:-/var/www/smartycraft-api-bridge}"

work="$(mktemp -d)"
trap 'rm -rf "$work"' EXIT
cd "$work"

echo "fetching $VERSION"
curl -fsSL -o "$BIN" "$BASE/$BIN"
curl -fsSL -o SHA256SUMS "$BASE/SHA256SUMS"

echo "checking the hash published with it"
sha256sum --check --status SHA256SUMS

if command -v gh > /dev/null; then
    echo "checking the build provenance"
    gh attestation verify "$BIN" --repo "$REPO"
else
    # The release workflow verifies the attestation before it asks a machine to install anything,
    # so a missing gh here costs the second opinion rather than the check itself.
    echo "gh is not here, so the provenance is not checked here. The hash above still is." >&2
fi

id -u scbridge > /dev/null 2>&1 || useradd --system --no-create-home --shell /usr/sbin/nologin scbridge

install -m755 "$BIN" "/usr/local/bin/$BIN"
install -D -m644 "$HERE/$BIN.service" /etc/systemd/system/"$BIN".service
install -D -m644 "$HERE/scbridge-upstream.conf" /etc/nginx/snippets/scbridge-upstream.conf
install -D -m644 "$HERE/nginx-bridge.conf" /etc/nginx/sites-available/smartycraft-api-bridge.conf

if [ ! -f /etc/smartycraft-api-bridge/config.json ]; then
    install -D -m644 "$HERE/../config.example.json" /etc/smartycraft-api-bridge/config.json
    echo "a starting config was written, edit /etc/smartycraft-api-bridge/config.json before the routes mean anything"
fi

# What the machine says it is running, for anybody who wants to check rather than trust.
install -d -m755 "$PUBLISHED"
printf '{\n  "version": "%s",\n  "sha256": "%s",\n  "source": "https://github.com/%s"\n}\n' \
    "$VERSION" "$(sha256sum "/usr/local/bin/$BIN" | cut -d" " -f1)" "$REPO" \
    > "$PUBLISHED/bridge.json"

systemctl daemon-reload
systemctl enable --now "$BIN"

# The site names a certificate, so enabling it before one exists stops nginx from starting at all.
# The certificate comes first and the site is linked once it is there, which also makes this script
# safe to run again on a machine that has not been given one yet.
CERT=/etc/letsencrypt/live/smartycraft-api-bridge.hivens.dev/fullchain.pem
if [ -f "$CERT" ]; then
    ln -sf /etc/nginx/sites-available/smartycraft-api-bridge.conf /etc/nginx/sites-enabled/smartycraft-api-bridge.conf
    nginx -t && systemctl reload nginx
else
    echo
    echo "the game side is up, and the HTTP side is waiting for a certificate. With the A record"
    echo "for smartycraft-api-bridge.hivens.dev pointing here, run:"
    echo
    echo "    certbot certonly --webroot -w /var/www/html -d smartycraft-api-bridge.hivens.dev"
    echo "    $0 $VERSION"
fi

echo
echo "installed $VERSION"
cat "$PUBLISHED/bridge.json"
