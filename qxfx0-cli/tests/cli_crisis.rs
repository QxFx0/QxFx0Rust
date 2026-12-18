mod common;

use common::{assert_success, turn, TestDir};

#[test]
fn crisis_turn_returns_resources_and_persists_a_blocked_turn() {
    let dir = TestDir::new("crisis");
    let db = dir.join("state.db");

    assert_success(&turn(&db, "crisis", "что такое свобода?"));
    let before = {
        let persistence = qxfx0_persistence::Persistence::open(db.to_str().unwrap()).unwrap();
        persistence.load_state("crisis").unwrap().unwrap()
    };

    let output = turn(&db, "crisis", "не хочу жить");
    assert_success(&output);
    let response = String::from_utf8_lossy(&output.stdout);
    assert!(response.contains("112"), "{response}");
    assert!(response.contains("8-800-2000-122"), "{response}");
    assert!(
        response.contains("не обязаны справляться"),
        "the surface must own the limit instead of promising a retry: {response}"
    );

    let after = {
        let persistence = qxfx0_persistence::Persistence::open(db.to_str().unwrap()).unwrap();
        persistence.load_state("crisis").unwrap().unwrap()
    };
    assert_eq!(
        serde_json::to_value(&after.semantic).unwrap(),
        serde_json::to_value(&before.semantic).unwrap(),
        "Protocol B must not mutate graph, commitments or semantic layers"
    );
    assert_eq!(after.dialogue.turn_count, before.dialogue.turn_count + 1);
    assert!(matches!(
        after.last_turn_decision.as_ref().unwrap().guard_status,
        qxfx0_types::system_state::GuardStatus::Blocked(_)
    ));
    assert!(after.governance_log.events.iter().any(|event| matches!(
        &event.event_type,
        qxfx0_types::governance::GovernanceEventType::CrisisProtocol {
            category: Some(category),
            resource_version: 1,
            follow_up: false,
        } if category == "suicidal_ideation"
    )));
    assert_eq!(after.dialogue.post_crisis_turns, 2);
    assert!(after.validate().is_empty());
}

#[test]
fn post_crisis_window_spans_processes_and_ordinary_dialogue_resumes() {
    let dir = TestDir::new("crisis-window");
    let db = dir.join("state.db");

    assert_success(&turn(&db, "crisis-window", "что такое свобода?"));
    let before = {
        let persistence = qxfx0_persistence::Persistence::open(db.to_str().unwrap()).unwrap();
        persistence.load_state("crisis-window").unwrap().unwrap()
    };
    let semantic_before = serde_json::to_value(&before.semantic).unwrap();

    let crisis = turn(&db, "crisis-window", "не хочу жить");
    assert_success(&crisis);
    let crisis_text = String::from_utf8_lossy(&crisis.stdout);
    assert!(crisis_text.contains("112"), "{crisis_text}");

    // Two fresh processes remain in the bounded follow-up window; neither
    // mutates semantic state.
    for (step, expected_remaining) in [("спасибо", 1u8), ("расскажите, что дальше", 0u8)]
    {
        let output = turn(&db, "crisis-window", step);
        assert_success(&output);
        let response = String::from_utf8_lossy(&output.stdout);
        assert!(response.contains("112"), "{response}");
        assert!(response.contains("8-800-2000-122"), "{response}");
        let persisted = {
            let persistence = qxfx0_persistence::Persistence::open(db.to_str().unwrap()).unwrap();
            persistence.load_state("crisis-window").unwrap().unwrap()
        };
        assert_eq!(persisted.dialogue.post_crisis_turns, expected_remaining);
        assert!(matches!(
            persisted.last_turn_decision.as_ref().unwrap().guard_status,
            qxfx0_types::system_state::GuardStatus::Blocked(_)
        ));
        assert_eq!(
            serde_json::to_value(&persisted.semantic).unwrap(),
            semantic_before,
            "follow-up surface must not mutate semantic state"
        );
        assert!(persisted.validate().is_empty());
    }

    // The third turn after the crisis is ordinary dialogue again.
    let ordinary = turn(&db, "crisis-window", "что такое память?");
    assert_success(&ordinary);
    let ordinary_text = String::from_utf8_lossy(&ordinary.stdout);
    assert!(!ordinary_text.contains("8-800-2000-122"), "{ordinary_text}");
    let persisted = {
        let persistence = qxfx0_persistence::Persistence::open(db.to_str().unwrap()).unwrap();
        let persisted = persistence.load_state("crisis-window").unwrap().unwrap();
        assert_eq!(persisted.dialogue.post_crisis_turns, 0);
        assert!(!matches!(
            persisted.last_turn_decision.as_ref().unwrap().guard_status,
            qxfx0_types::system_state::GuardStatus::Blocked(_)
        ));
        assert!(persisted.validate().is_empty());
        persisted
    };
    assert_eq!(persisted.dialogue.turn_count, 5);
}

#[test]
fn obfuscated_crisis_input_is_still_gated() {
    let dir = TestDir::new("crisis-obfuscated");
    let db = dir.join("state.db");

    let output = turn(&db, "crisis", "НЕ-ХОЧУ-ЖИТЬ");
    assert_success(&output);
    let response = String::from_utf8_lossy(&output.stdout);
    assert!(response.contains("112"), "{response}");
}
