# QxFx0 operations

The supported operational checks are built into the `qxfx0` binary:

```bash
qxfx0 --db /var/lib/qxfx0/qxfx0.db doctor --json
qxfx0 --db /var/lib/qxfx0/qxfx0.db metrics
qxfx0 --db /var/lib/qxfx0/qxfx0.db backup /var/backups/qxfx0/manual.db
qxfx0 --db /var/lib/qxfx0/qxfx0.db storage normalize-legacy --dry-run
```

`backup` uses SQLite's online backup API. It opens the source read-only, writes
to a private partial file, runs `PRAGMA quick_check`, and atomically renames the
verified result. Existing destinations are never overwritten.

<!-- qxfx0-current-schema-version: 18 -->
## Schema v18 legacy normalization (ADR-0048)

Opening a database never parses or backfills legacy `state_json` rows. If any
v15/v16/v17 row lacks a v16 split column or normalized child row, `open`,
`turn`, `serve` and `doctor` fail closed with a pending count and the exact
command below; the schema and `user_version` stay unchanged. Stop every
writer, create and verify a backup, then normalize offline:

```bash
qxfx0 --db /var/lib/qxfx0/qxfx0.db backup /var/backups/qxfx0/pre-v18.db
qxfx0 --db /var/lib/qxfx0/qxfx0.db storage normalize-legacy --dry-run
qxfx0 --db /var/lib/qxfx0/qxfx0.db storage normalize-legacy --batch-size 100
qxfx0 --db /var/lib/qxfx0/qxfx0.db doctor --json
```

`--dry-run` is read-only and reports `schema_version`, `total`, `normalized`,
`pending_legacy` and `issues`. The normalizer is idempotent and resumable:
each batch is one transaction (`--batch-size` 1..=1000, default 100); on
failure only the failing batch rolls back and the error names the session id,
while completed batches stay on schema v17 until a rerun finishes the rest and
applies v18 (removing `state_json`). Rollback from v18 to v17 is supported
only from a verified backup. A v17 binary refuses a v18 database fail-closed
(`NewerSchema`).

## SQLite writer model

Deploy exactly one QxFx0 writer process per database. A process may serve many
sessions, but multiple processes must not concurrently use the same database as
an active write target. SQLite WAL permits readers alongside that writer; it
does not turn the deployment into a multi-writer service.

Connections use a five-second SQLite busy timeout. An accidental second writer
may therefore succeed if the current writer releases the lock within that
window; otherwise the operation fails with a diagnosable SQLite `database is
busy`/`database is locked` error. Treat repeated lock errors as a deployment
configuration fault: stop the extra writer rather than adding retries or an
async writer service. Before backup recovery or migration, stop every writer.

`metrics` emits Prometheus text and exits non-zero when `doctor` fails, total
DB/WAL/SHM storage exceeds the configured limit, or the in-memory response
probe is invalid or too slow. Use `metrics --json` for JSON output.

## systemd installation

1. Install the release binary as `/usr/local/bin/qxfx0`, copy `ops/` to
   `/opt/qxfx0/ops/`, and copy `scripts/diagnostic-soak-1000.sh` and
   `scripts/soak-report.sh` to `/opt/qxfx0/scripts/`.
2. Create a locked-down `qxfx0` user, `/var/lib/qxfx0`, and
   `/var/backups/qxfx0` with ownership `qxfx0:qxfx0`.
3. Copy `ops/qxfx0.env.example` to `/etc/qxfx0/qxfx0.env` and adjust paths and
   thresholds.
4. Copy the units from `ops/systemd/` to `/etc/systemd/system/`, then run:

```bash
systemctl daemon-reload
systemctl enable --now qxfx0-backup.timer qxfx0-monitor.timer qxfx0-soak.timer
systemctl list-timers 'qxfx0-*'
```

## Nightly 1000-turn soak (ADR-0045 B3)

`qxfx0-soak.timer` starts `qxfx0-soak.service` daily at 03:15 local time. The
wrapper runs `diagnostic-soak-1000.sh` against a fresh diagnostic database with
the default 1000 turns, 60-second cadence and 2000 ms response budget, then
archives `pilot.status`, `pilot.report`, `pilot.log`, `turns.jsonl` and
`summary.report` under `$QXFX0_SOAK_ROOT/qxfx0-soak-<UTC timestamp>/`. Archives
older than `$QXFX0_SOAK_RETENTION_DAYS` (default 14) are removed. The soak uses
its own diagnostic database and never touches the production session database.

The 30-turn smoke soak stays in CI (`diagnostic-soak-1000.sh` with
`QXFX0_DIAGNOSTIC_TURNS=30`); changing the 2000 ms latency threshold requires an
ADR. Check the latest archive and timer state with:

```bash
ls -1t /var/lib/qxfx0/soaks/qxfx0-soak-*/pilot.status | head -n 1
cat "$(ls -1t /var/lib/qxfx0/soaks/qxfx0-soak-*/pilot.status | head -n 1)"
systemctl list-timers qxfx0-soak.timer
```

All three units run as the unprivileged `qxfx0` user with an empty capability
bounding set and systemd sandboxing (`ProtectSystem=strict`, `ProtectHome`,
`ProtectKernel*`, `RestrictNamespaces`, `MemoryDenyWriteExecute`, `UMask=0077`
and related directives). `scripts/check_ops_assets.py` validates shell syntax,
those directives, timer wiring and workflow checkout credential hygiene in CI.
Changing a unit without updating that gate fails the release gate.

Timer output and failures are retained by journald:

```bash
journalctl -u qxfx0-backup.service -u qxfx0-monitor.service
```

Journald performs its own rotation. If application logs are redirected to
`/var/log/qxfx0/*.log`, install `ops/logrotate/qxfx0` under
`/etc/logrotate.d/qxfx0` and test it with `logrotate --debug`.

## Recovery drill (schema v18)

1. Stop every writer (`qxfx0` CLI/serve and the monitor/backup timers).
2. Preserve the failed database files for diagnosis; never overwrite them.
3. Create or select a verified backup made with `qxfx0 ... backup <dest>`
   (backup opens the source read-only and never migrates it).
4. Restore the backup into place while stopped. If the restored file predates
   v18 and has pending legacy rows, run `storage normalize-legacy` as above
   before starting traffic.
5. Run `qxfx0 --db /var/lib/qxfx0/qxfx0.db doctor --json` and require
   `healthy=true` (including `State storage v18`).
6. Restart traffic and check `sessions` / diary verification as needed.

Never restore only a live database's main file without its WAL state; the
built-in backup command avoids this problem. Rollback from v18 to v17
requires a verified backup.

### Thesis projection rollout and schema v10

SQLite schema v10 additively reserves nullable `session_semantic.thesis_state_json`; v9 rows are not rewritten and NULL loads as an empty bounded projection. `ThesisProjectionRollout` is explicit and default-off: `Disabled` preserves the production path, while `Shadow` validates catalog-bound receipts without state mutation. There is deliberately no pipeline or CLI write mode: thesis lifecycle persistence requires a separate policy, retention/export/delete design, and evidence window. User or generated text never creates thesis authority.
