# ADR-0016: Controlled authority for audited plan rendering

- Status: Accepted
- Date: 2026-07-27

## Context

The `audited_v1` response plan can identify exact admitted claims, but legacy
rendering still reads the broad runtime graph. Its output may therefore differ
from the plan even when the plan itself is correct.

## Decision

Introduce explicit `RendererAuthority` with `legacy_shadow` as the default
and `audited_plan` as an opt-in CLI flag. In both modes, renderer trace records
whether a topic-backed plan surface was available and whether it matched the
returned output.

`audited_plan` resolves surfaces only by `PredicateRef` through the admitted
topic registry. It validates topic, canonical proposition, role-specific
predicate references, discourse structure and dialogue obligation before
rendering. It has no runtime graph input. Any non-topic ready plan or fallback
continues through the established route contract.

## Consequences

The 30-topic corpus gate now checks exact curated plan surfaces in fresh and
shared sessions, including punctuation and morphology embodied by the reviewed
leaves. The default surface remains unchanged until rollout explicitly enables
the flag. A new soak pilot must run with `--render-audited-plan` before the
flag can become the default.

## Addendum — разнообразие предложений рендерера (2026-12-16)

После расширения корпуса до 141 допущенной темы `renderer-audit` показал
141/141 уникальных ответа и открытия, но 140 повторов на уровне предложений:
финальная проверочная фраза `Проверка: верно ли это?` была универсальной для
всех тем. Это нарушало обязательство `CheckAgreement` не по смыслу, а по
поверхности: аудитор не различал, о каком тезисе идёт проверка.

Решение ограничено рендерером и не меняет admission-границу, семантику или
состав планов:

- `check_sentence` строит вопрос из уже проверенной поверхности тезиса:
  `Проверка: верно ли, что {тезис}?`; конечная пунктуация тезиса снимается,
  чтобы не появлялись `??`/`?!`;
- фраза детерминирована и зависит только от допущенной поверхности тезиса,
  поэтому seed не нужен, а replay и сохранённые ответы остаются стабильными;
- `renderer-audit` и `qxfx0-cli`-тесты требуют нулевого числа повторённых
  предложений (`unique_sentences == total_sentences`,
  `repeated_sentence_kinds == 0`, `max_repeated_sentence.count == 1`);
- структурный корпус и unit-тест рендерера закрепляют новую поверхность для
  всех 141 темы и для регрессионной поверхности двух- и трёхзвенных планов.

Обычный `legacy_shadow` остаётся доступен через `--render-legacy` и не
меняется; по умолчанию действует `audited_plan`, поэтому новая проверочная
фраза видна в штатном ответе допущенных тем. Верификация среза включает
seeded replay-последовательность ходов с кризисными окнами, полный
структурный корпус, `renderer-audit` и существующий restart-soak.
