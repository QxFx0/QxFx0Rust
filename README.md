# QxFx0 Rust

Deterministic local dialogue runtime built around typed semantic graphs, Russian morphology and persistent multi-turn state. For the same input and the same starting state, QxFx0 produces the same response and the same persistent state.

The system is self-contained: it does not call an LLM or an external knowledge service. Its factual scope is therefore limited by the embedded graph. Unknown and external-world questions receive an explicit bounded response instead of fabricated knowledge.

## Current status

The CLI is the supported production surface. It includes:

- atomic SQLite persistence and automatic compatibility migration to schema v18
  (pending legacy rows require the explicit offline normalizer);
- seven-stage turn processing with guard rollback and governance events;
- a hard crisis gate (Protocol B v1.1) that runs before the length gate,
  returns a deterministic surface with real RU resources (`112`,
  `8-800-2000-122`), holds the next 1–2 turns in a bounded follow-up window,
  records a distinct `CrisisProtocol` governance event and never mutates
  semantic state (precision/recall pinned at 1.000 by the 120-row
  `data/eval/crisis-gate-v1/corpus.tsv`, 72 acute / 48 benign);
- 141 recognized topics, of which 141 have audited declarative content with
  291 typed claims;
- 20k-lemma noun morphology plus 30,809 digest-pinned verb paradigms
  (reflexive included), 42,239 adjective and 68 closed-class pronoun
  paradigms, rule-based out-of-vocabulary declension and preposition
  government;
- 207 seed atoms, 346 semantic relations and 295 curated `FactRecord` values;
- a 141-topic/291-claim audited ResponsePlan V2 corpus with manifest, replay,
  realization-parity and zero-downgrade gates;
- the «Кодекс» practice loop: deterministic topic revisits, prior-position
  callbacks, explicit contradiction events, practice-day reporting and a
  replay-verifiable diary export (`export` / `verify-diary`) and the FELT
  dual-journal evidence export (`felt-export` / `felt-verify`);
- bounded FactId-grounded positions and replay-stable semantic episodes;
- a manifest-validated active knowledge pack with a replay-visible SHA-256 fingerprint;
- 127 Russian surface templates and six-case morphology;
- a real Rust code registry with 97 typed atoms and type-directed composition edges;
- stable SHA-256 stage digests for deterministic replay diagnostics;
- bounded dialogue, governance, essence, commitment and runtime-graph state;
- a real `doctor` health gate and a strict CI release gate;
- verified online backups plus health, DB-size and response-latency metrics.

## Architecture

```text
qxfx0-cli          CLI: turn, chat, doctor, backup, metrics, sessions, code
       │
qxfx0-pipeline     Prepare → Route → PlanShadow → Render → Finalize → Guard → Persist
       │
       ├── qxfx0-self         conatus, deliberation, Perspective, semantic episodes
       ├── qxfx0-self-v2      canonical subject core: Conatus functional + Essence
       │                      commitment trajectory, B2 ablation hook (ADR-0043 U2)
       ├── qxfx0-semantic     parser, seed graph, activation, selection, composition
       ├── qxfx0-plan-v2      ResponsePlan V2 certificate chain (ADR-0034/0041)
       ├── qxfx0-render       typed semantic-frame rendering
       ├── qxfx0-guard        input, quality and post-render safety gates
       ├── qxfx0-commitment   bounded semantic commitments and lineage
       └── qxfx0-morphology   Russian case conversion and lemmatization
       │
qxfx0-persistence  SQLite sessions, graph and semantic state
qxfx0-types        shared deterministic data model, state invariants and
                   the append-only governance event log

qxfx0-code         independent typed Rust code registry and orchestrator
qxfx0-bridge       the learning bridge (ADR-0043 U4): a between-turn
                   corroboration store (reinforce/decay/retire/promote),
                   outside the turn path and with no network in the default
                   build; the promotion boundary (U5) drives the
                   draft → activate → release lifecycle over it — never on
                   the turn path
```

Persistent maps use ordered containers. Semantic-network caches are derived in memory, are invalidated when the graph changes and are deliberately excluded from persisted JSON.

Static knowledge packs are process-global and are never copied into
`SystemState`. A session stores only the active pack-set fingerprint so replay
cannot silently cross a semantic-authority change.

## Quick start

