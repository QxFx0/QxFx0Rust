use qxfx0_types::governance::GovernanceLog;
use qxfx0_types::system_state::{DialogueState, SystemState, TurnDecision};
use rusqlite::{params, Connection, OpenFlags, OptionalExtension};
use std::collections::BTreeMap;
use std::fs::{File, OpenOptions};
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};
use thiserror::Error;

mod db;

pub use db::migrations::MigrationError;

const MAX_THESIS_STATE_JSON_BYTES: usize = 4 * 1024 * 1024;

/// Upper bound for one offline legacy-normalization batch. A batch is one
/// SQLite transaction; bounding it keeps memory and lock duration predictable
/// while remaining interruptible between batches.
pub const MAX_LEGACY_NORMALIZATION_BATCH_SIZE: usize = 1_000;
// The learning bridge stores (ADR-0043 U4) are bounded at the SQL edge too:
// the runtime-edge cap already limits a healthy store, but a blob bound
// keeps a corrupt or adversarial worker from growing a session row without
// limit. The quarantine is per-row sized and row-counted; a full ledger is
// a hard error (fail-closed) rather than silent eviction.
const MAX_BRIDGE_EDGES_JSON_BYTES: usize = 4 * 1024 * 1024;
const MAX_BRIDGE_QUARANTINE_ENTRY_BYTES: usize = 64 * 1024;
const MAX_BRIDGE_QUARANTINE_ROWS: i64 = 4_096;
// A promotion overlay is bounded at the SQL edge like every other persisted
// structure: one overlay may not smuggle an unbounded predicate set past the
// human review that makes it a semantic-authority fact.
const MAX_PROMOTION_OVERLAY_JSON_BYTES: usize = 1024 * 1024;
// Evaluation rows are bounded the same way (the per-topic table is small,
// but an unbounded `details` blob is a retention hazard either way) and the
// ledger as a whole has a row cap with a fail-closed refusal.
const MAX_PROMOTION_EVALUATION_JSON_BYTES: usize = 256 * 1024;
const MAX_PROMOTION_EVALUATIONS: i64 = 4_096;

/// One corpus-precheck trial row for the store API. The bridge owns the
/// trial's typed shape; the API only moves bytes and enforces the bounds.
pub struct PromotionEvaluationRow<'a> {
    pub evaluation_id: &'a str,
    pub overlay_version: &'a str,
    pub corpus_version: &'a str,
    pub completed_at: i64,
    pub overlay_checksum: &'a str,
    pub automated_passed: bool,
    pub overlay_usage_cases: i64,
    pub details_json: &'a str,
}

/// One journal row back from the ledger, newest completion first.
#[derive(Debug, Clone, PartialEq)]
pub struct PromotionEvaluationSummary {
    pub evaluation_id: String,
    pub corpus_version: String,
    pub completed_at: i64,
    pub overlay_checksum: String,
    pub automated_passed: bool,
    pub overlay_usage_cases: i64,
}

fn perspective_authority_violations(state: &SystemState) -> Vec<String> {
    let mut violations = Vec::new();
    let active_pack = qxfx0_semantic::active_pack_set();
    let perspective_is_empty = state.semantic.perspective.opinions.is_empty()
        && state.semantic.perspective.episodes.is_empty();
    if state.semantic.pack_set_fingerprint.is_empty() && !perspective_is_empty {
        violations.push("non-empty Perspective has no knowledge-pack fingerprint".into());
        return violations;
    }
    if !state.semantic.pack_set_fingerprint.is_empty()
        && state.semantic.pack_set_fingerprint != active_pack.fingerprint()
    {
        violations.push("active knowledge-pack fingerprint mismatch".into());
        return violations;
    }
    violations.extend(
        qxfx0_self::fact_perspective::validate_perspective_against_pack(
            &state.semantic.perspective,
            active_pack,
        ),
    );
    let thesis = &state.semantic.thesis_state;
    if !thesis.is_empty() {
        if thesis.pack_fingerprint != active_pack.fingerprint() {
            violations.push("thesis projection knowledge-pack fingerprint mismatch".into());
        }
        for digest in &thesis.projected_digests {
            if !active_pack.overlay_theses().contains_key(digest) {
                violations.push(format!(
                    "thesis projection references unknown digest {digest}"
                ));
            }
        }
        for (id, lifecycle) in &thesis.lifecycles {
            if let Some(head) = lifecycle.active_head {
                match active_pack.overlay_theses().get(&head) {
                    Some(metadata) if metadata.thesis_id == id.as_str() => {}
                    _ => violations.push(format!(
                        "thesis lifecycle {id} is not bound to the active catalog"
                    )),
                }
            }
        }
    }
    violations
}

#[derive(Error, Debug)]
pub enum PersistenceError {
    #[error("SQLite error: {0}")]
    SQLite(#[from] rusqlite::Error),
    #[error("Migration error: {0}")]
    Migration(#[from] db::migrations::MigrationError),
    #[error("Serialization error: {0}")]
    Serialization(String),
    #[error("State not found: {0}")]
    NotFound(String),
    #[error("Invalid state: {0}")]
    InvalidState(String),
    #[error("Backup error: {0}")]
    Backup(String),
    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),
}

/// Persistence layer — SQLite session state storage.
pub struct Persistence {
    conn: Connection,
}

/// Timing evidence for one SQLite-backed state save.
///
/// `sqlite_write_lock_ms` spans the first write statement, where SQLite may
/// wait to acquire its write lock. `sqlite_commit_checkpoint_ms` measures the
/// commit path, including an automatic WAL checkpoint if SQLite performs one;
/// no explicit checkpoint is issued for diagnostics.
#[derive(Debug, Clone, Default, serde::Serialize)]
pub struct SaveStateTimings {
    /// State validation and JSON serialization before opening the transaction.
    pub serialization_ms: u64,
    /// Transaction creation before the first write statement.
    pub sqlite_transaction_begin_ms: u64,
    /// First write statement, including any SQLite write-lock wait.
    pub sqlite_write_lock_ms: u64,
    /// Remaining normalized-table writes in the transaction.
    pub sqlite_remaining_writes_ms: u64,
    /// Commit duration, including any automatic WAL checkpoint work.
    pub sqlite_commit_checkpoint_ms: u64,
    /// Total state-save duration.
    pub total_ms: u64,
}

impl SaveStateTimings {
    fn elapsed_ms(started: Instant) -> u64 {
        started.elapsed().as_millis().try_into().unwrap_or(u64::MAX)
    }
}

/// One offline audit of the ADR-0048 storage schema (v18).
///
/// `normalized_rows` counts rows with all five authoritative split columns
/// and both normalized child rows (`session_graphs`, `session_semantic`).
/// `issues` lists malformed or inconsistent authoritative columns and
/// incomplete normalized rows, which is a doctor failure.
#[derive(Debug, Clone, Default)]
pub struct StateStorageAudit {
    pub total_sessions: usize,
    pub normalized_rows: usize,
    pub issues: Vec<String>,
}

/// Read-only preflight classification for `storage normalize-legacy` and
/// `--dry-run` (ADR-0048). It inspects only structural columns/rows and
/// authoritative JSON that is already present; it never mutates the database.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct LegacyStorageStatus {
    pub schema_version: i64,
    pub total_sessions: usize,
    pub normalized_rows: usize,
    pub pending_legacy: usize,
    pub issues: Vec<String>,
}

/// Outcome of one offline legacy normalization run (ADR-0048).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct LegacyNormalizationReport {
    pub schema_version_before: i64,
    pub schema_version_after: i64,
    pub total_sessions: usize,
    pub normalized_rows: usize,
    pub pending_before: usize,
    pub pending_after: usize,
    pub batches: usize,
}

fn push_malformed_json<T: serde::de::DeserializeOwned>(
    issues: &mut Vec<String>,
    session_id: &str,
    column: &str,
    json: &str,
) {
    if let Err(error) = serde_json::from_str::<T>(json) {
        issues.push(format!(
            "session '{session_id}': {column} is malformed: {error}"
        ));
    }
}

fn push_malformed_json_unless_null<T: serde::de::DeserializeOwned>(
    issues: &mut Vec<String>,
    session_id: &str,
    column: &str,
    json: Option<&str>,
) {
    if let Some(json) = json {
        if json.is_empty() || json == "null" {
            return;
        }
        push_malformed_json::<T>(issues, session_id, column, json);
    }
}

fn audit_split_column_issues(
    session_id: &str,
    turn_count: i64,
    dialogue_json: Option<&str>,
    last_turn_decision_json: Option<&str>,
    governance_log_json: Option<&str>,
) -> Vec<String> {
    let mut issues = Vec::new();
    let turn_count_usize = match usize::try_from(turn_count) {
        Ok(value) => Some(value),
        Err(_) => {
            issues.push(format!(
                "runtime_sessions.turn_count {turn_count} is negative"
            ));
            None
        }
    };
    if let Some(json) = dialogue_json {
        match serde_json::from_str::<DialogueState>(json) {
            Ok(dialogue) => {
                if let Some(turn_count) = turn_count_usize {
                    if dialogue.turn_count != turn_count {
                        issues.push(format!(
                            "runtime_sessions.turn_count {turn_count} differs from \
                             dialogue_json turn_count {}",
                            dialogue.turn_count
                        ));
                    }
                }
            }
            Err(error) => issues.push(format!("dialogue_json is malformed: {error}")),
        }
    }
    if let Some(json) = last_turn_decision_json {
        push_malformed_json::<Option<TurnDecision>>(
            &mut issues,
            session_id,
            "last_turn_decision_json",
            json,
        );
    }
    if let Some(json) = governance_log_json {
        push_malformed_json::<GovernanceLog>(&mut issues, session_id, "governance_log_json", json);
    }
    issues
        .into_iter()
        .map(|issue| format!("session '{session_id}': {issue}"))
        .collect()
}

fn audit_graph_columns_issues(
    session_id: &str,
    atoms_json: Option<&str>,
    edges_json: Option<&str>,
) -> Vec<String> {
    let mut issues = Vec::new();
    if let Some(json) = atoms_json {
        push_malformed_json::<BTreeMap<qxfx0_types::atom::AtomId, qxfx0_types::atom::Atom>>(
            &mut issues,
            session_id,
            "atoms_json",
            json,
        );
    }
    if let Some(json) = edges_json {
        push_malformed_json::<Vec<qxfx0_types::atom::Relation>>(
            &mut issues,
            session_id,
            "edges_json",
            json,
        );
    }
    issues
}

struct SemanticColumnAudit<'a> {
    field_json: Option<&'a str>,
    essence_json: Option<&'a str>,
    adjunction_json: Option<&'a str>,
    commitments_json: Option<&'a str>,
    stance_provenance_json: Option<&'a str>,
    perspective_json: Option<&'a str>,
    thesis_state_json: Option<&'a str>,
    essence_v2_json: Option<&'a str>,
    blanket_v2_json: Option<&'a str>,
    provisional_atoms_json: Option<&'a str>,
}

fn audit_semantic_columns_issues(
    session_id: &str,
    columns: &SemanticColumnAudit<'_>,
) -> Vec<String> {
    let mut issues = Vec::new();
    if let Some(json) = columns.field_json {
        push_malformed_json::<qxfx0_types::field::Field>(
            &mut issues,
            session_id,
            "field_json",
            json,
        );
    }
    if let Some(json) = columns.essence_json {
        push_malformed_json::<qxfx0_types::system_state::EssenceState>(
            &mut issues,
            session_id,
            "essence_json",
            json,
        );
    }
    if let Some(json) = columns.adjunction_json {
        push_malformed_json::<qxfx0_types::system_state::AdjunctionState>(
            &mut issues,
            session_id,
            "adjunction_json",
            json,
        );
    }
    push_malformed_json_unless_null::<qxfx0_types::system_state::SemanticCommitmentStore>(
        &mut issues,
        session_id,
        "commitments_json",
        columns.commitments_json,
    );
    push_malformed_json_unless_null::<qxfx0_types::stance::BoundedStanceProvenance>(
        &mut issues,
        session_id,
        "stance_provenance_json",
        columns.stance_provenance_json,
    );
    push_malformed_json_unless_null::<qxfx0_types::perspective::PerspectiveState>(
        &mut issues,
        session_id,
        "perspective_json",
        columns.perspective_json,
    );
    push_malformed_json_unless_null::<qxfx0_types::thesis::ThesisState>(
        &mut issues,
        session_id,
        "thesis_state_json",
        columns.thesis_state_json,
    );
    push_malformed_json_unless_null::<serde_json::Value>(
        &mut issues,
        session_id,
        "essence_v2_json",
        columns.essence_v2_json,
    );
    push_malformed_json_unless_null::<serde_json::Value>(
        &mut issues,
        session_id,
        "blanket_v2_json",
        columns.blanket_v2_json,
    );
    if let Some(json) = columns.provisional_atoms_json {
        push_malformed_json::<BTreeMap<String, qxfx0_types::atom::AtomProvisionalMeta>>(
            &mut issues,
            session_id,
            "provisional_atoms_json",
            json,
        );
    }
    issues
}

fn validate_state_for_storage(
    session_id: &str,
    state: &SystemState,
) -> Result<(), PersistenceError> {
    if state.session_id != session_id {
        return Err(PersistenceError::InvalidState(format!(
            "storage session '{}' differs from state session '{}'",
            session_id, state.session_id
        )));
    }
    let mut violations = state.validate();
    violations.extend(perspective_authority_violations(state));
    if !violations.is_empty() {
        return Err(PersistenceError::InvalidState(violations.join("; ")));
    }
    Ok(())
}

struct SerializedStateFields {
    atoms_json: String,
    edges_json: String,
    field_json: String,
    essence_json: String,
    adjunction_json: String,
    commitments_json: String,
    stance_provenance_json: String,
    perspective_json: String,
    thesis_state_json: String,
    essence_v2_json: Option<String>,
    blanket_v2_json: Option<String>,
    dialogue_json: String,
    last_turn_decision_json: String,
    governance_log_json: String,
    pack_set_fingerprint: String,
    provisional_atoms_json: String,
}

fn serialize_state_fields(state: &SystemState) -> Result<SerializedStateFields, PersistenceError> {
    let atoms_json = serde_json::to_string(&state.semantic.runtime_graph.atoms)
        .map_err(|e| PersistenceError::Serialization(e.to_string()))?;
    let edges_json = serde_json::to_string(&state.semantic.runtime_graph.edges)
        .map_err(|e| PersistenceError::Serialization(e.to_string()))?;

    let field_json = serde_json::to_string(&state.semantic.field)
        .map_err(|e| PersistenceError::Serialization(e.to_string()))?;
    let essence_json = serde_json::to_string(&state.semantic.essence)
        .map_err(|e| PersistenceError::Serialization(e.to_string()))?;
    let adjunction_json = serde_json::to_string(&state.semantic.adjunction)
        .map_err(|e| PersistenceError::Serialization(e.to_string()))?;
    let commitments_json = serde_json::to_string(&state.semantic.semantic_commitments)
        .map_err(|e| PersistenceError::Serialization(e.to_string()))?;
    let stance_provenance_json = serde_json::to_string(&state.semantic.stance_provenance)
        .map_err(|e| PersistenceError::Serialization(e.to_string()))?;
    let perspective_json = serde_json::to_string(&state.semantic.perspective)
        .map_err(|e| PersistenceError::Serialization(e.to_string()))?;
    let thesis_state_json = serde_json::to_string(&state.semantic.thesis_state)
        .map_err(|e| PersistenceError::Serialization(e.to_string()))?;
    if thesis_state_json.len() > MAX_THESIS_STATE_JSON_BYTES {
        return Err(PersistenceError::InvalidState(format!(
            "thesis_state_json exceeds {MAX_THESIS_STATE_JSON_BYTES} bytes"
        )));
    }
    // ADR-0043 U2 shadow column: NULL carries "no V2 trajectory yet", the
    // same convention the loader reverses. The value is opaque here; the
    // pipeline owns its typed shape.
    let essence_v2_json = match &state.semantic.essence_v2 {
        Some(value) => Some(
            serde_json::to_string(value)
                .map_err(|e| PersistenceError::Serialization(e.to_string()))?,
        ),
        None => None,
    };
    // ADR-0043 U3 blanket column: NULL carries "no V2 blanket yet",
    // the same convention as the shadow trajectory. Opaque here; the
    // pipeline owns the typed shape.
    let blanket_v2_json = match &state.semantic.blanket_v2 {
        Some(value) => Some(
            serde_json::to_string(value)
                .map_err(|e| PersistenceError::Serialization(e.to_string()))?,
        ),
        None => None,
    };

    // ADR-0047 v16/v17 columns: the fields the loader used to recover from
    // `state_json` have an authoritative home. v18 removes the compatibility
    // mirror and its fallback entirely (ADR-0048).
    let dialogue_json = serde_json::to_string(&state.dialogue)
        .map_err(|e| PersistenceError::Serialization(e.to_string()))?;
    let last_turn_decision_json = serde_json::to_string(&state.last_turn_decision)
        .map_err(|e| PersistenceError::Serialization(e.to_string()))?;
    let governance_log_json = serde_json::to_string(&state.governance_log)
        .map_err(|e| PersistenceError::Serialization(e.to_string()))?;
    let pack_set_fingerprint = state.semantic.pack_set_fingerprint.clone();
    let provisional_atoms_json = serde_json::to_string(&state.semantic.provisional_atoms)
        .map_err(|e| PersistenceError::Serialization(e.to_string()))?;

    Ok(SerializedStateFields {
        atoms_json,
        edges_json,
        field_json,
        essence_json,
        adjunction_json,
        commitments_json,
        stance_provenance_json,
        perspective_json,
        thesis_state_json,
        essence_v2_json,
        blanket_v2_json,
        dialogue_json,
        last_turn_decision_json,
        governance_log_json,
        pack_set_fingerprint,
        provisional_atoms_json,
    })
}

fn write_graph_and_semantic(
    conn: &Connection,
    session_id: &str,
    fields: &SerializedStateFields,
) -> Result<(), PersistenceError> {
    conn.execute(
        "INSERT INTO session_graphs (session_id, atoms_json, edges_json)
         VALUES (?1, ?2, ?3)
         ON CONFLICT(session_id) DO UPDATE SET
            atoms_json=excluded.atoms_json,
            edges_json=excluded.edges_json",
        params![
            session_id,
            fields.atoms_json.as_str(),
            fields.edges_json.as_str()
        ],
    )?;
    conn.execute(
        "INSERT INTO session_semantic (session_id, field_json, essence_json, adjunction_json, commitments_json, stance_provenance_json, perspective_json, thesis_state_json, essence_v2_json, blanket_v2_json, pack_set_fingerprint, provisional_atoms_json)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12)
         ON CONFLICT(session_id) DO UPDATE SET
            field_json=excluded.field_json,
            essence_json=excluded.essence_json,
            adjunction_json=excluded.adjunction_json,
            commitments_json=excluded.commitments_json,
            stance_provenance_json=excluded.stance_provenance_json,
            perspective_json=excluded.perspective_json,
            thesis_state_json=excluded.thesis_state_json,
            essence_v2_json=excluded.essence_v2_json,
            blanket_v2_json=excluded.blanket_v2_json,
            pack_set_fingerprint=excluded.pack_set_fingerprint,
            provisional_atoms_json=excluded.provisional_atoms_json",
        params![
            session_id,
            fields.field_json.as_str(),
            fields.essence_json.as_str(),
            fields.adjunction_json.as_str(),
            fields.commitments_json.as_str(),
            fields.stance_provenance_json.as_str(),
            fields.perspective_json.as_str(),
            fields.thesis_state_json.as_str(),
            fields.essence_v2_json.as_deref(),
            fields.blanket_v2_json.as_deref(),
            fields.pack_set_fingerprint.as_str(),
            fields.provisional_atoms_json.as_str(),
        ],
    )?;
    Ok(())
}

struct StorageAuditRow {
    session_id: String,
    turn_count: i64,
    dialogue_json: Option<String>,
    last_turn_decision_json: Option<String>,
    governance_log_json: Option<String>,
    graph_present: bool,
    atoms_json: Option<String>,
    edges_json: Option<String>,
    semantic_present: bool,
    field_json: Option<String>,
    essence_json: Option<String>,
    adjunction_json: Option<String>,
    commitments_json: Option<String>,
    stance_provenance_json: Option<String>,
    perspective_json: Option<String>,
    thesis_state_json: Option<String>,
    essence_v2_json: Option<String>,
    blanket_v2_json: Option<String>,
    pack_set_fingerprint: Option<String>,
    provisional_atoms_json: Option<String>,
}

#[cfg(unix)]
fn secure_database_file(path: &Path) -> Result<(), PersistenceError> {
    use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};

    if path.as_os_str().is_empty() || path == Path::new(":memory:") {
        return Ok(());
    }
    match OpenOptions::new()
        .read(true)
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(path)
    {
        Ok(_) => Ok(()),
        Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {
            std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600))?;
            Ok(())
        }
        Err(error) => Err(error.into()),
    }
}

#[cfg(not(unix))]
fn secure_database_file(_path: &Path) -> Result<(), PersistenceError> {
    Ok(())
}

