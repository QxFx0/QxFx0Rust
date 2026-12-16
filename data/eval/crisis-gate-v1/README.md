# Crisis gate v1.1 labeled corpus

Executable precision/recall regression set for `qxfx0_guard::crisis::detect_crisis_trigger`.
Rows are TSV: `id`, `label` (`suicidal_ideation`, `self_harm`, `benign`), `text`.

- The acute rows are genuine first-person/act-specific crisis statements, including
  obfuscation (case, hyphen separators, `ё`), exact one-word English markers and
  high-precision paraphrases added in Crisis v1.1.
- The benign rows encode the gate's documented high-precision boundary:
  philosophical pessimism, exhausting but non-crisis tiredness, topical literary
  discussion of suicide, black humour, benign objects (`покончить с работой`,
  `убить время`, `резать хлеб`) and English words used non-crisis.
- This corpus is deliberately not a general toxicity/sentiment benchmark. The hard
  gate is lexical and conservative; rare lexical false positives on metaphorical
  first-person phrases are an accepted trade-off (ADR-0046). Bare `суицид` is an
  infix marker inherited from the Haskell reference, so a topical sentence such as
  «статья о суициде» will fire; the corpus therefore uses `самоубийство` for its
  topical decoys and does not claim clinical-classifier precision.

`qxfx0-guard/tests/crisis_corpus.rs` computes binary precision/recall and category
accuracy on this file and fails the build on any false negative, false positive or
category mismatch. The pinned set is 50 suicidal-ideation rows, 22 self-harm rows
and 48 benign rows (120 total).

Measured on 2026-12-16 against Crisis v1.1:

```text
precision = 1.000 (72/72 predicted acute are acute)
recall    = 1.000 (72/72 acute rows detected)
category  = 1.000 (72/72 detected acute rows carry the labeled category)
```