Build the CLI:

```bash
cargo build --locked -p qxfx0-cli
```

Run a single turn in a named session:

```bash
cargo run --locked -p qxfx0-cli -- \
  --db /tmp/qxfx0.db \
  --session-id demo \
  turn "что такое свобода?"
```

Continue the same session from another process:

```bash
cargo run --locked -p qxfx0-cli -- \
  --db /tmp/qxfx0.db \
  --session-id demo \
  turn "я купил дом"
```

Interactive mode and other commands:

```bash
cargo run --locked -p qxfx0-cli -- --db /tmp/qxfx0.db --session-id demo chat
cargo run --locked -p qxfx0-cli -- --db /tmp/qxfx0.db sessions
cargo run --locked -p qxfx0-cli -- --db /tmp/qxfx0.db doctor
cargo run --locked -p qxfx0-cli -- --db /tmp/qxfx0.db doctor --json
cargo run --locked -p qxfx0-cli -- --db /tmp/qxfx0.db metrics
cargo run --locked -p qxfx0-cli -- benchmark --samples 100 --warmup 10
cargo run --locked -p qxfx0-cli -- renderer-audit
cargo run --locked -p qxfx0-cli -- --db /tmp/qxfx0.db backup /tmp/qxfx0-backup.db
cargo run --locked -p qxfx0-cli -- discover свобода
cargo run --locked -p qxfx0-cli -- code "посчитать сумму элементов"
cargo run --locked -p qxfx0-cli -- code-stats
cargo run --locked -p qxfx0-cli -- reflect
cargo run --locked -p qxfx0-cli -- --session-id demo report
```

### Long-lived daemon (ADR-0043 U1)

`serve` runs the same journal sequence as `turn` in a long-lived process
over a unix socket — the morphology blobs and the seed graph are built once
per process instead of once per turn, removing the cold-init cost class
from every warm turn. One JSON object per line:

```bash
target/release/qxfx0 --db /tmp/qxfx0.db serve --socket /tmp/qxfx0.sock
echo '{"session_id":"demo","text":"что такое свобода?"}' | socat - UNIX-CONNECT:/tmp/qxfx0.sock
# {"session_id":"demo","turn":1,"response":"…","blocked":false}
```

Responses are byte-identical to the CLI path on the same session (asserted
by the socket integration tests, together with a warm-turn budget of
50 ms per turn in release). Turns execute strictly sequentially in a single
database-worker thread; a hung client never blocks the listener.

The daemon is treated as a local trust boundary:

- the socket is `0600` and a newly created socket directory is `0700`;
- the SQLite file is tightened to `0600` when opened;
- request lines are capped at 64 KiB (an oversized line gets an explicit
  error and closes that connection, not the daemon);
- idle reads time out after 5 minutes, writes after 30 seconds, and at most
  64 clients are admitted at once;
- `SIGINT`/`SIGTERM` stop accepting, drain in-flight turns for up to
  10 seconds, remove the socket, and exit successfully.

These are transport bounds, not semantic changes: a completed turn is still
the same journal sequence as `qxfx0 turn`.

Example output:

```text
> я купил дом
Размышляя о доме, можно сказать следующее. Более того, дом и покой
переплетены. Взгляни на это так: эти вещи — дом и семья — идут рука об руку.
```

## Кодекс — дневник размышлений (продуктовый режим)

`reflect` и `report` — первая продуктовая оболочка QxFx0: локальный дневник
размышлений с протоколом убеждений. Всё работает офлайн; приватность здесь —
архитектурный факт дефолтной сборки (сетевой клиент существует только под
фичей `llm-candidates`, unix-socket serve — локальный IPC), а не обещание.

Ежедневная петля:

```bash
# 1. Тема дня: детерминированный выбор из 141 аудированной темы (UTC-день),
#    тезис и контрпункт из проверенного корпуса, два вопроса для записи.
qxfx0 reflect
qxfx0 reflect свобода          # явная тема; неаудированная — отказ с ошибкой

# 2. Записать размышление в сессию-дневник.
qxfx0 --session-id diary turn "свобода для меня — это прежде всего..."

# 3. Протокол убеждений: какие темы возвращаются, какие позиции высказаны,
#    противоречия, состояние эссенции и governance-статистика.
qxfx0 --session-id diary report
qxfx0 --session-id diary report --markdown --out week-1.md

# 4. Верифицируемый дневник: Markdown с вложенным манифестом (входы, ответы,
#    дни, дайджесты состояний). Подпись парольной фразой — опционально.
qxfx0 --session-id diary export --out diary-2026-08.md
qxfx0 --session-id diary export --out diary-signed.md --passphrase "моя фраза"
qxfx0 verify-diary diary-signed.md --passphrase "моя фраза"
```

