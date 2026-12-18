#!/usr/bin/env bash
# Gives a machine a key that can install a release of this repository and do nothing else.
#
#   ./deploy-user.sh ~/bridge-deploy.pub
#
# What it sets up, and why in this shape:
#
# The deploy user owns nothing, runs nothing and cannot write where the service lives. Its key is
# pinned to a forced command, so whatever an SSH client asks for is discarded and [bridge-deploy]
# runs instead with the request in SSH_ORIGINAL_COMMAND. That wrapper accepts a version tag and
# refuses everything else, then hands the tag to the installer through one sudo rule naming one
# path. So the capability the key carries is "install a published release of this repository",
# which is what a release pipeline needs and the whole of what it needs.
#
# The alternative, a key that may scp into /usr/local/bin and call systemctl, is a root key with
# extra steps: anything it copies, it then runs as root.
#
# Run again whenever the installer or the wrapper changes. It replaces both and leaves the key.
set -euo pipefail

PUBKEY="${1:?usage: deploy-user.sh <path to the deploy public key>}"
HERE="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
USER_NAME=bridgedeploy
HOME_DIR=/var/lib/bridgedeploy

[ -r "$PUBKEY" ] || { echo "cannot read $PUBKEY" >&2; exit 66; }
grep -q '^ssh-' "$PUBKEY" || { echo "$PUBKEY does not look like an SSH public key" >&2; exit 65; }

# A login shell, because a forced command needs one to run. Everything it may do is in the
# forced command, not in the shell.
id -u "$USER_NAME" > /dev/null 2>&1 ||
    useradd --system --create-home --home-dir "$HOME_DIR" --shell /bin/bash "$USER_NAME"

install -m 755 "$HERE/bridge-deploy" /usr/local/sbin/bridge-deploy
install -m 755 "$HERE/install.sh" /usr/local/sbin/bridge-install

# The installer takes the unit, the nginx pieces and the starting config from the release it
# installs. Copies an older installer read from beside itself are removed, so nothing stale is left
# where it looks like the configuration in use.
rm -f /usr/local/sbin/smartycraft-api-bridge.service /usr/local/sbin/scbridge-upstream.conf \
    /usr/local/sbin/nginx-bridge.conf /usr/local/config.example.json

# One rule, one path, no arguments matched by pattern: the wrapper checks the tag before this is
# reached, and a sudoers wildcard is a worse place to decide what a tag looks like.
printf '%s ALL=(root) NOPASSWD: /usr/local/sbin/bridge-install\n' "$USER_NAME" \
    > /etc/sudoers.d/bridge-deploy
chmod 440 /etc/sudoers.d/bridge-deploy
visudo -cf /etc/sudoers.d/bridge-deploy > /dev/null

install -d -m 700 -o "$USER_NAME" -g "$USER_NAME" "$HOME_DIR/.ssh"
# restrict turns off port, agent and X11 forwarding, the pty and user rc, so the key is the
# forced command and nothing around it.
{
    printf 'command="/usr/local/sbin/bridge-deploy",restrict '
    cat "$PUBKEY"
} > "$HOME_DIR/.ssh/authorized_keys"
chown "$USER_NAME:$USER_NAME" "$HOME_DIR/.ssh/authorized_keys"
chmod 600 "$HOME_DIR/.ssh/authorized_keys"

echo "the deploy key may now install a release, and nothing else:"
echo
echo "    ssh $USER_NAME@<this host> v1.2.3"
