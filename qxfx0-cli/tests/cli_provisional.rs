mod common;

use common::{assert_success, turn, TestDir};

#[test]
fn provisional_sightings_survive_separate_cli_processes() {
    let dir = TestDir::new("provisional");
    let db = dir.join("state.db");

    assert_success(&turn(&db, "provisional", "ксеномодус это важно"));
    assert_success(&turn(&db, "provisional", "ксеномодус снова здесь"));

    // v18 physically removes the legacy state_json column and makes the
    // authoritative split columns NOT NULL; a fresh CLI process must load
    // the provisional candidate from those columns alone.
    let connection = rusqlite::Connection::open(&db).unwrap();
    let state_json_columns: i64 = connection
        .query_row(
            "SELECT COUNT(*) FROM pragma_table_info('runtime_sessions') WHERE name = 'state_json'",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(
        state_json_columns, 0,
        "v18 must remove the legacy state_json column"
    );
    let not_null_split_columns: i64 = connection
        .query_row(
            "SELECT COUNT(*) FROM pragma_table_info('runtime_sessions')
             WHERE name IN ('dialogue_json', 'last_turn_decision_json', 'governance_log_json')
               AND \"notnull\" = 1",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(
        not_null_split_columns, 3,
        "v18 must make the runtime split columns NOT NULL"
    );
    drop(connection);
    assert_success(&turn(&db, "provisional", "что такое свобода?"));

    let persistence = qxfx0_persistence::Persistence::open(db.to_str().unwrap()).unwrap();
    let state = persistence.load_state("provisional").unwrap().unwrap();
    let candidate = state
        .semantic
        .provisional_atoms
        .get("ксеномодус")
        .expect("the unknown noun must remain a provisional candidate");
    assert_eq!(candidate.occurrences, 2);
    assert_eq!(candidate.first_turn, 1);
    assert_eq!(candidate.last_turn, 2);
    assert!(state.validate().is_empty());
}