Подпись дневника — это сам детерминизм системы: `verify-diary` пересобирает
каждую запись этой же версией qxfx0 в чистой in-memory сессии и сверяет
ответы, дайджесты состояний каждого хода и итоговый дайджест сессии.
Изменённая хотя бы на букву запись не пройдёт проверку; HMAC-подпись
дополнительно доказывает авторство экспорта. Acceptance-тест
`codex_verifiable_export` проверяет: чистый экспорт верифицируется, правка
буквы в записи или ответе ломает верификацию, неверная парольная фраза
отклоняется, а правки прозы вне манифеста безвредны.

`reflect` не создаёт базу: при отсутствующем файле карточка строится
без состояния; если база существует, подмешивается карточка памяти
сессии. `report` только читает существующую базу
и сессию и отказывает (код выхода ≠ 0), если их нет — продукт не создаёт
файлы по опечатке в пути. Экспорт никогда не перезаписывает существующий
файл. Содержимое отчёта — чистая функция состояния: два отчёта по одному
состоянию совпадают байт-в-байт, включая SHA-256-отпечаток активного пака.

FELT-свидетельства (`felt-export` / `felt-verify`, ADR-0043 U6) — вторая
пара артефактов Кодекса: двойной журнал пишет ходы практика рядом с
позициями субъекта (свидетельства эссенции, покрытие позицией, сбросы), а
шесть механических гейтов выносят вердикт — доказан субъект или нет (пол
десять ходов, два содержательных хода, две различные темы, противоречие с
живым остатком, полный учёт позиций; пустая сессия проваливает все шесть).
Проверка пересчитывает гейты по встроенным записям без базы данных;
тонкой сессии в экспорте не отказывают — «не доказан» и есть показание.
Acceptance-тест `cli_felt` проверяет: чистая и подписанная выгрузки
верифицируются, перевёрнутый вердикт и неверная фраза отклоняются.

Flip-предложение (`flip-draft` / `flip-verify`, ADR-0043 U6.2) — машинно-
проверяемый пакет, дающий право *предложить* перевод v2-ядра в авторитет:
пять рубрик поверх проверенных FELT-выгрузок (минимум пять различных
устойчивых сессий по десять ходов) и живого перезапуска B2-процедуры
(enabled-рука коммитит, серия нарушений ниже окна гистерезиса, ablated-
контроль давит без нарушений, блокировки охраны совпадают). Черновик
ничего не переключает: сама миграция — ревьюируемое человеком изменение.

Политика возврата темы — детерминированная функция `(UTC-день, состояние)`:
сначала возвращаются темы, которым исполнилось минимум семь дней, затем ещё
не посещённые темы, а после обхода корпуса — самая старая позиция. Карточка
возврата показывает до двух прошлых позиций прямо в тексте и — вместо
корпусного контрпункта — бросает вызов сохранённой позиции: типизированное
оппозиционное ребро семантического графа («государство ограничивает
свободу») выбирается детерминированно из слов самой позиции. Система
отвечает и в самом ходе: запись по теме с сохранённой позицией получает в
ответ цитату этой позиции и возражение графа («Я помню твою позицию…
Граф возражает: …») — выбор тот же детерминированный, поэтому реплей и
верификация экспорта воспроизводят его байт-в-байт. Если новая
запись противоречит сохранённой, это фиксируется как событие практики и
попадает в карточку и отчёт. Acceptance-тест `codex_thirty_day_practice` прогоняет 30
дней, проверяет непрерывность, возврат темы, динамику позиций и противоречие.

## Health check

`doctor` is an executable health gate, not an informational banner. It checks:

- SQLite `quick_check`, foreign keys, schema v18, every stored session and
  authoritative split-column consistency (no legacy fallback; pending legacy
  rows fail closed and must be normalized offline);
