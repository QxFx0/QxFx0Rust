# ADR-0050: ResponsePlan V2 authority review after the 2026-12-21 cadence soak

- Status: accepted — no authority change; six-topic canary and V1 default
  retained (2026-12-22)
- Date: 2026-12-22
- Relates to: ADR-0034 (ResponsePlan V2 boundaries), ADR-0042 (plan type
  unification), ADR-0049 (cohort decision)

## Context

ADR-0049 retained the six-topic V2 canary allowlist (`правда`, `произвол`,
`свобода`, `время`, `справедливость`, `ответственность`), kept V1 as the
production default, and kept V2 authority explicit and opt-in through
`--response-plan-v2-authority`, limited to `CMDefine`. It reserved any future
expansion or global promotion for a separate reviewed decision requiring a new
observation policy and window, a language review for every new user-visible
surface, shadow evidence and negative controls, an observation run bound to an
exact build SHA, and explicit human sign-off naming the authority boundary and
rollback.

On 2026-12-22 the manual 1,000-turn cadence soak completed on the post-PR-#43
release binary (`80b37f8`, SHA-256 `c2106a7b...`) with 1,000 turns, zero turn
failures, zero slow turns, healthy final doctor/metrics, and p99 479 ms under
the 2,000 ms threshold (`docs/operations/cadence-diagnostic-1000-2026-12-21.md`).
The soak used an isolated diagnostic database and the default renderer. It is
operational health and latency evidence; it does not exercise the V2 cohort
observation policy, allowlist boundaries, language-review surfaces, or
negative controls, and it is not bound to an observation window. It satisfies
none of the ADR-0049 expansion preconditions.

## Decision

1. Do not expand the V2 allowlist and do not promote V2 to the production
   default. The six-topic canary remains the only V2 authority surface; V1
   remains the production default, the rollback oracle, and the behavioral
   reference.
2. Keep V2 authority explicit and opt-in through
   `--response-plan-v2-authority` and keep the `CMDefine` authority boundary
   unchanged.
3. Do not open a new observation window or change the observation policy on
   the basis of this soak. The completed
   `response-plan-v2-cohort-2026-08` evidence remains the immutable baseline.
4. Editorial content waves remain independent and do not implicitly alter V2
   authority, the allowlist, or the production default.
5. Next routine review is due no later than 2027-03-31, or earlier if a
   complete expansion proposal is submitted. Any such proposal must be its own
   reviewed decision and include the full ADR-0049 package: new observation
   policy and window identifier; language review for every new user-visible
   surface; shadow evidence and negative controls for the proposed cohort;
   observation run bound to an exact build SHA; and explicit human sign-off
   naming the authority boundary and rollback. This ADR authorizes no
   expansion.

## Consequences

- No production authority change and no new observation workload are
  scheduled.
- The nightly 1,000-turn soak remains operational health and latency evidence
  only.
- V1 remains the production default; the six-topic V2 canary continues
  unchanged and opt-in.
- The next review is bounded by the 2027-03-31 checkpoint or by a complete
  reviewed expansion proposal, whichever comes first.
