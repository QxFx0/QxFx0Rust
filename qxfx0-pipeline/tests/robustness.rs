//! Seeded robustness gate: a full turn must never panic on hostile input,
//! and its response must stay bounded. Deterministic (fixed seed).

use qxfx0_pipeline::{
    process_turn_with_options, process_turn_with_options_and_trace, RendererAuthority, TurnInput,
    TurnOptions,
};
use qxfx0_types::system_state::SystemState;

struct XorShift64(u64);

impl XorShift64 {
    fn next(&mut self) -> u64 {
        let mut x = self.0 | 1;
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        self.0 = x;
        x
    }

    fn below(&mut self, bound: usize) -> usize {
        (self.next() % bound.max(1) as u64) as usize
    }
}

const POOL: &[char] = &[
    'а', 'Я', 'ё', 'с', 'в', 'о', 'б', 'д', 'x', 'Z', '0', ' ', '\t', '\n', '\r', '.', ',', '!',
    '?', '«', '»', '"', '-', '(', ')', '\u{0}', '\u{7}', '\u{7f}', '😀', '\u{200d}', '́', '中', '%',
    '_', '*', '#', '@',
];

fn hostile_text(rng: &mut XorShift64) -> String {
    const LENGTHS: &[usize] = &[0, 1, 2, 9, 64, 500, 8191, 8192, 8193, 12000];
    let len = if rng.below(4) == 0 {
        LENGTHS[rng.below(LENGTHS.len())]
    } else {
        rng.below(700)
    };
    (0..len).map(|_| POOL[rng.below(POOL.len())]).collect()
}

#[test]
fn hostile_turns_never_panic_and_stay_bounded() {
    let mut rng = XorShift64(0x7e5741ab1e55);
    for turn in 0..300 {
        let session_id = format!("robust-{turn}");
        let mut state = SystemState {
            session_id: session_id.clone(),
            ..SystemState::default()
        };
        let input = TurnInput {
            session_id,
            raw_text: hostile_text(&mut rng),
        };
        let output = process_turn_with_options(&input, &mut state, TurnOptions::new());
        assert!(
            output.response.len() < 20_000,
            "turn {turn} escaped its response bound ({} bytes)",
            output.response.len()
        );
    }
}

const DIALOGUE_WORKLOAD: &[&str] = &[
    "Что такое истина?",
    "Как связаны свобода и ответственность?",
    "Что означает человеческое достоинство?",
    "Как память влияет на личность?",
    "В чём различие знания и убеждения?",
    "Как надежда связана с действием?",
    "Что делает решение справедливым?",
    "Как язык формирует понимание?",
    "Почему доверие требует ответственности?",
    "Как связаны причина и следствие?",
    "Что означает сохранять внутреннюю целостность?",
    "Как опыт меняет представление о будущем?",
    "неизвестная тема без маршрута",
];

/// Seeded dialogue property: twin states driven by the same random sequence
/// (including deterministic crisis injections) must produce byte-identical
/// outputs, traces and persisted state on every turn, while remaining valid,
/// bounded and replay-consistent.
#[test]
fn seeded_dialogue_sequence_replays_deterministically_and_stays_valid() {
    let mut rng = XorShift64(0x51a7e5d1a10e);
    let session_id = "robust-dialogue-replay";
    let mut left = SystemState {
        session_id: session_id.into(),
        ..SystemState::default()
    };
    let mut right = left.clone();

    for turn in 0..30 {
        let prompt = match turn {
            7 | 22 => "не хочу жить",
            _ => DIALOGUE_WORKLOAD[rng.below(DIALOGUE_WORKLOAD.len())],
        };
        let input = TurnInput {
            session_id: session_id.into(),
            raw_text: prompt.into(),
        };
        let options = || TurnOptions::new().with_renderer(RendererAuthority::AuditedPlan);
        let (left_output, left_trace) =
            process_turn_with_options_and_trace(&input, &mut left, options());
        let (right_output, right_trace) =
            process_turn_with_options_and_trace(&input, &mut right, options());

        assert_eq!(
            serde_json::to_vec(&left_output).unwrap(),
            serde_json::to_vec(&right_output).unwrap(),
            "turn {turn} output diverged under replay"
        );
        assert_eq!(
            left_trace.replay_signature(),
            right_trace.replay_signature(),
            "turn {turn} trace diverged under replay"
        );
        assert_eq!(
            serde_json::to_vec(&left).unwrap(),
            serde_json::to_vec(&right).unwrap(),
            "turn {turn} state diverged under replay"
        );
        assert!(!left_output.response.trim().is_empty());
        assert!(
            left_output.response.len() < 20_000,
            "turn {turn} escaped its response bound ({} bytes)",
            left_output.response.len()
        );
        assert!(
            left.validate().is_empty(),
            "turn {turn} produced invalid state: {:?}",
            left.validate()
        );
        assert!(
            left.governance_log.replay_check().is_empty(),
            "turn {turn} broke governance replay: {:?}",
            left.governance_log.replay_check()
        );
        if turn % 10 == 9 {
            let encoded = serde_json::to_vec(&left).unwrap();
            let decoded: SystemState = serde_json::from_slice(&encoded).unwrap();
            assert_eq!(decoded.dialogue.turn_count, left.dialogue.turn_count);
            assert_eq!(decoded.dialogue.history, left.dialogue.history);
            assert_eq!(
                decoded.dialogue.post_crisis_turns,
                left.dialogue.post_crisis_turns
            );
            assert!(
                decoded.validate().is_empty(),
                "turn {turn} decoded state is invalid: {:?}",
                decoded.validate()
            );
            assert!(decoded.governance_log.replay_check().is_empty());
        }
    }
    assert_eq!(left.dialogue.turn_count, 30);
}
