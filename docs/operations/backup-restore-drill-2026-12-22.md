# Backup restore drill — 2026-12-22

## Scope

This drill verified the latest automatic nightly backup produced by the
user-level `qxfx0-local-backup.timer` / `ops/qxfx0-backup.sh` against the
production database:

- backup: `/home/liskil/QxFx0Backups/automatic/qxfx0-20261221T210948Z.db`
  (372,736 bytes, mode `0600`, created 2026-12-22 00:09:48 MSK /
  2026-12-21T21:09:48Z);
- production database: `/home/liskil/QxFx0Runtime/qxfx0.db`
  (372,736 bytes, SHA-256 `df0df1e765883a72932b9eb06ad9042644d8ef9d749ab6dccd91b3fc39000d22`
  before and after the drill);
- release binary: `/home/liskil/QxFx0Rust/target/release/qxfx0` (QxFx0 Rust
  v0.1.1, SHA-256 `c2106a7b89477d0f55cd94327184216c727525b07faa71ade2fb7c40540a153d`,
  commit `80b37f8`).

Backup SHA-256 before and after the drill:
`1026b91522fc77bb89684c2704fed438d9359e4ae3e9cb307bc1c3d24ffeb3ff`.

## Procedure

1. Copied the backup into a private temporary directory
   (`/tmp/opencode/qxfx0-restore-drill-20261222T1220/restore.db`, directory
   mode `0700`) and verified that the copy and source hashes matched.
2. Ran read-only SQLite checks on the copy: `PRAGMA quick_check`,
   `PRAGMA foreign_key_check`, `PRAGMA user_version`, row counts, and the
   normalized split-column check.
3. Ran `qxfx0 --db <copy> doctor --json`, `metrics --json --max-response-ms
   2000`, and `storage normalize-legacy --dry-run` against the copy.
4. Ran one continuation `turn` against the copy to exercise the write path,
   then repeated `PRAGMA quick_check` and `doctor`.
5. Verified the archived backup still had its original SHA-256 and left no
   stray `-wal`/`-shm` files; checked production `doctor` and `metrics`; removed
   the temporary drill directory after recording these results.

**Procedure finding — copy first.** Opening a completed backup directly with
`qxfx0` changes its SQLite `journal_mode` from `delete` to `wal` as part of
`Persistence::open` and rewrites SQLite header bytes (mode, change counter,
version-valid-for), which changes the backup file's SHA-256. During this
drill the archive was observed to change when opened directly; its original
bytes were restored byte-for-byte and verified against the original SHA-256
above. Treat completed backups as immutable and always verify or drill from a
copy. This rule is noted in `ops/README.md`.

## Results

| Check | Result |
| --- | --- |
| Backup copy SHA-256 vs source | match (`1026b915...`) |
| `PRAGMA quick_check` | `ok` |
| `PRAGMA foreign_key_check` | no violations |
| `PRAGMA user_version` | `18` |
| Rows (`runtime_sessions` / `session_graphs` / `session_semantic`) | 1 / 1 / 1 |
| Pending legacy rows (NULL split columns) | 0 |
| `doctor` on restored copy | `healthy=true`, all 20 checks pass (including `SQLite` and `State storage v18`) |
| `metrics` on restored copy | `doctor_healthy=true`, `database_bytes=372736`, `response_probe_ms=25`, `response_probe_healthy=true` |
| `storage normalize-legacy --dry-run` | `schema_version=18`, `total=1`, `normalized=1`, `pending_legacy=0`, `issues=[]` |
| Continuation `turn` on copy | succeeded; post-turn `quick_check=ok`; post-turn `doctor` `healthy=true` |
| Production `doctor` / `metrics` after drill | `healthy=true`; `database_bytes=372736`; `response_probe_ms=25` |
| Backup SHA-256 after drill | unchanged (`1026b915...`) |

The production `default` session contains no diary entries from before the
current diary format, so a full `export`/`verify-diary` replay of its
pre-existing state is not possible (same behavior on the live database).
Backup/restore replay parity is covered by the workspace CLI test scenario 11
(`backup_of_legacy_v15_source_restores_normalizes_and_matches_replay`);
the drill verified restore health and the continuation write path instead.
