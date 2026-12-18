//! C3 in-house grid search (ADR-0045): coordinate descent over the six
//! V2 salience coefficients on `data/eval/salience-hemisphere-v1`,
//! scored behaviorally — full pipeline turns in topic-grouped sessions,
//! `output.holistic_dominant` vs the corpus label.
//!
//! Fixed procedure (decided before the first run, not fitted to it):
//! * sessions chunk each set into consecutive groups of 10 prompts;
//!   fresh `SystemState` per session, file order, no shuffling;
//! * absolute grid levels per coefficient vs the BUILTIN base
//!   {−0.05, −0.025, 0, +0.025, +0.05} — inside the doctor ±0.05 nudge
//!   bound by construction; thresholds never vary;
//! * coordinate descent from CALIBRATED on train (strict improvement
//!   adopts, first-found wins ties, fixed coefficient order, ≤10 rounds);
//! * promotion rule: winner_train ≥ base_train AND winner_dev ≥ base_dev
//!   with at least one strict side — else the nudge stands;
//! * blocked turns count normally (deployment-faithful).
//!
//! Offline drill, manual runs only (like practices): results land in
//! `docs/operations/c3-grid/`. Examples are built, not run, by CI.

use qxfx0_pipeline::{TurnInput, TurnOptions};
use qxfx0_self_v2::SalienceWeightsV2;
use qxfx0_types::system_state::SystemState;

const TRAIN_TSV: &str = include_str!("../../data/eval/salience-hemisphere-v1/train.tsv");
const DEV_TSV: &str = include_str!("../../data/eval/salience-hemisphere-v1/dev.tsv");

const SESSION_CHUNK: usize = 10;
const MAX_ROUNDS: usize = 10;

#[derive(Debug, Clone)]
struct LabeledPrompt {
    text: String,
    holistic: bool,
}

#[derive(Debug, Clone, Copy)]
struct Coeff {
    name: &'static str,
    base: f64,
}

const COEFFS: [Coeff; 6] = [
    Coeff {
        name: "resonance",
        base: 1.0,
    },
    Coeff {
        name: "atmosphere",
        base: 0.5,
    },
    Coeff {
        name: "consolidation",
        base: 0.75,
    },
    Coeff {
        name: "counterfactual",
        base: 0.75,
    },
    Coeff {
        name: "field_confidence",
        base: 0.5,
    },
    Coeff {
        name: "content_saliency",
        base: 0.6,
    },
];

const LEVELS: [f64; 5] = [-0.05, -0.025, 0.0, 0.025, 0.05];

fn load_set(tsv: &str, name: &str) -> Vec<LabeledPrompt> {
    let mut rows = Vec::new();
    for (index, line) in tsv.lines().enumerate() {
        if line.trim().is_empty() {
            continue;
        }
        let mut cols = line.split('\t');
        let text = cols.next().unwrap_or("").trim().to_string();
        let label = cols.next().unwrap_or("").trim();
        assert!(!text.is_empty(), "{name} line {}: empty prompt", index + 1);
        assert!(
            label == "holistic" || label == "formal",
            "{name} line {}: bad label {label:?}",
            index + 1
        );
        rows.push(LabeledPrompt {
            text,
            holistic: label == "holistic",
        });
    }
    rows
}

fn with_coeff(weights: SalienceWeightsV2, name: &str, value: f64) -> SalienceWeightsV2 {
    match name {
        "resonance" => SalienceWeightsV2 {
            resonance: value,
            ..weights
        },
        "atmosphere" => SalienceWeightsV2 {
            atmosphere: value,
            ..weights
        },
        "consolidation" => SalienceWeightsV2 {
            consolidation: value,
            ..weights
        },
        "counterfactual" => SalienceWeightsV2 {
            counterfactual: value,
            ..weights
        },
        "field_confidence" => SalienceWeightsV2 {
            field_confidence: value,
            ..weights
        },
        "content_saliency" => SalienceWeightsV2 {
            content_saliency: value,
            ..weights
        },
        _ => panic!("unknown coefficient {name}"),
    }
}

fn get_coeff(weights: SalienceWeightsV2, name: &str) -> f64 {
    match name {
        "resonance" => weights.resonance,
        "atmosphere" => weights.atmosphere,
        "consolidation" => weights.consolidation,
        "counterfactual" => weights.counterfactual,
        "field_confidence" => weights.field_confidence,
        "content_saliency" => weights.content_saliency,
        _ => panic!("unknown coefficient {name}"),
    }
}

/// Behavioral accuracy of one weight set over a prompt set: fresh state
/// per 10-prompt chunk, full turns, predicted-holistic vs label.
/// `C3_VERBOSE=1` prints per-prompt (label, predicted) for distribution
/// diagnosis.
fn evaluate(weights: SalienceWeightsV2, set: &[LabeledPrompt], tag: &str) -> (usize, usize, usize) {
    let (correct, total, blocked, _) = evaluate_vec(weights, set, tag);
    (correct, total, blocked)
}

