use rusqlite::{Connection, Result};

/// Current SQLite schema understood by this build.
///
/// Versions 1-6 existed in two incompatible migration systems: early builds
/// tracked versions in a `schema_version` table while later development builds
/// used `PRAGMA user_version`. Version 8 adds typed stance provenance and
/// version 9 adds bounded fact-grounded perspective state without
/// rewriting session rows, so databases from either lineage upgrade safely.
/// Version 11 adds the nullable `essence_v2_json` shadow column
/// (ADR-0043 U2); absent means "no V2 trajectory yet".
/// Version 12 adds the nullable `blanket_v2_json` column (ADR-0043 U3): the
/// previous turn's structural self-blanket the transition invariants check
/// against; absent means "no V2 blanket yet".
/// Version 13 adds the learning-bridge tables (ADR-0043 U4): a per-session
/// runtime-edge store and a per-event quarantine ledger. They live beside —
/// never inside — the session state, so the bridge can only ever be read and
/// written by its own maintenance path, never on the turn path.
/// Version 14 adds the global promotion boundary (ADR-0043 U5): the overlay
/// journal and a one-row active pointer. Promotion state is deliberately
/// global (a released overlay is a semantic-authority fact, not a session
/// fact) and equally beside the session: the turn path never reads it.
/// Version 15 adds the promotion evaluation ledger (ADR-0043 U5.2): the
/// corpus-precheck trial rows an `approve` binds to. Same placement,
/// same rules — opaque details, beside-state, never on the turn path.
/// Version 16 starts the state-storage split (ADR-0047): dialogue, last turn
/// decision, governance log, pack fingerprint and provisional atoms get
/// their own columns. `state_json` stays as a dual-write compatibility
/// mirror until v17, but v16 loads never parse it for fully migrated rows.
/// Version 17 removes that mirror (ADR-0047): `save_state` stops writing
/// `state_json` and clears it when a legacy row is rewritten, while existing
/// legacy blobs remain readable through the fallback. The compatibility
/// column becomes nullable so new rows can omit it cleanly.
/// Version 18 (ADR-0048) removes the legacy `state_json` column and the lazy
/// fallback entirely. A preflight refuses to migrate while any row still
/// lacks a split column or normalized child row, so a normal `open` never
/// backfills or parses legacy blobs on the turn path; those rows must be
/// normalized offline by `qxfx0 storage normalize-legacy` first.
pub const CURRENT_SCHEMA_VERSION: i64 = 18;

/// Error type for schema compatibility failures.
#[derive(Debug)]
pub enum MigrationError {
    /// The database was written by a newer build (`user_version` above the
    /// version this binary understands). Failing closed here prevents an
    /// older binary from silently loading a partially compatible state.
    NewerSchema(i64),
    /// At least one legacy row still needs `storage normalize-legacy` before
    /// v18 can remove `state_json`. The migration transaction rolls back
    /// without changing the schema or `user_version`.
    LegacyRowsPending {
        count: usize,
    },
    Sqlite(rusqlite::Error),
    /// A schema rebuild would leave foreign-key violations behind; fail
    /// closed instead of committing a broken database.
    Integrity(String),
}

impl std::fmt::Display for MigrationError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::NewerSchema(version) => write!(
                formatter,
                "database schema version {version} is newer than this build supports \
                 ({}); upgrade the binary before opening this database",
                CURRENT_SCHEMA_VERSION
            ),
            Self::LegacyRowsPending { count } => write!(
                formatter,
                "database has {count} legacy session row(s) pending offline normalization \
                 before schema v{CURRENT_SCHEMA_VERSION}; stop writers, create a verified \
                 backup with `qxfx0 --db <path> backup <destination>`, then run \
                 `qxfx0 --db <path> storage normalize-legacy`"
            ),
            Self::Sqlite(error) => write!(formatter, "{error}"),
            Self::Integrity(message) => write!(formatter, "migration integrity error: {message}"),
        }
    }
}

impl std::error::Error for MigrationError {}

impl From<rusqlite::Error> for MigrationError {
    fn from(error: rusqlite::Error) -> Self {
        Self::Sqlite(error)
    }
}