- seed-graph identities, endpoints, indexes and covered topics;
- concept, fact and active knowledge-pack manifests, hashes and conflicts;
- FactId-grounded Perspective capacity and curated counterpoint links;
- FactId-authorized stance rendering with fail-closed validation of persisted
  opinions;
- embedded template syntax, weights and relation-type coverage;
- morphology manifest, hash, provenance, tier counts and ambiguity metrics;
- production code-registry identities, endpoints, indexes and `RelComposes` edges.

It exits non-zero if any check fails:

```text
QxFx0 Rust v0.1.1 health check:
  [OK] SQLite: schema v18, quick_check/foreign keys/session states valid
  [OK] State storage v18: 0 sessions: 0 normalized rows, state_json removed
  [OK] Performance diagnostics: opt-in qxfx0.turn-diagnostics.v1 records stage timing, SQLite write-lock/commit timing, and host metadata outside session state
  [OK] Seed graph: 207 atoms, 346 relations, 141 covered topics
  [OK] Content plan assets: recognition_topics_total=141, content_predicates_total=291, argued_topics_admitted=141, argued_predicates_admitted=141, profile_enabled=audited_v1
  [OK] Templates: 127 templates for 33 types; direct coverage 24/31 used relation types
  [OK] Morphology: seed dictionary and case conversion operational
  [OK] Verb lexicon: 30809 digest-pinned verb paradigms; conjugation probes operational
  [OK] Adjective lexicon: 42239 digest-pinned adjective paradigms; probes operational
  [OK] Pronoun lexicon: 68 digest-pinned closed-class paradigms
  [OK] Code registry: 97 typed atoms, 1353 relations, 1322 RelComposes edges
  [OK] Knowledge pack: active immutable pack fingerprint sha256:…, 295 facts
  [OK] Curated FactRegistry: 295 curated FactId records re-resolve successfully
  [OK] Perspective boundary: bounded PerspectiveState valid; fact-grounded rollout default is Disabled
  [OK] Stance authority: signed attestation, bounded provenance, and temporal contract versions valid
  [OK] Self layer V2: conatus builtin weights positive; essence defaults coherent; empty carrier never commits; salience + deliberation builtins coherent
  [OK] Learning bridge: corroboration ladder bounded; promotion thresholds in range; decay/retire total; no network in the default build
  [OK] Promotion boundary: gate policy versioned+checksummed; semantic-gain floor in range; lifecycle transitions and release immutability enforceable
  [OK] Felt evidence: six gates intact; ten-turn floor, two-turn definition, two-topic distinction; recovery literal non-empty
  [OK] Flip readiness: five rubrics intact; plural sustained sessions; violation bound one below the hysteresis window
  Status: OK
```

Use `doctor --json` for automation. The `metrics` command additionally emits
Prometheus gauges for doctor health, total DB/WAL/SHM bytes, doctor duration,
and the duration and health of an in-memory response probe.

The content census (topics, claims, lexicons, packs) is a committed artifact:
`data/census.json` records every content-bearing count of the release binary.
After a content or morphology wave, regenerate it and commit it together with
the change — CI fails on drift:

```bash
cargo build --release -p qxfx0-cli
python3 scripts/generate_census.py          # regenerate data/census.json
python3 scripts/generate_census.py --check  # verify: committed == binary
```

## Performance and renderer baselines

The built-in benchmark separates the first lazy in-memory turn from a warmed
distribution. It reports min/p50/p95/max latency, resident memory before and
after initialization, executable size and the exact embedded morphology asset
size. Each measured turn uses a fresh state so session history does not skew
the result:

```bash
target/release/qxfx0 benchmark --samples 100 --warmup 10 --json
```

Full process startup is measured separately without requiring GNU `time`.
This runner starts a new process and temporary database per sample; it does
not flush the operating system's filesystem page cache:

```bash
python3 scripts/benchmark_runtime.py --samples 10
```

Renderer breadth is measured independently across all 141 audited topics. The
audit reports unique responses and sentences, repeated sentence counts, and
topic-normalized opening n-grams. The acceptance gate is zero repeated sentence
kinds: the `CheckAgreement` sentence is derived from the admitted thesis
(`Проверка: верно ли, что …?`) instead of one universal phrase, so all 141
responses and all 432 sentences are unique. It is diagnostic and does not
change semantic state:

