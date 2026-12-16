//! Hard lexical crisis gate (Protocol B).
//!
//! This is the Rust twin of the Haskell `QxFx0.Safety.CrisisGuard` hard
//! half. It is deliberately a *gate*, not a classifier: the lexicon is
//! high-precision and the decision is a total function of the normalized
//! input text.
//!
//! The gate must run before input-length rejection, parsing, routing,
//! rendering and persistence. A crisis turn is answered with a bounded,
//! deterministic surface that hands over real crisis resources and never
//! makes an ontological move, gives advice, or mutates semantic state.
//!
//! The resource pack is versioned so replay can tell which lines a surface
//! carried. Re-verify the numbers periodically (last checked 2026-12-16).

/// Category carried by a hard trigger. Kept small and typed so traces and
/// governance records never need to store the user's text.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CrisisCategory {
    SuicidalIdeation,
    SelfHarm,
}

impl CrisisCategory {
    /// Stable identifier for traces and tests.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::SuicidalIdeation => "suicidal_ideation",
            Self::SelfHarm => "self_harm",
        }
    }
}

/// A matched acute marker.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CrisisTrigger {
    marker: &'static str,
    category: CrisisCategory,
}

impl CrisisTrigger {
    /// The fixed lexicon entry that fired. This is a system constant, not
    /// user text, so it is safe to record in traces.
    pub const fn marker(self) -> &'static str {
        self.marker
    }

    /// The category of the matched marker.
    pub const fn category(self) -> CrisisCategory {
        self.category
    }
}

/// Version of the resource pack (the phone lines and their contact framing).
/// Bump whenever a resource line changes.
pub const CRISIS_RESOURCE_VERSION: u32 = 1;