const SCHEMA_V8: &str = r#"
CREATE TABLE IF NOT EXISTS runtime_sessions (
    id TEXT PRIMARY KEY,
    state_json TEXT,
    last_active TEXT NOT NULL DEFAULT (datetime('now')),
    turn_count INTEGER NOT NULL DEFAULT 0,
    dialogue_json TEXT,
    last_turn_decision_json TEXT,
    governance_log_json TEXT
);

CREATE TABLE IF NOT EXISTS session_graphs (
    session_id TEXT PRIMARY KEY,
    atoms_json TEXT NOT NULL,
    edges_json TEXT NOT NULL,
    FOREIGN KEY (session_id) REFERENCES runtime_sessions(id) ON DELETE CASCADE
);

CREATE TABLE IF NOT EXISTS session_semantic (
    session_id TEXT PRIMARY KEY,
    field_json TEXT NOT NULL,
    essence_json TEXT NOT NULL,
    adjunction_json TEXT NOT NULL,
    commitments_json TEXT,
    stance_provenance_json TEXT,
    perspective_json TEXT,
    thesis_state_json TEXT,
    essence_v2_json TEXT,
    blanket_v2_json TEXT,
    pack_set_fingerprint TEXT,
    provisional_atoms_json TEXT,
    FOREIGN KEY (session_id) REFERENCES runtime_sessions(id) ON DELETE CASCADE
);

CREATE TABLE IF NOT EXISTS session_bridge_edges (
    session_id TEXT PRIMARY KEY,
    edges_json TEXT NOT NULL,
    FOREIGN KEY (session_id) REFERENCES runtime_sessions(id) ON DELETE CASCADE
);

CREATE TABLE IF NOT EXISTS session_bridge_quarantine (
    session_id TEXT NOT NULL,
    seq INTEGER NOT NULL,
    entry_json TEXT NOT NULL,
    PRIMARY KEY (session_id, seq),
    FOREIGN KEY (session_id) REFERENCES runtime_sessions(id) ON DELETE CASCADE
);

CREATE TABLE IF NOT EXISTS promotion_overlays (
    version TEXT PRIMARY KEY,
    status TEXT NOT NULL CHECK (status IN ('Draft', 'Activated', 'Released')),
    snapshot_id TEXT NOT NULL,
    parent_version TEXT,
    checksum TEXT NOT NULL,
    overlay_json TEXT NOT NULL,
    created_at INTEGER NOT NULL
);

CREATE TABLE IF NOT EXISTS promotion_active (
    singleton INTEGER PRIMARY KEY CHECK (singleton = 1),
    overlay_version TEXT,
    updated_at INTEGER NOT NULL
);

CREATE TABLE IF NOT EXISTS promotion_evaluations (
    evaluation_id TEXT PRIMARY KEY,
    overlay_version TEXT NOT NULL,
    corpus_version TEXT NOT NULL,
    completed_at INTEGER NOT NULL,
    overlay_checksum TEXT NOT NULL,
    automated_passed INTEGER NOT NULL CHECK (automated_passed IN (0, 1)),
    overlay_usage_cases INTEGER NOT NULL,
    details TEXT NOT NULL
);

"#;

const PENDING_LEGACY_WHERE: &str = "r.dialogue_json IS NULL
    OR r.last_turn_decision_json IS NULL
    OR r.governance_log_json IS NULL
    OR g.session_id IS NULL
    OR s.session_id IS NULL
    OR s.pack_set_fingerprint IS NULL
    OR s.provisional_atoms_json IS NULL";

/// Apply the compatibility schema in one transaction.
///
/// `CREATE TABLE IF NOT EXISTS` preserves the original `runtime_sessions`
/// table (including its historical `started_at` column) and all session rows.
/// We intentionally leave the old `schema_version` table untouched because
/// its shape differs between released database generations.
///
/// `table` and `column` are compile-time constants from the migration list
/// below, never caller input, so the formatted PRAGMA/ALTER is not an
/// injection surface.
pub(crate) fn has_column(conn: &Connection, table: &str, column: &str) -> Result<bool> {
    let mut statement = conn.prepare(&format!("PRAGMA table_info({table})"))?;
    let names = statement.query_map([], |row| row.get::<_, String>(1))?;
    for name in names {
        if name? == column {
            return Ok(true);
        }
    }
    Ok(false)
}