/// evaluate plus the per-prompt prediction vector (for flip counting).
fn evaluate_vec(
    weights: SalienceWeightsV2,
    set: &[LabeledPrompt],
    tag: &str,
) -> (usize, usize, usize, Vec<bool>) {
    let verbose = std::env::var("C3_VERBOSE").is_ok();
    // C3_LONG=1: one session per set (50-turn history) instead of
    // 10-prompt chunks — tests whether fields ever reach formal regimes.
    let chunk_size = if std::env::var("C3_LONG").is_ok() {
        set.len()
    } else {
        SESSION_CHUNK
    };
    let mut correct = 0usize;
    let mut total = 0usize;
    let mut blocked = 0usize;
    let mut predictions = Vec::with_capacity(set.len());
    for (chunk_index, chunk) in set.chunks(chunk_size).enumerate() {
        let session = format!("c3-{tag}-{chunk_index}");
        let mut state = SystemState {
            session_id: session.clone(),
            ..SystemState::default()
        };
        for prompt in chunk {
            let input = TurnInput {
                session_id: session.clone(),
                raw_text: prompt.text.clone(),
            };
            let options = TurnOptions::new().with_salience_weights_v2(weights);
            let output = qxfx0_pipeline::process_turn_with_options(&input, &mut state, options);
            if output.blocked {
                blocked += 1;
            }
            total += 1;
            predictions.push(output.holistic_dominant);
            if output.holistic_dominant == prompt.holistic {
                correct += 1;
            }
            if verbose {
                println!(
                    "  [{}] label={} pred={} {}",
                    tag,
                    if prompt.holistic { "hol" } else { "for" },
                    if output.holistic_dominant {
                        "hol"
                    } else {
                        "for"
                    },
                    prompt.text.chars().take(48).collect::<String>()
                );
            }
        }
    }
    (correct, total, blocked, predictions)
}

fn fmt_score(correct: usize, total: usize) -> String {
    format!("{correct}/{total}={:.3}", correct as f64 / total as f64)
}

fn fmt_weights(weights: SalienceWeightsV2) -> String {
    format!(
        "r={:.3} a={:.3} c={:.3} f={:.3} fc={:.3} cs={:.3}",
        weights.resonance,
        weights.atmosphere,
        weights.consolidation,
        weights.counterfactual,
        weights.field_confidence,
        weights.content_saliency
    )
}

fn main() {
    let train = load_set(TRAIN_TSV, "train");
    let dev = load_set(DEV_TSV, "dev");
    println!("corpus: train={} dev={}", train.len(), dev.len());

    let builtin = SalienceWeightsV2::default();
    let base = SalienceWeightsV2::calibrated();
    let started = std::time::Instant::now();
    let (b_train, train_n, b_train_blocked) = evaluate(builtin, &train, "train");
    let (b_dev, dev_n, b_dev_blocked) = evaluate(builtin, &dev, "dev");
    let (c_train, _, c_train_blocked) = evaluate(base, &train, "train");
    let (c_dev, _, c_dev_blocked) = evaluate(base, &dev, "dev");
    println!(
        "builtin:    train {} blocked={} | dev {} blocked={}",
        fmt_score(b_train, train_n),
        b_train_blocked,
        fmt_score(b_dev, dev_n),
        b_dev_blocked
    );
    println!(
        "calibrated: train {} blocked={} | dev {} blocked={}",
        fmt_score(c_train, train_n),
        c_train_blocked,
        fmt_score(c_dev, dev_n),
        c_dev_blocked
    );
    if std::env::var("C3_DIST").is_ok() {
        return;
    }

    // Coordinate descent on train from calibrated.
    let mut current = base;
    let mut current_train = c_train;
    let (_, _, _, base_vec) = evaluate_vec(base, &train, "train");
    let mut round1_flips = 0usize;
    for round in 1..=MAX_ROUNDS {
        let mut improved = false;
        for coeff in COEFFS {
            for level in LEVELS {
                let value = coeff.base + level;
                if (value - get_coeff(current, coeff.name)).abs() < 1e-12 {
                    continue;
                }
                let candidate = with_coeff(current, coeff.name, value);
                let (score, _, _, vec) = evaluate_vec(candidate, &train, "train");
                if round == 1 {
                    let flips = vec
                        .iter()
                        .zip(base_vec.iter())
                        .filter(|(a, b)| a != b)
                        .count();
                    round1_flips = round1_flips.max(flips);
                }
                if score > current_train {
                    println!(
                        "round {round}: {} {:.3}->{:.3} train {}->{}",
                        coeff.name,
                        get_coeff(current, coeff.name),
                        value,
                        fmt_score(current_train, train_n),
                        fmt_score(score, train_n)
                    );
                    current = candidate;
                    current_train = score;
                    improved = true;
                }
            }
        }
        if !improved {
            println!("round {round}: no strict train improvement — converged");
            break;
        }
    }
    println!(
        "round-1 max flips vs calibrated on train: {round1_flips}/{}",
        train.len()
    );

    let (w_train, _, w_train_blocked) = evaluate(current, &train, "train");
    let (w_dev, _, w_dev_blocked) = evaluate(current, &dev, "dev");
    println!("winner: {}", fmt_weights(current));
    println!(
        "winner: train {} blocked={} | dev {} blocked={}",
        fmt_score(w_train, train_n),
        w_train_blocked,
        fmt_score(w_dev, dev_n),
        w_dev_blocked
    );
    let promotes = w_train >= c_train && w_dev >= c_dev && (w_train > c_train || w_dev > c_dev);
    println!(
        "verdict: {} (rule: train≥base-train AND dev≥base-dev, ≥1 strict)",
        if promotes {
            "ADOPT"
        } else {
            "STAND — nudge stays"
        }
    );
    println!("wall: {:.1}s", started.elapsed().as_secs_f64());
}
