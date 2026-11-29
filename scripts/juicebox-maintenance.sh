#!/usr/bin/env bash
# Juicebox storage maintenance.
# - deletes orphaned files with no DB row (including capability sidecars)
# - deletes abandoned .live.*.tmp files
# - clears stale local upload rows that never wrote bytes
# - warns when EU-1 usable space is low
# - keeps system logs from filling the root disk
set -euo pipefail

DB=/var/lib/juicebox/delta.db
FILES_DIR=/mnt/fruitbasket
BACKUP_DIR=/var/lib/juicebox/backups
WARN_USABLE_GB=${JUICEBOX_WARN_USABLE_GB:-5}
ORPHAN_AGE_HOURS=1
LIVE_TMP_AGE_HOURS=1
MESSAGES_MAX_BYTES=$((500 * 1024 * 1024))

mkdir -p "$BACKUP_DIR"

if [ -d "$FILES_DIR" ] && [ -f "$DB" ]; then
  python3 - "$DB" "$FILES_DIR" "$BACKUP_DIR" "$ORPHAN_AGE_HOURS" "$LIVE_TMP_AGE_HOURS" <<'PY'
import datetime, os, sqlite3, sys, time

db_path, files_dir, backup_dir, orphan_age_h, live_age_h = sys.argv[1:]
orphan_age_h = float(orphan_age_h)
live_age_h = float(live_age_h)
now = time.time()

conn = sqlite3.connect(db_path)
ids = {row[0] for row in conn.execute('SELECT id FROM files')}
stale_uploads = [
    row[0]
    for row in conn.execute(
        """SELECT id FROM files
           WHERE status='uploading' AND uploaded_at < ?
             AND (storage_host='' OR storage_host LIKE '%eu1%' OR storage_host LIKE '%f.juicey%')""",
        (int(now) - 3600,),
    )
]
conn.close()

all_names = os.listdir(files_dir)
regular = {
    name for name in all_names
    if os.path.isfile(os.path.join(files_dir, name)) and not name.startswith('.')
}

targets = []
for name in all_names:
    path = os.path.join(files_dir, name)
    if not os.path.isfile(path):
        continue
    stat = os.stat(path)
    age_h = (now - stat.st_mtime) / 3600

    if name.startswith('.cap.'):
        fid = name[5:]
        if not any(existing.startswith(fid + '.') for existing in regular) and age_h >= orphan_age_h:
            targets.append((path, stat.st_size, age_h, name))
        continue

    if name.startswith('.live.') and name.endswith('.tmp'):
        fid = name[6:-4]
        if fid not in ids and age_h >= live_age_h:
            targets.append((path, stat.st_size, age_h, name))
        continue

    fid = os.path.splitext(name)[0]
    if fid not in ids and age_h >= orphan_age_h:
        targets.append((path, stat.st_size, age_h, name))

# Remove DB rows for stale local uploads that never wrote any bytes.
removed_rows = 0
if stale_uploads:
    conn = sqlite3.connect(db_path)
    for fid in stale_uploads:
        if any(existing.startswith(fid + '.') for existing in regular):
            continue
        conn.execute('DELETE FROM client_files WHERE file_id=?', (fid,))
        conn.execute('DELETE FROM files WHERE id=?', (fid,))
        removed_rows += 1
    conn.commit()
    conn.close()

if not targets and not removed_rows:
    print('juicebox-maintenance: no dead files')
    raise SystemExit

ts = datetime.datetime.now().strftime('%Y%m%d-%H%M%S')
manifest = os.path.join(backup_dir, f'orphan-cleanup-auto-{ts}.manifest.tsv')
with open(manifest, 'w') as fh:
    fh.write('size_bytes\tage_hours\tname\n')
    for _, size, age, name in targets:
        fh.write(f'{size}\t{age:.2f}\t{name}\n')

freed = 0
for path, size, _, _ in targets:
    try:
        os.remove(path)
        freed += size
    except FileNotFoundError:
        pass
print(f'juicebox-maintenance: deleted {len(targets)} dead files, freed {freed / 1024**3:.2f} GiB')
print(f'juicebox-maintenance: cleared {removed_rows} stale upload rows')
print(f'juicebox-maintenance: manifest {manifest}')
PY
fi

# Warn before usable space reaches zero.
if command -v curl >/dev/null 2>&1; then
  STORAGE=$(curl -fsS --max-time 10 http://127.0.0.1:6402/api/storage 2>/dev/null || true)
  if [ -n "$STORAGE" ]; then
    python3 - "$STORAGE" "$WARN_USABLE_GB" <<'PY'
import json, sys
try:
    data = json.loads(sys.argv[1])
    free = int(data['free_bytes'])
    reserve = int(data.get('min_free_bytes', 0))
    threshold = float(sys.argv[2]) * 1024**3
except Exception:
    raise SystemExit
usable = max(0, free - reserve)
if usable < threshold:
    print(f'juicebox-maintenance: WARNING EU-1 usable space low: {usable / 1024**3:.2f} GiB')
PY
  fi
fi

# Keep the system disk from filling with logs.
if [ -f /var/log/messages ]; then
  SIZE=$(stat -c %s /var/log/messages 2>/dev/null || echo 0)
  if [ "$SIZE" -gt "$MESSAGES_MAX_BYTES" ]; then
    truncate -s 0 /var/log/messages
    echo 'juicebox-maintenance: truncated /var/log/messages'
  fi
fi
if command -v journalctl >/dev/null 2>&1; then
  journalctl --rotate --vacuum-size=200M >/dev/null 2>&1 || true
fi