fn add_column_if_missing(
    conn: &Connection,
    table: &str,
    column: &str,
    definition: &str,
) -> Result<()> {
    if !has_column(conn, table, column)? {
        conn.execute_batch(&format!(
            "ALTER TABLE {table} ADD COLUMN {column} {definition}"
        ))?;
    }
    Ok(())
}

pub(crate) fn table_exists(conn: &Connection, table: &str) -> Result<bool> {
    let exists: i64 = conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = ?1)",
        [table],
        |row| row.get(0),
    )?;
    Ok(exists != 0)
}

fn column_is_not_null(conn: &Connection, table: &str, column: &str) -> Result<bool> {
    let mut statement = conn.prepare(&format!("PRAGMA table_info({table})"))?;
    let rows = statement.query_map([], |row| {
        Ok((row.get::<_, String>(1)?, row.get::<_, i64>(3)?))
    })?;
    for row in rows {
        let (name, not_null) = row?;
        if name == column {
            return Ok(not_null != 0);
        }
    }
    Ok(false)
}

fn add_split_columns(conn: &Connection) -> Result<()> {
    for (table, column, definition) in [
        ("session_semantic", "stance_provenance_json", "TEXT"),
        ("session_semantic", "perspective_json", "TEXT"),
        ("session_semantic", "thesis_state_json", "TEXT"),
        ("session_semantic", "essence_v2_json", "TEXT"),
        ("session_semantic", "blanket_v2_json", "TEXT"),
        // ADR-0047 / schema v16.
        ("session_semantic", "pack_set_fingerprint", "TEXT"),
        ("session_semantic", "provisional_atoms_json", "TEXT"),
        ("runtime_sessions", "dialogue_json", "TEXT"),
        ("runtime_sessions", "last_turn_decision_json", "TEXT"),
        ("runtime_sessions", "governance_log_json", "TEXT"),
    ] {
        add_column_if_missing(conn, table, column, definition)?;
    }
    Ok(())
}

/// Count rows that still need offline normalization before v18 can remove
/// `state_json`. This is deliberate SQL-only preflight: it never parses JSON
/// or `state_json` on the open path.
pub(crate) fn count_pending_legacy_rows(conn: &Connection) -> Result<i64> {
    conn.query_row(
        &format!(
            "SELECT COUNT(*)
             FROM runtime_sessions r
             LEFT JOIN session_graphs g ON g.session_id = r.id
             LEFT JOIN session_semantic s ON s.session_id = r.id
             WHERE {PENDING_LEGACY_WHERE}"
        ),
        [],
        |row| row.get(0),
    )
}

/// Pending legacy session ids in deterministic order, bounded for one
/// normalization batch.
pub(crate) fn pending_legacy_session_ids(conn: &Connection, limit: usize) -> Result<Vec<String>> {
    let limit = i64::try_from(limit).unwrap_or(i64::MAX);
    let mut statement = conn.prepare_cached(&format!(
        "SELECT r.id
         FROM runtime_sessions r
         LEFT JOIN session_graphs g ON g.session_id = r.id
         LEFT JOIN session_semantic s ON s.session_id = r.id
         WHERE {PENDING_LEGACY_WHERE}
         ORDER BY r.id
         LIMIT ?1"
    ))?;
    let rows = statement.query_map([limit], |row| row.get::<_, String>(0))?;
    rows.collect()
}

