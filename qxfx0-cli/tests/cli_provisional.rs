mod common;

use common::{assert_success, turn, TestDir};

#[test]
fn provisional_sightings_survive_separate_cli_processes() {
    let dir = TestDir::new("provisional");
    let db = dir.join("state.db");

    assert_success(&turn(&db, "provisional", "ксеномодус это важно"));
    assert_success(&turn(&db, "provisional", "ксеномодус снова здесь"));

    // v16 columns are self-contained: a fresh CLI process must load the
    // candidate even when the compatibility `state_json` mirror is unusable.
    let connection = rusqlite::Connection::open(&db).unwrap();
    connection
        .execute(
            "UPDATE runtime_sessions SET state_json = ?1 WHERE id = ?2",
            ["{not-valid-json}", "provisional"],
        )
        .unwrap();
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
