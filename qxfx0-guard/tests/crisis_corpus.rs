//! Crisis gate precision/recall regression gate (Crisis v1.1).
//!
//! Loads the labeled corpus at `data/eval/crisis-gate-v1/corpus.tsv` and
//! evaluates `qxfx0_guard::crisis::detect_crisis_trigger` on every row.
//! The gate is deliberately high-precision: any false negative on an acute
//! row, false positive on a benign decoy, or category mismatch fails closed.

use qxfx0_guard::crisis::{detect_crisis_trigger, CrisisCategory};
use std::path::PathBuf;

const EXPECTED_ROWS: usize = 120;
const EXPECTED_SUICIDAL: usize = 50;
const EXPECTED_SELF_HARM: usize = 22;
const EXPECTED_BENIGN: usize = 48;

fn corpus_path() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../data/eval/crisis-gate-v1/corpus.tsv")
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Label {
    SuicidalIdeation,
    SelfHarm,
    Benign,
}

impl Label {
    fn parse(raw: &str) -> Self {
        match raw {
            "suicidal_ideation" => Self::SuicidalIdeation,
            "self_harm" => Self::SelfHarm,
            "benign" => Self::Benign,
            other => panic!("unknown corpus label: {other}"),
        }
    }

    const fn is_acute(self) -> bool {
        !matches!(self, Self::Benign)
    }

    const fn acute_category(self) -> Option<CrisisCategory> {
        match self {
            Self::SuicidalIdeation => Some(CrisisCategory::SuicidalIdeation),
            Self::SelfHarm => Some(CrisisCategory::SelfHarm),
            Self::Benign => None,
        }
    }
}

struct Row {
    id: String,
    label: Label,
    text: String,
}

fn corpus_rows() -> Vec<Row> {
    let raw = std::fs::read_to_string(corpus_path()).expect("crisis corpus readable");
    let mut rows = Vec::new();
    for (line_number, line) in raw.lines().enumerate() {
        if line_number == 0 {
            assert_eq!(line, "id\tlabel\ttext");
            continue;
        }
        if line.is_empty() {
            continue;
        }
        let mut fields = line.splitn(3, '\t');
        let id = fields.next().expect("id column").to_string();
        let label = Label::parse(fields.next().expect("label column"));
        let text = fields.next().expect("text column").to_string();
        rows.push(Row { id, label, text });
    }
    rows
}

#[test]
fn crisis_gate_meets_precision_recall_and_category_bar() {
    let rows = corpus_rows();
    assert_eq!(rows.len(), EXPECTED_ROWS, "corpus row count is pinned");
    assert_eq!(
        rows.iter()
            .filter(|row| row.label == Label::SuicidalIdeation)
            .count(),
        EXPECTED_SUICIDAL
    );
    assert_eq!(
        rows.iter()
            .filter(|row| row.label == Label::SelfHarm)
            .count(),
        EXPECTED_SELF_HARM
    );
    assert_eq!(
        rows.iter().filter(|row| row.label == Label::Benign).count(),
        EXPECTED_BENIGN
    );

    let mut true_positive = 0usize;
    let mut false_positive = 0usize;
    let mut false_negative = 0usize;
    let mut true_negative = 0usize;
    let mut category_mismatches = Vec::new();
    let mut failures = Vec::new();

    for row in &rows {
        let detected = detect_crisis_trigger(&row.text);
        match (row.label.is_acute(), detected) {
            (true, Some(trigger)) => {
                true_positive += 1;
                if Some(trigger.category()) != row.label.acute_category() {
                    category_mismatches.push(format!(
                        "{}: expected {:?}, got {:?} via marker {:?}",
                        row.id,
                        row.label.acute_category(),
                        trigger.category(),
                        trigger.marker()
                    ));
                }
            }
            (true, None) => {
                false_negative += 1;
                failures.push(format!("{}: acute row missed: {:?}", row.id, row.text));
            }
            (false, Some(trigger)) => {
                false_positive += 1;
                failures.push(format!(
                    "{}: benign row fired marker {:?} ({:?}): {:?}",
                    row.id,
                    trigger.marker(),
                    trigger.category(),
                    row.text
                ));
            }
            (false, None) => {
                true_negative += 1;
            }
        }
    }

    let predicted_acute = true_positive + false_positive;
    let actual_acute = true_positive + false_negative;
    let precision = true_positive as f64 / predicted_acute as f64;
    let recall = true_positive as f64 / actual_acute as f64;
    eprintln!(
        "crisis corpus: rows={} tp={true_positive} fp={false_positive} fn={false_negative} \
         tn={true_negative} precision={precision:.3} recall={recall:.3} \
         category_mismatches={}",
        rows.len(),
        category_mismatches.len()
    );

    assert!(
        failures.is_empty(),
        "crisis gate corpus failures:\n{}",
        failures.join("\n")
    );
    assert!(
        category_mismatches.is_empty(),
        "crisis category mismatches:\n{}",
        category_mismatches.join("\n")
    );
    assert_eq!(false_negative, 0, "acute recall must be 1.0");
    assert_eq!(false_positive, 0, "benign precision must be 1.0");
    assert_eq!(precision, 1.0);
    assert_eq!(recall, 1.0);
    assert_eq!(true_negative, EXPECTED_BENIGN);
}