/// Rebuild `runtime_sessions` so the legacy compatibility column
/// `state_json` is nullable. SQLite cannot drop a NOT NULL constraint in
/// place; the rebuild keeps every column, copies rows verbatim and leaves
/// historical `started_at` untouched when present.
///
/// Callers must disable `PRAGMA foreign_keys` outside the transaction so
/// `DROP TABLE` cannot cascade through the child session tables.
fn rebuild_runtime_sessions_nullable_state_json(
    conn: &Connection,
    has_started_at: bool,
) -> Result<()> {
    let started_at_column = if has_started_at { ", started_at" } else { "" };
    let started_at_definition = if has_started_at {
        ", started_at TEXT NOT NULL DEFAULT (datetime('now'))"
    } else {
        ""
    };
    conn.execute_batch(&format!(
        "CREATE TABLE runtime_sessions_v17 (
            id TEXT PRIMARY KEY,
            state_json TEXT,
            last_active TEXT NOT NULL DEFAULT (datetime('now')),
            turn_count INTEGER NOT NULL DEFAULT 0,
            dialogue_json TEXT,
            last_turn_decision_json TEXT,
            governance_log_json TEXT{started_at_definition}
        );
        INSERT INTO runtime_sessions_v17 (
            id, state_json, last_active, turn_count,
            dialogue_json, last_turn_decision_json, governance_log_json{started_at_column}
        )
        SELECT
            id, state_json, last_active, turn_count,
            dialogue_json, last_turn_decision_json, governance_log_json{started_at_column}
        FROM runtime_sessions;
        DROP TABLE runtime_sessions;
        ALTER TABLE runtime_sessions_v17 RENAME TO runtime_sessions;"
    ))
}

/// Rebuild `runtime_sessions` for schema v18: remove the legacy `state_json`
/// column and make the three runtime split columns NOT NULL. Callers have
/// already passed the pending-legacy preflight, so no fallback data is read
/// or needed here.
///
/// Callers must disable `PRAGMA foreign_keys` outside the transaction so
/// `DROP TABLE` cannot cascade through the child session tables.
fn rebuild_runtime_sessions_v18(conn: &Connection, has_started_at: bool) -> Result<()> {
    let started_at_column = if has_started_at { ", started_at" } else { "" };
    let started_at_definition = if has_started_at {
        ", started_at TEXT NOT NULL DEFAULT (datetime('now'))"
    } else {
        ""
    };
    conn.execute_batch(&format!(
        "CREATE TABLE runtime_sessions_v18 (
            id TEXT PRIMARY KEY,
            last_active TEXT NOT NULL DEFAULT (datetime('now')),
            turn_count INTEGER NOT NULL DEFAULT 0,
            dialogue_json TEXT NOT NULL,
            last_turn_decision_json TEXT NOT NULL,
            governance_log_json TEXT NOT NULL{started_at_definition}
        );
        INSERT INTO runtime_sessions_v18 (
            id, last_active, turn_count,
            dialogue_json, last_turn_decision_json, governance_log_json{started_at_column}
        )
        SELECT
            id, last_active, turn_count,
            dialogue_json, last_turn_decision_json, governance_log_json{started_at_column}
        FROM runtime_sessions;
        DROP TABLE runtime_sessions;
        ALTER TABLE runtime_sessions_v18 RENAME TO runtime_sessions;"
    ))
}