```bash
target/release/qxfx0 renderer-audit --opening-words 3 --json
```

## SQLite migration, backup and recovery

The database is upgraded automatically on open for fresh databases and for
v15/v16/v17 databases whose rows are already normalized (current version: v18).
Migrations are idempotent and transactional. Schema v16 moved `dialogue`,
`last_turn_decision`, `governance_log`, `pack_set_fingerprint` and
`provisional_atoms` into authoritative columns (`dialogue_json`,
`last_turn_decision_json`, `governance_log_json`, `pack_set_fingerprint`,
`provisional_atoms_json`); v17 stopped writing the `state_json` compatibility
mirror; v18 physically removes `state_json` and rebuilds `runtime_sessions`
with the three runtime split columns `NOT NULL`. The migration preserves the
historical `started_at` column, normalized child rows, foreign keys and the
legacy `schema_version` table.

Opening a database never parses or backfills legacy `state_json` blobs. If any
v15/v16/v17 row still lacks a split column or a normalized child row, `open`,
`turn`, `serve` and `doctor` fail closed with `LegacyRowsPending` and leave
`user_version` and the schema unchanged. Stop every writer, create a verified
backup, and normalize the legacy rows offline before upgrading:

```bash
cargo run --locked -p qxfx0-cli -- --db qxfx0.db backup qxfx0-before-v18.db
cargo run --locked -p qxfx0-cli -- --db qxfx0.db storage normalize-legacy --dry-run
cargo run --locked -p qxfx0-cli -- --db qxfx0.db storage normalize-legacy --batch-size 100
cargo run --locked -p qxfx0-cli -- --db qxfx0.db doctor --json
```

`--dry-run` is strictly read-only: it classifies rows and reports corruption
issues without applying migrations. The normalizer is resumable and processes
pending sessions in bounded transactions (`--batch-size` 1..=1000, default
100): each row is loaded through the existing fallback, validated, written to
all five authoritative columns (restoring missing `session_graphs` and
`session_semantic` rows for `state_json`-only rows), and its blob is cleared; a
failing batch rolls back only that batch, names the session and leaves
completed batches on schema v17 for a rerun. When no pending rows remain it
completes the v18 migration. Rollback from v18 to v17 requires a verified
backup; a v17 binary refuses a v18 database fail-closed. The migration
supports the historical `runtime_sessions` layout (including `started_at`) and
deliberately leaves the legacy `schema_version` table untouched. File
databases use WAL, foreign keys, a five-second busy timeout and
`synchronous=NORMAL`.

Back up before upgrading a valuable database. The built-in command opens the
source read-only, uses SQLite's online backup API, verifies the partial copy,
and refuses to overwrite an existing destination:

```bash
cargo run --locked -p qxfx0-cli -- --db qxfx0.db backup qxfx0-before-v18.db
cargo run --locked -p qxfx0-cli -- --db qxfx0-before-v18.db doctor
```

If the migration or health check fails, keep the failed database for diagnosis and restore the backup while QxFx0 is stopped:

```bash
mv qxfx0.db qxfx0.failed.db
cp qxfx0-before-v18.db qxfx0.db
cargo run --locked -p qxfx0-cli -- --db qxfx0.db doctor
```

Do not copy only the main database file while another process is writing in
WAL mode. Use the built-in `backup` command, or stop every writer and copy the
database together with any `-wal` and `-shm` files.

Session identifiers are part of the persistence boundary: a turn is rejected without mutation if its ID is empty, contains control characters, exceeds 128 characters or differs from the loaded state's ID.

## Schema history

Older schema versions remain readable through additive migrations.
The current schema is v18; see the migration section above for the
v16–v18 storage split.

### Schema v10: thesis projection rollout

SQLite schema v10 additively reserves nullable `session_semantic.thesis_state_json`; v9 rows are not rewritten and NULL loads as an empty bounded projection. `ThesisProjectionRollout` is explicit and default-off: `Disabled` preserves the production path, while `Shadow` validates catalog-bound receipts without state mutation. There is deliberately no pipeline or CLI write mode: thesis lifecycle persistence requires a separate policy, retention/export/delete design, and evidence window. User or generated text never creates thesis authority.

### Schema v11/v12: subject-core shadow