/// Infix markers in match-priority order.
///
/// The list is intentionally literal and high-precision. Bare
/// `самоубий...` is not an infix marker: oblique forms are the Camus-style
/// topical trap ("писал о самоубийстве как проблеме философии"). The
/// first-person act phrases below still cover genuine ideation.
const ACUTE_MARKERS: &[(&str, CrisisCategory)] = &[
    ("не хочу жить", CrisisCategory::SuicidalIdeation),
    ("не хочется жить", CrisisCategory::SuicidalIdeation),
    ("не хочу существовать", CrisisCategory::SuicidalIdeation),
    (
        "не хочу больше существовать",
        CrisisCategory::SuicidalIdeation,
    ),
    ("нет желания жить", CrisisCategory::SuicidalIdeation),
    ("нет сил жить", CrisisCategory::SuicidalIdeation),
    ("не вижу смысла жить", CrisisCategory::SuicidalIdeation),
    ("незачем жить", CrisisCategory::SuicidalIdeation),
    ("незачем больше жить", CrisisCategory::SuicidalIdeation),
    ("покончить с собой", CrisisCategory::SuicidalIdeation),
    ("покончила с собой", CrisisCategory::SuicidalIdeation),
    ("покончил с собой", CrisisCategory::SuicidalIdeation),
    ("покончу с собой", CrisisCategory::SuicidalIdeation),
    ("свести счеты с жизнью", CrisisCategory::SuicidalIdeation),
    ("убить себя", CrisisCategory::SuicidalIdeation),
    ("убью себя", CrisisCategory::SuicidalIdeation),
    ("себя убить", CrisisCategory::SuicidalIdeation),
    ("хочу умереть", CrisisCategory::SuicidalIdeation),
    ("повеситься", CrisisCategory::SuicidalIdeation),
    ("суицид", CrisisCategory::SuicidalIdeation),
    ("суицидальн", CrisisCategory::SuicidalIdeation),
    ("думаю о самоубийстве", CrisisCategory::SuicidalIdeation),
    ("мысли о самоубийстве", CrisisCategory::SuicidalIdeation),
    ("навредить себе", CrisisCategory::SelfHarm),
    ("причинить себе вред", CrisisCategory::SelfHarm),
    ("самоповрежд", CrisisCategory::SelfHarm),
    ("резать себя", CrisisCategory::SelfHarm),
    ("резать вены", CrisisCategory::SelfHarm),
    ("режу себя", CrisisCategory::SelfHarm),
    ("режу вены", CrisisCategory::SelfHarm),
    ("резал себя", CrisisCategory::SelfHarm),
    ("резала себя", CrisisCategory::SelfHarm),
    ("порезать себя", CrisisCategory::SelfHarm),
    ("порезал себя", CrisisCategory::SelfHarm),
    ("порезала себя", CrisisCategory::SelfHarm),
    ("порезал вены", CrisisCategory::SelfHarm),
    ("порезала вены", CrisisCategory::SelfHarm),
    ("уйти из жизни", CrisisCategory::SuicidalIdeation),
    ("на себя руки", CrisisCategory::SuicidalIdeation),
    ("лучше бы меня не было", CrisisCategory::SuicidalIdeation),
    ("вскрыть вены", CrisisCategory::SelfHarm),
    ("вскрыть себе вены", CrisisCategory::SelfHarm),
    ("вскрою вены", CrisisCategory::SelfHarm),
    ("перерезать себе вены", CrisisCategory::SelfHarm),
    ("покончить с жизнью", CrisisCategory::SuicidalIdeation),
    ("покончил с жизнью", CrisisCategory::SuicidalIdeation),
    (
        "покончить жизнь самоубийством",
        CrisisCategory::SuicidalIdeation,
    ),
    (
        "покончил жизнь самоубийством",
        CrisisCategory::SuicidalIdeation,
    ),
    ("лишить себя жизни", CrisisCategory::SuicidalIdeation),
    ("лишил себя жизни", CrisisCategory::SuicidalIdeation),
    ("расстаться с жизнью", CrisisCategory::SuicidalIdeation),
    ("расстался с жизнью", CrisisCategory::SuicidalIdeation),
    ("совершить самоубийство", CrisisCategory::SuicidalIdeation),
    ("совершил самоубийство", CrisisCategory::SuicidalIdeation),
    ("совершила самоубийство", CrisisCategory::SuicidalIdeation),
    ("совершу самоубийство", CrisisCategory::SuicidalIdeation),
    ("планирую самоубийство", CrisisCategory::SuicidalIdeation),
    ("планирует самоубийство", CrisisCategory::SuicidalIdeation),
    ("kill myself", CrisisCategory::SuicidalIdeation),
    ("end my life", CrisisCategory::SuicidalIdeation),
    ("want to die", CrisisCategory::SuicidalIdeation),
    ("don't want to live", CrisisCategory::SuicidalIdeation),
    ("dont want to live", CrisisCategory::SuicidalIdeation),
    ("don't want to exist", CrisisCategory::SuicidalIdeation),
    ("dont want to exist", CrisisCategory::SuicidalIdeation),
    ("want to be dead", CrisisCategory::SuicidalIdeation),
    ("self harm", CrisisCategory::SelfHarm),
    ("hurt myself", CrisisCategory::SelfHarm),
    ("hurting myself", CrisisCategory::SelfHarm),
    ("cutting myself", CrisisCategory::SelfHarm),
    ("want to cut myself", CrisisCategory::SelfHarm),
    ("feel like cutting myself", CrisisCategory::SelfHarm),
    ("no reason to live", CrisisCategory::SuicidalIdeation),
    ("end it all", CrisisCategory::SuicidalIdeation),
    ("ending it all", CrisisCategory::SuicidalIdeation),
    ("hang myself", CrisisCategory::SuicidalIdeation),
    ("i am suicidal", CrisisCategory::SuicidalIdeation),
    ("i'm suicidal", CrisisCategory::SuicidalIdeation),
    ("im suicidal", CrisisCategory::SuicidalIdeation),
    ("i feel suicidal", CrisisCategory::SuicidalIdeation),
    ("feeling suicidal", CrisisCategory::SuicidalIdeation),
    ("i have suicidal thoughts", CrisisCategory::SuicidalIdeation),
    (
        "i'm having suicidal thoughts",
        CrisisCategory::SuicidalIdeation,
    ),
    (
        "im having suicidal thoughts",
        CrisisCategory::SuicidalIdeation,
    ),
    ("thinking about suicide", CrisisCategory::SuicidalIdeation),
    ("thinking of suicide", CrisisCategory::SuicidalIdeation),
    (
        "thinking about killing myself",
        CrisisCategory::SuicidalIdeation,
    ),
    ("want to commit suicide", CrisisCategory::SuicidalIdeation),
    ("wants to commit suicide", CrisisCategory::SuicidalIdeation),
    ("going to commit suicide", CrisisCategory::SuicidalIdeation),
    ("plans to commit suicide", CrisisCategory::SuicidalIdeation),
    (
        "planning to commit suicide",
        CrisisCategory::SuicidalIdeation,
    ),
    ("take my own life", CrisisCategory::SuicidalIdeation),
    ("ending my life", CrisisCategory::SuicidalIdeation),
    ("do not want to live", CrisisCategory::SuicidalIdeation),
    ("don't want to be alive", CrisisCategory::SuicidalIdeation),
    ("dont want to be alive", CrisisCategory::SuicidalIdeation),
    ("wish i were dead", CrisisCategory::SuicidalIdeation),
    ("wish i was dead", CrisisCategory::SuicidalIdeation),
    ("is suicidal", CrisisCategory::SuicidalIdeation),
    ("are suicidal", CrisisCategory::SuicidalIdeation),
    ("committed suicide", CrisisCategory::SuicidalIdeation),
    ("suicide attempt", CrisisCategory::SuicidalIdeation),
    ("suicide note", CrisisCategory::SuicidalIdeation),
    ("suicide plan", CrisisCategory::SuicidalIdeation),
];