/// Migrate a database to schema v18.
///
/// The whole path is one transaction: legacy v15/v16 upgrades add the split
/// columns, preflight runs before any `DROP`/`RENAME`, and either the schema
/// reaches v18 or it rolls back unchanged. A pending legacy row yields
/// `MigrationError::LegacyRowsPending` and leaves `user_version` untouched.
pub fn apply_migrations(conn: &mut Connection) -> Result<(), MigrationError> {
    let current_version: i64 = conn.query_row("PRAGMA user_version", [], |row| row.get(0))?;
    if current_version > CURRENT_SCHEMA_VERSION {
        return Err(MigrationError::NewerSchema(current_version));
    }
    if current_version == CURRENT_SCHEMA_VERSION {
        return Ok(());
    }

    let runtime_exists = table_exists(conn, "runtime_sessions")?;
    let has_started_at = runtime_exists && has_column(conn, "runtime_sessions", "started_at")?;
    let foreign_keys_enabled =
        conn.query_row("PRAGMA foreign_keys", [], |row| row.get::<_, i64>(0))? != 0;
    let disabled_foreign_keys = current_version < CURRENT_SCHEMA_VERSION && foreign_keys_enabled;
    if disabled_foreign_keys {
        conn.pragma_update(None, "foreign_keys", "OFF")?;
    }

    let outcome = (|| -> Result<(), MigrationError> {
        let tx = conn.transaction()?;
        tx.execute_batch(SCHEMA_V8)?;
        add_split_columns(&tx)?;
        let pending = count_pending_legacy_rows(&tx)?;
        if pending > 0 {
            let count = usize::try_from(pending).map_err(|_| {
                MigrationError::Integrity(format!(
                    "negative pending legacy row count from SQLite: {pending}"
                ))
            })?;
            return Err(MigrationError::LegacyRowsPending { count });
        }
        rebuild_runtime_sessions_v18(&tx, has_started_at)?;
        let foreign_key_violations: i64 =
            tx.query_row("SELECT COUNT(*) FROM pragma_foreign_key_check", [], |row| {
                row.get(0)
            })?;
        if foreign_key_violations != 0 {
            return Err(MigrationError::Integrity(format!(
                "v18 runtime_sessions rebuild left {foreign_key_violations} foreign-key violations"
            )));
        }
        tx.pragma_update(None, "user_version", CURRENT_SCHEMA_VERSION)?;
        tx.commit()?;
        Ok(())
    })();

    let restore_result = if disabled_foreign_keys {
        conn.pragma_update(None, "foreign_keys", "ON")
            .map_err(MigrationError::from)
    } else {
        Ok(())
    };
    outcome?;
    restore_result?;
    Ok(())
}

/// Bring a legacy database to schema v17 for offline normalization (ADR-0048).
///
/// This is the internal entry used only by `storage normalize-legacy`: it
/// adds the v16 split columns and makes `state_json` nullable, but does not
/// enforce the v18 preflight or remove the compatibility column. A database
/// already at v17 or v18 is left untouched.
pub(crate) fn migrate_to_v17(conn: &mut Connection) -> Result<(), MigrationError> {
    let current_version: i64 = conn.query_row("PRAGMA user_version", [], |row| row.get(0))?;
    if current_version > CURRENT_SCHEMA_VERSION {
        return Err(MigrationError::NewerSchema(current_version));
    }
    if current_version >= 17 {
        return Ok(());
    }

    let runtime_exists = table_exists(conn, "runtime_sessions")?;
    let has_started_at = runtime_exists && has_column(conn, "runtime_sessions", "started_at")?;
    let needs_v17_rebuild =
        runtime_exists && column_is_not_null(conn, "runtime_sessions", "state_json")?;
    let foreign_keys_enabled =
        conn.query_row("PRAGMA foreign_keys", [], |row| row.get::<_, i64>(0))? != 0;
    let disabled_foreign_keys = needs_v17_rebuild && foreign_keys_enabled;
    if disabled_foreign_keys {
        conn.pragma_update(None, "foreign_keys", "OFF")?;
    }

    let outcome = (|| -> Result<(), MigrationError> {
        let tx = conn.transaction()?;
        tx.execute_batch(SCHEMA_V8)?;
        add_split_columns(&tx)?;
        if needs_v17_rebuild {
            rebuild_runtime_sessions_nullable_state_json(&tx, has_started_at)?;
            let foreign_key_violations: i64 =
                tx.query_row("SELECT COUNT(*) FROM pragma_foreign_key_check", [], |row| {
                    row.get(0)
                })?;
            if foreign_key_violations != 0 {
                return Err(MigrationError::Integrity(format!(
                    "v17 runtime_sessions rebuild left {foreign_key_violations} foreign-key violations"
                )));
            }
        }
        tx.pragma_update(None, "user_version", 17)?;
        tx.commit()?;
        Ok(())
    })();

    let restore_result = if disabled_foreign_keys {
        conn.pragma_update(None, "foreign_keys", "ON")
            .map_err(MigrationError::from)
    } else {
        Ok(())
    };
    outcome?;
    restore_result?;
    Ok(())
}