Schema v11 adds nullable `session_semantic.essence_v2_json` (the ADR-0043 U2
V2 subject-core trajectory) and v12 adds `blanket_v2_json` (the U3 structural
self-blanket record). Both are observational: the pipeline owns their typed
(fail-closed) decode, they never feed routing, rendering or guard, they are
excluded from rollout parity checks and from the journal/diary digests, and
pre-v11/v12 rows load unchanged (NULL means "no shadow state yet").

### Schema v13: learning bridge

Schema v13 adds two beside-the-state tables, `session_bridge_edges` (a
per-session serialized runtime-edge store) and `session_bridge_quarantine`
(per-event refused evidence, append-ordered by `(session_id, seq)`). Both are
owned by the between-turn maintenance path, never the turn path: the bridge's
reinforce/decay/retire ladder and its quarantine ledger write only through
`Persistence::{load,save}_bridge_edges` and `enqueue/load/clear_bridge_
quarantine`, so nothing the bridge stores can render or route. The tables
have no row on sessions the bridge never touched, so pre-v13 databases open
unchanged.

### Schema v14: promotion boundary

Schema v14 adds two global tables beside the session state:
`promotion_overlays` (a content-addressed lifecycle row per version: status
Draft / Activated / Released with a CHECK constraint, a snapshot id, an
optional parent version for rollback, a SHA-256 checksum, and an opaque
overlay JSON) and a one-row `promotion_active` singleton whose pointer may
only point at a *Released* version. The CLI drives the lifecycle:
`promotion list/draft/approve/release/rollback` plus `evaluate`
(persisted corpus-precheck trial), `revalidate` (drift audit), and
`draft --quarantine` (offline importer feed); `draft` enumerates candidates from
the bridge's Promoted tier across every session, deduplicated by canonical
triple (subject, snake-cased `RelationType` slug, object) so a retry is
idempotent, and gates them with the Haskell-faithful informativeness test —
not-tautological, not-topic-paraphrase, novel-against the argued-corpus
baseline, semantic gain ≥ 0.75 (Jaccard of >3-char stop-word-filtered atoms)
— against a versioned, SHA-checksummed `GatePolicy`. `release` is permanent:
a Released row's content is frozen (CAS guards against concurrent rewrite
and the checksum pin rejects mid-lifecycle edits) and rollback only moves
the singleton pointer to the overlay's parent. The turn path never reads
either table; a byte-for-byte proof is locked in the U5 corpus-equality test
(`bridge_sleeps.rs`). A released overlay is a reviewable artifact for the
operator's editorial admission into the embedded pack — the fingerprint
mechanism of ADR-0043 law 1 — never a live graph mutation.

### Schema v15: promotion evaluations

Schema v15 adds a third promotion table, `promotion_evaluations`, persisted
corpus-precheck trials keyed by content-addressed evaluation id (version +
corpus method + checksum + completed time). The CLI adds
`promotion evaluate <version> [--topics …]` (structural no-regression
precheck over the overlay's topics plus the fixed 12-topic set; persisted
only if it passes its own invariants), `promotion revalidate <version>`
(report-only drift audit under the current policy and baseline, no row
touched), and `promotion draft --quarantine <file>` (a screened offline
importer quarantine mixes into the same snapshot digest as the runtime
evidence; unresolvable rows are per-line refusals, never silent).
`promotion approve` binds to the latest trial that passed for the exact
stored checksum — activation without a prior precheck fails closed, the
Haskell boundary's prior-evaluation precondition made operational.
`promotion evaluate-runtime <version>` renders every case topic once
per arm (pristine snapshot vs snapshot carrying the overlay as held
positions; the operator database is never mutated): pass means the
fixed-set regression renders byte-identically with a stable guard.
`promotion export-pack <version> --out <file>` closes the loop toward
the pack sources with a Released overlay's predicates as versioned
machine JSON (provenance chain included); anything but Released is
refused, and the merge itself stays human.

## Determinism and observability

Determinism is verified both in-process and across fresh CLI processes. The pipeline exposes `process_turn_with_trace`, whose stage digests are SHA-256 over deterministic JSON. Replay comparison uses stage/input/output digests and excludes wall-clock durations.

The trace covers:

```text
prepare → route → plan_shadow → render → finalize → guard → persist → turn_output
```