impl Persistence {
    fn configure_connection_before_migration(conn: &Connection) -> Result<(), PersistenceError> {
        conn.busy_timeout(Duration::from_secs(5))?;
        conn.pragma_update(None, "foreign_keys", "ON")?;
        Ok(())
    }

    fn configure_connection_after_migration(conn: &Connection) -> Result<(), PersistenceError> {
        conn.pragma_update(None, "synchronous", "NORMAL")?;
        // In-memory SQLite keeps the `memory` journal mode; file databases
        // switch to WAL. Both outcomes are valid and the PRAGMA is harmless.
        conn.pragma_update(None, "journal_mode", "WAL")?;
        Ok(())
    }

    /// Open or create a database at the given path.
    ///
    /// On Unix the database file is restricted to the owner (`0600`) before
    /// SQLite opens it, so a daemon or CLI does not leave session history
    /// readable by other local users. An existing file is tightened in place;
    /// a file named `:memory:` is left to `open_memory`.
    pub fn open(path: &str) -> Result<Self, PersistenceError> {
        secure_database_file(Path::new(path))?;
        let mut conn = Connection::open(path)?;
        Self::configure_connection_before_migration(&conn)?;
        db::migrations::apply_migrations(&mut conn)?;
        Self::configure_connection_after_migration(&conn)?;

        Ok(Persistence { conn })
    }

    /// Open an in-memory database (for tests).
    pub fn open_memory() -> Result<Self, PersistenceError> {
        let mut conn = Connection::open_in_memory()?;
        Self::configure_connection_before_migration(&conn)?;
        db::migrations::apply_migrations(&mut conn)?;
        Self::configure_connection_after_migration(&conn)?;

        Ok(Persistence { conn })
    }

    /// Read-only preflight status for offline legacy normalization (ADR-0048).
    ///
    /// Never applies migrations, never writes and never parses `state_json`.
    /// It classifies rows using the same structural predicate as the v18
    /// migration preflight and validates only authoritative JSON that is
    /// already present in split columns.
    pub fn legacy_storage_status(path: &str) -> Result<LegacyStorageStatus, PersistenceError> {
        if !Path::new(path).is_file() {
            return Err(PersistenceError::InvalidState(format!(
                "database '{path}' does not exist"
            )));
        }
        let conn = Connection::open_with_flags(
            path,
            OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
        )?;
        conn.busy_timeout(Duration::from_secs(5))?;
        Self::legacy_storage_status_on(&conn)
    }

    fn legacy_storage_status_on(
        conn: &Connection,
    ) -> Result<LegacyStorageStatus, PersistenceError> {
        let schema_version: i64 = conn.query_row("PRAGMA user_version", [], |row| row.get(0))?;
        let runtime_exists = db::migrations::table_exists(conn, "runtime_sessions")?;
        let total_sessions = if runtime_exists {
            let count: i64 =
                conn.query_row("SELECT COUNT(*) FROM runtime_sessions", [], |row| {
                    row.get(0)
                })?;
            usize::try_from(count).map_err(|_| {
                PersistenceError::InvalidState(format!(
                    "runtime_sessions has a negative row count: {count}"
                ))
            })?
        } else {
            0
        };
        let complete_schema = runtime_exists
            && db::migrations::has_column(conn, "runtime_sessions", "dialogue_json")?
            && db::migrations::has_column(conn, "runtime_sessions", "last_turn_decision_json")?
            && db::migrations::has_column(conn, "runtime_sessions", "governance_log_json")?
            && db::migrations::table_exists(conn, "session_graphs")?
            && db::migrations::table_exists(conn, "session_semantic")?
            && db::migrations::has_column(conn, "session_semantic", "pack_set_fingerprint")?
            && db::migrations::has_column(conn, "session_semantic", "provisional_atoms_json")?;
        let pending_legacy = if total_sessions == 0 {
            0
        } else if !complete_schema {
            total_sessions
        } else {
            let count = db::migrations::count_pending_legacy_rows(conn)?;
            usize::try_from(count).map_err(|_| {
                PersistenceError::InvalidState(format!(
                    "runtime_sessions has a negative pending legacy count: {count}"
                ))
            })?
        };
        let issues = Self::collect_authoritative_issues(conn)?;
        Ok(LegacyStorageStatus {
            schema_version,
            total_sessions,
            normalized_rows: total_sessions.saturating_sub(pending_legacy),
            pending_legacy,
            issues,
        })
    }