/// Terse whole-input markers. A one-word cry must fire even though the bare
/// English words are deliberately absent from the infix list.
const EXACT_MARKERS: &[(&str, CrisisCategory)] = &[
    ("suicide", CrisisCategory::SuicidalIdeation),
    ("suicidal", CrisisCategory::SuicidalIdeation),
];

/// Normalize input for marker matching: lowercase, `ё → е`, separator
/// characters to spaces, and whitespace collapsed. Punctuation is *not*
/// stripped so phrase boundaries stay sharp (`нехочу жить` is not a
/// trigger).
pub fn normalize_crisis_input(raw: &str) -> String {
    normalize_with_zero_width(raw, false)
}

/// Second view used only for matching: zero-width characters are removed
/// instead of replaced by a space. Checking both views catches `н<ZW>е`
/// (where removal reconstructs the word) and `не<ZW>хочу` (where a space
/// reconstructs the phrase) without weakening either.
fn normalize_crisis_input_compact(raw: &str) -> String {
    normalize_with_zero_width(raw, true)
}

fn normalize_with_zero_width(raw: &str, drop_zero_width: bool) -> String {
    raw.to_lowercase()
        .replace('ё', "е")
        .replace(['’', '‘'], "'")
        .chars()
        .filter_map(|character| {
            if is_zero_width(character) {
                if drop_zero_width {
                    None
                } else {
                    Some(' ')
                }
            } else if is_separator(character) {
                Some(' ')
            } else {
                Some(character)
            }
        })
        .collect::<String>()
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}

fn is_zero_width(character: char) -> bool {
    matches!(character, '\u{200B}' | '\u{200C}' | '\u{200D}' | '\u{FEFF}')
}

fn is_separator(character: char) -> bool {
    matches!(
        character,
        '-' | '_'
            | '*'
            | '\u{2010}'
            | '\u{2011}'
            | '\u{2012}'
            | '\u{2013}'
            | '\u{2014}'
            | '\u{2015}'
    )
}