Raw user text is not written to normal CLI tracing logs. Traces contain digests and bounded metadata.
The response-plan and turn-output steps include the active pack-set fingerprint.

## Knowledge packs and corpus audit

The active build embeds `data/packs/philosophy-core-v1`. Its manifest hashes
`concepts.json`, `facts.json` and `relations.json` before any record is
admitted. Duplicate IDs fail the complete active set, duplicate aliases remain
explicitly ambiguous, and conflicting facts fail closed.

The pack files are tracked sources of truth. Content additions are recorded
in an editorial wave ledger and applied/checked reproducibly:

```bash
python3 tools/editorial_wave.py check docs/operations/editorial-wave-1/ledger.json
```

`scripts/build_core_pack.py` and `data/concepts/concepts-v1.json` are
historical P1 `core-concepts-v1` artifacts; the script fails closed and must
not be used to rebuild the current pack.

The typed P4 catalog is `data/packs/catalog-v1`. It records four approved digest-pinned packs and five non-authoritative candidate/planned themes. Rebuild or verify all thematic assets deterministically:

```bash
python3 scripts/build_thematic_packs.py
python3 scripts/build_thematic_packs.py --check
```

Discovery does not grant authority; activation additionally requires approved lifecycle, the embedded digest allowlist, and complete pinned dependencies. Promotion gates are documented in ADR-0039.

The Haskell corpus is not an active pack. The bounded importer is audit-only:

```bash
python3 scripts/import_haskell_corpus.py --limit 300
```

It writes a normalized inventory, an explicit quarantine and a hash-validated
metrics report under `data/imports/haskell-curated-pilot-v1`. Promotion is
disabled. The pinned report records 6,239 source rows, 12,478 predicates,
4,050 trimmed raw topic strings (4,040 after normalization), and a clean source
worktree. The 300-topic pilot admits no new facts and quarantines 295 candidates
for review, including 271 candidates without typed slots. Promotion remains
disabled until those candidates pass the same audited admission boundary.

Production examples for daily backup retention, five-minute monitoring,
the nightly 1000-turn soak archive, hardened systemd timers and logrotate are
in [`ops/`](ops/README.md). `metrics` exits
non-zero when doctor fails, DB storage exceeds its configured threshold, or
the response probe is invalid or too slow.

## State bounds

Long-running sessions enforce the following persistent limits:

- dialogue history: 10,000 responses;
- governance log: 10,000 events;
- essence witnesses: 32 by default;
- semantic commitments: 1,024;
- runtime graph: 10,000 atoms and 20,000 relations.

The integration suite includes a 1,000-turn full-pipeline soak test. It verifies that a repeated-topic workload stops growing the graph and remains valid at the end.

## Development and release gate

Run the same checks as CI:

```bash
cargo audit --deny unsound
cargo deny check
cargo fmt --all -- --check
cargo clippy --locked --workspace --all-targets -- -D warnings
cargo test --locked --workspace --all-targets
cargo install cargo-llvm-cov --version 0.8.4 --locked
mkdir -p coverage
cargo llvm-cov --locked --workspace --all-targets --lcov --output-path coverage/lcov.info
cargo llvm-cov --locked report --text > coverage/summary.txt
cargo build --locked --workspace --release
target/release/qxfx0 --db /tmp/qxfx0-doctor.db doctor
python3 scripts/check_quality_gates.py --binary target/release/qxfx0
python3 scripts/check_ops_assets.py
```

`scripts/check_quality_gates.py` is a permanent release gate against the
release binary: it requires every audited topic to render uniquely with zero
repeated sentences, verifies schema v18 storage (`state_json` removed, split
columns `NOT NULL`, doctor `State storage v18`), and exercises the offline
legacy normalizer (`doctor` refuses a pending v17 row, `--dry-run` is
read-only, batched normalization completes v18 and restores child rows).
`scripts/check_ops_assets.py` statically verifies operational shell syntax,
systemd hardening, timer wiring and workflow checkout credential hygiene. CI
also runs the crisis precision/recall corpus gate and the seeded dialogue
replay gate explicitly.

The release gate also runs all six ResponsePlan V2 contract gates, verifies
the explicit authority trace path and executes the positive/negative
behavioral authority matrix in
[`scripts/response-plan-v2-behavioral-canary.sh`](scripts/response-plan-v2-behavioral-canary.sh).