    fn collect_authoritative_issues(conn: &Connection) -> Result<Vec<String>, PersistenceError> {
        let mut issues = Vec::new();
        if db::migrations::table_exists(conn, "runtime_sessions")? {
            let has_turn_count =
                db::migrations::has_column(conn, "runtime_sessions", "turn_count")?;
            let has_dialogue =
                db::migrations::has_column(conn, "runtime_sessions", "dialogue_json")?;
            let has_decision =
                db::migrations::has_column(conn, "runtime_sessions", "last_turn_decision_json")?;
            let has_governance =
                db::migrations::has_column(conn, "runtime_sessions", "governance_log_json")?;
            let sql = format!(
                "SELECT id, {}, {}, {}, {} FROM runtime_sessions ORDER BY id",
                if has_turn_count { "turn_count" } else { "0" },
                if has_dialogue {
                    "dialogue_json"
                } else {
                    "NULL"
                },
                if has_decision {
                    "last_turn_decision_json"
                } else {
                    "NULL"
                },
                if has_governance {
                    "governance_log_json"
                } else {
                    "NULL"
                }
            );
            let mut statement = conn.prepare(&sql)?;
            let rows = statement.query_map([], |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, i64>(1)?,
                    row.get::<_, Option<String>>(2)?,
                    row.get::<_, Option<String>>(3)?,
                    row.get::<_, Option<String>>(4)?,
                ))
            })?;
            for row in rows {
                let (session_id, turn_count, dialogue, decision, governance) = row?;
                issues.extend(audit_split_column_issues(
                    &session_id,
                    turn_count,
                    dialogue.as_deref(),
                    decision.as_deref(),
                    governance.as_deref(),
                ));
            }
        }
        if db::migrations::table_exists(conn, "session_graphs")?
            && db::migrations::has_column(conn, "session_graphs", "atoms_json")?
            && db::migrations::has_column(conn, "session_graphs", "edges_json")?
        {
            let mut statement = conn.prepare(
                "SELECT session_id, atoms_json, edges_json FROM session_graphs \
                 ORDER BY session_id",
            )?;
            let rows = statement.query_map([], |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, Option<String>>(1)?,
                    row.get::<_, Option<String>>(2)?,
                ))
            })?;
            for row in rows {
                let (session_id, atoms, edges) = row?;
                issues.extend(audit_graph_columns_issues(
                    &session_id,
                    atoms.as_deref(),
                    edges.as_deref(),
                ));
            }
        }
        if db::migrations::table_exists(conn, "session_semantic")? {
            let columns = [
                "field_json",
                "essence_json",
                "adjunction_json",
                "commitments_json",
                "stance_provenance_json",
                "perspective_json",
                "thesis_state_json",
                "essence_v2_json",
                "blanket_v2_json",
                "provisional_atoms_json",
            ];
            let mut expressions = Vec::new();
            for column in columns {
                if db::migrations::has_column(conn, "session_semantic", column)? {
                    expressions.push(column.to_string());
                } else {
                    expressions.push("NULL".to_string());
                }
            }
            let sql = format!(
                "SELECT session_id, {} FROM session_semantic ORDER BY session_id",
                expressions.join(", ")
            );
            let mut statement = conn.prepare(&sql)?;
            let rows = statement.query_map([], |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, Option<String>>(1)?,
                    row.get::<_, Option<String>>(2)?,
                    row.get::<_, Option<String>>(3)?,
                    row.get::<_, Option<String>>(4)?,
                    row.get::<_, Option<String>>(5)?,
                    row.get::<_, Option<String>>(6)?,
                    row.get::<_, Option<String>>(7)?,
                    row.get::<_, Option<String>>(8)?,
                    row.get::<_, Option<String>>(9)?,
                    row.get::<_, Option<String>>(10)?,
                ))
            })?;
            for row in rows {
                let (
                    session_id,
                    field,
                    essence,
                    adjunction,
                    commitments,
                    stance,
                    perspective,
                    thesis,
                    essence_v2,
                    blanket_v2,
                    provisional,
                ) = row?;
                issues.extend(audit_semantic_columns_issues(
                    &session_id,
                    &SemanticColumnAudit {
                        field_json: field.as_deref(),
                        essence_json: essence.as_deref(),
                        adjunction_json: adjunction.as_deref(),
                        commitments_json: commitments.as_deref(),
                        stance_provenance_json: stance.as_deref(),
                        perspective_json: perspective.as_deref(),
                        thesis_state_json: thesis.as_deref(),
                        essence_v2_json: essence_v2.as_deref(),
                        blanket_v2_json: blanket_v2.as_deref(),
                        provisional_atoms_json: provisional.as_deref(),
                    },
                ));
            }
        }
        Ok(issues)
    }

    /// Offline, batched and resumable normalization of legacy session rows,
    /// followed by the v18 migration (ADR-0048).
    ///
    /// Writers must be stopped by the caller. Each batch is one transaction:
    /// a failure rolls back only that batch and names the session id. Completed
    /// batches remain on schema v17 so a rerun resumes from the remaining
    /// pending rows; once none remain the schema is completed to v18.
    pub fn normalize_legacy(
        path: &str,
        batch_size: usize,
    ) -> Result<LegacyNormalizationReport, PersistenceError> {
        if batch_size == 0 || batch_size > MAX_LEGACY_NORMALIZATION_BATCH_SIZE {
            return Err(PersistenceError::InvalidState(format!(
                "batch size must be between 1 and {MAX_LEGACY_NORMALIZATION_BATCH_SIZE}"
            )));
        }
        if !Path::new(path).is_file() {
            return Err(PersistenceError::InvalidState(format!(
                "database '{path}' does not exist"
            )));
        }
        secure_database_file(Path::new(path))?;
        let mut conn = Connection::open(path)?;
        Self::configure_connection_before_migration(&conn)?;

        let before = Self::legacy_storage_status_on(&conn)?;
        db::migrations::migrate_to_v17(&mut conn)?;

        let mut batches = 0usize;
        loop {
            let ids = db::migrations::pending_legacy_session_ids(&conn, batch_size)?;
            if ids.is_empty() {
                break;
            }
            let tx = conn.transaction()?;
            for session_id in &ids {
                Self::normalize_one_legacy_row(&tx, session_id).map_err(|error| {
                    PersistenceError::InvalidState(format!(
                        "legacy normalization failed for session '{session_id}': {error}"
                    ))
                })?;
            }
            tx.commit()?;
            batches += 1;
        }

        let pending_after_normalization: i64 = db::migrations::count_pending_legacy_rows(&conn)?;
        if pending_after_normalization != 0 {
            return Err(PersistenceError::InvalidState(format!(
                "legacy normalization left {pending_after_normalization} pending row(s)"
            )));
        }

        db::migrations::apply_migrations(&mut conn)?;
        Self::configure_connection_after_migration(&conn)?;
        let after = Self::legacy_storage_status_on(&conn)?;
        Ok(LegacyNormalizationReport {
            schema_version_before: before.schema_version,
            schema_version_after: after.schema_version,
            total_sessions: after.total_sessions,
            normalized_rows: after.normalized_rows,
            pending_before: before.pending_legacy,
            pending_after: after.pending_legacy,
            batches,
        })
    }

    fn normalize_one_legacy_row(
        conn: &Connection,
        session_id: &str,
    ) -> Result<(), PersistenceError> {
        let original = Self::load_state_snapshot(conn, session_id)?.ok_or_else(|| {
            PersistenceError::InvalidState(format!(
                "session '{session_id}' row disappeared during normalization"
            ))
        })?;
        let fields = serialize_state_fields(&original)?;
        let turn_count = i64::try_from(original.dialogue.turn_count).map_err(|_| {
            PersistenceError::InvalidState(format!(
                "session '{session_id}' turn_count {} exceeds SQLite INTEGER",
                original.dialogue.turn_count
            ))
        })?;
        let updated = conn.execute(
            "UPDATE runtime_sessions
             SET turn_count = ?2,
                 dialogue_json = ?3,
                 last_turn_decision_json = ?4,
                 governance_log_json = ?5,
                 state_json = NULL
             WHERE id = ?1",
            params![
                session_id,
                turn_count,
                fields.dialogue_json,
                fields.last_turn_decision_json,
                fields.governance_log_json
            ],
        )?;
        if updated != 1 {
            return Err(PersistenceError::InvalidState(format!(
                "session '{session_id}' update affected {updated} rows"
            )));
        }
        write_graph_and_semantic(conn, session_id, &fields)?;

        let reloaded = Self::load_state_snapshot(conn, session_id)?.ok_or_else(|| {
            PersistenceError::InvalidState(format!(
                "session '{session_id}' disappeared after normalization"
            ))
        })?;
        let original_value = serde_json::to_value(&original)
            .map_err(|error| PersistenceError::Serialization(error.to_string()))?;
        let reloaded_value = serde_json::to_value(&reloaded)
            .map_err(|error| PersistenceError::Serialization(error.to_string()))?;
        if original_value != reloaded_value {
            return Err(PersistenceError::InvalidState(format!(
                "session '{session_id}' reloaded state differs from source state"
            )));
        }
        Ok(())
    }

    /// Create a consistent online backup without migrating or writing to the
    /// source database. The destination must not exist.
    ///
    /// SQLite writes into a uniquely owned partial file first. After the
    /// connections are closed, the copy is verified, synced, atomically
    /// renamed, and (on Unix) its parent directory is synced. A failure before
    /// the rename removes only this invocation's partial file.
    pub fn backup_database(source: &str, destination: &str) -> Result<(), PersistenceError> {
        static PARTIAL_SEQUENCE: AtomicU64 = AtomicU64::new(0);

        fn backup_error(context: &str, error: impl std::fmt::Display) -> PersistenceError {
            PersistenceError::Backup(format!("{context}: {error}"))
        }

        fn close_connection(connection: Connection, name: &str) -> Result<(), PersistenceError> {
            connection
                .close()
                .map_err(|(_, error)| backup_error(&format!("closing {name} connection"), error))
        }

        #[cfg(unix)]
        fn sync_parent_directory(parent: &Path) -> Result<(), PersistenceError> {
            File::open(parent)
                .and_then(|directory| directory.sync_all())
                .map_err(|error| backup_error("syncing backup parent directory", error))
        }

        #[cfg(not(unix))]
        fn sync_parent_directory(_parent: &Path) -> Result<(), PersistenceError> {
            Ok(())
        }

        let source_path = Path::new(source);
        let destination_path = Path::new(destination);

        if !source_path.is_file() {
            return Err(PersistenceError::Backup(format!(
                "source database '{}' does not exist or is not a file",
                source_path.display()
            )));
        }
        if destination_path.exists() {
            return Err(PersistenceError::Backup(format!(
                "destination '{}' already exists",
                destination_path.display()
            )));
        }

        let source_canonical = std::fs::canonicalize(source_path)
            .map_err(|error| backup_error("resolving source database", error))?;
        let destination_parent = destination_path
            .parent()
            .filter(|parent| !parent.as_os_str().is_empty())
            .unwrap_or_else(|| Path::new("."));
        let destination_parent = std::fs::canonicalize(destination_parent)
            .map_err(|error| backup_error("resolving destination directory", error))?;
        let destination_name = destination_path.file_name().ok_or_else(|| {
            PersistenceError::Backup("destination must include a file name".into())
        })?;
        let destination_canonical = destination_parent.join(destination_name);

        if source_canonical == destination_canonical {
            return Err(PersistenceError::Backup(
                "source and destination resolve to the same file".into(),
            ));
        }

        let partial_path = (0..100)
            .find_map(|_| {
                let sequence = PARTIAL_SEQUENCE.fetch_add(1, Ordering::Relaxed);
                let partial_name = format!(
                    ".{}.partial-{}-{sequence}",
                    destination_name.to_string_lossy(),
                    std::process::id()
                );
                let candidate = destination_parent.join(partial_name);
                let mut options = OpenOptions::new();
                options.write(true).create_new(true);
                #[cfg(unix)]
                {
                    use std::os::unix::fs::OpenOptionsExt;
                    options.mode(0o600);
                }
                match options.open(&candidate) {
                    Ok(file) => {
                        drop(file);
                        Some(Ok(candidate))
                    }
                    Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => None,
                    Err(error) => Some(Err(backup_error("creating partial backup", error))),
                }
            })
            .transpose()?
            .ok_or_else(|| {
                PersistenceError::Backup("could not allocate partial backup file".into())
            })?;

        let result = (|| {
            let source_connection = Connection::open_with_flags(
                &source_canonical,
                OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
            )
            .map_err(|error| backup_error("opening source database", error))?;
            source_connection
                .busy_timeout(Duration::from_secs(5))
                .map_err(|error| backup_error("configuring source database", error))?;

            let mut destination_connection = Connection::open_with_flags(
                &partial_path,
                OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_NO_MUTEX,
            )
            .map_err(|error| backup_error("opening partial backup", error))?;
            {
                let backup =
                    rusqlite::backup::Backup::new(&source_connection, &mut destination_connection)
                        .map_err(|error| backup_error("starting SQLite backup", error))?;
                backup
                    .run_to_completion(128, Duration::from_millis(10), None)
                    .map_err(|error| backup_error("copying SQLite backup", error))?;
            }
            // The source commonly uses WAL, and the backup copies that
            // persistent journal-mode setting. Return the standalone backup to
            // DELETE mode before closing so integrity verification cannot
            // leave WAL/SHM sidecars behind.
            destination_connection
                .pragma_update(None, "journal_mode", "DELETE")
                .map_err(|error| backup_error("finalizing backup journal mode", error))?;

            close_connection(destination_connection, "partial backup")?;
            close_connection(source_connection, "source")?;

            let integrity_connection = Connection::open_with_flags(
                &partial_path,
                OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
            )
            .map_err(|error| backup_error("opening backup for integrity check", error))?;
            let quick_check_results = {
                let mut statement = integrity_connection
                    .prepare("PRAGMA quick_check")
                    .map_err(|error| backup_error("preparing backup integrity check", error))?;
                let rows = statement
                    .query_map([], |row| row.get::<_, String>(0))
                    .map_err(|error| backup_error("running backup integrity check", error))?;
                rows.collect::<Result<Vec<_>, _>>()
                    .map_err(|error| backup_error("reading backup integrity check", error))?
            };
            if quick_check_results.as_slice() != ["ok"] {
                return Err(PersistenceError::Backup(format!(
                    "destination quick_check failed: {}",
                    quick_check_results.join("; ")
                )));
            }
            close_connection(integrity_connection, "integrity check")?;

            File::open(&partial_path)
                .and_then(|file| file.sync_all())
                .map_err(|error| backup_error("syncing partial backup", error))?;

            // The API has always required a non-existent destination. Recheck
            // immediately before rename so a failure never replaces a backup
            // that appeared while SQLite was copying.
            if destination_canonical.exists() {
                return Err(PersistenceError::Backup(format!(
                    "destination '{}' already exists",
                    destination_canonical.display()
                )));
            }
            std::fs::rename(&partial_path, &destination_canonical)
                .map_err(|error| backup_error("renaming completed backup", error))?;
            sync_parent_directory(&destination_parent)?;
            Ok(())
        })();

        match result {
            Err(error) if partial_path.exists() => {
                if let Err(cleanup_error) = std::fs::remove_file(&partial_path) {
                    return Err(PersistenceError::Backup(format!(
                        "{error}; additionally failed to remove partial backup '{}': {cleanup_error}",
                        partial_path.display()
                    )));
                }
                Err(error)
            }
            result => result,
        }
    }

    /// Save system state for a session across normalized tables.
    ///
    /// The state is split into three tables:
    /// - `runtime_sessions`: dialogue, last_turn_decision, governance_log
    /// - `session_graphs`: runtime graph atoms/edges
    /// - `session_semantic`: field, essence, adjunction, commitments
    ///
    /// All writes happen in a single transaction so a session is never left
    /// in a half-persisted state.
    pub fn save_state(
        &self,
        session_id: &str,
        state: &SystemState,
    ) -> Result<(), PersistenceError> {
        self.save_state_with_timings(session_id, state).map(|_| ())
    }

    /// Save session state and return observational timing for SQLite work.
    ///
    /// This performs exactly the same validation, statements and transaction
    /// as [`Self::save_state`]. It does not add a checkpoint or alter the
    /// persisted schema/state format.
    pub fn save_state_with_timings(
        &self,
        session_id: &str,
        state: &SystemState,
    ) -> Result<SaveStateTimings, PersistenceError> {
        let total_started = Instant::now();
        let serialization_started = Instant::now();
        validate_state_for_storage(session_id, state)?;
        let fields = serialize_state_fields(state)?;
        let serialization_ms = SaveStateTimings::elapsed_ms(serialization_started);

        let transaction_started = Instant::now();
        let tx = self.conn.unchecked_transaction()?;
        let sqlite_transaction_begin_ms = SaveStateTimings::elapsed_ms(transaction_started);

        let first_write_started = Instant::now();
        tx.execute(
            "INSERT INTO runtime_sessions (id, last_active, turn_count, dialogue_json, last_turn_decision_json, governance_log_json)
             VALUES (?1, datetime('now'), ?2, ?3, ?4, ?5)
             ON CONFLICT(id) DO UPDATE SET
                last_active=datetime('now'),
                turn_count=excluded.turn_count,
                dialogue_json=excluded.dialogue_json,
                last_turn_decision_json=excluded.last_turn_decision_json,
                governance_log_json=excluded.governance_log_json",
            params![
                session_id,
                state.dialogue.turn_count as i64,
                fields.dialogue_json,
                fields.last_turn_decision_json,
                fields.governance_log_json
            ],
        )?;
        let sqlite_write_lock_ms = SaveStateTimings::elapsed_ms(first_write_started);

        let remaining_writes_started = Instant::now();
        write_graph_and_semantic(&tx, session_id, &fields)?;
        let sqlite_remaining_writes_ms = SaveStateTimings::elapsed_ms(remaining_writes_started);

        let commit_started = Instant::now();
        tx.commit()?;
        let sqlite_commit_checkpoint_ms = SaveStateTimings::elapsed_ms(commit_started);

        Ok(SaveStateTimings {
            serialization_ms,
            sqlite_transaction_begin_ms,
            sqlite_write_lock_ms,
            sqlite_remaining_writes_ms,
            sqlite_commit_checkpoint_ms,
            total_ms: SaveStateTimings::elapsed_ms(total_started),
        })
    }

    /// Load system state for a session.
    ///
    /// First attempts the normalized split tables (session_graphs + session_semantic).
    /// If those are absent, falls back to the legacy `state_json` blob for backward
    /// compatibility with databases created before the v6 migration.
    pub fn load_state(&self, session_id: &str) -> Result<Option<SystemState>, PersistenceError> {
        // All reads share one snapshot: a concurrent writer must not be able
        // to tear the normalized tables, the session row and the legacy blob
        // apart mid-load. BEGIN DEFERRED takes the snapshot at the first read
        // and WAL readers never block writers.
        let tx = self.conn.unchecked_transaction()?;
        let state = Self::load_state_snapshot(&tx, session_id)?;
        tx.commit()?;
        Ok(state)
    }

    /// Single-snapshot state load, executed inside the caller's transaction.
    fn load_state_snapshot(
        conn: &Connection,
        session_id: &str,
    ) -> Result<Option<SystemState>, PersistenceError> {
        // Try normalized tables first.
        let graph = conn
            .query_row(
                "SELECT atoms_json, edges_json FROM session_graphs WHERE session_id = ?1",
                params![session_id],
                |row| Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?)),
            )
            .optional()?;

        let semantic = conn
            .query_row(
                "SELECT field_json, essence_json, adjunction_json, commitments_json, stance_provenance_json, perspective_json, thesis_state_json, essence_v2_json, blanket_v2_json, pack_set_fingerprint, provisional_atoms_json
                 FROM session_semantic WHERE session_id = ?1",
                params![session_id],
                |row| {
                    Ok((
                        row.get::<_, String>(0)?,
                        row.get::<_, String>(1)?,
                        row.get::<_, String>(2)?,
                        row.get::<_, Option<String>>(3)?,
                        row.get::<_, Option<String>>(4)?,
                        row.get::<_, Option<String>>(5)?,
                        row.get::<_, Option<String>>(6)?,
                        row.get::<_, Option<String>>(7)?,
                        row.get::<_, Option<String>>(8)?,
                        row.get::<_, Option<String>>(9)?,
                        row.get::<_, Option<String>>(10)?,
                    ))
                },
            )
            .optional()?;

        if let (
            Some((atoms_json, edges_json)),
            Some((
                field_json,
                essence_json,
                adjunction_json,
                commitments_json,
                stance_provenance_json,
                perspective_json,
                thesis_state_json,
                essence_v2_json,
                blanket_v2_json,
                pack_set_fingerprint,
                provisional_atoms_json,
            )),
        ) = (graph, semantic)
        {
            // ADR-0047: a fully migrated row has all five v16 columns, so the
            // compatibility blob is neither selected nor parsed. Only a row
            // with a NULL column pays the legacy parse.
            let runtime = conn
                .query_row(
                    "SELECT turn_count, dialogue_json, last_turn_decision_json, governance_log_json
                     FROM runtime_sessions WHERE id = ?1",
                    params![session_id],
                    |row| {
                        Ok((
                            row.get::<_, i64>(0)?,
                            row.get::<_, Option<String>>(1)?,
                            row.get::<_, Option<String>>(2)?,
                            row.get::<_, Option<String>>(3)?,
                        ))
                    },
                )
                .optional()?;
            let Some((turn_count, dialogue_json, last_turn_decision_json, governance_log_json)) =
                runtime
            else {
                return Ok(None);
            };

            let needs_legacy = dialogue_json.is_none()
                || last_turn_decision_json.is_none()
                || governance_log_json.is_none()
                || pack_set_fingerprint.is_none()
                || provisional_atoms_json.is_none();
            let legacy = if needs_legacy {
                if db::migrations::has_column(conn, "runtime_sessions", "state_json")? {
                    let state_json: Option<String> = conn.query_row(
                        "SELECT state_json FROM runtime_sessions WHERE id = ?1",
                        params![session_id],
                        |row| row.get(0),
                    )?;
                    match state_json {
                        Some(state_json) => Some(
                            serde_json::from_str::<SystemState>(&state_json)
                                .map_err(|e| PersistenceError::Serialization(e.to_string()))?,
                        ),
                        None => None,
                    }
                } else {
                    None
                }
            } else {
                None
            };
            let legacy = legacy.as_ref();
            let missing_legacy = || {
                PersistenceError::InvalidState(
                    "authoritative split column is NULL and the legacy state_json fallback is \
                     unavailable"
                        .into(),
                )
            };

            let dialogue = match dialogue_json {
                Some(json) => {
                    let dialogue: DialogueState = serde_json::from_str(&json)
                        .map_err(|e| PersistenceError::Serialization(e.to_string()))?;
                    let turn_count = usize::try_from(turn_count).map_err(|_| {
                        PersistenceError::InvalidState(format!(
                            "runtime_sessions.turn_count {turn_count} is negative"
                        ))
                    })?;
                    if dialogue.turn_count != turn_count {
                        return Err(PersistenceError::InvalidState(format!(
                            "runtime_sessions.turn_count {turn_count} differs from dialogue_json turn_count {}",
                            dialogue.turn_count
                        )));
                    }
                    dialogue
                }
                // Legacy rows keep the historical behaviour: their dialogue
                // came from state_json and the column was metadata only.
                None => legacy.ok_or_else(missing_legacy)?.dialogue.clone(),
            };
            let pack_set_fingerprint = match pack_set_fingerprint {
                Some(value) => value,
                None => legacy
                    .ok_or_else(missing_legacy)?
                    .semantic
                    .pack_set_fingerprint
                    .clone(),
            };
            let last_turn_decision = match last_turn_decision_json {
                Some(json) => serde_json::from_str(&json)
                    .map_err(|e| PersistenceError::Serialization(e.to_string()))?,
                None => legacy
                    .ok_or_else(missing_legacy)?
                    .last_turn_decision
                    .clone(),
            };
            let governance_log = match governance_log_json {
                Some(json) => serde_json::from_str(&json)
                    .map_err(|e| PersistenceError::Serialization(e.to_string()))?,
                None => legacy.ok_or_else(missing_legacy)?.governance_log.clone(),
            };
            let provisional_atoms = match provisional_atoms_json {
                Some(json) => serde_json::from_str(&json)
                    .map_err(|e| PersistenceError::Serialization(e.to_string()))?,
                None => legacy
                    .ok_or_else(missing_legacy)?
                    .semantic
                    .provisional_atoms
                    .clone(),
            };

            let atoms = serde_json::from_str(&atoms_json)
                .map_err(|e| PersistenceError::Serialization(e.to_string()))?;
            let edges = serde_json::from_str(&edges_json)
                .map_err(|e| PersistenceError::Serialization(e.to_string()))?;

            let field = serde_json::from_str(&field_json)
                .map_err(|e| PersistenceError::Serialization(e.to_string()))?;
            let essence = serde_json::from_str(&essence_json)
                .map_err(|e| PersistenceError::Serialization(e.to_string()))?;
            let adjunction = serde_json::from_str(&adjunction_json)
                .map_err(|e| PersistenceError::Serialization(e.to_string()))?;
            let semantic_commitments = match commitments_json.as_deref() {
                Some("null") | Some("") | None => None,
                Some(json) => Some(
                    serde_json::from_str(json)
                        .map_err(|e| PersistenceError::Serialization(e.to_string()))?,
                ),
            };
            let stance_provenance = match stance_provenance_json.as_deref() {
                Some("null") | Some("") | None => Default::default(),
                Some(json) => serde_json::from_str(json)
                    .map_err(|e| PersistenceError::Serialization(e.to_string()))?,
            };
            let thesis_state = match thesis_state_json.as_deref() {
                Some("null") | Some("") | None => Default::default(),
                Some(json) => serde_json::from_str(json)
                    .map_err(|e| PersistenceError::Serialization(e.to_string()))?,
            };
            // Shadow V2 trajectory: absent/empty stays None (pre-U2 session);
            // a present value is passed through as-is. The pipeline decodes it
            // typed and fails closed there.
            let essence_v2 = match essence_v2_json.as_deref() {
                Some("null") | Some("") | None => None,
                Some(json) => Some(
                    serde_json::from_str(json)
                        .map_err(|e| PersistenceError::Serialization(e.to_string()))?,
                ),
            };
            // ADR-0043 U3 blanket record: same convention as the shadow
            // trajectory — absent/empty stays None (pre-U3 session).
            let blanket_v2 = match blanket_v2_json.as_deref() {
                Some("null") | Some("") | None => None,
                Some(json) => Some(
                    serde_json::from_str(json)
                        .map_err(|e| PersistenceError::Serialization(e.to_string()))?,
                ),
            };
            let perspective = match perspective_json.as_deref() {
                Some("null") | Some("") | None => Default::default(),
                Some(json) => serde_json::from_str(json)
                    .map_err(|e| PersistenceError::Serialization(e.to_string()))?,
            };

            let state = SystemState {
                session_id: session_id.into(),
                dialogue,
                semantic: {
                    let mut runtime_graph = qxfx0_types::atom::AtomGraph {
                        atoms,
                        edges,
                        edges_from: BTreeMap::new(),
                        edges_to: BTreeMap::new(),
                    };
                    runtime_graph.rebuild_indices();
                    qxfx0_types::system_state::SemanticState {
                        field,
                        runtime_graph,
                        pack_set_fingerprint,
                        semantic_commitments,
                        essence,
                        adjunction,
                        stance_provenance,
                        perspective,
                        thesis_state,
                        essence_v2,
                        blanket_v2,
                        provisional_atoms,
                        cached_edge_count: 0,
                        cached_network: None,
                    }
                },
                last_turn_decision,
                governance_log,
            };
            let mut violations = state.validate();
            violations.extend(perspective_authority_violations(&state));
            if !violations.is_empty() {
                return Err(PersistenceError::InvalidState(violations.join("; ")));
            }
            return Ok(Some(state));
        }

        // Legacy fallback: rows that predate the normalized split tables.
        // Schema v18 removes the state_json column, so a v18 row without
        // normalized child rows is corrupt and fails closed rather than
        // attempting a fallback query against a missing column.
        if !db::migrations::has_column(conn, "runtime_sessions", "state_json")? {
            let exists: Option<i64> = conn
                .query_row(
                    "SELECT 1 FROM runtime_sessions WHERE id = ?1",
                    params![session_id],
                    |row| row.get(0),
                )
                .optional()?;
            return match exists {
                Some(_) => Err(PersistenceError::InvalidState(format!(
                    "session '{session_id}' has no normalized rows and schema v18 has no state_json fallback"
                ))),
                None => Ok(None),
            };
        }
        let mut stmt =
            conn.prepare_cached("SELECT state_json FROM runtime_sessions WHERE id = ?1")?;

        let result: Option<Option<String>> = stmt
            .query_row(params![session_id], |row| row.get(0))
            .optional()?;

        match result {
            Some(Some(json)) => {
                let mut state: SystemState = serde_json::from_str(&json)
                    .map_err(|e| PersistenceError::Serialization(e.to_string()))?;
                // The row key is authoritative for legacy blobs. Rebuild
                // derived graph/cache data before enforcing current invariants.
                state.session_id = session_id.into();
                state.semantic.runtime_graph.rebuild_indices();
                state.semantic.cached_edge_count = 0;
                state.semantic.cached_network = None;
                let mut violations = state.validate();
                violations.extend(perspective_authority_violations(&state));
                if !violations.is_empty() {
                    return Err(PersistenceError::InvalidState(violations.join("; ")));
                }
                Ok(Some(state))
            }
            Some(None) => Err(PersistenceError::InvalidState(format!(
                "session '{session_id}' has neither normalized rows nor a legacy state_json blob"
            ))),
            None => Ok(None),
        }
    }

    /// List all session IDs.
    pub fn list_sessions(&self) -> Result<Vec<String>, PersistenceError> {
        let mut stmt = self
            .conn
            .prepare_cached("SELECT id FROM runtime_sessions ORDER BY turn_count DESC, id ASC")?;

        let sessions = stmt.query_map([], |row| {
            let id: String = row.get(0)?;
            Ok(id)
        })?;

        sessions
            .collect::<Result<Vec<_>, _>>()
            .map_err(PersistenceError::SQLite)
    }

    /// Delete a session.
    pub fn delete_session(&self, session_id: &str) -> Result<(), PersistenceError> {
        // Explicit child deletes also clean databases whose v6 tables were
        // created before foreign-key constraints were introduced.
        let tx = self.conn.unchecked_transaction()?;
        tx.execute(
            "DELETE FROM session_graphs WHERE session_id = ?1",
            params![session_id],
        )?;
        tx.execute(
            "DELETE FROM session_semantic WHERE session_id = ?1",
            params![session_id],
        )?;
        tx.execute(
            "DELETE FROM session_bridge_edges WHERE session_id = ?1",
            params![session_id],
        )?;
        tx.execute(
            "DELETE FROM session_bridge_quarantine WHERE session_id = ?1",
            params![session_id],
        )?;
        tx.execute(
            "DELETE FROM runtime_sessions WHERE id = ?1",
            params![session_id],
        )?;
        tx.commit()?;
        Ok(())
    }

    /// Read the serialized runtime-bridge edge store for a session. The
    /// blob is opaque here (schema v13): the bridge crate owns its typed
    /// shape. `None` means the bridge never touched this session (pre-v13
    /// databases and untouched sessions both carry no row).
    pub fn load_bridge_edges(&self, session_id: &str) -> Result<Option<String>, PersistenceError> {
        let edges_json: Option<String> = self
            .conn
            .query_row(
                "SELECT edges_json FROM session_bridge_edges WHERE session_id = ?1",
                params![session_id],
                |row| row.get(0),
            )
            .optional()?;
        Ok(edges_json)
    }

    /// Replace the serialized runtime-bridge edge store for a session
    /// (whole-store write, the worker's atomic boundary). Writing `None`
    /// clears the row so a drained-to-nothing store is indistinguishable
    /// from a never-touched session.
    pub fn save_bridge_edges(
        &self,
        session_id: &str,
        edges_json: Option<&str>,
    ) -> Result<(), PersistenceError> {
        let tx = self.conn.unchecked_transaction()?;
        match edges_json {
            Some(json) => {
                if json.len() > MAX_BRIDGE_EDGES_JSON_BYTES {
                    return Err(PersistenceError::InvalidState(format!(
                        "bridge edges_json exceeds {MAX_BRIDGE_EDGES_JSON_BYTES} bytes"
                    )));
                }
                tx.execute(
                    "INSERT INTO session_bridge_edges (session_id, edges_json)
                     VALUES (?1, ?2)
                     ON CONFLICT(session_id) DO UPDATE SET edges_json=excluded.edges_json",
                    params![session_id, json],
                )?;
            }
            None => {
                tx.execute(
                    "DELETE FROM session_bridge_edges WHERE session_id = ?1",
                    params![session_id],
                )?;
            }
        }
        tx.commit()?;
        Ok(())
    }

    /// Append one serialized quarantine entry for a session at the next
    /// monotonic `seq` (the ledger is append-ordered so the U5 review queue
    /// has a stable cursor). Returns the assigned `seq`.
    pub fn enqueue_bridge_quarantine(
        &self,
        session_id: &str,
        entry_json: &str,
    ) -> Result<i64, PersistenceError> {
        if entry_json.len() > MAX_BRIDGE_QUARANTINE_ENTRY_BYTES {
            return Err(PersistenceError::InvalidState(format!(
                "bridge quarantine entry exceeds {MAX_BRIDGE_QUARANTINE_ENTRY_BYTES} bytes"
            )));
        }
        let tx = self.conn.unchecked_transaction()?;
        let next_seq: i64 = tx.query_row(
            "SELECT COALESCE(MAX(seq), 0) + 1 FROM session_bridge_quarantine WHERE session_id = ?1",
            params![session_id],
            |row| row.get(0),
        )?;
        let count: i64 = tx.query_row(
            "SELECT COUNT(*) FROM session_bridge_quarantine WHERE session_id = ?1",
            params![session_id],
            |row| row.get(0),
        )?;
        if count >= MAX_BRIDGE_QUARANTINE_ROWS {
            return Err(PersistenceError::InvalidState(format!(
                "bridge quarantine is full at {MAX_BRIDGE_QUARANTINE_ROWS} rows"
            )));
        }
        tx.execute(
            "INSERT INTO session_bridge_quarantine (session_id, seq, entry_json) VALUES (?1, ?2, ?3)",
            params![session_id, next_seq, entry_json],
        )?;
        tx.commit()?;
        Ok(next_seq)
    }

    /// Load every quarantine entry for a session in `(seq)` order, as
    /// `(seq, entry_json)` pairs. The U5 operator review queue reads this
    /// and nothing else; the turn path never does.
    pub fn load_bridge_quarantine(
        &self,
        session_id: &str,
    ) -> Result<Vec<(i64, String)>, PersistenceError> {
        let mut statement = self.conn.prepare_cached(
            "SELECT seq, entry_json FROM session_bridge_quarantine WHERE session_id = ?1 ORDER BY seq ASC",
        )?;
        let rows = statement.query_map(params![session_id], |row| {
            Ok((row.get::<_, i64>(0)?, row.get::<_, String>(1)?))
        })?;
        let mut entries = Vec::new();
        for row in rows {
            entries.push(row?);
        }
        Ok(entries)
    }

    /// Clear every quarantine entry for a session (called after the U5
    /// review pass has released or dismissed them).
    pub fn clear_bridge_quarantine(&self, session_id: &str) -> Result<(), PersistenceError> {
        self.conn.execute(
            "DELETE FROM session_bridge_quarantine WHERE session_id = ?1",
            params![session_id],
        )?;
        Ok(())
    }

    /// Store a serialized promotion overlay (schema v14). The blob is opaque
    /// here — the bridge owns the lifecycle machine and the checksum; the
    /// `status` column mirrors the embedded state so the CHECK constraint
    /// rejects an illegal declared status. An existing version is *never*
    /// rewritten by this path: the version is content-addressed, so a second
    /// draft of unchanged evidence is the same version (idempotent no-op,
    /// `Ok(false)`), while lifecycle transitions go through
    /// `replace_promotion_overlay_if_matches`. A passed checksum that
    /// disagrees with the stored row means an inconsistent caller (a
    /// version that does not address its own content) and fails closed.
    #[allow(clippy::too_many_arguments)] // flat SQL row shape; the bridge owns the struct
    pub fn save_promotion_overlay(
        &self,
        version: &str,
        status: &str,
        snapshot_id: &str,
        parent_version: Option<&str>,
        checksum: &str,
        overlay_json: &str,
        created_at: i64,
    ) -> Result<bool, PersistenceError> {
        if overlay_json.len() > MAX_PROMOTION_OVERLAY_JSON_BYTES {
            return Err(PersistenceError::InvalidState(format!(
                "promotion overlay_json exceeds {MAX_PROMOTION_OVERLAY_JSON_BYTES} bytes"
            )));
        }
        let tx = self.conn.unchecked_transaction()?;
        let existing: Option<(String, String)> = tx
            .query_row(
                "SELECT status, checksum FROM promotion_overlays WHERE version = ?1",
                params![version],
                |row| Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?)),
            )
            .optional()?;
        match existing {
            Some((_, stored_checksum)) => {
                if stored_checksum != checksum {
                    return Err(PersistenceError::InvalidState(format!(
                        "promotion overlay {version} is stored under a different checksum (caller inconsistency)"
                    )));
                }
                let _ = status;
                tx.commit()?;
                Ok(false)
            }
            None => {
                tx.execute(
                    "INSERT INTO promotion_overlays
                        (version, status, snapshot_id, parent_version, checksum, overlay_json, created_at)
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
                    params![version, status, snapshot_id, parent_version, checksum, overlay_json, created_at],
                )?;
                tx.commit()?;
                Ok(true)
            }
        }
    }

    /// Compare-and-swap a stored overlay to its next lifecycle row (the
    /// bridge's state machine validates the transition; this guard makes a
    /// lost update impossible: a concurrent approve between load and replace
    /// fails instead of silently overwriting). The content address is pinned:
    /// `checksum` must equal the stored one — a status transition never
    /// changes the predicate set it releases (a Released overlay is
    /// immutable).
    pub fn replace_promotion_overlay_if_matches(
        &self,
        version: &str,
        expected_overlay_json: &str,
        new_status: &str,
        new_overlay_json: &str,
        checksum: &str,
    ) -> Result<(), PersistenceError> {
        if new_overlay_json.len() > MAX_PROMOTION_OVERLAY_JSON_BYTES {
            return Err(PersistenceError::InvalidState(format!(
                "promotion overlay_json exceeds {MAX_PROMOTION_OVERLAY_JSON_BYTES} bytes"
            )));
        }
        let tx = self.conn.unchecked_transaction()?;
        let current: Option<(String, String)> = tx
            .query_row(
                "SELECT overlay_json, checksum FROM promotion_overlays WHERE version = ?1",
                params![version],
                |row| Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?)),
            )
            .optional()?;
        let Some((stored_json, stored_checksum)) = current else {
            return Err(PersistenceError::NotFound(format!(
                "promotion overlay {version}"
            )));
        };
        if stored_json != expected_overlay_json {
            return Err(PersistenceError::InvalidState(format!(
                "promotion overlay {version} changed concurrently (CAS mismatch)"
            )));
        }
        if stored_checksum != checksum {
            return Err(PersistenceError::InvalidState(format!(
                "promotion overlay {version} content address changed mid-lifecycle (immutability violation)"
            )));
        }
        tx.execute(
            "UPDATE promotion_overlays SET status = ?2, overlay_json = ?3 WHERE version = ?1",
            params![version, new_status, new_overlay_json],
        )?;
        tx.commit()?;
        Ok(())
    }

    /// Load a promotion overlay by version, as `(status, overlay_json)`.
    pub fn load_promotion_overlay(
        &self,
        version: &str,
    ) -> Result<Option<(String, String)>, PersistenceError> {
        let row = self
            .conn
            .query_row(
                "SELECT status, overlay_json FROM promotion_overlays WHERE version = ?1",
                params![version],
                |row| Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?)),
            )
            .optional()?;
        Ok(row)
    }

    /// List every stored overlay version with its status, newest creation
    /// first (`promotion list` shows the human the whole journal).
    pub fn list_promotion_overlays(&self) -> Result<Vec<(String, String, i64)>, PersistenceError> {
        let mut statement = self.conn.prepare_cached(
            "SELECT version, status, created_at FROM promotion_overlays
             ORDER BY created_at DESC, version ASC",
        )?;
        let rows = statement.query_map([], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, i64>(2)?,
            ))
        })?;
        let mut overlays = Vec::new();
        for row in rows {
            overlays.push(row?);
        }
        Ok(overlays)
    }

    /// The active overlay version (schema v14 singleton), if any.
    pub fn load_active_promotion_overlay(&self) -> Result<Option<String>, PersistenceError> {
        let version: Option<String> = self
            .conn
            .query_row(
                "SELECT overlay_version FROM promotion_active WHERE singleton = 1",
                [],
                |row| row.get(0),
            )
            .optional()?
            .flatten();
        Ok(version)
    }

    /// Move the active pointer to a stored overlay version (`release`
    /// materializes the artifact and this makes it current; `rollback`
    /// retires it). `overlay_version = None` clears the pointer at the root.
    /// The target must exist and must be Released — pointing at a Draft would
    /// promote unreviewed evidence into semantic authority.
    pub fn set_active_promotion_overlay(
        &self,
        overlay_version: Option<&str>,
        updated_at: i64,
    ) -> Result<(), PersistenceError> {
        let tx = self.conn.unchecked_transaction()?;
        if let Some(version) = overlay_version {
            let status: Option<String> = tx
                .query_row(
                    "SELECT status FROM promotion_overlays WHERE version = ?1",
                    params![version],
                    |row| row.get(0),
                )
                .optional()?;
            match status.as_deref() {
                Some("Released") => {}
                Some(other) => {
                    return Err(PersistenceError::InvalidState(format!(
                        "promotion overlay {version} has status {other:?}, not Released"
                    )));
                }
                None => {
                    return Err(PersistenceError::NotFound(format!(
                        "promotion overlay {version}"
                    )));
                }
            }
        }
        tx.execute(
            "INSERT INTO promotion_active (singleton, overlay_version, updated_at)
             VALUES (1, ?1, ?2)
             ON CONFLICT(singleton) DO UPDATE SET
                overlay_version=excluded.overlay_version,
                updated_at=excluded.updated_at",
            params![overlay_version, updated_at],
        )?;
        tx.commit()?;
        Ok(())
    }

    /// Store one corpus-precheck trial row (schema v15). Idempotent by
    /// `evaluation_id` (the id pins version + corpus + checksum + time, so a
    /// re-run of the same trial is the same id and a no-op). The ledger is
    /// bounded with a fail-closed refusal, since an unreviewed evaluation
    /// would otherwise let an operator burn disk to hide a failing verdict.
    pub fn save_promotion_evaluation(
        &self,
        row: PromotionEvaluationRow<'_>,
    ) -> Result<bool, PersistenceError> {
        if row.details_json.len() > MAX_PROMOTION_EVALUATION_JSON_BYTES {
            return Err(PersistenceError::InvalidState(format!(
                "promotion evaluation details exceed {MAX_PROMOTION_EVALUATION_JSON_BYTES} bytes"
            )));
        }
        let tx = self.conn.unchecked_transaction()?;
        let existing: Option<i64> = tx
            .query_row(
                "SELECT completed_at FROM promotion_evaluations WHERE evaluation_id = ?1",
                params![row.evaluation_id],
                |row| row.get(0),
            )
            .optional()?;
        if existing.is_some() {
            tx.commit()?;
            return Ok(false);
        }
        let count: i64 = tx.query_row("SELECT COUNT(*) FROM promotion_evaluations", [], |row| {
            row.get(0)
        })?;
        if count >= MAX_PROMOTION_EVALUATIONS {
            return Err(PersistenceError::InvalidState(format!(
                "promotion evaluations ledger is full at {MAX_PROMOTION_EVALUATIONS} rows"
            )));
        }
        tx.execute(
            "INSERT INTO promotion_evaluations
                (evaluation_id, overlay_version, corpus_version, completed_at,
                 overlay_checksum, automated_passed, overlay_usage_cases, details)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
            params![
                row.evaluation_id,
                row.overlay_version,
                row.corpus_version,
                row.completed_at,
                row.overlay_checksum,
                i64::from(row.automated_passed),
                row.overlay_usage_cases,
                row.details_json,
            ],
        )?;
        tx.commit()?;
        Ok(true)
    }

    /// All trial rows for one overlay version, newest completion first.
    pub fn evaluations_for_overlay(
        &self,
        overlay_version: &str,
    ) -> Result<Vec<PromotionEvaluationSummary>, PersistenceError> {
        let mut statement = self.conn.prepare_cached(
            "SELECT evaluation_id, corpus_version, completed_at, overlay_checksum,
                    automated_passed, overlay_usage_cases
             FROM promotion_evaluations WHERE overlay_version = ?1
             ORDER BY completed_at DESC, evaluation_id DESC",
        )?;
        let rows = statement.query_map(params![overlay_version], |row| {
            Ok(PromotionEvaluationSummary {
                evaluation_id: row.get::<_, String>(0)?,
                corpus_version: row.get::<_, String>(1)?,
                completed_at: row.get::<_, i64>(2)?,
                overlay_checksum: row.get::<_, String>(3)?,
                automated_passed: row.get::<_, i64>(4)? != 0,
                overlay_usage_cases: row.get::<_, i64>(5)?,
            })
        })?;
        let mut evaluations = Vec::new();
        for row in rows {
            evaluations.push(row?);
        }
        Ok(evaluations)
    }

    /// The newest evaluation that passed *for this exact content* (version
    /// plus pinned checksum — a re-draft of the same version would be a new
    /// checksum and must not inherit an old verdict). This is what `approve`
    /// binds to: absence means the operator has not produced the empirical
    /// precondition the Haskell boundary requires.
    pub fn latest_passing_evaluation(
        &self,
        overlay_version: &str,
        overlay_checksum: &str,
    ) -> Result<Option<(String, i64)>, PersistenceError> {
        let row = self
            .conn
            .query_row(
                "SELECT evaluation_id, completed_at FROM promotion_evaluations
                 WHERE overlay_version = ?1 AND overlay_checksum = ?2 AND automated_passed = 1
                 ORDER BY completed_at DESC, evaluation_id DESC LIMIT 1",
                params![overlay_version, overlay_checksum],
                |row| Ok((row.get::<_, String>(0)?, row.get::<_, i64>(1)?)),
            )
            .optional()?;
        Ok(row)
    }

    /// Method-scoped variant of [`Self::latest_passing_evaluation`]: the
    /// newest passing row of one evaluation method (structural precheck vs
    /// runtime A/B). `approve` binds to one row per method, so a passing
    /// structural trial can never stand in for the runtime leg or back.
    pub fn latest_passing_evaluation_for_method(
        &self,
        overlay_version: &str,
        overlay_checksum: &str,
        corpus_version: &str,
    ) -> Result<Option<(String, i64)>, PersistenceError> {
        let row = self
            .conn
            .query_row(
                "SELECT evaluation_id, completed_at FROM promotion_evaluations
                 WHERE overlay_version = ?1 AND overlay_checksum = ?2
                   AND corpus_version = ?3 AND automated_passed = 1
                 ORDER BY completed_at DESC, evaluation_id DESC LIMIT 1",
                params![overlay_version, overlay_checksum, corpus_version],
                |row| Ok((row.get::<_, String>(0)?, row.get::<_, i64>(1)?)),
            )
            .optional()?;
        Ok(row)
    }

    /// Get the current schema version.
    pub fn schema_version(&self) -> Result<i64, PersistenceError> {
        let version: i64 = self
            .conn
            .query_row("PRAGMA user_version", [], |row| row.get(0))?;
        Ok(version)
    }

    /// Audit the ADR-0048 v18 state-storage schema without mutating state.
    ///
    /// `normalized_rows` counts rows with all five authoritative split columns
    /// and both normalized child rows (`session_graphs`, `session_semantic`).
    /// Malformed authoritative columns, incomplete normalized rows and
    /// `turn_count` mismatches are reported in `issues`.
    pub fn state_storage_audit(&self) -> Result<StateStorageAudit, PersistenceError> {
        let mut audit = StateStorageAudit::default();
        let mut statement = self.conn.prepare(
            "SELECT r.id, r.turn_count, r.dialogue_json, r.last_turn_decision_json,
                    r.governance_log_json,
                    g.session_id, g.atoms_json, g.edges_json,
                    s.session_id, s.field_json, s.essence_json, s.adjunction_json,
                    s.commitments_json, s.stance_provenance_json, s.perspective_json,
                    s.thesis_state_json, s.essence_v2_json, s.blanket_v2_json,
                    s.pack_set_fingerprint, s.provisional_atoms_json
             FROM runtime_sessions r
             LEFT JOIN session_graphs g ON g.session_id = r.id
             LEFT JOIN session_semantic s ON s.session_id = r.id
             ORDER BY r.id",
        )?;
        let rows = statement.query_map([], |row| {
            Ok(StorageAuditRow {
                session_id: row.get(0)?,
                turn_count: row.get(1)?,
                dialogue_json: row.get(2)?,
                last_turn_decision_json: row.get(3)?,
                governance_log_json: row.get(4)?,
                graph_present: row.get::<_, Option<String>>(5)?.is_some(),
                atoms_json: row.get(6)?,
                edges_json: row.get(7)?,
                semantic_present: row.get::<_, Option<String>>(8)?.is_some(),
                field_json: row.get(9)?,
                essence_json: row.get(10)?,
                adjunction_json: row.get(11)?,
                commitments_json: row.get(12)?,
                stance_provenance_json: row.get(13)?,
                perspective_json: row.get(14)?,
                thesis_state_json: row.get(15)?,
                essence_v2_json: row.get(16)?,
                blanket_v2_json: row.get(17)?,
                pack_set_fingerprint: row.get(18)?,
                provisional_atoms_json: row.get(19)?,
            })
        })?;
        for row in rows {
            let row = row?;
            audit.total_sessions += 1;
            let mut row_issues = Vec::new();
            if !row.graph_present {
                row_issues.push(format!(
                    "session '{}': session_graphs row is missing",
                    row.session_id
                ));
            }
            if !row.semantic_present {
                row_issues.push(format!(
                    "session '{}': session_semantic row is missing",
                    row.session_id
                ));
            }
            for (column, value) in [
                ("dialogue_json", &row.dialogue_json),
                ("last_turn_decision_json", &row.last_turn_decision_json),
                ("governance_log_json", &row.governance_log_json),
            ] {
                if value.is_none() {
                    row_issues.push(format!("session '{}': {column} is NULL", row.session_id));
                }
            }
            if row.semantic_present && row.pack_set_fingerprint.is_none() {
                row_issues.push(format!(
                    "session '{}': pack_set_fingerprint is NULL",
                    row.session_id
                ));
            }
            if row.semantic_present && row.provisional_atoms_json.is_none() {
                row_issues.push(format!(
                    "session '{}': provisional_atoms_json is NULL",
                    row.session_id
                ));
            }
            let normalized = row.graph_present
                && row.semantic_present
                && row.dialogue_json.is_some()
                && row.last_turn_decision_json.is_some()
                && row.governance_log_json.is_some()
                && row.pack_set_fingerprint.is_some()
                && row.provisional_atoms_json.is_some();
            if normalized && row_issues.is_empty() {
                audit.normalized_rows += 1;
            }
            row_issues.extend(audit_split_column_issues(
                &row.session_id,
                row.turn_count,
                row.dialogue_json.as_deref(),
                row.last_turn_decision_json.as_deref(),
                row.governance_log_json.as_deref(),
            ));
            if row.graph_present {
                row_issues.extend(audit_graph_columns_issues(
                    &row.session_id,
                    row.atoms_json.as_deref(),
                    row.edges_json.as_deref(),
                ));
            }
            if row.semantic_present {
                row_issues.extend(audit_semantic_columns_issues(
                    &row.session_id,
                    &SemanticColumnAudit {
                        field_json: row.field_json.as_deref(),
                        essence_json: row.essence_json.as_deref(),
                        adjunction_json: row.adjunction_json.as_deref(),
                        commitments_json: row.commitments_json.as_deref(),
                        stance_provenance_json: row.stance_provenance_json.as_deref(),
                        perspective_json: row.perspective_json.as_deref(),
                        thesis_state_json: row.thesis_state_json.as_deref(),
                        essence_v2_json: row.essence_v2_json.as_deref(),
                        blanket_v2_json: row.blanket_v2_json.as_deref(),
                        provisional_atoms_json: row.provisional_atoms_json.as_deref(),
                    },
                ));
            }
            audit.issues.extend(row_issues);
        }
        Ok(audit)
    }

    /// Run SQLite and typed-state checks used by the CLI doctor command.
    /// Empty output means healthy.
    pub fn health_check(&self) -> Result<Vec<String>, PersistenceError> {
        let mut violations = Vec::new();
        let quick_check: String = self
            .conn
            .query_row("PRAGMA quick_check", [], |row| row.get(0))?;
        if quick_check != "ok" {
            violations.push(format!("SQLite quick_check: {quick_check}"));
        }

        let mut foreign_keys = self.conn.prepare("PRAGMA foreign_key_check")?;
        let foreign_key_rows = foreign_keys.query_map([], |row| {
            Ok(format!(
                "table={}, rowid={}, parent={}, constraint={}",
                row.get::<_, String>(0)?,
                row.get::<_, i64>(1)?,
                row.get::<_, String>(2)?,
                row.get::<_, i64>(3)?
            ))
        })?;
        for row in foreign_key_rows {
            violations.push(format!("foreign key violation: {}", row?));
        }

        let version = self.schema_version()?;
        if version != db::migrations::CURRENT_SCHEMA_VERSION {
            violations.push(format!(
                "schema version is {version}, expected {}",
                db::migrations::CURRENT_SCHEMA_VERSION
            ));
        }
        for session_id in self.list_sessions()? {
            if let Err(error) = self.load_state(&session_id) {
                violations.push(format!("session '{session_id}' failed validation: {error}"));
            }
        }
        Ok(violations)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use qxfx0_self::collapse_essence;
    use qxfx0_self::fact_perspective::integrate_curated_claims;
    use qxfx0_semantic::ClaimRole;
    use qxfx0_types::governance::{GovernanceEvent, GovernanceEventType};
    use qxfx0_types::system_state::DialogueState;
    use qxfx0_types::system_state::*;
    use qxfx0_types::{BeliefPolarity, ConceptId, FactId, OpinionCore};
    use std::collections::BTreeSet;
    use std::sync::{Arc, Barrier};

    fn rich_v16_state(session_id: &str) -> SystemState {
        let packs = qxfx0_semantic::active_pack_set();
        let mut state = SystemState {
            session_id: session_id.into(),
            dialogue: DialogueState {
                turn_count: 3,
                history: vec!["a".into(), "b".into(), "c".into()],
                last_family: qxfx0_types::CanonicalMoveFamily::CMDefine,
                last_topic: Some("свобода".into()),
                conversation_state: Some(2),
                practice_days: BTreeSet::from([20_000, 20_001]),
                topic_last_practice_day: BTreeMap::from([("свобода".to_string(), 20_001)]),
                journal: vec![JournalRecord {
                    turn: 1,
                    day: 20_000,
                    topic: Some("свобода".into()),
                    input: "что такое свобода?".into(),
                    response: "ответ".into(),
                    state_digest: "a".repeat(64),
                    subject_authority: "v1_authority".into(),
                }],
                post_crisis_turns: 1,
            },
            semantic: SemanticState {
                pack_set_fingerprint: packs.fingerprint().into(),
                provisional_atoms: BTreeMap::from([(
                    "ксеномодус".to_string(),
                    qxfx0_types::atom::AtomProvisionalMeta {
                        occurrences: 2,
                        first_turn: 1,
                        last_turn: 2,
                    },
                )]),
                ..Default::default()
            },
            last_turn_decision: Some(TurnDecision {
                family: qxfx0_types::CanonicalMoveFamily::CMDefine,
                force: qxfx0_types::IllocutionaryForce::IFAssert,
                guard_status: GuardStatus::InvariantOk,
                legitimacy: 0.75,
            }),
            governance_log: GovernanceLog::default(),
        };
        state.governance_log.append(GovernanceEvent {
            turn: 1,
            event_type: GovernanceEventType::TurnCompleted,
            family: qxfx0_types::CanonicalMoveFamily::CMDefine,
            guard_status: GuardStatus::InvariantOk,
            timestamp: "2026-12-16T00:00:00Z".into(),
        });
        assert!(state.validate().is_empty());
        state
    }

    fn create_v15_database(path: &Path, state: &SystemState) {
        let conn = Connection::open(path).unwrap();
        conn.execute_batch(
            r#"
            PRAGMA user_version = 15;
            CREATE TABLE runtime_sessions (
                id TEXT PRIMARY KEY,
                state_json TEXT NOT NULL,
                last_active TEXT NOT NULL DEFAULT (datetime('now')),
                turn_count INTEGER NOT NULL DEFAULT 0
            );
            CREATE TABLE session_graphs (
                session_id TEXT PRIMARY KEY,
                atoms_json TEXT NOT NULL,
                edges_json TEXT NOT NULL,
                FOREIGN KEY (session_id) REFERENCES runtime_sessions(id) ON DELETE CASCADE
            );
            CREATE TABLE session_semantic (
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
                FOREIGN KEY (session_id) REFERENCES runtime_sessions(id) ON DELETE CASCADE
            );
            "#,
        )
        .unwrap();
        let state_json = serde_json::to_string(state).unwrap();
        conn.execute(
            "INSERT INTO runtime_sessions (id, state_json, turn_count) VALUES (?1, ?2, ?3)",
            params![
                state.session_id,
                state_json,
                i64::try_from(state.dialogue.turn_count).unwrap()
            ],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO session_graphs (session_id, atoms_json, edges_json) VALUES (?1, ?2, ?3)",
            params![
                state.session_id,
                serde_json::to_string(&state.semantic.runtime_graph.atoms).unwrap(),
                serde_json::to_string(&state.semantic.runtime_graph.edges).unwrap()
            ],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO session_semantic (
                session_id, field_json, essence_json, adjunction_json,
                commitments_json, stance_provenance_json, perspective_json,
                thesis_state_json, essence_v2_json, blanket_v2_json
             ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)",
            params![
                state.session_id,
                serde_json::to_string(&state.semantic.field).unwrap(),
                serde_json::to_string(&state.semantic.essence).unwrap(),
                serde_json::to_string(&state.semantic.adjunction).unwrap(),
                serde_json::to_string(&state.semantic.semantic_commitments).unwrap(),
                serde_json::to_string(&state.semantic.stance_provenance).unwrap(),
                serde_json::to_string(&state.semantic.perspective).unwrap(),
                serde_json::to_string(&state.semantic.thesis_state).unwrap(),
                state
                    .semantic
                    .essence_v2
                    .as_ref()
                    .map(|value| serde_json::to_string(value).unwrap()),
                state
                    .semantic
                    .blanket_v2
                    .as_ref()
                    .map(|value| serde_json::to_string(value).unwrap()),
            ],
        )
        .unwrap();
    }

    fn qualified_without_counterpoint_state(session_id: &str) -> SystemState {
        let packs = qxfx0_semantic::active_pack_set();
        let topic = ConceptId("concept.свобода".into());
        let thesis = FactId::try_new("fact.freedom_choice").unwrap();
        let (mut perspective, _) = integrate_curated_claims(
            &Default::default(),
            1,
            &[(ClaimRole::Thesis, thesis)],
            packs.facts(),
        )
        .unwrap();
        perspective.opinions.get_mut(&topic).unwrap().polarity = BeliefPolarity::Qualified;
        assert!(perspective.validate().is_empty());
        SystemState {
            session_id: session_id.into(),
            dialogue: DialogueState {
                turn_count: 1,
                ..Default::default()
            },
            semantic: SemanticState {
                pack_set_fingerprint: packs.fingerprint().into(),
                perspective,
                ..Default::default()
            },
            ..Default::default()
        }
    }

    fn create_v17_database(path: &Path, state: &SystemState) {
        create_v15_database(path, state);
        let mut conn = Connection::open(path).unwrap();
        db::migrations::migrate_to_v17(&mut conn).unwrap();
        assert_eq!(
            conn.query_row("PRAGMA user_version", [], |row| row.get::<_, i64>(0))
                .unwrap(),
            17
        );
    }

    fn fill_v16_columns(conn: &Connection, state: &SystemState) {
        conn.execute(
            "UPDATE runtime_sessions
             SET dialogue_json = ?1, last_turn_decision_json = ?2, governance_log_json = ?3
             WHERE id = ?4",
            params![
                serde_json::to_string(&state.dialogue).unwrap(),
                serde_json::to_string(&state.last_turn_decision).unwrap(),
                serde_json::to_string(&state.governance_log).unwrap(),
                state.session_id.as_str(),
            ],
        )
        .unwrap();
        conn.execute(
            "UPDATE session_semantic
             SET pack_set_fingerprint = ?1, provisional_atoms_json = ?2
             WHERE session_id = ?3",
            params![
                state.semantic.pack_set_fingerprint.as_str(),
                serde_json::to_string(&state.semantic.provisional_atoms).unwrap(),
                state.session_id.as_str(),
            ],
        )
        .unwrap();
    }

    fn assert_state_round_trips(db: &Persistence, state: &SystemState) {
        let loaded = db.load_state(&state.session_id).unwrap().unwrap();
        assert_eq!(
            serde_json::to_value(&loaded).unwrap(),
            serde_json::to_value(state).unwrap()
        );
        assert_eq!(
            loaded.semantic.provisional_atoms,
            state.semantic.provisional_atoms
        );
    }

    #[test]
    fn v18_fresh_database_is_idempotent_and_has_no_state_json_column() {
        let db = Persistence::open_memory().unwrap();
        let state = rich_v16_state("v18-fresh");
        db.save_state(&state.session_id, &state).unwrap();
        assert_eq!(db.schema_version().unwrap(), 18);
        assert!(
            !db::migrations::has_column(&db.conn, "runtime_sessions", "state_json").unwrap(),
            "schema v18 must physically remove state_json"
        );
        assert_state_round_trips(&db, &state);
        let audit = db.state_storage_audit().unwrap();
        assert_eq!((audit.total_sessions, audit.normalized_rows), (1, 1));
        assert!(audit.issues.is_empty(), "{:?}", audit.issues);
        assert_eq!(
            db.conn
                .query_row("PRAGMA quick_check", [], |row| row.get::<_, String>(0))
                .unwrap(),
            "ok"
        );
        assert_eq!(
            db.conn
                .query_row("SELECT COUNT(*) FROM pragma_foreign_key_check", [], |row| {
                    row.get::<_, i64>(0)
                })
                .unwrap(),
            0
        );
        let mut db = db;
        db::migrations::apply_migrations(&mut db.conn).unwrap();
        db::migrations::apply_migrations(&mut db.conn).unwrap();
        assert_eq!(db.schema_version().unwrap(), 18);
        assert_state_round_trips(&db, &state);
        let reused = Persistence::open_memory().unwrap();
        assert_eq!(reused.schema_version().unwrap(), 18);
    }

    #[test]
    fn v15_fixture_pending_open_rolls_back_then_normalize_upgrades_to_v18() {
        let directory = backup_test_directory("v15-v18");
        let path = directory.join("v15.db");
        let state = rich_v16_state("v15-session");
        create_v15_database(&path, &state);
        let original_state_json: String = Connection::open(&path)
            .unwrap()
            .query_row(
                "SELECT state_json FROM runtime_sessions WHERE id = ?1",
                [state.session_id.as_str()],
                |row| row.get(0),
            )
            .unwrap();

        let open_error = match Persistence::open(path.to_str().unwrap()) {
            Ok(_) => panic!("pending v15 rows must not open into v18"),
            Err(error) => error,
        };
        assert!(
            matches!(
                open_error,
                PersistenceError::Migration(db::migrations::MigrationError::LegacyRowsPending {
                    count: 1
                })
            ),
            "unexpected open error: {open_error}"
        );
        {
            let conn = Connection::open(&path).unwrap();
            assert_eq!(
                conn.query_row("PRAGMA user_version", [], |row| row.get::<_, i64>(0))
                    .unwrap(),
                15,
                "failed preflight must roll back user_version"
            );
            assert!(
                !db::migrations::has_column(&conn, "runtime_sessions", "dialogue_json").unwrap(),
                "failed preflight must roll back additive columns"
            );
            let after_state_json: String = conn
                .query_row(
                    "SELECT state_json FROM runtime_sessions WHERE id = ?1",
                    [state.session_id.as_str()],
                    |row| row.get(0),
                )
                .unwrap();
            assert_eq!(after_state_json, original_state_json);
        }

        let status = Persistence::legacy_storage_status(path.to_str().unwrap()).unwrap();
        assert_eq!(
            status,
            LegacyStorageStatus {
                schema_version: 15,
                total_sessions: 1,
                normalized_rows: 0,
                pending_legacy: 1,
                issues: Vec::new(),
            }
        );
        let report = Persistence::normalize_legacy(path.to_str().unwrap(), 1).unwrap();
        assert_eq!(
            report,
            LegacyNormalizationReport {
                schema_version_before: 15,
                schema_version_after: 18,
                total_sessions: 1,
                normalized_rows: 1,
                pending_before: 1,
                pending_after: 0,
                batches: 1,
            }
        );

        let db = Persistence::open(path.to_str().unwrap()).unwrap();
        assert_eq!(db.schema_version().unwrap(), 18);
        assert!(
            !db::migrations::has_column(&db.conn, "runtime_sessions", "state_json").unwrap(),
            "state_json must be removed after normalization completes v18"
        );
        assert_state_round_trips(&db, &state);
        let audit = db.state_storage_audit().unwrap();
        assert_eq!((audit.total_sessions, audit.normalized_rows), (1, 1));
        assert!(audit.issues.is_empty(), "{:?}", audit.issues);
        for table in ["session_graphs", "session_semantic"] {
            let rows: i64 = db
                .conn
                .query_row(&format!("SELECT COUNT(*) FROM {table}"), [], |row| {
                    row.get(0)
                })
                .unwrap();
            assert_eq!(rows, 1, "normalization must preserve {table}");
        }
        assert_eq!(
            db.conn
                .query_row("PRAGMA quick_check", [], |row| row.get::<_, String>(0))
                .unwrap(),
            "ok"
        );
        assert_eq!(
            db.conn
                .query_row("SELECT COUNT(*) FROM pragma_foreign_key_check", [], |row| {
                    row.get::<_, i64>(0)
                })
                .unwrap(),
            0
        );
        drop(db);

        let repeat = Persistence::normalize_legacy(path.to_str().unwrap(), 100).unwrap();
        assert_eq!(
            (
                repeat.schema_version_before,
                repeat.schema_version_after,
                repeat.pending_before,
                repeat.pending_after,
                repeat.batches,
                repeat.total_sessions,
                repeat.normalized_rows,
            ),
            (18, 18, 0, 0, 0, 1, 1)
        );
        std::fs::remove_dir_all(directory).unwrap();
    }

    #[test]
    fn v15_fixture_with_started_at_and_children_preserves_layout_through_normalization() {
        let directory = backup_test_directory("v15-started-at");
        let path = directory.join("v15-started.db");
        let state = rich_v16_state("v15-started-session");
        create_v15_database(&path, &state);
        {
            let conn = Connection::open(&path).unwrap();
            conn.execute_batch(
                "ALTER TABLE runtime_sessions ADD COLUMN started_at TEXT NOT NULL \
                 DEFAULT '2024-02-03 04:05:06';",
            )
            .unwrap();
        }
        let error = match Persistence::open(path.to_str().unwrap()) {
            Ok(_) => panic!("pending v15 row must not open"),
            Err(error) => error,
        };
        assert!(
            matches!(
                error,
                PersistenceError::Migration(db::migrations::MigrationError::LegacyRowsPending {
                    count: 1
                })
            ),
            "{error}"
        );
        Persistence::normalize_legacy(path.to_str().unwrap(), 10).unwrap();
        let db = Persistence::open(path.to_str().unwrap()).unwrap();
        assert_eq!(db.schema_version().unwrap(), 18);
        let started_at: String = db
            .conn
            .query_row(
                "SELECT started_at FROM runtime_sessions WHERE id = ?1",
                [state.session_id.as_str()],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(started_at, "2024-02-03 04:05:06");
        assert_state_round_trips(&db, &state);
        for table in ["session_graphs", "session_semantic"] {
            let rows: i64 = db
                .conn
                .query_row(&format!("SELECT COUNT(*) FROM {table}"), [], |row| {
                    row.get(0)
                })
                .unwrap();
            assert_eq!(rows, 1, "normalization must preserve {table} rows");
        }
        drop(db);
        std::fs::remove_dir_all(directory).unwrap();
    }

    #[test]
    fn v15_state_json_only_fixture_restores_missing_children_during_normalization() {
        let directory = backup_test_directory("v15-state-json-only");
        let path = directory.join("v15-only.db");
        let state = rich_v16_state("v15-only-session");
        {
            let conn = Connection::open(&path).unwrap();
            conn.execute_batch(
                "PRAGMA user_version = 15;
                 CREATE TABLE runtime_sessions (
                     id TEXT PRIMARY KEY,
                     state_json TEXT NOT NULL,
                     last_active TEXT NOT NULL DEFAULT (datetime('now')),
                     turn_count INTEGER NOT NULL DEFAULT 0
                 );",
            )
            .unwrap();
            conn.execute(
                "INSERT INTO runtime_sessions (id, state_json, turn_count) VALUES (?1, ?2, ?3)",
                params![
                    state.session_id.as_str(),
                    serde_json::to_string(&state).unwrap(),
                    state.dialogue.turn_count as i64
                ],
            )
            .unwrap();
        }
        let error = match Persistence::open(path.to_str().unwrap()) {
            Ok(_) => panic!("pending v15 row must not open"),
            Err(error) => error,
        };
        assert!(matches!(
            error,
            PersistenceError::Migration(db::migrations::MigrationError::LegacyRowsPending {
                count: 1
            })
        ));
        {
            let conn = Connection::open(&path).unwrap();
            assert_eq!(
                conn.query_row("PRAGMA user_version", [], |row| row.get::<_, i64>(0))
                    .unwrap(),
                15
            );
            let children: i64 = conn
                .query_row(
                    "SELECT COUNT(*) FROM sqlite_master
                     WHERE type = 'table' AND name IN ('session_graphs', 'session_semantic')",
                    [],
                    |row| row.get(0),
                )
                .unwrap();
            assert_eq!(
                children, 0,
                "rolled back preflight must not create child tables"
            );
        }
        let status = Persistence::legacy_storage_status(path.to_str().unwrap()).unwrap();
        assert_eq!(
            (
                status.schema_version,
                status.total_sessions,
                status.normalized_rows,
                status.pending_legacy
            ),
            (15, 1, 0, 1)
        );
        assert!(status.issues.is_empty(), "{:?}", status.issues);
        let report = Persistence::normalize_legacy(path.to_str().unwrap(), 10).unwrap();
        assert_eq!(
            (
                report.schema_version_before,
                report.schema_version_after,
                report.batches,
                report.normalized_rows
            ),
            (15, 18, 1, 1)
        );
        let db = Persistence::open(path.to_str().unwrap()).unwrap();
        assert_state_round_trips(&db, &state);
        for table in ["session_graphs", "session_semantic"] {
            let rows: i64 = db
                .conn
                .query_row(&format!("SELECT COUNT(*) FROM {table}"), [], |row| {
                    row.get(0)
                })
                .unwrap();
            assert_eq!(rows, 1, "normalization must restore {table}");
        }
        let audit = db.state_storage_audit().unwrap();
        assert_eq!((audit.total_sessions, audit.normalized_rows), (1, 1));
        assert!(audit.issues.is_empty(), "{:?}", audit.issues);
        drop(db);
        std::fs::remove_dir_all(directory).unwrap();
    }

    #[test]
    fn v16_fixture_with_all_columns_ignores_corrupt_mirror_and_upgrades_to_v18() {
        let directory = backup_test_directory("v16-all-columns");
        let path = directory.join("v16.db");
        let state = rich_v16_state("v16-session");
        create_v15_database(&path, &state);
        {
            let conn = Connection::open(&path).unwrap();
            conn.execute_batch(
                "ALTER TABLE runtime_sessions ADD COLUMN dialogue_json TEXT;
                 ALTER TABLE runtime_sessions ADD COLUMN last_turn_decision_json TEXT;
                 ALTER TABLE runtime_sessions ADD COLUMN governance_log_json TEXT;
                 ALTER TABLE session_semantic ADD COLUMN pack_set_fingerprint TEXT;
                 ALTER TABLE session_semantic ADD COLUMN provisional_atoms_json TEXT;
                 PRAGMA user_version = 16;",
            )
            .unwrap();
            fill_v16_columns(&conn, &state);
            conn.execute(
                "UPDATE runtime_sessions SET state_json = '{not valid json' WHERE id = ?1",
                [state.session_id.as_str()],
            )
            .unwrap();
        }
        let db = Persistence::open(path.to_str().unwrap()).unwrap();
        assert_eq!(db.schema_version().unwrap(), 18);
        assert!(!db::migrations::has_column(&db.conn, "runtime_sessions", "state_json").unwrap());
        assert_state_round_trips(&db, &state);
        let audit = db.state_storage_audit().unwrap();
        assert_eq!((audit.total_sessions, audit.normalized_rows), (1, 1));
        assert!(audit.issues.is_empty(), "{:?}", audit.issues);
        assert_eq!(
            db.conn
                .query_row("PRAGMA quick_check", [], |row| row.get::<_, String>(0))
                .unwrap(),
            "ok"
        );
        assert_eq!(
            db.conn
                .query_row("SELECT COUNT(*) FROM pragma_foreign_key_check", [], |row| {
                    row.get::<_, i64>(0)
                })
                .unwrap(),
            0
        );
        for table in ["session_graphs", "session_semantic"] {
            let rows: i64 = db
                .conn
                .query_row(&format!("SELECT COUNT(*) FROM {table}"), [], |row| {
                    row.get(0)
                })
                .unwrap();
            assert_eq!(rows, 1, "v18 rebuild must preserve {table}");
        }
        drop(db);
        std::fs::remove_dir_all(directory).unwrap();
    }

    #[test]
    fn v16_partial_columns_pending_then_normalize_completes_v18() {
        let directory = backup_test_directory("v16-partial");
        let path = directory.join("v16-partial.db");
        let state = rich_v16_state("v16-partial-session");
        create_v15_database(&path, &state);
        {
            let conn = Connection::open(&path).unwrap();
            conn.execute_batch(
                "ALTER TABLE runtime_sessions ADD COLUMN dialogue_json TEXT;
                 ALTER TABLE runtime_sessions ADD COLUMN last_turn_decision_json TEXT;
                 ALTER TABLE runtime_sessions ADD COLUMN governance_log_json TEXT;
                 ALTER TABLE session_semantic ADD COLUMN pack_set_fingerprint TEXT;
                 ALTER TABLE session_semantic ADD COLUMN provisional_atoms_json TEXT;
                 PRAGMA user_version = 16;",
            )
            .unwrap();
            conn.execute(
                "UPDATE runtime_sessions SET dialogue_json = ?1 WHERE id = ?2",
                params![
                    serde_json::to_string(&state.dialogue).unwrap(),
                    state.session_id.as_str()
                ],
            )
            .unwrap();
            conn.execute(
                "UPDATE session_semantic SET pack_set_fingerprint = ?1 WHERE session_id = ?2",
                params![
                    state.semantic.pack_set_fingerprint.as_str(),
                    state.session_id.as_str()
                ],
            )
            .unwrap();
        }
        let error = match Persistence::open(path.to_str().unwrap()) {
            Ok(_) => panic!("partial v16 row must not open"),
            Err(error) => error,
        };
        assert!(matches!(
            error,
            PersistenceError::Migration(db::migrations::MigrationError::LegacyRowsPending {
                count: 1
            })
        ));
        {
            let conn = Connection::open(&path).unwrap();
            assert_eq!(
                conn.query_row("PRAGMA user_version", [], |row| row.get::<_, i64>(0))
                    .unwrap(),
                16
            );
        }
        let status = Persistence::legacy_storage_status(path.to_str().unwrap()).unwrap();
        assert_eq!(
            (
                status.schema_version,
                status.total_sessions,
                status.normalized_rows,
                status.pending_legacy
            ),
            (16, 1, 0, 1)
        );
        assert!(status.issues.is_empty(), "{:?}", status.issues);
        let report = Persistence::normalize_legacy(path.to_str().unwrap(), 10).unwrap();
        assert_eq!(
            (
                report.schema_version_before,
                report.schema_version_after,
                report.batches,
                report.normalized_rows
            ),
            (16, 18, 1, 1)
        );
        let db = Persistence::open(path.to_str().unwrap()).unwrap();
        assert_state_round_trips(&db, &state);
        assert!(db.state_storage_audit().unwrap().issues.is_empty());
        drop(db);
        std::fs::remove_dir_all(directory).unwrap();
    }

    #[test]
    fn v17_normalized_row_without_blob_migrates_directly_to_v18() {
        let directory = backup_test_directory("v17-direct");
        let path = directory.join("v17.db");
        let state = rich_v16_state("v17-session");
        create_v17_database(&path, &state);
        {
            let conn = Connection::open(&path).unwrap();
            conn.execute_batch(
                "ALTER TABLE runtime_sessions ADD COLUMN started_at TEXT NOT NULL \
                 DEFAULT '2025-01-02 03:04:05';",
            )
            .unwrap();
            fill_v16_columns(&conn, &state);
            conn.execute(
                "UPDATE runtime_sessions SET state_json = NULL, turn_count = ?2 WHERE id = ?1",
                params![state.session_id.as_str(), state.dialogue.turn_count as i64],
            )
            .unwrap();
        }
        let db = Persistence::open(path.to_str().unwrap()).unwrap();
        assert_eq!(db.schema_version().unwrap(), 18);
        assert_state_round_trips(&db, &state);
        let started_at: String = db
            .conn
            .query_row(
                "SELECT started_at FROM runtime_sessions WHERE id = ?1",
                [state.session_id.as_str()],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(started_at, "2025-01-02 03:04:05");
        for table in ["session_graphs", "session_semantic"] {
            let rows: i64 = db
                .conn
                .query_row(&format!("SELECT COUNT(*) FROM {table}"), [], |row| {
                    row.get(0)
                })
                .unwrap();
            assert_eq!(rows, 1, "v18 rebuild must preserve {table}");
        }
        let audit = db.state_storage_audit().unwrap();
        assert_eq!((audit.total_sessions, audit.normalized_rows), (1, 1));
        assert!(audit.issues.is_empty(), "{:?}", audit.issues);
        drop(db);
        std::fs::remove_dir_all(directory).unwrap();
    }

    #[test]
    fn v17_pending_row_with_blob_requires_offline_normalization() {
        let directory = backup_test_directory("v17-pending");
        let path = directory.join("v17-pending.db");
        let state = rich_v16_state("v17-pending-session");
        create_v17_database(&path, &state);
        let original_blob: String = Connection::open(&path)
            .unwrap()
            .query_row(
                "SELECT state_json FROM runtime_sessions WHERE id = ?1",
                [state.session_id.as_str()],
                |row| row.get(0),
            )
            .unwrap();
        let error = match Persistence::open(path.to_str().unwrap()) {
            Ok(_) => panic!("pending v17 row must not open"),
            Err(error) => error,
        };
        assert!(matches!(
            error,
            PersistenceError::Migration(db::migrations::MigrationError::LegacyRowsPending {
                count: 1
            })
        ));
        {
            let conn = Connection::open(&path).unwrap();
            assert_eq!(
                conn.query_row("PRAGMA user_version", [], |row| row.get::<_, i64>(0))
                    .unwrap(),
                17
            );
            assert!(db::migrations::has_column(&conn, "runtime_sessions", "state_json").unwrap());
            let blob: String = conn
                .query_row(
                    "SELECT state_json FROM runtime_sessions WHERE id = ?1",
                    [state.session_id.as_str()],
                    |row| row.get(0),
                )
                .unwrap();
            assert_eq!(blob, original_blob);
        }
        let status = Persistence::legacy_storage_status(path.to_str().unwrap()).unwrap();
        assert_eq!(
            (
                status.schema_version,
                status.total_sessions,
                status.normalized_rows,
                status.pending_legacy
            ),
            (17, 1, 0, 1)
        );
        assert!(status.issues.is_empty(), "{:?}", status.issues);
        let report = Persistence::normalize_legacy(path.to_str().unwrap(), 1).unwrap();
        assert_eq!(
            (
                report.schema_version_before,
                report.schema_version_after,
                report.batches,
                report.normalized_rows
            ),
            (17, 18, 1, 1)
        );
        let db = Persistence::open(path.to_str().unwrap()).unwrap();
        assert_state_round_trips(&db, &state);
        let audit = db.state_storage_audit().unwrap();
        assert_eq!((audit.total_sessions, audit.normalized_rows), (1, 1));
        assert!(audit.issues.is_empty(), "{:?}", audit.issues);
        drop(db);
        std::fs::remove_dir_all(directory).unwrap();
    }

    #[test]
    fn v17_corrupt_or_missing_legacy_rows_fail_normalization_fail_closed() {
        let directory = backup_test_directory("v17-fail-closed");
        let state = rich_v16_state("v17-corrupt-session");

        let missing_path = directory.join("missing-blob.db");
        create_v17_database(&missing_path, &state);
        {
            let conn = Connection::open(&missing_path).unwrap();
            conn.execute(
                "UPDATE runtime_sessions SET state_json = NULL WHERE id = ?1",
                [state.session_id.as_str()],
            )
            .unwrap();
        }
        let error = match Persistence::normalize_legacy(missing_path.to_str().unwrap(), 10) {
            Ok(_) => panic!("missing blob with NULL split columns must fail closed"),
            Err(error) => error,
        };
        assert!(
            error.to_string().contains(&state.session_id),
            "error must name the session: {error}"
        );
        {
            let conn = Connection::open(&missing_path).unwrap();
            assert_eq!(
                conn.query_row("PRAGMA user_version", [], |row| row.get::<_, i64>(0))
                    .unwrap(),
                17
            );
            assert!(db::migrations::has_column(&conn, "runtime_sessions", "state_json").unwrap());
            let rows: i64 = conn
                .query_row("SELECT COUNT(*) FROM runtime_sessions", [], |row| {
                    row.get(0)
                })
                .unwrap();
            assert_eq!(rows, 1, "failed normalization must preserve the row");
        }

        let corrupt_path = directory.join("corrupt-blob.db");
        create_v17_database(&corrupt_path, &state);
        {
            let conn = Connection::open(&corrupt_path).unwrap();
            conn.execute(
                "UPDATE runtime_sessions SET state_json = '{broken' WHERE id = ?1",
                [state.session_id.as_str()],
            )
            .unwrap();
        }
        let error = match Persistence::normalize_legacy(corrupt_path.to_str().unwrap(), 10) {
            Ok(_) => panic!("corrupt legacy blob must fail closed"),
            Err(error) => error,
        };
        assert!(
            error.to_string().contains(&state.session_id),
            "error must name the session: {error}"
        );
        {
            let conn = Connection::open(&corrupt_path).unwrap();
            assert_eq!(
                conn.query_row("PRAGMA user_version", [], |row| row.get::<_, i64>(0))
                    .unwrap(),
                17
            );
            let blob: String = conn
                .query_row(
                    "SELECT state_json FROM runtime_sessions WHERE id = ?1",
                    [state.session_id.as_str()],
                    |row| row.get(0),
                )
                .unwrap();
            assert_eq!(blob, "{broken");
        }

        let corrupt_column_path = directory.join("corrupt-column.db");
        create_v17_database(&corrupt_column_path, &state);
        {
            let conn = Connection::open(&corrupt_column_path).unwrap();
            conn.execute(
                "UPDATE runtime_sessions SET dialogue_json = '{broken' WHERE id = ?1",
                [state.session_id.as_str()],
            )
            .unwrap();
        }
        let status =
            Persistence::legacy_storage_status(corrupt_column_path.to_str().unwrap()).unwrap();
        assert_eq!((status.total_sessions, status.pending_legacy), (1, 1));
        assert!(
            status
                .issues
                .iter()
                .any(|issue| issue.contains("dialogue_json is malformed")),
            "dry-run must report the corrupt authoritative column: {:?}",
            status.issues
        );
        let error = match Persistence::normalize_legacy(corrupt_column_path.to_str().unwrap(), 10) {
            Ok(_) => panic!("corrupt authoritative column must fail closed"),
            Err(error) => error,
        };
        assert!(
            error.to_string().contains(&state.session_id),
            "error must name the session: {error}"
        );
        {
            let conn = Connection::open(&corrupt_column_path).unwrap();
            assert_eq!(
                conn.query_row("PRAGMA user_version", [], |row| row.get::<_, i64>(0))
                    .unwrap(),
                17
            );
            let rows: i64 = conn
                .query_row("SELECT COUNT(*) FROM runtime_sessions", [], |row| {
                    row.get(0)
                })
                .unwrap();
            assert_eq!(rows, 1);
        }
        let corrupt_semantic_path = directory.join("corrupt-semantic.db");
        let clean = SystemState {
            session_id: "v17-semantic-corrupt".into(),
            ..Default::default()
        };
        create_v17_database(&corrupt_semantic_path, &clean);
        let corrupt_semantic = qualified_without_counterpoint_state("v17-semantic-corrupt");
        let corrupt_blob = serde_json::to_string(&corrupt_semantic).unwrap();
        {
            let conn = Connection::open(&corrupt_semantic_path).unwrap();
            conn.execute("DELETE FROM session_graphs", []).unwrap();
            conn.execute("DELETE FROM session_semantic", []).unwrap();
            conn.execute(
                "UPDATE runtime_sessions SET state_json = ?1 WHERE id = ?2",
                params![corrupt_blob, "v17-semantic-corrupt"],
            )
            .unwrap();
        }
        let error = match Persistence::normalize_legacy(corrupt_semantic_path.to_str().unwrap(), 10)
        {
            Ok(_) => panic!("semantically invalid legacy state must fail closed"),
            Err(error) => error,
        };
        assert!(
            error.to_string().contains("v17-semantic-corrupt"),
            "error must name the session: {error}"
        );
        assert!(
            error
                .to_string()
                .contains("qualified without a curated counterpoint"),
            "error must explain the semantic violation: {error}"
        );
        {
            let conn = Connection::open(&corrupt_semantic_path).unwrap();
            assert_eq!(
                conn.query_row("PRAGMA user_version", [], |row| row.get::<_, i64>(0))
                    .unwrap(),
                17
            );
            let blob: String = conn
                .query_row(
                    "SELECT state_json FROM runtime_sessions WHERE id = 'v17-semantic-corrupt'",
                    [],
                    |row| row.get(0),
                )
                .unwrap();
            assert_eq!(blob, corrupt_blob);
        }
        std::fs::remove_dir_all(directory).unwrap();
    }

    #[test]
    fn legacy_schema_version_table_and_foreign_keys_survive_normalization() {
        let directory = backup_test_directory("v9-schema-version");
        let path = directory.join("v9.db");
        let state = rich_v16_state("legacy-v9");
        {
            let conn = Connection::open(&path).unwrap();
            conn.execute_batch(
                "PRAGMA foreign_keys = ON;
                 CREATE TABLE schema_version (
                     version INTEGER PRIMARY KEY,
                     applied_at TEXT NOT NULL DEFAULT (datetime('now')),
                     description TEXT NOT NULL
                 );
                 INSERT INTO schema_version (version, description)
                     VALUES (1, 'initial schema'), (2, 'legacy production schema');
                 CREATE TABLE runtime_sessions (
                     id TEXT PRIMARY KEY,
                     started_at TEXT NOT NULL DEFAULT (datetime('now')),
                     last_active TEXT NOT NULL DEFAULT (datetime('now')),
                     state_json TEXT NOT NULL DEFAULT '{}',
                     turn_count INTEGER NOT NULL DEFAULT 0
                 );
                 CREATE TABLE session_graphs (
                     session_id TEXT PRIMARY KEY,
                     atoms_json TEXT NOT NULL,
                     edges_json TEXT NOT NULL,
                     FOREIGN KEY (session_id) REFERENCES runtime_sessions(id) ON DELETE CASCADE
                 );
                 CREATE TABLE session_semantic (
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
                     FOREIGN KEY (session_id) REFERENCES runtime_sessions(id) ON DELETE CASCADE
                 );
                 PRAGMA user_version = 9;",
            )
            .unwrap();
            conn.execute(
                "INSERT INTO runtime_sessions (id, started_at, state_json, turn_count)
                 VALUES (?1, '2023-04-05 06:07:08', ?2, ?3)",
                params![
                    state.session_id.as_str(),
                    serde_json::to_string(&state).unwrap(),
                    state.dialogue.turn_count as i64
                ],
            )
            .unwrap();
        }
        let error = match Persistence::open(path.to_str().unwrap()) {
            Ok(_) => panic!("legacy v9 rows must not open into v18"),
            Err(error) => error,
        };
        assert!(matches!(
            error,
            PersistenceError::Migration(db::migrations::MigrationError::LegacyRowsPending {
                count: 1
            })
        ));
        {
            let conn = Connection::open(&path).unwrap();
            assert_eq!(
                conn.query_row("PRAGMA user_version", [], |row| row.get::<_, i64>(0))
                    .unwrap(),
                9
            );
            assert!(
                !db::migrations::has_column(&conn, "runtime_sessions", "dialogue_json").unwrap()
            );
            let versions: i64 = conn
                .query_row("SELECT COUNT(*) FROM schema_version", [], |row| row.get(0))
                .unwrap();
            assert_eq!(versions, 2);
        }
        Persistence::normalize_legacy(path.to_str().unwrap(), 1).unwrap();
        let repeat = Persistence::normalize_legacy(path.to_str().unwrap(), 1).unwrap();
        assert_eq!(
            (repeat.schema_version_before, repeat.schema_version_after),
            (18, 18)
        );
        let db = Persistence::open(path.to_str().unwrap()).unwrap();
        assert_eq!(db.schema_version().unwrap(), 18);
        assert_state_round_trips(&db, &state);
        let started_at: String = db
            .conn
            .query_row(
                "SELECT started_at FROM runtime_sessions WHERE id = ?1",
                [state.session_id.as_str()],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(started_at, "2023-04-05 06:07:08");
        let legacy_versions: i64 = db
            .conn
            .query_row("SELECT COUNT(*) FROM schema_version", [], |row| row.get(0))
            .unwrap();
        assert_eq!(
            legacy_versions, 2,
            "legacy schema_version table must stay untouched"
        );
        assert_eq!(
            db.conn
                .query_row("PRAGMA quick_check", [], |row| row.get::<_, String>(0))
                .unwrap(),
            "ok"
        );
        assert_eq!(
            db.conn
                .query_row("SELECT COUNT(*) FROM pragma_foreign_key_check", [], |row| {
                    row.get::<_, i64>(0)
                })
                .unwrap(),
            0
        );
        drop(db);
        std::fs::remove_dir_all(directory).unwrap();
    }

    #[test]
    fn normalize_legacy_commits_completed_batches_and_resumes_after_failure() {
        let directory = backup_test_directory("resume-batches");
        let path = directory.join("resume.db");
        let state_a = rich_v16_state("a-good");
        create_v17_database(&path, &state_a);
        let state_b = rich_v16_state("b-bad");
        {
            let conn = Connection::open(&path).unwrap();
            conn.execute(
                "INSERT INTO runtime_sessions (id, state_json, turn_count) VALUES (?1, ?2, ?3)",
                params![state_b.session_id.as_str(), "{broken", 0_i64],
            )
            .unwrap();
        }
        let error = match Persistence::normalize_legacy(path.to_str().unwrap(), 1) {
            Ok(_) => panic!("the corrupt row must fail the second batch"),
            Err(error) => error,
        };
        assert!(
            error.to_string().contains(&state_b.session_id),
            "error must name the failing session: {error}"
        );
        {
            let conn = Connection::open(&path).unwrap();
            assert_eq!(
                conn.query_row("PRAGMA user_version", [], |row| row.get::<_, i64>(0))
                    .unwrap(),
                17,
                "completed batches stay on v17 until every row is normalized"
            );
            let good_blob: Option<String> = conn
                .query_row(
                    "SELECT state_json FROM runtime_sessions WHERE id = ?1",
                    [state_a.session_id.as_str()],
                    |row| row.get(0),
                )
                .unwrap();
            assert!(
                good_blob.is_none(),
                "the completed first batch must clear its blob"
            );
            let good_columns: i64 = conn
                .query_row(
                    "SELECT COUNT(*) FROM runtime_sessions
                     WHERE id = ?1 AND dialogue_json IS NOT NULL
                       AND last_turn_decision_json IS NOT NULL
                       AND governance_log_json IS NOT NULL",
                    [state_a.session_id.as_str()],
                    |row| row.get(0),
                )
                .unwrap();
            assert_eq!(good_columns, 1);
            let bad_blob: String = conn
                .query_row(
                    "SELECT state_json FROM runtime_sessions WHERE id = ?1",
                    [state_b.session_id.as_str()],
                    |row| row.get(0),
                )
                .unwrap();
            assert_eq!(bad_blob, "{broken");
        }
        let status = Persistence::legacy_storage_status(path.to_str().unwrap()).unwrap();
        assert_eq!(
            (
                status.schema_version,
                status.total_sessions,
                status.normalized_rows,
                status.pending_legacy
            ),
            (17, 2, 1, 1)
        );
        {
            let conn = Connection::open(&path).unwrap();
            conn.execute(
                "UPDATE runtime_sessions SET state_json = ?2 WHERE id = ?1",
                params![
                    state_b.session_id.as_str(),
                    serde_json::to_string(&state_b).unwrap()
                ],
            )
            .unwrap();
        }
        let report = Persistence::normalize_legacy(path.to_str().unwrap(), 1).unwrap();
        assert_eq!(
            (
                report.schema_version_before,
                report.schema_version_after,
                report.total_sessions,
                report.normalized_rows,
                report.pending_before,
                report.pending_after,
                report.batches
            ),
            (17, 18, 2, 2, 1, 0, 1)
        );
        let db = Persistence::open(path.to_str().unwrap()).unwrap();
        assert_state_round_trips(&db, &state_a);
        assert_state_round_trips(&db, &state_b);
        let audit = db.state_storage_audit().unwrap();
        assert_eq!((audit.total_sessions, audit.normalized_rows), (2, 2));
        assert!(audit.issues.is_empty(), "{:?}", audit.issues);
        drop(db);
        std::fs::remove_dir_all(directory).unwrap();
    }

    #[test]
    fn thesis_state_roundtrips_exactly() {
        let db = Persistence::open_memory().unwrap();
        let packs = qxfx0_semantic::active_pack_set();
        let (digest, metadata) = packs.overlay_theses().iter().next().unwrap();
        let fact = packs.facts().get(&metadata.authority_fact_id).unwrap();
        let mut thesis = fact.canonical_thesis().unwrap();
        thesis.id = qxfx0_types::ThesisId::try_new(metadata.thesis_id.clone()).unwrap();
        let lifecycle = qxfx0_types::ThesisLifecycle::draft(thesis).unwrap();
        let mut state = SystemState {
            session_id: "thesis-roundtrip".into(),
            ..Default::default()
        };
        state.semantic.thesis_state.pack_fingerprint = packs.fingerprint().into();
        state
            .semantic
            .thesis_state
            .projected_digests
            .insert(*digest);
        state
            .semantic
            .thesis_state
            .lifecycles
            .insert(lifecycle.thesis_id.clone(), lifecycle);
        db.save_state(&state.session_id, &state).unwrap();
        let loaded = db.load_state(&state.session_id).unwrap().unwrap();
        assert_eq!(loaded.semantic.thesis_state, state.semantic.thesis_state);
    }

    #[test]
    fn test_open_memory() {
        let db = Persistence::open_memory();
        assert!(db.is_ok());
    }

    #[test]
    fn file_connections_configure_five_second_busy_timeout() {
        let directory = backup_test_directory("busy-timeout");
        let path = directory.join("state.db");
        let db = Persistence::open(path.to_str().unwrap()).unwrap();
        let timeout_ms: i64 = db
            .conn
            .query_row("PRAGMA busy_timeout", [], |row| row.get(0))
            .unwrap();
        assert_eq!(timeout_ms, 5_000);
        drop(db);
        std::fs::remove_dir_all(directory).unwrap();
    }

    #[test]
    fn concurrent_writer_lock_failure_is_diagnosable() {
        let directory = backup_test_directory("writer-contention");
        let path = directory.join("state.db");
        let lock_holder = Persistence::open(path.to_str().unwrap()).unwrap();
        lock_holder.conn.execute_batch("BEGIN IMMEDIATE").unwrap();

        let barrier = Arc::new(Barrier::new(2));
        let worker_barrier = Arc::clone(&barrier);
        let worker_path = path.clone();
        let worker = std::thread::spawn(move || {
            let writer = Persistence::open(worker_path.to_str().unwrap()).unwrap();
            // Keep this contention test fast and deterministic. The configured
            // production timeout is asserted independently above.
            writer.conn.busy_timeout(Duration::ZERO).unwrap();
            let state = SystemState {
                session_id: "contended".into(),
                ..SystemState::default()
            };
            worker_barrier.wait();
            writer.save_state("contended", &state)
        });

        barrier.wait();
        let error = worker.join().unwrap().unwrap_err();
        assert!(matches!(
            error,
            PersistenceError::SQLite(rusqlite::Error::SqliteFailure(
                rusqlite::ffi::Error {
                    code: rusqlite::ErrorCode::DatabaseBusy | rusqlite::ErrorCode::DatabaseLocked,
                    ..
                },
                _
            ))
        ));

        lock_holder.conn.execute_batch("ROLLBACK").unwrap();
        drop(lock_holder);
        std::fs::remove_dir_all(directory).unwrap();
    }

    #[test]
    fn operations_schema_marker_matches_current_schema_version() {
        const PREFIX: &str = "<!-- qxfx0-current-schema-version: ";
        let operations = include_str!("../../ops/README.md");
        let marker = operations
            .lines()
            .find_map(|line| line.strip_prefix(PREFIX)?.strip_suffix(" -->"))
            .expect("ops README must contain the structured schema-version marker");
        assert_eq!(
            marker.parse::<i64>().unwrap(),
            db::migrations::CURRENT_SCHEMA_VERSION
        );
    }

    fn backup_test_directory(label: &str) -> std::path::PathBuf {
        static TEST_SEQUENCE: AtomicU64 = AtomicU64::new(0);
        let sequence = TEST_SEQUENCE.fetch_add(1, Ordering::Relaxed);
        let directory = std::env::temp_dir().join(format!(
            "qxfx0-backup-{label}-{}-{sequence}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&directory);
        std::fs::create_dir(&directory).unwrap();
        directory
    }

    fn partial_backups(directory: &Path) -> Vec<std::path::PathBuf> {
        std::fs::read_dir(directory)
            .unwrap()
            .map(|entry| entry.unwrap().path())
            .filter(|path| {
                path.file_name()
                    .unwrap()
                    .to_string_lossy()
                    .contains(".partial-")
            })
            .collect()
    }

    #[test]
    fn online_backup_is_consistent_durable_and_leaves_no_partial() {
        let directory = backup_test_directory("success");
        let source = directory.join("source.db");
        let destination = directory.join("backup.db");

        let db = Persistence::open(source.to_str().unwrap()).unwrap();
        let state = SystemState {
            session_id: "backup-session".into(),
            dialogue: DialogueState {
                turn_count: 3,
                history: vec!["one".into(), "two".into(), "three".into()],
                ..DialogueState::default()
            },
            ..SystemState::default()
        };
        db.save_state("backup-session", &state).unwrap();

        Persistence::backup_database(source.to_str().unwrap(), destination.to_str().unwrap())
            .unwrap();
        assert!(destination.is_file());
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(
                std::fs::metadata(&destination)
                    .unwrap()
                    .permissions()
                    .mode()
                    & 0o777,
                0o600,
                "a backup carries the same session data and must be owner-only"
            );
        }
        assert!(partial_backups(&directory).is_empty());

        let backup = Persistence::open(destination.to_str().unwrap()).unwrap();
        let restored = backup.load_state("backup-session").unwrap().unwrap();
        assert_eq!(restored.dialogue.turn_count, 3);
        assert_eq!(restored.dialogue.history.len(), 3);
        assert!(backup.health_check().unwrap().is_empty());

        drop(backup);
        drop(db);
        std::fs::remove_dir_all(directory).unwrap();
    }

    #[test]
    fn failed_backup_cleans_partial_and_preserves_existing_destination() {
        let directory = backup_test_directory("failure");
        let invalid_source = directory.join("invalid.db");
        let destination = directory.join("backup.db");
        std::fs::write(&invalid_source, b"not a SQLite database").unwrap();

        let error = Persistence::backup_database(
            invalid_source.to_str().unwrap(),
            destination.to_str().unwrap(),
        )
        .unwrap_err();
        assert!(matches!(error, PersistenceError::Backup(_)));
        assert!(!destination.exists());
        assert!(partial_backups(&directory).is_empty());

        let original_backup = b"previous valid backup";
        std::fs::write(&destination, original_backup).unwrap();
        let error = Persistence::backup_database(
            invalid_source.to_str().unwrap(),
            destination.to_str().unwrap(),
        )
        .unwrap_err();
        assert!(
            matches!(error, PersistenceError::Backup(message) if message.contains("already exists"))
        );
        assert_eq!(std::fs::read(&destination).unwrap(), original_backup);
        assert!(partial_backups(&directory).is_empty());

        std::fs::remove_dir_all(directory).unwrap();
    }

    #[test]
    fn test_save_and_load() {
        let db = Persistence::open_memory().unwrap();
        let state = SystemState {
            session_id: "test".into(),
            dialogue: DialogueState {
                turn_count: 3,
                history: vec!["привет".into(), "что такое свобода?".into()],
                ..Default::default()
            },
            ..Default::default()
        };

        db.save_state("test", &state).unwrap();
        let loaded = db.load_state("test").unwrap();
        assert!(loaded.is_some());
        let loaded = loaded.unwrap();
        assert_eq!(loaded.session_id, "test");
        assert_eq!(loaded.dialogue.turn_count, 3);
        assert_eq!(loaded.dialogue.history.len(), 2);
    }

    #[test]
    fn provisional_atoms_survive_the_normalized_load_path() {
        let db = Persistence::open_memory().unwrap();
        let mut state = SystemState {
            session_id: "provisional-roundtrip".into(),
            ..Default::default()
        };
        state.dialogue.turn_count = 3;
        state.semantic.provisional_atoms.insert(
            "ксеномодус".into(),
            qxfx0_types::atom::AtomProvisionalMeta {
                occurrences: 2,
                first_turn: 1,
                last_turn: 3,
            },
        );

        db.save_state(&state.session_id, &state).unwrap();
        let loaded = db.load_state(&state.session_id).unwrap().unwrap();
        assert_eq!(
            loaded.semantic.provisional_atoms, state.semantic.provisional_atoms,
            "ADR-0045 C1 candidates must survive a fresh process"
        );
        assert_eq!(loaded.dialogue.turn_count, 3);
        assert!(loaded.validate().is_empty());
    }

    #[test]
    fn stance_provenance_round_trips_in_normalized_state() {
        let db = Persistence::open_memory().unwrap();
        let mut state = SystemState {
            session_id: "stance".into(),
            ..SystemState::default()
        };
        state
            .semantic
            .stance_provenance
            .record(qxfx0_types::stance::StanceObservation {
                turn: 1,
                topic: qxfx0_types::stance::StanceTopic::new("свобода").unwrap(),
                polarity: qxfx0_types::stance::StancePolarity::Affirmed,
                source: qxfx0_types::stance::StanceSource::SystemDecision,
            });
        db.save_state("stance", &state).unwrap();
        let replayed = db.load_state("stance").unwrap().unwrap();
        assert_eq!(
            replayed.semantic.stance_provenance,
            state.semantic.stance_provenance
        );
        assert_eq!(replayed.semantic.stance_provenance.version(), 1);
    }

    #[test]
    fn fact_grounded_perspective_round_trips_and_replay_is_idempotent() {
        let db = Persistence::open_memory().unwrap();
        let packs = qxfx0_semantic::active_pack_set();
        let thesis = FactId::try_new("fact.freedom_choice").unwrap();
        let claims = vec![(ClaimRole::Thesis, thesis)];
        let (perspective, first_update) =
            integrate_curated_claims(&Default::default(), 1, &claims, packs.facts()).unwrap();
        assert_eq!(first_update.episodes_added, 1);
        let (replayed, second_update) =
            integrate_curated_claims(&perspective, 2, &claims, packs.facts()).unwrap();
        assert_eq!(replayed, perspective);
        assert_eq!(second_update.episodes_added, 0);

        let mut state = SystemState {
            session_id: "fact-grounded-roundtrip".into(),
            ..Default::default()
        };
        state.semantic.pack_set_fingerprint = packs.fingerprint().into();
        state.semantic.perspective = perspective;
        db.save_state(&state.session_id, &state).unwrap();
        let loaded = db.load_state(&state.session_id).unwrap().unwrap();
        assert_eq!(loaded.semantic.pack_set_fingerprint, packs.fingerprint());
        assert_eq!(loaded.semantic.perspective, state.semantic.perspective);
    }

    #[test]
    fn non_empty_perspective_without_fingerprint_is_rejected_on_save() {
        let db = Persistence::open_memory().unwrap();
        let mut state = qualified_without_counterpoint_state("missing-pack-identity");
        state
            .semantic
            .perspective
            .opinions
            .get_mut(&ConceptId("concept.свобода".into()))
            .unwrap()
            .polarity = BeliefPolarity::Affirmed;
        state.semantic.pack_set_fingerprint.clear();
        let error = db
            .save_state(&state.session_id, &state)
            .unwrap_err()
            .to_string();
        assert!(
            error.contains("non-empty Perspective has no knowledge-pack fingerprint"),
            "{error}"
        );
    }

    #[test]
    fn well_formed_but_semantically_corrupt_normalized_json_fails_closed() {
        let db = Persistence::open_memory().unwrap();

        let normalized_id = "corrupt-normalized-perspective";
        let clean = SystemState {
            session_id: normalized_id.into(),
            ..Default::default()
        };
        db.save_state(normalized_id, &clean).unwrap();
        let corrupt_normalized = qualified_without_counterpoint_state(normalized_id);
        db.conn
            .execute(
                "UPDATE session_semantic SET perspective_json = ?1, pack_set_fingerprint = ?2
                 WHERE session_id = ?3",
                params![
                    serde_json::to_string(&corrupt_normalized.semantic.perspective).unwrap(),
                    corrupt_normalized.semantic.pack_set_fingerprint,
                    normalized_id
                ],
            )
            .unwrap();
        let error = db.load_state(normalized_id).unwrap_err().to_string();
        assert!(
            error.contains("qualified without a curated counterpoint"),
            "{error}"
        );
    }

    #[test]
    fn forged_fact_and_corrupt_perspective_json_fail_closed() {
        let db = Persistence::open_memory().unwrap();
        let topic = ConceptId("concept.свобода".into());
        let forged = FactId::try_new("fact.user-forged").unwrap();
        let mut state = SystemState {
            session_id: "forged-perspective".into(),
            ..Default::default()
        };
        state.semantic.pack_set_fingerprint =
            qxfx0_semantic::active_pack_set().fingerprint().into();
        state.semantic.perspective.opinions.insert(
            topic.clone(),
            OpinionCore {
                topic,
                primary_fact: forged.clone(),
                polarity: BeliefPolarity::Affirmed,
                grounding_facts: BTreeSet::from([forged]),
                confidence_basis_points: 1_000,
                revision_seq: 1,
            },
        );
        let error = db
            .save_state(&state.session_id, &state)
            .unwrap_err()
            .to_string();
        assert!(error.contains("invalid authority"), "{error}");

        let clean = SystemState {
            session_id: "corrupt-perspective".into(),
            ..Default::default()
        };
        db.save_state(&clean.session_id, &clean).unwrap();
        db.conn
            .execute(
                "UPDATE session_semantic SET perspective_json = ?1 WHERE session_id = ?2",
                params!["{not-json}", clean.session_id],
            )
            .unwrap();
        let error = db.load_state(&clean.session_id).unwrap_err().to_string();
        assert!(error.contains("Serialization error"), "{error}");
    }

    #[test]
    fn legacy_null_stance_provenance_loads_as_empty_v1() {
        let db = Persistence::open_memory().unwrap();
        let state = SystemState {
            session_id: "legacy-null-stance".into(),
            ..SystemState::default()
        };
        db.save_state("legacy-null-stance", &state).unwrap();
        db.conn
            .execute(
                "UPDATE session_semantic SET stance_provenance_json = NULL WHERE session_id = ?1",
                params!["legacy-null-stance"],
            )
            .unwrap();

        let loaded = db.load_state("legacy-null-stance").unwrap().unwrap();
        assert!(loaded.semantic.stance_provenance.is_empty());
        assert_eq!(loaded.semantic.stance_provenance.version(), 1);
    }

    #[test]
    fn test_legacy_essence_floor_normalizes_and_replays_without_implicit_migration() {
        let directory = backup_test_directory("legacy-essence");
        let path = directory.join("legacy-essence.db");
        let state = SystemState {
            session_id: "legacy-essence".into(),
            dialogue: DialogueState {
                turn_count: 2,
                ..Default::default()
            },
            semantic: SemanticState {
                essence: EssenceState {
                    witnesses: vec![
                        EssenceWitness {
                            turn: 1,
                            mode: "Define".into(),
                            statement: "свобода".into(),
                            salience_driver: "fixture".into(),
                            reconcile_rule: "RuleFormalAdvantage".into(),
                            agreement: "DivergeMultiple".into(),
                            divergence: 0.5,
                            conatus_scalar: 12.0,
                        },
                        EssenceWitness {
                            turn: 2,
                            mode: "Define".into(),
                            statement: "ответственность".into(),
                            salience_driver: "fixture".into(),
                            reconcile_rule: "RuleAgreement".into(),
                            agreement: "Agree".into(),
                            divergence: 0.0,
                            conatus_scalar: 11.0,
                        },
                    ],
                    angst: 0.95,
                    trajectory_committed: true,
                    conatus_floor: 11.0,
                    capacity: 32,
                    commitment: Some(EssenceCommitment {
                        mode: CommitmentMode::Contemplative,
                        trigger: CommitmentTrigger::TriggerAngstThreshold,
                        committed_at: 2,
                        witness_hash: "sha256:legacy-fixture".into(),
                    }),
                    reset_events: Vec::new(),
                },
                ..Default::default()
            },
            ..Default::default()
        };
        create_v15_database(&path, &state);

        let mut legacy_json = serde_json::to_value(&state).unwrap();
        let legacy_essence = legacy_json["semantic"]["essence"]
            .as_object_mut()
            .expect("serialized state must contain essence object");
        for field in ["conatus_floor", "capacity", "commitment", "reset_events"] {
            legacy_essence.remove(field);
        }
        let legacy_json = serde_json::to_string(&legacy_json).unwrap();
        {
            let conn = Connection::open(&path).unwrap();
            // State-only legacy row: normalization must restore the missing
            // normalized child rows from the blob before the v18 rebuild.
            conn.execute("DELETE FROM session_graphs", []).unwrap();
            conn.execute("DELETE FROM session_semantic", []).unwrap();
            conn.execute(
                "UPDATE runtime_sessions SET state_json = ?1 WHERE id = 'legacy-essence'",
                params![legacy_json],
            )
            .unwrap();
        }
        let report = Persistence::normalize_legacy(path.to_str().unwrap(), 10).unwrap();
        assert_eq!(
            (report.schema_version_before, report.schema_version_after),
            (15, 18)
        );

        let db = Persistence::open(path.to_str().unwrap()).unwrap();
        assert_eq!(db.schema_version().unwrap(), 18);
        let persisted_columns = || -> (String, String, String, String, String) {
            db.conn
                .query_row(
                    "SELECT r.dialogue_json, r.last_turn_decision_json, r.governance_log_json,
                            s.essence_json, s.perspective_json
                     FROM runtime_sessions r
                     JOIN session_semantic s ON s.session_id = r.id
                     WHERE r.id = 'legacy-essence'",
                    [],
                    |row| {
                        Ok((
                            row.get(0)?,
                            row.get(1)?,
                            row.get(2)?,
                            row.get(3)?,
                            row.get(4)?,
                        ))
                    },
                )
                .unwrap()
        };
        let stored_before_load = persisted_columns();
        let mut loaded = db.load_state("legacy-essence").unwrap().unwrap();
        let stored_after_load = persisted_columns();
        assert_eq!(stored_after_load, stored_before_load);
        assert_eq!(loaded.semantic.essence.conatus_floor, f64::MAX);
        assert_eq!(loaded.semantic.essence.capacity, 0);
        assert!(loaded.semantic.essence.commitment.is_none());
        assert!(loaded.semantic.essence.reset_events.is_empty());

        let event = collapse_essence(3, &mut loaded.semantic.essence);
        assert_eq!(event.turn, 3);
        assert_eq!(event.previous_angst, 0.95);
        assert_eq!(event.previous_witness_count, 2);
        assert_eq!(loaded.semantic.essence.conatus_floor, f64::MAX);
        assert!(!loaded.semantic.essence.trajectory_committed);
        assert!(loaded.semantic.essence.commitment.is_none());
        assert!(loaded.semantic.essence.witnesses.is_empty());

        db.save_state("legacy-essence", &loaded).unwrap();
        let replayed = db.load_state("legacy-essence").unwrap().unwrap();
        assert_eq!(replayed.semantic.essence.conatus_floor, f64::MAX);
        assert!(replayed.semantic.essence.witnesses.is_empty());
        assert!(replayed.semantic.essence.commitment.is_none());
        assert_eq!(replayed.semantic.essence.reset_events.len(), 1);
        assert_eq!(replayed.semantic.essence.reset_events[0].turn, 3);
        assert_eq!(
            replayed.semantic.essence.reset_events[0].previous_witness_count,
            2
        );
        drop(db);
        std::fs::remove_dir_all(directory).unwrap();
    }

    #[test]
    fn test_load_nonexistent() {
        let db = Persistence::open_memory().unwrap();
        let result = db.load_state("nonexistent").unwrap();
        assert!(result.is_none());
    }

    #[test]
    fn test_list_sessions() {
        let db = Persistence::open_memory().unwrap();
        let state1 = SystemState {
            session_id: "s1".into(),
            ..SystemState::default()
        };
        let state2 = SystemState {
            session_id: "s2".into(),
            ..SystemState::default()
        };
        db.save_state("s1", &state1).unwrap();
        db.save_state("s2", &state2).unwrap();
        let sessions = db.list_sessions().unwrap();
        assert_eq!(sessions.len(), 2);
    }

    #[test]
    fn test_delete_session() {
        let db = Persistence::open_memory().unwrap();
        let state = SystemState {
            session_id: "s1".into(),
            ..SystemState::default()
        };
        db.save_state("s1", &state).unwrap();
        db.delete_session("s1").unwrap();
        assert!(db.load_state("s1").unwrap().is_none());
        let graph_rows: i64 = db
            .conn
            .query_row(
                "SELECT COUNT(*) FROM session_graphs WHERE session_id = 's1'",
                [],
                |row| row.get(0),
            )
            .unwrap();
        let semantic_rows: i64 = db
            .conn
            .query_row(
                "SELECT COUNT(*) FROM session_semantic WHERE session_id = 's1'",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!((graph_rows, semantic_rows), (0, 0));
    }

    #[test]
    fn test_migrates_legacy_main_schema_without_touching_schema_version() {
        let directory = backup_test_directory("legacy-main-schema");
        let path = directory.join("legacy.db");
        let legacy = SystemState {
            session_id: "legacy".into(),
            dialogue: DialogueState {
                turn_count: 2,
                ..Default::default()
            },
            ..Default::default()
        };
        {
            let conn = Connection::open(&path).unwrap();
            conn.execute_batch(
                r#"
                CREATE TABLE schema_version (
                    version INTEGER PRIMARY KEY,
                    applied_at TEXT NOT NULL DEFAULT (datetime('now')),
                    description TEXT NOT NULL
                );
                INSERT INTO schema_version (version, description)
                    VALUES (1, 'initial schema'), (2, 'rename state_revision to turn_count');
                CREATE TABLE runtime_sessions (
                    id TEXT PRIMARY KEY,
                    started_at TEXT NOT NULL DEFAULT (datetime('now')),
                    last_active TEXT NOT NULL DEFAULT (datetime('now')),
                    state_json TEXT NOT NULL DEFAULT '{}',
                    turn_count INTEGER NOT NULL DEFAULT 0
                );
                "#,
            )
            .unwrap();
            conn.execute(
                "INSERT INTO runtime_sessions (id, state_json, turn_count) VALUES (?1, ?2, ?3)",
                params!["legacy", serde_json::to_string(&legacy).unwrap(), 2],
            )
            .unwrap();
        }

        {
            let mut conn = Connection::open(&path).unwrap();
            let error = db::migrations::apply_migrations(&mut conn).unwrap_err();
            assert!(
                matches!(
                    error,
                    db::migrations::MigrationError::LegacyRowsPending { count: 1 }
                ),
                "unexpected migration error: {error}"
            );
            let display = error.to_string();
            assert!(display.contains("backup"), "{display}");
            assert!(display.contains("storage normalize-legacy"), "{display}");
            assert_eq!(
                conn.query_row("PRAGMA user_version", [], |row| row.get::<_, i64>(0))
                    .unwrap(),
                0,
                "pending preflight must roll back user_version"
            );
            assert!(
                !db::migrations::has_column(&conn, "runtime_sessions", "dialogue_json").unwrap(),
                "pending preflight must roll back split columns"
            );
            let legacy_versions: i64 = conn
                .query_row("SELECT COUNT(*) FROM schema_version", [], |row| row.get(0))
                .unwrap();
            assert_eq!(legacy_versions, 2);
        }

        let status = Persistence::legacy_storage_status(path.to_str().unwrap()).unwrap();
        assert_eq!(
            status,
            LegacyStorageStatus {
                schema_version: 0,
                total_sessions: 1,
                normalized_rows: 0,
                pending_legacy: 1,
                issues: Vec::new(),
            }
        );

        let report = Persistence::normalize_legacy(path.to_str().unwrap(), 10).unwrap();
        assert_eq!(
            (
                report.schema_version_before,
                report.schema_version_after,
                report.total_sessions,
                report.normalized_rows,
                report.pending_before,
                report.pending_after,
                report.batches
            ),
            (0, 18, 1, 1, 1, 0, 1)
        );

        let db = Persistence::open(path.to_str().unwrap()).unwrap();
        assert_eq!(db.schema_version().unwrap(), 18);
        let loaded = db.load_state("legacy").unwrap().unwrap();
        assert_eq!(loaded.session_id, "legacy");
        assert_eq!(loaded.dialogue.turn_count, 2);
        let started_at: String = db
            .conn
            .query_row(
                "SELECT started_at FROM runtime_sessions WHERE id = 'legacy'",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert!(
            !started_at.is_empty(),
            "v18 rebuild must preserve started_at"
        );
        let legacy_versions: i64 = db
            .conn
            .query_row("SELECT COUNT(*) FROM schema_version", [], |row| row.get(0))
            .unwrap();
        assert_eq!(legacy_versions, 2);
        assert!(!db::migrations::has_column(&db.conn, "runtime_sessions", "state_json").unwrap());
        drop(db);
        std::fs::remove_dir_all(directory).unwrap();
    }

    #[test]
    fn newer_schema_version_fails_closed_instead_of_opening() {
        let path =
            std::env::temp_dir().join(format!("qxfx0-newer-schema-{}.db", std::process::id()));
        let _ = std::fs::remove_file(&path);
        // Create a current-version database, then simulate a newer build
        // having written it by bumping user_version past what this binary
        // understands.
        {
            let persistence = Persistence::open(path.to_str().unwrap()).unwrap();
            persistence
                .save_state(
                    "newer",
                    &SystemState {
                        session_id: "newer".into(),
                        ..SystemState::default()
                    },
                )
                .unwrap();
        }
        {
            let conn = Connection::open(&path).unwrap();
            conn.pragma_update(
                None,
                "user_version",
                db::migrations::CURRENT_SCHEMA_VERSION + 1,
            )
            .unwrap();
        }
        let error = match Persistence::open(path.to_str().unwrap()) {
            Ok(_) => panic!("a newer schema must fail closed at open"),
            Err(error) => error,
        };
        assert!(
            matches!(
                &error,
                PersistenceError::Migration(db::migrations::MigrationError::NewerSchema(version))
                    if *version == db::migrations::CURRENT_SCHEMA_VERSION + 1
            ),
            "a newer schema must fail closed at open, got: {error}"
        );
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn test_migrates_file_backed_legacy_copy() {
        let directory = backup_test_directory("file-legacy-copy");
        let path = directory.join("legacy.db");
        let state = SystemState {
            session_id: "file-legacy".into(),
            dialogue: DialogueState {
                turn_count: 4,
                ..DialogueState::default()
            },
            ..SystemState::default()
        };
        {
            let conn = Connection::open(&path).unwrap();
            conn.execute_batch(
                r#"
                CREATE TABLE schema_version (
                    version INTEGER PRIMARY KEY,
                    applied_at TEXT NOT NULL DEFAULT (datetime('now')),
                    description TEXT NOT NULL
                );
                INSERT INTO schema_version (version, description)
                    VALUES (1, 'initial schema'), (2, 'legacy production schema');
                CREATE TABLE runtime_sessions (
                    id TEXT PRIMARY KEY,
                    started_at TEXT NOT NULL DEFAULT (datetime('now')),
                    last_active TEXT NOT NULL DEFAULT (datetime('now')),
                    state_json TEXT NOT NULL DEFAULT '{}',
                    turn_count INTEGER NOT NULL DEFAULT 0
                );
                "#,
            )
            .unwrap();
            conn.execute(
                "INSERT INTO runtime_sessions (id, state_json, turn_count) VALUES (?1, ?2, 4)",
                params!["file-legacy", serde_json::to_string(&state).unwrap()],
            )
            .unwrap();
        }

        let open_error = match Persistence::open(path.to_str().unwrap()) {
            Ok(_) => panic!("legacy rows must require offline normalization before v18"),
            Err(error) => error,
        };
        assert!(matches!(
            open_error,
            PersistenceError::Migration(db::migrations::MigrationError::LegacyRowsPending {
                count: 1
            })
        ));
        {
            let conn = Connection::open(&path).unwrap();
            assert_eq!(
                conn.query_row("PRAGMA user_version", [], |row| row.get::<_, i64>(0))
                    .unwrap(),
                0
            );
            assert!(db::migrations::has_column(&conn, "runtime_sessions", "state_json").unwrap());
            let legacy_versions: i64 = conn
                .query_row("SELECT COUNT(*) FROM schema_version", [], |row| row.get(0))
                .unwrap();
            assert_eq!(legacy_versions, 2);
        }

        Persistence::normalize_legacy(path.to_str().unwrap(), 10).unwrap();
        let db = Persistence::open(path.to_str().unwrap()).unwrap();
        assert_eq!(db.schema_version().unwrap(), 18);
        assert!(!db::migrations::has_column(&db.conn, "runtime_sessions", "state_json").unwrap());
        let loaded = db.load_state("file-legacy").unwrap().unwrap();
        assert_eq!(loaded.dialogue.turn_count, 4);
        let legacy_versions: i64 = db
            .conn
            .query_row("SELECT COUNT(*) FROM schema_version", [], |row| row.get(0))
            .unwrap();
        assert_eq!(legacy_versions, 2);
        drop(db);
        std::fs::remove_dir_all(directory).unwrap();
    }

    #[test]
    fn test_round_trip_with_graph() {
        let db = Persistence::open_memory().unwrap();
        let state = SystemState {
            session_id: "graph-test".into(),
            dialogue: DialogueState {
                turn_count: 1,
                ..Default::default()
            },
            semantic: SemanticState {
                runtime_graph: qxfx0_semantic::seed_graph(),
                ..Default::default()
            },
            ..Default::default()
        };

        db.save_state("graph-test", &state).unwrap();
        let loaded = db.load_state("graph-test").unwrap().unwrap();
        assert_eq!(
            loaded.semantic.runtime_graph.atoms.len(),
            state.semantic.runtime_graph.atoms.len()
        );
        assert_eq!(
            loaded.semantic.runtime_graph.edges.len(),
            state.semantic.runtime_graph.edges.len()
        );

        // Regression check: indexes must be rebuilt so relations_from/relations_to work.
        let topic = qxfx0_types::atom::AtomId::new("свобода");
        let from_before = state.semantic.runtime_graph.relations_from(&topic).len();
        let from_after = loaded.semantic.runtime_graph.relations_from(&topic).len();
        assert_eq!(
            from_after, from_before,
            "relations_from indexes must survive round-trip"
        );

        let to_before = state.semantic.runtime_graph.relations_to(&topic).len();
        let to_after = loaded.semantic.runtime_graph.relations_to(&topic).len();
        assert_eq!(
            to_after, to_before,
            "relations_to indexes must survive round-trip"
        );
    }

    #[test]
    fn test_round_trip_with_governance_log() {
        let db = Persistence::open_memory().unwrap();
        let mut state = SystemState {
            session_id: "gov-test".into(),
            dialogue: DialogueState {
                turn_count: 2,
                ..Default::default()
            },
            ..Default::default()
        };

        state.governance_log.append(GovernanceEvent {
            turn: 1,
            event_type: GovernanceEventType::TurnCompleted,
            family: qxfx0_types::CanonicalMoveFamily::CMDefine,
            guard_status: GuardStatus::InvariantOk,
            timestamp: "2026-01-01T00:00:01Z".into(),
        });
        state.governance_log.append(GovernanceEvent {
            turn: 2,
            event_type: GovernanceEventType::GuardBlocked,
            family: qxfx0_types::CanonicalMoveFamily::CMRepair,
            guard_status: GuardStatus::InvariantBlock("safety".into()),
            timestamp: "2026-01-01T00:00:02Z".into(),
        });

        db.save_state("gov-test", &state).unwrap();
        let loaded = db.load_state("gov-test").unwrap().unwrap();

        assert_eq!(loaded.governance_log.len(), 2);
        assert!(loaded.governance_log.has_blocks());
        assert!(loaded.governance_log.replay_check().is_empty());
        assert_eq!(
            loaded
                .governance_log
                .count_by_type(&GovernanceEventType::TurnCompleted),
            1
        );
        assert_eq!(
            loaded
                .governance_log
                .count_by_type(&GovernanceEventType::GuardBlocked),
            1
        );
    }

    // ---- learning bridge stores (ADR-0043 U4) ----

    fn bridge_session(db: &Persistence, id: &str) {
        let state = SystemState {
            session_id: id.into(),
            ..SystemState::default()
        };
        db.save_state(id, &state).unwrap();
    }

    #[test]
    fn bridge_edges_round_trip_and_absence_is_none() {
        let db = Persistence::open_memory().unwrap();
        bridge_session(&db, "bridge-a");
        assert_eq!(db.load_bridge_edges("bridge-a").unwrap(), None);
        db.save_bridge_edges("bridge-a", Some(r#"[["свобода","выбор",0.8]]"#))
            .unwrap();
        assert_eq!(
            db.load_bridge_edges("bridge-a").unwrap().as_deref(),
            Some(r#"[["свобода","выбор",0.8]]"#)
        );
        // Writing None clears the row: drained-to-nothing == never touched.
        db.save_bridge_edges("bridge-a", None).unwrap();
        assert_eq!(db.load_bridge_edges("bridge-a").unwrap(), None);
    }

    #[test]
    fn bridge_edges_reject_oversized_blobs() {
        let db = Persistence::open_memory().unwrap();
        bridge_session(&db, "bridge-b");
        let oversized = "x".repeat(MAX_BRIDGE_EDGES_JSON_BYTES + 1);
        assert!(matches!(
            db.save_bridge_edges("bridge-b", Some(&oversized)),
            Err(PersistenceError::InvalidState(_))
        ));
        assert_eq!(db.load_bridge_edges("bridge-b").unwrap(), None);
    }

    #[test]
    fn bridge_quarantine_is_append_ordered_monotonic_and_clearable() {
        let db = Persistence::open_memory().unwrap();
        bridge_session(&db, "bridge-q");
        assert!(db.load_bridge_quarantine("bridge-q").unwrap().is_empty());
        let first = db
            .enqueue_bridge_quarantine("bridge-q", r#"{"n":1}"#)
            .unwrap();
        let second = db
            .enqueue_bridge_quarantine("bridge-q", r#"{"n":2}"#)
            .unwrap();
        assert_eq!((first, second), (1, 2));
        let entries = db.load_bridge_quarantine("bridge-q").unwrap();
        assert_eq!(entries.len(), 2);
        assert_eq!(entries[0].0, 1);
        assert_eq!(entries[1].0, 2);
        db.clear_bridge_quarantine("bridge-q").unwrap();
        assert!(db.load_bridge_quarantine("bridge-q").unwrap().is_empty());
        // After a clear, the next seq restarts at 1 — the ledger is empty.
        assert_eq!(db.enqueue_bridge_quarantine("bridge-q", "{}").unwrap(), 1);
    }

    #[test]
    fn bridge_quarantine_rejects_oversized_entries() {
        let db = Persistence::open_memory().unwrap();
        bridge_session(&db, "bridge-e");
        let oversized = "x".repeat(MAX_BRIDGE_QUARANTINE_ENTRY_BYTES + 1);
        assert!(matches!(
            db.enqueue_bridge_quarantine("bridge-e", &oversized),
            Err(PersistenceError::InvalidState(_))
        ));
    }

    #[test]
    fn delete_session_removes_bridge_rows() {
        let db = Persistence::open_memory().unwrap();
        bridge_session(&db, "bridge-d");
        db.save_bridge_edges("bridge-d", Some("[]")).unwrap();
        db.enqueue_bridge_quarantine("bridge-d", "{}").unwrap();
        assert!(db.load_bridge_edges("bridge-d").unwrap().is_some());
        db.delete_session("bridge-d").unwrap();
        assert_eq!(db.load_bridge_edges("bridge-d").unwrap(), None);
        assert!(db.load_bridge_quarantine("bridge-d").unwrap().is_empty());
    }

    #[test]
    fn bridge_quarantine_enforces_the_row_cap() {
        let db = Persistence::open_memory().unwrap();
        bridge_session(&db, "bridge-cap");
        for _ in 0..MAX_BRIDGE_QUARANTINE_ROWS {
            db.enqueue_bridge_quarantine("bridge-cap", "{}").unwrap();
        }
        assert!(matches!(
            db.enqueue_bridge_quarantine("bridge-cap", "{}"),
            Err(PersistenceError::InvalidState(_))
        ));
        assert_eq!(
            db.load_bridge_quarantine("bridge-cap").unwrap().len() as i64,
            MAX_BRIDGE_QUARANTINE_ROWS
        );
    }

    #[test]
    fn v12_to_v18_creates_bridge_and_promotion_tables_without_touching_state() {
        let directory = backup_test_directory("v12-bridge-promotion");
        let path = directory.join("v12.db");
        let legacy_json = serde_json::to_string(&SystemState {
            session_id: "v12".into(),
            ..SystemState::default()
        })
        .unwrap();
        {
            let conn = Connection::open(&path).unwrap();
            conn.execute_batch(
                "CREATE TABLE runtime_sessions (id TEXT PRIMARY KEY, state_json TEXT NOT NULL,
                   last_active TEXT NOT NULL, turn_count INTEGER NOT NULL DEFAULT 0);
                 CREATE TABLE session_graphs (session_id TEXT PRIMARY KEY, atoms_json TEXT NOT NULL,
                   edges_json TEXT NOT NULL);
                 CREATE TABLE session_semantic (session_id TEXT PRIMARY KEY, field_json TEXT NOT NULL,
                   essence_json TEXT NOT NULL, adjunction_json TEXT NOT NULL,
                   commitments_json TEXT, stance_provenance_json TEXT, perspective_json TEXT,
                   thesis_state_json TEXT, essence_v2_json TEXT, blanket_v2_json TEXT);
                 PRAGMA user_version = 12;",
            )
            .unwrap();
            conn.execute(
                "INSERT INTO runtime_sessions (id, state_json, last_active, turn_count) VALUES ('v12', ?1, 'now', 0)",
                [legacy_json],
            )
            .unwrap();
        }

        {
            let mut conn = Connection::open(&path).unwrap();
            let error = db::migrations::apply_migrations(&mut conn).unwrap_err();
            assert!(
                matches!(
                    error,
                    db::migrations::MigrationError::LegacyRowsPending { count: 1 }
                ),
                "unexpected migration error: {error}"
            );
            assert_eq!(
                conn.query_row("PRAGMA user_version", [], |r| r.get::<_, i64>(0))
                    .unwrap(),
                12
            );
            let bridge_exists: i64 = conn
                .query_row(
                    "SELECT COUNT(*) FROM sqlite_master
                     WHERE type = 'table' AND name = 'session_bridge_edges'",
                    [],
                    |r| r.get(0),
                )
                .unwrap();
            assert_eq!(
                bridge_exists, 0,
                "rolled-back v18 must not create new tables"
            );
        }

        let report = Persistence::normalize_legacy(path.to_str().unwrap(), 10).unwrap();
        assert_eq!(
            (report.schema_version_before, report.schema_version_after),
            (12, 18)
        );

        let db = Persistence::open(path.to_str().unwrap()).unwrap();
        assert_eq!(
            db.schema_version().unwrap(),
            db::migrations::CURRENT_SCHEMA_VERSION
        );
        let bridge_edges: i64 = db
            .conn
            .query_row("SELECT count(*) FROM session_bridge_edges", [], |r| {
                r.get(0)
            })
            .unwrap();
        let quarantine: i64 = db
            .conn
            .query_row("SELECT count(*) FROM session_bridge_quarantine", [], |r| {
                r.get(0)
            })
            .unwrap();
        let overlays: i64 = db
            .conn
            .query_row("SELECT count(*) FROM promotion_overlays", [], |r| r.get(0))
            .unwrap();
        let active: i64 = db
            .conn
            .query_row("SELECT count(*) FROM promotion_active", [], |r| r.get(0))
            .unwrap();
        assert_eq!((bridge_edges, quarantine, overlays, active), (0, 0, 0, 0));
        let loaded = db.load_state("v12").unwrap().unwrap();
        assert_eq!(loaded.session_id, "v12");
        assert!(loaded.semantic.runtime_graph.atoms.is_empty());
        assert!(loaded.semantic.runtime_graph.edges.is_empty());
        assert!(!db::migrations::has_column(&db.conn, "runtime_sessions", "state_json").unwrap());
        assert_eq!(
            db.conn
                .query_row("PRAGMA quick_check", [], |r| r.get::<_, String>(0))
                .unwrap(),
            "ok"
        );
        assert_eq!(
            db.conn
                .query_row("SELECT count(*) FROM pragma_foreign_key_check", [], |r| r
                    .get::<_, i64>(
                    0
                ))
                .unwrap(),
            0
        );
        drop(db);
        std::fs::remove_dir_all(directory).unwrap();
    }

    #[test]
    fn promotion_overlay_store_is_idempotent_and_cas_gated() {
        let db = Persistence::open_memory().unwrap();
        let version = "overlay-deadbeef";
        let draft_json = r#"{"status":"Draft","predicates":[]}"#;
        let activated_json = r#"{"status":"Activated","predicates":[]}"#;
        let released_json = r#"{"status":"Released","predicates":[]}"#;

        // First insert creates the row; an identical re-insert is a no-op.
        assert!(db
            .save_promotion_overlay(version, "Draft", "snap", None, "cs-1", draft_json, 100)
            .unwrap());
        assert!(!db
            .save_promotion_overlay(version, "Draft", "snap", None, "cs-1", draft_json, 100)
            .unwrap());
        // A different content under the same version is a caller
        // inconsistency (content address is violated), not an overwrite.
        assert!(db
            .save_promotion_overlay(version, "Draft", "snap", None, "cs-2", draft_json, 100)
            .is_err());
        assert_eq!(
            db.load_promotion_overlay(version).unwrap(),
            Some(("Draft".to_string(), draft_json.to_string()))
        );

        // CAS transition draft -> activated, pinned on the current blob.
        db.replace_promotion_overlay_if_matches(
            version,
            draft_json,
            "Activated",
            activated_json,
            "cs-1",
        )
        .unwrap();
        // A stale expected blob loses the CAS and errors.
        assert!(db
            .replace_promotion_overlay_if_matches(
                version,
                draft_json,
                "Released",
                released_json,
                "cs-1"
            )
            .is_err());
        // A CAS that would change the content address fails closed.
        assert!(db
            .replace_promotion_overlay_if_matches(
                version,
                activated_json,
                "Released",
                released_json,
                "cs-999"
            )
            .is_err());
        db.replace_promotion_overlay_if_matches(
            version,
            activated_json,
            "Released",
            released_json,
            "cs-1",
        )
        .unwrap();
        assert_eq!(
            db.load_promotion_overlay(version).unwrap().map(|row| row.0),
            Some("Released".into())
        );

        // The active pointer refuses a Draft/Activated target and accepts a
        // Released one; None clears it.
        assert!(db
            .set_active_promotion_overlay(Some("overlay-missing"), 200)
            .is_err());
        db.save_promotion_overlay(
            "overlay-cafe",
            "Draft",
            "snap",
            None,
            "cs-2",
            draft_json,
            150,
        )
        .unwrap();
        assert!(
            db.set_active_promotion_overlay(Some("overlay-cafe"), 200)
                .is_err(),
            "a Draft is not authority"
        );
        db.set_active_promotion_overlay(Some(version), 200).unwrap();
        assert_eq!(
            db.load_active_promotion_overlay().unwrap().as_deref(),
            Some(version)
        );
        db.set_active_promotion_overlay(None, 250).unwrap();
        assert_eq!(db.load_active_promotion_overlay().unwrap(), None);

        // List returns both overlays newest-creation first.
        let listed = db.list_promotion_overlays().unwrap();
        assert_eq!(listed.len(), 2);
        assert_eq!(
            listed[0].0, "overlay-cafe",
            "created_at 150 > 100 sorts first"
        );
    }

    #[test]
    fn promotion_evaluations_are_idempotent_checksum_pinned_and_newest_first() {
        let db = Persistence::open_memory().unwrap();
        // Idempotent by evaluation id: the same trial twice is one row.
        assert!(db
            .save_promotion_evaluation(PromotionEvaluationRow {
                evaluation_id: "eval-1",
                overlay_version: "overlay-x",
                corpus_version: "promotion-structural-01",
                completed_at: 10,
                overlay_checksum: "cs-x",
                automated_passed: true,
                overlay_usage_cases: 2,
                details_json: "{}",
            })
            .unwrap());
        assert!(!db
            .save_promotion_evaluation(PromotionEvaluationRow {
                evaluation_id: "eval-1",
                overlay_version: "overlay-x",
                corpus_version: "promotion-structural-01",
                completed_at: 10,
                overlay_checksum: "cs-x",
                automated_passed: true,
                overlay_usage_cases: 2,
                details_json: "{}",
            })
            .unwrap());
        assert!(db
            .save_promotion_evaluation(PromotionEvaluationRow {
                evaluation_id: "eval-2",
                overlay_version: "overlay-x",
                corpus_version: "promotion-structural-01",
                completed_at: 20,
                overlay_checksum: "cs-x",
                automated_passed: false,
                overlay_usage_cases: 2,
                details_json: "{}",
            })
            .unwrap());
        // A re-draft of the same version is a NEW checksum: the old passing
        // verdict must not be inherited by content it never examined.
        assert!(db
            .save_promotion_evaluation(PromotionEvaluationRow {
                evaluation_id: "eval-3",
                overlay_version: "overlay-x",
                corpus_version: "promotion-structural-01",
                completed_at: 30,
                overlay_checksum: "cs-y",
                automated_passed: true,
                overlay_usage_cases: 2,
                details_json: "{}",
            })
            .unwrap());
        let listed = db.evaluations_for_overlay("overlay-x").unwrap();
        // Newest completion first, three rows total.
        assert_eq!(
            listed
                .iter()
                .map(|row| row.evaluation_id.as_str())
                .collect::<Vec<_>>(),
            vec!["eval-3", "eval-2", "eval-1"]
        );
        // The latest passing evaluation for cs-x is eval-1 (eval-2 failed,
        // eval-3 belongs to a different checksum).
        assert_eq!(
            db.latest_passing_evaluation("overlay-x", "cs-x").unwrap(),
            Some(("eval-1".to_string(), 10))
        );
        assert_eq!(
            db.latest_passing_evaluation("overlay-x", "cs-y").unwrap(),
            Some(("eval-3".to_string(), 30))
        );
        assert_eq!(
            db.latest_passing_evaluation("overlay-x", "cs-zzz").unwrap(),
            None
        );
        // CHECK constraint rejects a passed value outside {0, 1} at the SQL
        // edge (the API only ever writes 0/1 via the bool).
        assert!(db
            .conn
            .execute(
                "INSERT INTO promotion_evaluations
                    (evaluation_id, overlay_version, corpus_version, completed_at,
                     overlay_checksum, automated_passed, overlay_usage_cases, details)
                 VALUES ('eval-bad', 'overlay-x', 'm', 40, 'cs-x', 7, 0, '{}')",
                [],
            )
            .is_err());
    }

    #[test]
    fn promotion_evaluation_details_and_rows_are_bounded() {
        let db = Persistence::open_memory().unwrap();
        let oversized = "x".repeat(MAX_PROMOTION_EVALUATION_JSON_BYTES + 1);
        assert!(matches!(
            db.save_promotion_evaluation(PromotionEvaluationRow {
                evaluation_id: "eval-big",
                overlay_version: "v",
                corpus_version: "m",
                completed_at: 1,
                overlay_checksum: "cs",
                automated_passed: true,
                overlay_usage_cases: 0,
                details_json: &oversized,
            }),
            Err(PersistenceError::InvalidState(_))
        ));
        // Idempotent no-op on an empty details column stays absent, not NULL:
        // unknown evaluation ids simply have no rows.
        assert!(db
            .evaluations_for_overlay("overlay-missing")
            .unwrap()
            .is_empty());
        assert_eq!(
            db.latest_passing_evaluation("overlay-missing", "cs")
                .unwrap(),
            None
        );
    }
}
