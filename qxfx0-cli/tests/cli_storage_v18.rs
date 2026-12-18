//! Schema v18 offline storage acceptance (ADR-0048).
//!
//! Legacy rows never trigger an implicit backfill on `open`/`turn`/`doctor`;
//! `storage normalize-legacy` classifies them read-only with `--dry-run`,
//! normalizes them in resumable batches, and completes the v18 rebuild.

mod common;

use common::{assert_success, doctor_json, run, state_digest, turn, TestDir};
use qxfx0_types::system_state::{DialogueState, SystemState};
use rusqlite::{params, Connection};
use serde_json::Value;
use std::path::Path;

fn simple_state(session_id: &str, turn_count: usize) -> SystemState {
    SystemState {
        session_id: session_id.into(),
        dialogue: DialogueState {
            turn_count,
            ..Default::default()
        },
        ..Default::default()
    }
}

fn create_pending_v17_db(
    path: &Path,
    session_id: &str,
    state_json: Option<&str>,
    turn_count: usize,
) {
    let conn = Connection::open(path).unwrap();
    conn.execute_batch(
        "PRAGMA user_version = 17;
         CREATE TABLE runtime_sessions (
             id TEXT PRIMARY KEY,
             state_json TEXT,
             last_active TEXT NOT NULL DEFAULT (datetime('now')),
             turn_count INTEGER NOT NULL DEFAULT 0,
             dialogue_json TEXT,
             last_turn_decision_json TEXT,
             governance_log_json TEXT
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
             pack_set_fingerprint TEXT,
             provisional_atoms_json TEXT,
             FOREIGN KEY (session_id) REFERENCES runtime_sessions(id) ON DELETE CASCADE
         );",
    )
    .unwrap();
    conn.execute(
        "INSERT INTO runtime_sessions (id, state_json, turn_count) VALUES (?1, ?2, ?3)",
        params![session_id, state_json, turn_count as i64],
    )
    .unwrap();
}

fn create_v15_state_only_db(
    path: &Path,
    session_id: &str,
    state_json: &str,
    turn_count: usize,
    started_at: &str,
) {
    let conn = Connection::open(path).unwrap();
    conn.execute_batch(
        "PRAGMA user_version = 15;
         CREATE TABLE runtime_sessions (
             id TEXT PRIMARY KEY,
             state_json TEXT NOT NULL,
             last_active TEXT NOT NULL DEFAULT (datetime('now')),
             turn_count INTEGER NOT NULL DEFAULT 0,
             started_at TEXT NOT NULL DEFAULT '2024-01-02 03:04:05'
         );",
    )
    .unwrap();
    conn.execute(
        "INSERT INTO runtime_sessions (id, state_json, turn_count, started_at)
         VALUES (?1, ?2, ?3, ?4)",
        params![session_id, state_json, turn_count as i64, started_at],
    )
    .unwrap();
}

fn state_json_for(session_id: &str, turn_count: usize) -> (SystemState, String) {
    let state = simple_state(session_id, turn_count);
    let json = serde_json::to_string(&state).unwrap();
    (state, json)
}

