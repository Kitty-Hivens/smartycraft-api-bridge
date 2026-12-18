#!/usr/bin/env bash
# Installs a published release, never a local build.
#
# That is the whole point of this script. Anyone can read the source, and the release carries a
# signed statement tying its files to the commit they were built from, but neither is worth much if
# the machine then runs something else. So every file that lands here comes from the release, the
# binary and the configuration nginx and systemd read alike, their hashes are checked against the
# ones published beside them, and what is then running is served at /.well-known/bridge so it can be
# compared from outside without asking anybody.
#
#   ./install.sh v0.1.4
#
# Nothing is read from beside this script. A copy of it lives on the machine as the deploy key's
# installer, and configuration kept next to that copy went stale without anything noticing: a
# release installed its binary and then an nginx file from weeks before it.
#
# Needs: curl, sha256sum, nginx, systemd, and gh where the attestation is to be checked as well.
set -euo pipefail

VERSION="${1:?usage: install.sh <tag>}"
REPO="${REPO:-Kitty-Hivens/smartycraft-api-bridge}"
BIN=smartycraft-api-bridge
BASE="https://github.com/$REPO/releases/download/$VERSION"
PUBLISHED="${PUBLISHED:-/var/www/smartycraft-api-bridge}"

UNIT=/etc/systemd/system/$BIN.service
SNIPPET=/etc/nginx/snippets/scbridge-upstream.conf
SITE=/etc/nginx/sites-available/smartycraft-api-bridge.conf
SITE_LINK=/etc/nginx/sites-enabled/smartycraft-api-bridge.conf
CONFIG=/etc/smartycraft-api-bridge/config.json
CERT=/etc/letsencrypt/live/smartycraft-api-bridge.hivens.dev/fullchain.pem

# The release's assets, each named as it is published and listed in its SHA256SUMS.
ASSETS=("$BIN" "$BIN.service" scbridge-upstream.conf nginx-bridge.conf config.example.json)

work="$(mktemp -d)"
trap 'rm -rf "$work"' EXIT
cd "$work"

echo "fetching $VERSION"
for asset in "${ASSETS[@]}" SHA256SUMS; do
    curl -fsSL -o "$asset" "$BASE/$asset"
done

# Every asset has to be listed, and every listed file has to match, so a release that left one out
# is refused here rather than installed with whatever the machine had before.
echo "checking the hashes published with it"
for asset in "${ASSETS[@]}"; do
    grep -q "  $asset\$" SHA256SUMS || { echo "SHA256SUMS does not list $asset" >&2; exit 1; }
done
sha256sum --check --strict --quiet SHA256SUMS

if command -v gh > /dev/null; then
    echo "checking the build provenance"
    for asset in "${ASSETS[@]}"; do
        gh attestation verify "$asset" --repo "$REPO"
    done
else
    # The release workflow verifies the attestation before it asks a machine to install anything,
    # so a missing gh here costs the second opinion rather than the check itself.
    echo "gh is not here, so the provenance is not checked here. The hashes above still are." >&2
fi

id -u scbridge > /dev/null 2>&1 || useradd --system --no-create-home --shell /usr/sbin/nologin scbridge

# What each file was before this run, put back if nginx refuses the new one or the service does not
# come up on the new binary. A file that did not exist is recorded as such and removed on the way back.
keep="$(mktemp -d)"
trap 'rm -rf "$work" "$keep"' EXIT
for f in "$SITE" "$SNIPPET" "$UNIT" "/usr/local/bin/$BIN"; do
    if [ -e "$f" ]; then cp -a "$f" "$keep/$(basename "$f")"; fi
done
put_back() {
    for f in "$@"; do
        if [ -e "$keep/$(basename "$f")" ]; then cp -a "$keep/$(basename "$f")" "$f"; else rm -f "$f"; fi
    done
}

install -D -m644 scbridge-upstream.conf "$SNIPPET"
install -D -m644 nginx-bridge.conf "$SITE"

# The site names a certificate, so enabling it before one exists stops nginx from starting at all.
# The certificate comes first and the site is linked once it is there, which also makes this script
# safe to run again on a machine that has not been given one yet.
if [ -f "$CERT" ]; then
    ln -sf "$SITE" "$SITE_LINK"
    if ! nginx -t; then
        echo "nginx refuses the configuration of $VERSION, the previous one is back and nothing else was changed" >&2
        put_back "$SITE" "$SNIPPET"
        [ -e "$SITE" ] || rm -f "$SITE_LINK"
        exit 1
    fi
    systemctl reload nginx
fi

install -m755 "$BIN" "/usr/local/bin/$BIN"
install -D -m644 "$BIN.service" "$UNIT"

if [ ! -f "$CONFIG" ]; then
    install -D -m644 config.example.json "$CONFIG"
    echo "a starting config was written, edit $CONFIG before the routes mean anything"
fi

# A restart, not a start: a running service keeps the binary it was started from, and enable --now
# leaves it on that one, so a release used to land on the disk and run only after the next reboot.
# The game connections open at this moment are dropped, which is what a new binary costs.
systemctl daemon-reload
systemctl enable "$BIN"
systemctl restart "$BIN"

# Long enough for a bad config or a port already taken to end the process, which is when it fails.
running() {
    sleep 3
    systemctl is-active --quiet "$BIN" && [ "$(systemctl show -p MainPID --value "$BIN")" != 0 ]
}
if ! running; then
    echo "$VERSION did not stay up, the previous binary and unit are back" >&2
    put_back "/usr/local/bin/$BIN" "$UNIT"
    systemctl daemon-reload
    systemctl restart "$BIN" || true
    exit 1
fi

# What the machine says it is running, for anybody who wants to check rather than trust. The binary's
# hash is taken from the running process, so a stale process cannot hide behind a fresh file, and the
# configuration is hashed as installed, under the name the release publishes it by.
pid="$(systemctl show -p MainPID --value "$BIN")"
hash() { sha256sum "$1" | cut -d" " -f1; }
install -d -m755 "$PUBLISHED"
printf '{\n  "version": "%s",\n  "sha256": "%s",\n  "files": {\n    "%s": "%s",\n    "%s": "%s",\n    "%s": "%s"\n  },\n  "source": "https://github.com/%s"\n}\n' \
    "$VERSION" "$(hash "/proc/$pid/exe")" \
    "$BIN.service" "$(hash "$UNIT")" \
    scbridge-upstream.conf "$(hash "$SNIPPET")" \
    nginx-bridge.conf "$(hash "$SITE")" \
    "$REPO" > "$PUBLISHED/bridge.json.new"
mv "$PUBLISHED/bridge.json.new" "$PUBLISHED/bridge.json"

if [ ! -f "$CERT" ]; then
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