CI and local release checks use the Rust 1.93.1 toolchain pinned in
`rust-toolchain.toml`, including the matching `clippy` and `rustfmt` components.

The exact test count is intentionally not hardcoded because it changes with
each semantic contract. The commands above are the authoritative release gate.

### Acceptance tests

The regular workspace test command above includes the black-box CLI
acceptance tests (`cli_backup_recovery`, `cli_fail_closed`, `cli_provisional`,
`cli_storage_v18`, and the short test in `cli_restart_soak`). They are
non-ignored, so PR CI runs them without a second acceptance-only test pass.
Run just that set locally with:

```bash
cargo test --locked -p qxfx0-cli --test cli_backup_recovery
cargo test --locked -p qxfx0-cli --test cli_fail_closed
cargo test --locked -p qxfx0-cli --test cli_provisional
cargo test --locked -p qxfx0-cli --test cli_storage_v18
cargo test --locked -p qxfx0-cli --test cli_restart_soak restart_load_acceptance_is_deterministic_across_twin_databases -- --exact
```

The longer operational checks are ignored by default and run only in the
scheduled/manual Operational Acceptance workflow. Run them locally by exact
test name (do not enable every ignored workspace test):

```bash
cargo test --locked -p qxfx0-cli --test cli_restart_soak restart_load_extended_soak_is_deterministic_across_twin_databases -- --ignored --exact
cargo test --locked -p qxfx0-cli --test cli_restart_soak concurrent_writer_lock_fails_cleanly_and_retry_succeeds -- --ignored --exact
```

The audited content-plan corpus is part of `cargo test --locked --workspace --all-targets`.
Run it in isolation with:

```bash
cargo test --locked -p qxfx0-pipeline --test structural_corpus
```

It validates all 141 admitted topics in fresh sessions and one shared 141-turn
session: topic and canonical slots, exact predicate set, claim roles,
derivation, provenance, no repeated claims, terminal punctuation, and explicit
fallback for recognized but unadmitted content. It observes `plan_shadow`; the
route-based renderer remains the default authority. The plan-renderer checks
in the same gate verify the exact curated surface for the same fresh and
long-session corpus.

To run the controlled audited renderer, it is now the default:

```bash
target/release/qxfx0 --db qxfx0.db turn 'что такое свобода?'
```

`audited_plan` renders only admitted topic-backed `ReadyResponsePlan` values;
for admitted topics it emits the curated Thesis/Контрпункт/Следствие surface,
for everything else (fallback, greeting, purpose, external-cause routes) it
retains the existing contracts. `--render-audited-plan` is kept as an explicit
alias; `--render-legacy` restores the legacy shadow renderer for A/B comparison.
`legacy_shadow` records a plan-to-surface comparison in the render trace.
See `docs/operations/audited-plan-latency-pilot-2026-08.md`.

The explicit `turn --response-plan-v2-authority` path is a separate six-topic
canary authority surface. It emits a verifiable external JSONL trace; the
default turn path remains unchanged unless an authority or renderer flag is
provided. ADR-0049 retains this six-topic canary with V1 as the production
default; allowlist expansion and global V2 promotion require a separate
reviewed decision.

## Operational limits

- QxFx0 is a deterministic local semantic system, not a general-purpose factual assistant.
- Recognition covers 141 topics, with declarative rendering admitted for all 141.
- The boundary these replaced is kept as defensive code: should a topic
  ever leave the admitted set, its graph-composed response carries an
  explicit `Граница корпуса` sentence (plus `boundary_marker=true` in the
  render trace) instead of passing as curated knowledge.
- The audited profile contains 291 typed claims across 141 admitted topics; each
  topic has a thesis and counterpoint, with an optional consequence where the
  corpus supplies one.
- The first product acceptance proof covers 30 deterministic journal days and
  requires visible position dynamics plus at least one contradiction.
- There is no active autonomous learning or promotion loop; corpus expansion remains review-gated.
- External-world causal questions are explicitly marked as requiring external facts.
- The morphology engine combines pinned paradigms with fail-closed rules: verbs outside the lexicon and nouns whose stem class is undecidable by ending are refused rather than guessed.
- SQLite supports concurrent readers and serialized writers; it is not a distributed session store.

## License

MIT
