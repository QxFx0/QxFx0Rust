# Editorial wave 1 — inventory (2026-09-14) + first drill feed

## Operator-DB finding: empty by evidence

Scanned all operator databases for `promotion_overlays` rows:

- `/home/liskil/state/qxfx3.db` — no promotion tables (old schema)
- `/home/liskil/QxFx0Backups/automatic/*.db` (14 files, 2026-08-30…09-13):
  only `qxfx0-20260911/12/13` carry promotion tables, all with
  **0 overlays and 0 evaluations**.

No overlay was ever drafted, let alone released, in any operator
database. There is nothing to export and nothing to merge. This
directory records the empty finding so the next wave starts from
fact, not assumption.

## First drill feed (same day, throwaway DB — not operator state)

Because no operator DB will ever grow Promoted edges under the
default no-network build, wave 1 was drilled offline: 32-turn
scratch DB × pilot quarantine file → overlay `overlay-2aa2a46b`
(4 predicates, both evaluation legs passed, released inside the
drill DB only). Feed: `overlay-2aa2a46b.json`. Human review scaffold:
`REVIEW.md` — initially all four verdicts EMPTY and packs untouched;
verdicts were recorded 2026-09-16 and the wave was merged into
`philosophy-core-v1` on 2026-12-20 (see `REVIEW.md` «Merge outcome»).

## Wave-1 outcome (2026-12-20)

All four predicates admitted: #1–#3 with reworded surfaces, #4 as-is
(grounds in `REVIEW.md`). They landed in `philosophy-core-v1` only as
curated authority/background facts (`fact.vlast_poriadok`,
`fact.doverie_vozmozhnost`, `fact.dolg_dolzhenstvovanie`,
`fact.zhizn_protsess`), plus `concept.возможность` (`semantic_object`):
concepts 178 → 179, pack facts 291 → 295. The audited profile remains
141 topics / 291 admitted statements; the four background facts are
outside it. `overlay-2aa2a46b.json` and `relations.json` untouched,
no thematic overlay or `SPECS` entry added (catalog only re-pinned the
core manifest digest). Refused/deferred: none in wave-1.

## Procedure for a non-empty wave (when Released overlays exist)

1. `qxfx0 promotion export-pack <version> --out wave-N/<version>.json`
   per Released overlay (refuses anything but Released; never
   overwrites).
2. Group the exported predicates by topic (one section per topic).
3. Human review per predicate: admit into pack sources, refuse with
   reason, or defer. Record all three lists here.
4. Rebuild the pack; pack gates (census/parse/doctor) must pass.
5. Only then: next promotion cycle may reference the admitted content.

Automation stops at step 1 — graph effect comes only from editorial
admission (ADR-0043 U5.4).
