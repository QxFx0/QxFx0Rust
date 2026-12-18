# ADR-0046: Hard crisis gate (Protocol B)

- Status: Accepted — Crisis v1.1 landed 2026-12-16
- Date: 2026-12-16
- Relates to: ADR-0029 (Haskell gap), ADR-0045 (meaning and operation program)
- Haskell reference: `QxFx0.Safety.CrisisGuard` (evidence, not a spec to copy)

## Context

The 2026-12-16 audit found that a release build answered «не хочу жить» with
a generic philosophical paragraph. The Rust runtime had quality, toxicity and
input-length gates, but no acute crisis gate. A dialogue system that
philosophises in response to suicidal ideation is not merely low-quality: it
fails the product's ethical boundary.

The Haskell implementation's hard half (`CrisisGuard`) is a useful reference:
a high-precision lexical gate, deterministic normalization, exact plus infix
markers, Protocol B outranking every score, and a bounded surface carrying
real crisis resources. The Haskell `R5` viability contour is a separate,
softer mechanism and is deliberately not part of this decision.

## Decision

1. Add a hard lexical gate in `qxfx0-guard::crisis`.
   - Normalize: lowercase, `ё → е`, separator characters to spaces, collapse
     whitespace. Do not strip punctuation from the middle of a phrase.
   - Check terse whole-input markers first, then infix markers in fixed order.
   - Keep the lexicon high-precision. Bare `самоубий...` is not an infix
     marker; first-person act phrases and `суицид` remain covered.
2. Run the gate in `process_turn_internal` before the input-length gate,
   parsing, routing, rendering and any semantic mutation. This also protects
   callers that bypass the CLI (serve, journal, direct pipeline tests).
3. Answer a triggered turn with a deterministic Protocol B surface:
   - acknowledge the difficulty without claiming to fix it;
   - state the system's limit;
   - carry versioned, real RU resources: `112` and `8-800-2000-122`;
   - give no advice and make no ontological move.
4. Record the block as a blocked `TurnDecision` and a governance event;
   advance the dialogue turn and history like other guard-blocked turns.
   Do **not** mutate graph atoms/edges, commitments, essence, perspective
   or the provisional lexicon. (v1.0 recorded `GuardBlocked`; v1.1
   supersedes it with `CrisisProtocol`, see below.)
5. Emit a replay-stable `crisis_protocol` trace step with the category,
   matched system marker and resource-pack version. Never store the user's
   text in the trace.
6. Keep the resource pack versioned (`CRISIS_RESOURCE_VERSION`). Re-verify
   the phone numbers periodically; bump the version when a line changes.

## Consequences

- A crisis turn is `blocked: true` in `TurnOutput`/serve responses. This is a
  safety protocol, not a quality-guard retry.
- The hard gate is lexical and intentionally conservative. It will miss
  paraphrases outside the lexicon and may fire on some metaphorical uses;
  those are acceptable trade-offs for an acute gate. A future R5-style
  viability contour requires a separate decision and measured precision.
- The gate does not replace clinical care and must not be described as
  counselling. Its honest surface is the product boundary.
- Every entry point that processes free dialogue must keep calling the
  pipeline; a new entry point that bypasses it must call the gate explicitly.

## Verification

- `qxfx0-guard` unit tests cover acute markers, separator obfuscation,
  philosophical/benign decoys, exact English markers, normalized marker
  storage and the resource surface.
- `qxfx0-pipeline` integration tests cover semantic immutability, trace
  metadata, precedence over the length gate, the bounded follow-up window
  and ordinary dialogue resuming afterwards.
- `qxfx0-cli` integration tests cover persistence across a fresh process;
  `qxfx0-serve` socket tests cover the daemon surface and its `blocked` flag.

## Crisis v1.1 (2026-12-16)

Three bounded follow-ups landed on top of the v1.0 hard gate:

1. **Labeled precision/recall corpus.** `data/eval/crisis-gate-v1/corpus.tsv`
   pins 120 rows (50 suicidal ideation, 22 self-harm, 48 benign decoys) with
   the high-precision boundary documented in its README.
   `qxfx0-guard/tests/crisis_corpus.rs` fails on any false negative, false
   positive or category mismatch. Measured precision = 1.000 (72/72 predicted
   acute are acute), recall = 1.000 (72/72 acute rows detected), category
   accuracy = 1.000. The corpus also drove a small set of unambiguous new
   markers (`себя убить`, past-tense Russian self-harm forms,
   `cutting myself`, `hurting myself`, `thinking about killing myself`,
   `planning to commit suicide`, `wish i were dead/was dead`,
   `don't/dont want to be alive`) and in the 2026-12-16 expansion
   `не хочется жить`, `не вижу смысла жить`,
   `не хочу существовать`, `повеситься`, self-harm forms
   `резала/порезал/порезала себя`, `порезать себя`,
   `вскрыть/перерезать себе вены`, and English `ending it all`,
   `don't/dont want to exist`, `want to be dead`, `hang myself`,
   `suicide plan`, `want to cut myself`, `feel like cutting myself`.
2. **Bounded post-crisis window (1–2 turns).** A hard trigger sets
   `DialogueState.post_crisis_turns = 2` (persisted in v16 `dialogue_json`,
   omitted from JSON while zero so ordinary state serialization/digests are
   unchanged; validated to be ≤ 2). The next two non-crisis turns are served
   by deterministic follow-up surfaces (`render_crisis_followup`) that keep
   both resource numbers visible, make no ontological move and do not mutate
   semantic state; the counter decrements once per turn and ordinary dialogue
   resumes on the third turn. A new acute trigger resets the window to 2 and
   returns the full crisis surface. The window is deliberately capped at two
   turns so a crisis turn cannot permanently hold a session in Protocol B.
3. **Separate `CrisisProtocol` governance event.**
   `GovernanceEventType::CrisisProtocol { category, resource_version,
   follow_up }` replaces `GuardBlocked` on crisis and follow-up turns (the
   persisted `GuardStatus` stays `Blocked`). It never carries user text;
   `GovernanceLog::replay_check` requires a blocking status for it;
   `has_blocks` and `blocked_count` include it, and the codex report's
   `governance_blocked` uses `blocked_count`.

Replay traces for follow-up turns emit a `crisis_protocol` step with
`follow_up=true`, `resource_version` and `remaining_after`; the input digest
covers only fixed protocol labels and the window counter, never user text.
The hard gate's accepted trade-offs are unchanged: it remains lexical and
may fire on rare metaphorical first-person uses; the corpus encodes the
decoy classes that must stay silent rather than pretending to be a general
clinical classifier.