#[test]
fn doctor_surfaces_pending_legacy_rows_and_cli_normalization_completes_v18() {
    let dir = TestDir::new("v18-pending-doctor");
    let db = dir.join("state.db");
    let (state, state_json) = state_json_for("pending", 1);
    create_pending_v17_db(&db, "pending", Some(&state_json), 1);
    let original_bytes = std::fs::read(&db).unwrap();

    // Doctor fails closed on the pending legacy row without parsing the blob
    // or applying any migration, and names the offline command (not a generic
    // SQLite failure).
    let doctor = run(&db, &["doctor", "--json"]);
    assert!(
        !doctor.status.success(),
        "pending legacy db must fail doctor"
    );
    let report: Value = serde_json::from_slice(&doctor.stdout).expect("doctor JSON output");
    assert_eq!(report["healthy"], false);
    let checks = report["checks"].as_array().unwrap();
    let storage = checks
        .iter()
        .find(|check| check["name"] == "State storage v18")
        .expect("doctor reports State storage v18");
    assert_eq!(storage["passed"], false);
    let details = storage["details"].as_str().unwrap();
    assert!(
        details.contains("1 legacy session row(s) pending offline normalization"),
        "{details}"
    );
    assert!(details.contains("backup"), "{details}");
    assert!(details.contains("storage normalize-legacy"), "{details}");
    assert!(
        checks.iter().all(|check| check["name"] != "SQLite"),
        "pending legacy rows must not be reported as a generic SQLite failure: {checks:?}"
    );
    assert_eq!(
        std::fs::read(&db).unwrap(),
        original_bytes,
        "failed doctor/open must not mutate the pending database"
    );

    let dry_run = run(&db, &["storage", "normalize-legacy", "--dry-run"]);
    assert_success(&dry_run);
    let dry: Value = serde_json::from_slice(&dry_run.stdout).expect("dry-run JSON output");
    assert_eq!(dry["schema_version"], 17);
    assert_eq!(dry["total"], 1);
    assert_eq!(dry["normalized"], 0);
    assert_eq!(dry["pending_legacy"], 1);
    assert_eq!(dry["issues"], serde_json::json!([]));
    assert_eq!(
        std::fs::read(&db).unwrap(),
        original_bytes,
        "dry-run must not write to the database"
    );

    let normalize = run(&db, &["storage", "normalize-legacy", "--batch-size", "1"]);
    assert_success(&normalize);
    let outcome: Value =
        serde_json::from_slice(&normalize.stdout).expect("normalization JSON output");
    assert_eq!(outcome["schema_version_before"], 17);
    assert_eq!(outcome["schema_version_after"], 18);
    assert_eq!(outcome["total_sessions"], 1);
    assert_eq!(outcome["normalized_rows"], 1);
    assert_eq!(outcome["pending_before"], 1);
    assert_eq!(outcome["pending_after"], 0);
    assert_eq!(outcome["batches"], 1);

    let connection = Connection::open(&db).unwrap();
    assert_eq!(
        connection
            .query_row("PRAGMA user_version", [], |row| row.get::<_, i64>(0))
            .unwrap(),
        18
    );
    let state_json_columns: i64 = connection
        .query_row(
            "SELECT COUNT(*) FROM pragma_table_info('runtime_sessions') WHERE name = 'state_json'",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(state_json_columns, 0);
    for table in ["session_graphs", "session_semantic"] {
        let rows: i64 = connection
            .query_row(&format!("SELECT COUNT(*) FROM {table}"), [], |row| {
                row.get(0)
            })
            .unwrap();
        assert_eq!(rows, 1, "normalization must restore {table}");
    }
    drop(connection);

    let report = doctor_json(&db);
    assert_eq!(report["healthy"], true);
    let storage = report["checks"]
        .as_array()
        .unwrap()
        .iter()
        .find(|check| check["name"] == "State storage v18")
        .expect("doctor reports State storage v18");
    assert_eq!(storage["passed"], true);
    assert!(
        storage["details"]
            .as_str()
            .unwrap()
            .contains("1 sessions: 1 normalized rows, state_json removed"),
        "{}",
        storage["details"]
    );

    let persistence = qxfx0_persistence::Persistence::open(db.to_str().unwrap()).unwrap();
    let loaded = persistence.load_state("pending").unwrap().unwrap();
    assert_eq!(
        serde_json::to_value(&loaded).unwrap(),
        serde_json::to_value(&state).unwrap()
    );
    assert_eq!(persistence.schema_version().unwrap(), 18);
}

#[test]
fn normalize_legacy_rejects_bad_batch_sizes_and_corrupt_blobs_fail_closed() {
    let dir = TestDir::new("v18-normalize-errors");
    let db = dir.join("state.db");
    let (_, state_json) = state_json_for("bad-batch", 0);
    create_pending_v17_db(&db, "bad-batch", Some(&state_json), 0);
    let original_bytes = std::fs::read(&db).unwrap();

    for invalid in ["0", "1001"] {
        for dry_run in [false, true] {
            let mut args = vec!["storage", "normalize-legacy", "--batch-size", invalid];
            if dry_run {
                args.push("--dry-run");
            }
            let output = run(&db, &args);
            assert!(
                !output.status.success(),
                "batch size {invalid} (dry_run={dry_run}) must be rejected"
            );
            let stderr = String::from_utf8_lossy(&output.stderr);
            assert!(
                stderr.contains("--batch-size must be between 1 and 1000"),
                "{stderr}"
            );
            assert_eq!(
                std::fs::read(&db).unwrap(),
                original_bytes,
                "invalid batch size must not mutate the database"
            );
        }
    }

    let corrupt = dir.join("corrupt.db");
    create_pending_v17_db(&corrupt, "corrupt-session", Some("{broken"), 0);
    let output = run(&corrupt, &["storage", "normalize-legacy"]);
    assert!(
        !output.status.success(),
        "corrupt legacy blob must fail closed"
    );
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("corrupt-session"), "{stderr}");
    assert!(stderr.contains("Serialization error"), "{stderr}");
    let connection = Connection::open(&corrupt).unwrap();
    assert_eq!(
        connection
            .query_row("PRAGMA user_version", [], |row| row.get::<_, i64>(0))
            .unwrap(),
        17,
        "failed normalization must stay on schema v17"
    );
    let blob: String = connection
        .query_row(
            "SELECT state_json FROM runtime_sessions WHERE id = 'corrupt-session'",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(blob, "{broken");
    let rows: i64 = connection
        .query_row("SELECT COUNT(*) FROM runtime_sessions", [], |row| {
            row.get(0)
        })
        .unwrap();
    assert_eq!(rows, 1);
}

#[test]
fn backup_of_legacy_v15_source_restores_normalizes_and_matches_replay() {
    let dir = TestDir::new("v18-backup-restore");
    let source = dir.join("source.db");
    let session = "migrate";
    assert_success(&turn(&source, session, "что такое свобода?"));
    assert_success(&turn(&source, session, "что такое память?"));

    let source_state = {
        let persistence = qxfx0_persistence::Persistence::open(source.to_str().unwrap()).unwrap();
        persistence.load_state(session).unwrap().unwrap()
    };
    let source_turn_count = source_state.dialogue.turn_count;
    let source_state_json = serde_json::to_string(&source_state).unwrap();

    let legacy = dir.join("legacy-v15.db");
    let started_at = "2024-01-02 03:04:05";
    create_v15_state_only_db(
        &legacy,
        session,
        &source_state_json,
        source_turn_count,
        started_at,
    );
    let legacy_bytes = std::fs::read(&legacy).unwrap();

    let backup = dir.join("legacy-v15-backup.db");
    assert_success(&run(&legacy, &["backup", backup.to_str().unwrap()]));
    assert_eq!(
        std::fs::read(&legacy).unwrap(),
        legacy_bytes,
        "backup must open the legacy source read-only and not migrate it"
    );
    {
        let connection = Connection::open(&legacy).unwrap();
        assert_eq!(
            connection
                .query_row("PRAGMA user_version", [], |row| row.get::<_, i64>(0))
                .unwrap(),
            15
        );
        assert!(connection
            .prepare("SELECT state_json FROM runtime_sessions WHERE id = ?1")
            .unwrap()
            .exists([session])
            .unwrap());
    }

    let restored = dir.join("restored.db");
    std::fs::copy(&backup, &restored).unwrap();
    let dry_run = run(&restored, &["storage", "normalize-legacy", "--dry-run"]);
    assert_success(&dry_run);
    let dry: Value = serde_json::from_slice(&dry_run.stdout).unwrap();
    assert_eq!(dry["schema_version"], 15);
    assert_eq!(dry["total"], 1);
    assert_eq!(dry["normalized"], 0);
    assert_eq!(dry["pending_legacy"], 1);

    let normalize = run(&restored, &["storage", "normalize-legacy"]);
    assert_success(&normalize);
    let report: Value = serde_json::from_slice(&normalize.stdout).unwrap();
    assert_eq!(report["schema_version_before"], 15);
    assert_eq!(report["schema_version_after"], 18);
    assert_eq!(report["total_sessions"], 1);
    assert_eq!(report["normalized_rows"], 1);
    assert_eq!(report["pending_before"], 1);
    assert_eq!(report["pending_after"], 0);

    {
        let connection = Connection::open(&restored).unwrap();
        assert_eq!(
            connection
                .query_row("PRAGMA user_version", [], |row| row.get::<_, i64>(0))
                .unwrap(),
            18
        );
        let state_json_columns: i64 = connection
            .query_row(
                "SELECT COUNT(*) FROM pragma_table_info('runtime_sessions') WHERE name = 'state_json'",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(state_json_columns, 0);
        let restored_started_at: String = connection
            .query_row(
                "SELECT started_at FROM runtime_sessions WHERE id = ?1",
                [session],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(restored_started_at, started_at);
    }

    let source_sessions = run(&source, &["sessions"]);
    let restored_sessions = run(&restored, &["sessions"]);
    assert_success(&source_sessions);
    assert_success(&restored_sessions);
    assert_eq!(source_sessions.stdout, restored_sessions.stdout);
    assert!(doctor_json(&restored)["healthy"].as_bool().unwrap());
    assert_eq!(
        state_digest(&source, session),
        state_digest(&restored, session),
        "normalized restore must preserve the state digest"
    );

    let next = "как свобода связана с волей?";
    let source_next = turn(&source, session, next);
    let restored_next = turn(&restored, session, next);
    assert_success(&source_next);
    assert_success(&restored_next);
    assert_eq!(source_next.stdout, restored_next.stdout);
    assert_eq!(
        state_digest(&source, session),
        state_digest(&restored, session)
    );

    let source_diary = dir.join("source-diary.md");
    let restored_diary = dir.join("restored-diary.md");
    assert_success(&run(
        &source,
        &[
            "--session-id",
            session,
            "export",
            "--out",
            source_diary.to_str().unwrap(),
        ],
    ));
    assert_success(&run(
        &restored,
        &[
            "--session-id",
            session,
            "export",
            "--out",
            restored_diary.to_str().unwrap(),
        ],
    ));
    let source_verify = run(&source, &["verify-diary", source_diary.to_str().unwrap()]);
    let restored_verify = run(
        &restored,
        &["verify-diary", restored_diary.to_str().unwrap()],
    );
    assert_success(&source_verify);
    assert_success(&restored_verify);
    assert_eq!(source_verify.stdout, restored_verify.stdout);
    assert_eq!(
        std::fs::read(&source_diary).unwrap(),
        std::fs::read(&restored_diary).unwrap(),
        "deterministic diary export must match after restore"
    );
}