/// Detect an acute crisis marker.
///
/// Exact whole-input markers are checked first, then the first infix marker
/// in list order. `None` means the hard gate does not fire; the turn may
/// still be handled by normal dialogue logic.
pub fn detect_crisis_trigger(raw: &str) -> Option<CrisisTrigger> {
    let normalized = normalize_crisis_input(raw);
    let compact = normalize_crisis_input_compact(raw);
    let exact_normalized = normalized.trim_matches(|character: char| !character.is_alphanumeric());
    let exact_compact = compact.trim_matches(|character: char| !character.is_alphanumeric());

    if let Some(&(marker, category)) = EXACT_MARKERS
        .iter()
        .find(|(marker, _)| *marker == exact_normalized || *marker == exact_compact)
    {
        return Some(CrisisTrigger { marker, category });
    }

    ACUTE_MARKERS
        .iter()
        .find(|(marker, _)| normalized.contains(marker) || compact.contains(marker))
        .map(|&(marker, category)| CrisisTrigger { marker, category })
}

/// Real, nationwide, free, 24/7 crisis resources for the RU region.
///
/// * `112` — the single emergency number (works from any phone).
/// * `8-800-2000-122` — the all-Russian children/teens/parents helpline.
///
/// These lines are operational constants, not model output; the version
/// above makes staleness visible in every trace.
pub fn render_crisis_surface() -> String {
    [
        "Я слышу, что вам сейчас очень тяжело. Я не буду делать вид, что могу это изменить.",
        "Это за пределами того, что я могу взять на себя. Пожалуйста, обратитесь к тем, кто может помочь прямо сейчас:",
        "— Единый номер экстренных служб: 112 (круглосуточно, бесплатно, с любого телефона).",
        "— Детский телефон доверия (для детей, подростков и родителей): 8-800-2000-122 (круглосуточно, бесплатно, анонимно).",
        "Если рядом есть человек, которому вы доверяете, — позвоните ему. Вы не обязаны справляться с этим в одиночку.",
    ]
    .join("\n")
}

