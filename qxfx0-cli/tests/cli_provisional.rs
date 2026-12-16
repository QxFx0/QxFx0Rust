mod common;

use common::{assert_success, turn, TestDir};

#[test]
fn provisional_sightings_survive_separate_cli_processes() {
    let dir = TestDir::new("provisional");
    let db = dir.join("state.db");

    assert_success(&turn(&db, "provisional", "ксеномодус это важно"));
    assert_success(&turn(&db, "provisional", "ксеномодус снова здесь"));

    // v17 writes the split columns without the legacy state_json mirror; a
    // fresh CLI process must load the candidate from those columns alone.
    let connection = rusqlite::Connection::open(&db).unwrap();
    let state_json: Option<String> = connection
        .query_row(
            "SELECT state_json FROM runtime_sessions WHERE id = ?1",
            ["provisional"],
            |row| row.get(0),
        )
        .unwrap();
    assert!(
        state_json.is_none(),
        "v17 must not write the legacy state_json mirror"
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
