# Editorial wave 1 — human review (verdicts recorded, merged)

## Provenance (drill, not operator state)

- Drill DB `/tmp/opencode/wave1/wave.db` (throwaway): 32 turns,
  session `wave-drill`, covering 16 import-overlapping topics.
- Import feed: `data/imports/haskell-curated-pilot-v1/quarantine.jsonl`
  (295 rows, genuine Haskell-corpus refusals — nothing hand-crafted).
- Overlay `overlay-2aa2a46b…`: Draft → structural precheck PASSED
  (`23c10857…`) → runtime A/B PASSED (`d9f76e9a…`, 11/11 regression
  identical, 2/4 overlay cases diverged as intended) → approve →
  release. Approve/release happened **only inside the drill DB**;
  no operator database carries this overlay. The drill feed
  `overlay-2aa2a46b.json` is untouched (`promotion-export-pack-01`,
  4 predicates). Automation stops here (ADR-0043 U5.4).

## Predicate verdicts (HUMAN-recorded 2026-09-16)

| # | topic | triple | ru surface | source | Решение | Основание |
|---|-------|--------|------------|--------|---------|-----------|
| 1 | власть | власть is_a порядок | власть устанавливает порядок через авторитет | quarantine line 142 (prop) | admit (reworded): «порядок это способ власти навязать свой ход событий» | утверждение более логичное |
| 2 | доверие | доверие is_a возможность | доверие открывает возможность сотрудничества | quarantine line 146 (prop) | admit (reworded): «Доверие вызывает возможность отсутствия страха» | утверждение более логичное |
| 3 | долг | долг is_a долженствование | долг выражает моральное долженствование | quarantine line 147 (prop) | admit (reworded): «ощущение долга выражает моральное долженствование» | утверждение более логичное |
| 4 | жизнь | жизнь is_a процесс | жизнь есть процесс постоянного становления | quarantine line 72 (prop) | admit (поверхность как есть) | утверждение логично |

Decision vocabulary: admit (merge into pack sources, naming target
file), refuse (reason), defer (condition for revisit). All four are
`prop`-kind identity edges (`RelIsA`); the reviewer weighed whether
identity claims belong in packs or only relational ones and admitted
all four into `philosophy-core-v1`.

Historical pre-verdict caution notes from the machine (not verdicts):
- #3 (долг/долженствование) is near-paraphrase; the machine's
  informativeness gate let it through, the human may still refuse.
- The `rel`-kind siblings of these rows (e.g. «жизнь ограничена
  смертью», «доверие требует уязвимости») never resolved — see
  refusals below. Admitting only the `prop` half may distort.

## Machine exclusions (10, already refused — info only)

- NovelInformation ×5: смысл is_a понимание; государство is_a
  порядок; воля is_a действие; надежда is_a возможность;
  свобода is_a возможность (baseline already covers them).
- SemanticGain ×1: государство limited_by произвол (below threshold).
- NoCounterpoint ×4: deystvie_neopredelennost / deystvie_nezavisimo
  (×2) / perezhitoe_v_novoy_ramke — topics outside the 141 covered.

## Import refusals (317, all UnknownEndpoint)

Every refusal is an unresolvable endpoint: the drill DB knows atoms
for 16 topics, so 259 of 295 rows match nothing. This is coverage,
not quality — a wider drill DB would resolve more. Do NOT weaken
the seed-atom bar to "fix" it (ADR-0045 C1: observed content is
never promotion-admissible while provisional).

## Human next steps

1. ~~Fill the verdict table above.~~ Done 2026-09-16: all four
   verdicts recorded (`bf40637`, `5bbbd93`, `a189cc2`). #1–#3 admit
   with rewording and rationale «утверждение более логичное»; #4
   admit as-is with rationale «утверждение логично». No refusals and
   no deferrals in wave-1.
2. ~~Merge admitted predicates into pack sources.~~ Done 2026-12-20
   in `philosophy-core-v1`; see «Merge outcome» below. The feed file
   `overlay-2aa2a46b.json` is never edited — rewording happens here
   and in pack sources (canonical triples only).
3. Pack gates pass: census (`generate_census.py --check`), parse,
   doctor, replay/corpus manifests.
4. Only then: next promotion cycle may reference admitted content.

## Merge outcome (editorial wave 1)

Target pack: **`philosophy-core-v1` only**. All four admitted triples
are authority/background facts carried by the authority pack, outside
the 141-topic / 291-statement audited profile. `agency-responsibility-v1`
was not expanded and no new thematic pack was added to `SPECS`;
`relations.json` was not extended (`RelIsA` was already present). The
catalog only re-pinned the updated `philosophy-core-v1` manifest digest.

Added to `data/packs/philosophy-core-v1/concepts.json`:

- `concept.возможность` (`graph_atom_id=возможность`,
  `canonical_lemma=возможность`, `ontology_kind=semantic_object`,
  `status=curated`, `source_pack=philosophy-core-v1`,
  `source_ref=concept:возможность`, `version=1`).
  Concept count: 178 → 179.

Added to `data/packs/philosophy-core-v1/facts.json` as curated
`interpretive_claim` records (`RelIsA`, `conditions=[]`,
`confidence_basis_points=9000`, `source_pack=philosophy-core-v1`,
`source_ref=predicate:<predicate_ref>`, `status=curated`):

| # | triple | predicate_ref | fact id | admitted surface (REVIEW only) |
|---|--------|---------------|---------|--------------------------------|
| 1 | власть RelIsA порядок | `vlast_poriadok` | `fact.vlast_poriadok` | «порядок это способ власти навязать свой ход событий» |
| 2 | доверие RelIsA возможность | `doverie_vozmozhnost` | `fact.doverie_vozmozhnost` | «Доверие вызывает возможность отсутствия страха» |
| 3 | долг RelIsA долженствование | `dolg_dolzhenstvovanie` | `fact.dolg_dolzhenstvovanie` | «ощущение долга выражает моральное долженствование» |
| 4 | жизнь RelIsA процесс | `zhizn_protsess` | `fact.zhizn_protsess` | «жизнь есть процесс постоянного становления» |

Pack fact registry: 291 → 295 curated facts. The audited profile stays
141 topics / 291 statements: the 4 background facts are not admitted
by `contains_fact_id` (profile membership stays the 291 statement
facts; leaf admission returns `NotInProfile` for background facts).
`content_predicates_total` remains 291. Refused: none. Deferred: none.
Machine exclusions/refusals above are unchanged.

Manifests: `philosophy-core-v1/manifest.json` file hashes refreshed;
`catalog-v1` repinned by `scripts/build_thematic_packs.py`;
`audited-corpus-manifest.json` and `replay-manifest.json` digests
regenerated; `data/census.json` updated (295 facts / 295 curated
records, 291 content predicates).

Machine record: `ledger.json` pins the verdicts, canonical triples, new
concept and feed SHA-256; `tools/editorial_wave.py check` validates the
pack and derived manifests against it, and CI runs its unit tests plus
the wave-1 ledger check.
