#!/usr/bin/env bash
# Nightly backup of the keeper's data folder WITHOUT blobs/ to the VM's own disk (owner decision 24/11: no R2).
# Keeps as many daily copies as fit in BUDGET_BYTES (default 8 GB), at most MAX_COPIES (14), at least 1.
# Exits 1 when one copy alone does not fit. A copy on the same disk does not survive losing the VM:
# copy BACKUP_DIR off the server now and then (README "Backup").
set -euo pipefail

[ -r /etc/miref-keeper/backup.env ] && . /etc/miref-keeper/backup.env
DATA_DIR="${DATA_DIR:-/var/lib/miref-keeper}"
BACKUP_DIR="${BACKUP_DIR:-/var/backups/miref-keeper}"
BUDGET_BYTES="${BUDGET_BYTES:-8589934592}"
MAX_COPIES="${MAX_COPIES:-14}"

install -d -m 0700 "$BACKUP_DIR"
STAMP="$(date -u +%Y-%m-%d)"
NAME="$STAMP.tar.gz"
TMP="$BACKUP_DIR/.$NAME.part"
trap 'rm -f "$TMP"' EXIT

# Everything except blobs/ (images are not backed up; members upload them again).
tar -C "$DATA_DIR" --exclude='./boards/*/blobs' -czf "$TMP" .
SIZE="$(stat -c %s "$TMP")"
if [ "$SIZE" -gt "$BUDGET_BYTES" ]; then
  echo "backup: one copy is $SIZE bytes, over the budget of $BUDGET_BYTES: not kept" >&2
  exit 1
fi
mv -f "$TMP" "$BACKUP_DIR/$NAME"
echo "backup: wrote $BACKUP_DIR/$NAME ($SIZE bytes)"

# Prune: newest first; keep while the count and the total still fit. The copy just written always stays.
total=0; kept=0
for f in $(ls -1 "$BACKUP_DIR"/*.tar.gz | sort -r); do
  size="$(stat -c %s "$f")"
  if [ "$(basename "$f")" = "$NAME" ] || { [ "$kept" -lt "$MAX_COPIES" ] && [ $((total + size)) -le "$BUDGET_BYTES" ]; }; then
    kept=$((kept + 1)); total=$((total + size))
  else
    rm -f "$f"; echo "backup: pruned $(basename "$f")"
  fi
done
