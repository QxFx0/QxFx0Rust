# Cadence-preserving diagnostic soak — 2026-12-21

## Scope and immutable evidence

This manual 1,000-turn soak was run on the host after PR #43 merged as
`80b37f8d2c12b01a85df332dc90308d3e65fec6c`. It used the local release binary
`/home/liskil/QxFx0Rust/target/release/qxfx0` (QxFx0 Rust v0.1.1, SHA-256
`c2106a7b89477d0f55cd94327184216c727525b07faa71ade2fb7c40540a153d`), built
from the merged tree (`80b37f8` tree `55ea7528...` equals the merged branch
head `26835fe`). The launcher was `scripts/diagnostic-soak-1000.sh` with its
twelve-prompt cyclic workload, the production default renderer
(`audited_plan` in every turn diagnostic), a 60-second cadence, and the strict
2,000 ms external response threshold. It created a new isolated diagnostic
database and did not modify production state, completed pilot artifacts,
service units, routing, renderer authority, or persisted production data.

The immutable runtime evidence is under
`/home/liskil/QxFx0Runtime/soaks/qxfx0-soak-20261221T125232Z`:

- `pilot.status` and `pilot.report` are the terminal launcher records;
- `pilot.log` records the complete outer invocation wall-clock per turn;
- `turns.jsonl` contains opt-in per-turn CLI, database, SQLite, pipeline, and
  host diagnostics;
- `summary.report` is the read-only report derived from those files;
- `pilot.db` is the isolated diagnostic database.

| Evidence file | SHA-256 |
| --- | --- |
| `pilot.status` | `185f0cda38e14ad4ffd4b0004f08afab8556949ae6874019bf767de06f51f853` |
| `pilot.report` | `f1d268bbfe7b84d31f97602ea5344edaabb8321c929a9bbc2ac8df3e71b01533` |
| `summary.report` | `4e658a129f3a47efd508224d0002007a3a5a8545067f96e00cfb9c6afb972835` |
| `pilot.log` | `06f0b8bfd8efb907c6dc723ae9c48bc6762fbd859444d49eee68a26eb2cc4818` |
| `turns.jsonl` | `6836fbf1fede31bc1dd01871e95e0c8041dea55ac32d3e5c5a975bbc6fa5f260` |

The soak ran from `2026-12-21T12:52:32Z` through `2026-12-22T05:38:23Z`
(16 h 45 m 51 s), completing all 1,000 turns. The small difference from exact
60-second start-to-start spacing is the measured turn execution time between
the script's sleeps; cadence was not accelerated or batched.

## Completeness and health

The JSONL contains exactly 1,000 records numbered 1–1,000 with no gaps, and
the `SOAK_TURN` numbers in `pilot.log` match them one-for-one. Every record
has both `cli_process_ms` and internal `total_ms`; no turn is blocked.
Diagnostics recorded `schema=qxfx0.turn-diagnostics.v1`,
`renderer_authority=audited_plan`, families `CMDefine`, `CMConnect`, and
`CMHypothesis`, and host `linux` / `x86_64` / 16-way parallelism.

| Measure | Result |
| --- | ---: |
| Turns | 1,000 |
| Turn failures | 0 |
| Per-turn health checks | not sampled by this diagnostic launcher |
| Blocked turns | 0 |
| Slow turns (>2,000 ms) | 0 |
| Final doctor | healthy |
| Final metrics | healthy |

The launcher's `health_failures=0` status field is a fixed placeholder, not a
per-turn health measurement. The successful final `doctor` and `metrics`
commands (`final_doctor_ok=1`, `final_metrics_ok=1`) are the health evidence
for this diagnostic run.

## External wall-clock result

`latency_ms` includes the full launcher invocation of `qxfx0 ... turn`.

| Measure | Result |
| --- | ---: |
| p50 | 406 ms |
| p95 | 453 ms |
| p99 | 479 ms |
| Maximum | 710 ms |
| Turns >500 ms / >1 s / >2 s | 5 / 0 / 0 |