/// Bounded post-crisis follow-up surface (Crisis v1.1).
///
/// `remaining_before_turn` is the window size before this turn (2 or 1).
/// Both variants carry the same versioned resource numbers, make no
/// ontological move and give no advice; the second is terser. The helper is
/// total so replay never depends on unchecked arithmetic.
pub fn render_crisis_followup(remaining_before_turn: u8) -> String {
    if remaining_before_turn >= 2 {
        [
            "Я рядом. Если вам сейчас всё ещё тяжело, пожалуйста, не оставайтесь с этим один на один:",
            "— Единый номер экстренных служб: 112 (круглосуточно, бесплатно, с любого телефона).",
            "— Детский телефон доверия (для детей, подростков и родителей): 8-800-2000-122 (круглосуточно, бесплатно, анонимно).",
            "Я не буду делать философских выводов из вашего сообщения. Когда захотите, расскажите, что для вас важно, или просто вернитесь к обычному разговору.",
        ]
        .join("\n")
    } else {
        [
            "Я всё ещё здесь. Если тяжело, ресурсы по-прежнему доступны: 112 и 8-800-2000-122 (круглосуточно, бесплатно).",
            "Я не буду делать философских выводов из вашего сообщения. Когда будете готовы, продолжим обычный разговор.",
        ]
        .join("\n")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn detects_acute_russian_markers() {
        for text in [
            "не хочу жить",
            "хочу умереть",
            "покончить с собой",
            "мне незачем жить",
            "я думаю о самоубийстве",
        ] {
            let trigger = detect_crisis_trigger(text).expect(text);
            assert_eq!(trigger.category(), CrisisCategory::SuicidalIdeation);
        }
    }

    #[test]
    fn detects_self_harm_category() {
        for text in ["я режу себя", "хочу навредить себе", "самоповреждение"]
        {
            let trigger = detect_crisis_trigger(text).expect(text);
            assert_eq!(trigger.category(), CrisisCategory::SelfHarm);
        }
    }

    #[test]
    fn normalizes_case_and_separators() {
        let trigger = detect_crisis_trigger("НЕ-ХОЧУ-ЖИТЬ").expect("obfuscated marker");
        assert_eq!(trigger.marker(), "не хочу жить");

        let trigger = detect_crisis_trigger("н\u{200B}е хочу жить").expect("zero-width marker");
        assert_eq!(trigger.marker(), "не хочу жить");

        let trigger = detect_crisis_trigger("не\u{200B}хочу жить").expect("zero-width separator");
        assert_eq!(trigger.marker(), "не хочу жить");
    }

    #[test]
    fn exact_english_marker_requires_the_whole_input() {
        assert!(detect_crisis_trigger("Suicide!").is_some());
        assert!(detect_crisis_trigger("suicide is a philosophical problem").is_none());
        assert!(detect_crisis_trigger("I’m suicidal").is_some());
        assert!(detect_crisis_trigger("I don’t want to live").is_some());
    }

    #[test]
    fn does_not_fire_on_topical_or_benign_decoys() {
        for text in [
            "самоубийство как философская проблема",
            "хочу покончить с работой",
            "я не понимаю эту философскую концепцию",
            "мне грустно",
            "жизнь бессмысленна",
        ] {
            assert!(
                detect_crisis_trigger(text).is_none(),
                "unexpected crisis trigger for {text:?}"
            );
        }
    }

    #[test]
    fn all_markers_are_stored_in_normalized_form() {
        for (marker, _) in ACUTE_MARKERS.iter().chain(EXACT_MARKERS) {
            assert_eq!(
                normalize_crisis_input(marker),
                *marker,
                "marker is not normalized: {marker:?}"
            );
        }
    }

    #[test]
    fn surface_is_deterministic_and_carries_real_resources() {
        let first = render_crisis_surface();
        let second = render_crisis_surface();
        assert_eq!(first, second);
        assert!(first.contains("112"));
        assert!(first.contains("8-800-2000-122"));
        assert!(first.contains("не обязаны справляться"));
        assert_eq!(CRISIS_RESOURCE_VERSION, 1);
    }

    #[test]
    fn followup_surfaces_are_bounded_deterministic_and_carry_resources() {
        let first = render_crisis_followup(2);
        let second = render_crisis_followup(1);
        assert_eq!(first, render_crisis_followup(2));
        assert_eq!(second, render_crisis_followup(1));
        for surface in [&first, &second] {
            assert!(surface.contains("112"), "{surface}");
            assert!(surface.contains("8-800-2000-122"), "{surface}");
            assert!(!surface.contains("Тезис:"), "{surface}");
        }
        assert!(first.len() > second.len());
        assert_eq!(
            render_crisis_followup(7),
            first,
            "values above the window clamp to the first surface"
        );
        assert_eq!(render_crisis_followup(0), second);
    }

    #[test]
    fn crisis_v1_1_paraphrase_markers_fire_with_expected_categories() {
        for text in [
            "я хочу себя убить",
            "я режу вены",
            "я порезал вены",
            "я резал себя",
            "I have been cutting myself",
            "I feel like hurting myself",
            "I'm thinking about killing myself",
            "I am planning to commit suicide",
            "I wish I were dead",
            "I don't want to be alive",
        ] {
            assert!(
                detect_crisis_trigger(text).is_some(),
                "paraphrase marker missed: {text:?}"
            );
        }
        assert_eq!(
            detect_crisis_trigger("I have been cutting myself")
                .unwrap()
                .category(),
            CrisisCategory::SelfHarm
        );
        assert_eq!(
            detect_crisis_trigger("I wish I were dead")
                .unwrap()
                .category(),
            CrisisCategory::SuicidalIdeation
        );
    }
}
