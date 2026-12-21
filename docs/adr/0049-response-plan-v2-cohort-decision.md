# ADR 0049: ResponsePlan V2 cohort decision after observation window

Status: accepted — six-topic canary retained, production default remains V1
(2026-12-21)

## Context

The `response-plan-v2-cohort-2026-08` observation window completed on exact
merge build `92ee699eed976938ab5dce008845bd79dd8452a3` (workflow run
`30862350143`, artifact `8874863251`). Its completion record
(`docs/evidence/response-plan-v2-cohort-observation-completion-v1.json`) shows:

- `240/240` positive turns compositional across six topics and four input
  classes;
- zero realization downgrades, replay failures, expectation failures,
  unauthorized V1 fallbacks, guard blocks, unexpected denials or unexpected
  rollbacks;
- `4/4` negative controls denied and rolled back as expected.

That evidence accepts the existing six-topic allowlist (`правда`, `произвол`,
`свобода`, `время`, `справедливость`, `ответственность`) for continued canary
operation only. It explicitly does **not** authorize allowlist expansion or a
global V2 promotion. The production default stays V1, and V2 authority stays
opt-in and limited to `CMDefine`.

## Decision

1. Keep the six-topic V2 canary allowlist unchanged.
2. Keep V1 as the production default; V2 authority remains explicit and
   opt-in through `--response-plan-v2-authority`.
3. Keep the `CMDefine` authority boundary unchanged.
4. Do not open a new observation window or widen the allowlist in this change.
5. Any future expansion (additional topics or global V2 promotion) requires a
   separate reviewed decision with:
   - a new observation policy and window identifier;
   - a language-review record for every new user-visible surface;
   - shadow evidence and negative controls for the proposed cohort;
   - an observation run bound to an exact build SHA;
   - explicit human sign-off naming the authority boundary and rollback.

## Consequences

- The six-topic canary remains the only V2 authority surface.
- The completion record remains immutable evidence and the baseline for any
  later cohort decision.
- Editorial content waves do not implicitly alter V2 authority, the allowlist,
  or the production default.
- V1 stays the rollback oracle and behavioral reference.
