#!/usr/bin/env bash
# Install the MiRef keeper on a Linux VM. Run as root: sudo ./install.sh /path/to/miref-keeper
# Written, not run: needs the owner's approval (plan task O1). Safe to run twice; it never replaces the key.
set -euo pipefail

BIN="${1:?usage: install.sh <path to miref-keeper binary>}"
HERE="$(cd "$(dirname "$0")" && pwd)"
[ "$(id -u)" -eq 0 ] || { echo "run as root" >&2; exit 1; }
[ -x "$BIN" ] || { echo "not an executable: $BIN" >&2; exit 1; }

id miref-keeper >/dev/null 2>&1 || useradd --system --home-dir /var/lib/miref-keeper --shell /usr/sbin/nologin miref-keeper

install -m 0755 "$BIN" /usr/local/bin/miref-keeper
install -d -m 0700 -o miref-keeper -g miref-keeper /var/lib/miref-keeper
install -d -m 0750 -o root -g miref-keeper /etc/miref-keeper

# The node key: 32 random bytes, made once. Back it up off the server (README). Never overwritten.
if [ ! -e /etc/miref-keeper/node.key ]; then
  umask 077
  head -c 32 /dev/urandom > /etc/miref-keeper/node.key
  chown miref-keeper:miref-keeper /etc/miref-keeper/node.key
  chmod 0600 /etc/miref-keeper/node.key
  echo "created /etc/miref-keeper/node.key: back it up now"
fi

[ -e /etc/miref-keeper/founders.txt ] || install -m 0640 -o root -g miref-keeper "$HERE/founders.txt.example" /etc/miref-keeper/founders.txt
[ -e /etc/miref-keeper/backup.env ] || install -m 0640 -o root -g root "$HERE/backup.env.example" /etc/miref-keeper/backup.env
install -m 0755 "$HERE/backup.sh" /usr/local/bin/miref-keeper-backup

install -m 0644 "$HERE/miref-keeper.service" /etc/systemd/system/miref-keeper.service
install -m 0644 "$HERE/miref-keeper-backup.service" "$HERE/miref-keeper-backup.timer" /etc/systemd/system/
systemctl daemon-reload

cat <<MSG
installed. Next (README): set MIREF_KEEPER_RELAY in /etc/miref-keeper/relay.env, open UDP 47182, then
  systemctl enable --now miref-keeper
  systemctl enable --now miref-keeper-backup.timer
  journalctl -u miref-keeper -n 20     # the first line printed is the node id
MSG