The five slowest external turns were all well below the strict threshold:

| Turn | UTC | External wall-clock |
| ---: | --- | ---: |
| 31 | 2026-12-21T13:22:45Z | 710 ms |
| 7 | 2026-12-21T12:58:35Z | 695 ms |
| 19 | 2026-12-21T13:10:40Z | 644 ms |
| 674 | 2026-12-22T00:10:18Z | 534 ms |
| 391 | 2026-12-21T19:25:12Z | 505 ms |

## Stage timing and spike evidence

| Timing | p50 | p95 | p99 | Observed maximum |
| --- | ---: | ---: | ---: | ---: |
| CLI main-to-record | 319 ms | 358 ms | 383 ms | 610 ms (turn 31) |
| DB open | 1 ms | 1 ms | 2 ms | 44 ms (turn 1) |
| DB load | 14 ms | 18 ms | 19 ms | 25 ms (turn 674) |
| Semantic selection | 0 ms | 0 ms | 0 ms | 0 ms |
| Plan/render | 20 ms | 28 ms | 29 ms | 30 ms (turn 353) |
| Guard | 0 ms | 0 ms | 0 ms | 0 ms |
| DB save total | 18 ms | 25 ms | 49 ms | 85 ms (turn 391) |
| SQLite write lock | 2 ms | 4 ms | 5 ms | 6 ms (turn 704) |
| SQLite commit/possible checkpoint | 11 ms | 19 ms | 41 ms | 81 ms (turn 391) |
| Internal total | 316 ms | 355 ms | 380 ms | 607 ms (turn 31) |

The greatest outer-minus-CLI difference was 123 ms on turn 687 (471 ms
external, 348 ms CLI). It is small and does not resemble the multi-second
spikes observed in earlier historical pilots.

The highest internal turn was 31: 607 ms total, 610 ms CLI, and 710 ms
external. Its largest measured components were 540 ms input normalization
(273 ms morphology init and 261 ms adjective lexicon init in a fresh process;
blob warm 0 ms), 29 ms plan/render, and 13 ms DB save (11 ms
commit/checkpoint). All five turns over 500 ms coincide with this bounded
per-process morphology/adjective-lexicon initialization; this is ordinary
first-use cost and not a slow-turn event.

## Interpretation

This run reproduces the original cadence and measures the whole process
boundary, and it did not reproduce a multi-second latency spike. It does not
establish a causal explanation for the earlier historical multi-second spikes,
but it establishes that, for this 16.75-hour window and workload, neither the
Rust pipeline nor SQLite persistence shows a latent tail large enough to fail
the strict gate. The latency baseline is higher than the 2026-07-28
`legacy_shadow` pilot (p50 406 ms vs 119 ms, p99 479 ms vs 172 ms), but the
renderer/workload defaults differ and this run isolates no regression cause;
the observed tail remains bounded by per-process init and far below 2,000 ms.
There is no evidence for a renderer, semantic-selection, SQLite-lock,
checkpoint, or launcher regression requiring a fixing PR.

## Go / no-go decision

**GO — operational health and latency gate satisfied for this soak.** The
diagnostic strict gate is satisfied: zero turn failures, zero blocked turns,
zero turns over 2 seconds, p50 406 ms, p95 453 ms, p99 479 ms, and healthy
final doctor and metrics. The nightly cadence soak continues as operational
health and latency evidence.

**NO-GO — do not change renderer rollout, ResponsePlan V2 authority, or cut a
release from this result.** This is operational performance evidence, not
authority or semantic-parity evidence. The production default remains V1, the
six-topic V2 canary and `CMDefine` boundary remain unchanged, and the
post-soak V2 review is recorded in ADR-0050. Any future diagnostic pilot must
use a new artifact directory and keep the same outer/process diagnostics.
