# ADR-0047: State storage v16 — убрать дублирование `SystemState` в `state_json`

- Status: accepted — schema v16 landed 2026-12-16; v17 mirror removal landed 2026-12-16; v18 `state_json` removal landed 2026-12-17 (ADR-0048)
- Date: 2026-12-16
- Relates to: ADR-0043 (U1/U2/U3), ADR-0045 (C1, `provisional_atoms`)

## Контекст

Схема v15 хранит одно и то же состояние дважды:

1. `runtime_sessions.state_json` — полный сериализованный `SystemState`;
2. нормализованные таблицы `session_graphs` и `session_semantic` — граф и
   почти весь `semantic`, кроме нескольких полей.

Загрузка уже предпочитает нормализованные таблицы, но всё равно читает и
**полностью парсит** `state_json`, чтобы достать пять полей:

- `dialogue` (включая `history` и `journal`);
- `semantic.pack_set_fingerprint`;
- `last_turn_decision`;
- `governance_log`;
- `semantic.provisional_atoms` (stopgap из ADR-0045 C1).

Замер на текущем release-бинарнике (50 ходов, одна сессия):

| Компонент | Размер |
|---|---:|
| `state_json` | ~264 KiB |
| `session_graphs` (atoms + edges) | ~177 KiB |
| `session_semantic` (без графа) | ~19 KiB |
| файл БД целиком | ~980 KiB |

То есть `state_json` дублирует граф и semantic-поля, которые уже лежат в
колонках, и растёт вместе с журналом. Каждый `load_state` платит за парсинг
всего блоба, хотя использует малую его часть. `provisional_atoms` зависят от
legacy-поля, поэтому их нельзя безопасно вынести без схемы.

## Решение

### 1. Схема v16 — аддитивные колонки

Добавить nullable-колонки, не переписывая существующие таблицы:

```sql
ALTER TABLE runtime_sessions ADD COLUMN dialogue_json TEXT;
ALTER TABLE runtime_sessions ADD COLUMN last_turn_decision_json TEXT;
ALTER TABLE runtime_sessions ADD COLUMN governance_log_json TEXT;

ALTER TABLE session_semantic ADD COLUMN pack_set_fingerprint TEXT;
ALTER TABLE session_semantic ADD COLUMN provisional_atoms_json TEXT;
```

`runtime_sessions.turn_count` остаётся единственным авторитетным счётчиком
ходов. `dialogue_json` хранит `DialogueState` целиком, но при загрузке
`turn_count` берётся из колонки; расхождение — ошибка состояния, а не
молчаливое предпочтение одного источника.

### 2. Dual-read с ленивым fallback

- Если новая колонка не `NULL`, читается только она.
- Если `NULL` (строка v15), соответствующее поле читается из `state_json`
  как раньше.
- На happy path v16 `state_json` **не парсится вообще**.
- Fallback остаётся до v17, поэтому старые БД открываются без backfill.

### 3. Dual-write на время v16

`save_state` пишет новые колонки **и** продолжает писать полный `state_json`
как compatibility mirror. Это осознанная цена переходного релиза:

- старый v15-бинарник всё ещё может прочитать новую БД;
- откат v16 → v15 не требует восстановления из бэкапа;
- `doctor` сверяет колонки с mirror и сообщает о расхождении;
- размер БД на v16 ещё не падает, но load-путь перестаёт зависеть от
  размера `state_json`.

### 4. v17 — снять mirror

Отдельным релизом, после одного цикла v16 и проверенного бэкапа:

- `save_state` перестаёт писать `state_json` (колонка остаётся nullable);
- новые строки читаются только из колонок;
- старые строки с `state_json` читаются через fallback, пока не будут
  перезаписаны;
- `doctor` показывает число строк, всё ещё зависящих от legacy-блоба;
- после перезаписи всех сессий колонка удаляется в v18.

Откат v17 → v15 без бэкапа не поддерживается: это явная граница
совместимости, которую фиксирует релиз-нота.

### 5. `provisional_atoms` перестают быть legacy

`session_semantic.provisional_atoms_json` становится основным источником.
Поле в `state_json` остаётся только в compatibility mirror до v17. Это
закрывает stopgap, зафиксированный в ADR-0045 C1.

## Инвентаризация `SystemState`

| Поле | v15: где лежит | v15: откуда читается | v16: целевой источник |
|---|---|---|---|
| `session_id` | `runtime_sessions.id` | ключ строки | `runtime_sessions.id` |
| `dialogue.turn_count` | `state_json` + `runtime_sessions.turn_count` | `state_json` | `runtime_sessions.turn_count` |
| `dialogue.history` | `state_json` | `state_json` | `dialogue_json` |
| `dialogue.last_family` | `state_json` | `state_json` | `dialogue_json` |
| `dialogue.last_topic` | `state_json` | `state_json` | `dialogue_json` |
| `dialogue.conversation_state` | `state_json` | `state_json` | `dialogue_json` |
| `dialogue.practice_days` | `state_json` | `state_json` | `dialogue_json` |
| `dialogue.topic_last_practice_day` | `state_json` | `state_json` | `dialogue_json` |
| `dialogue.journal` | `state_json` | `state_json` | `dialogue_json` |
| `semantic.field` | `session_semantic.field_json` | колонка | без изменений |
| `semantic.runtime_graph` | `session_graphs.atoms_json/edges_json` | колонки | без изменений |
| `semantic.pack_set_fingerprint` | `state_json` | `state_json` | `session_semantic.pack_set_fingerprint` |
| `semantic.semantic_commitments` | `session_semantic.commitments_json` | колонка | без изменений |
| `semantic.essence` | `session_semantic.essence_json` | колонка | без изменений |
| `semantic.adjunction` | `session_semantic.adjunction_json` | колонка | без изменений |
| `semantic.perspective` | `session_semantic.perspective_json` | колонка | без изменений |
| `semantic.stance_provenance` | `session_semantic.stance_provenance_json` | колонка | без изменений |
| `semantic.thesis_state` | `session_semantic.thesis_state_json` | колонка | без изменений |
| `semantic.essence_v2` | `session_semantic.essence_v2_json` | колонка | без изменений |
| `semantic.blanket_v2` | `session_semantic.blanket_v2_json` | колонка | без изменений |
| `semantic.provisional_atoms` | `state_json` | `state_json` | `session_semantic.provisional_atoms_json` |
| `semantic.cached_edge_count` | не хранится | пересчитывается | без изменений |
| `semantic.cached_network` | не хранится | пересчитывается | без изменений |
| `last_turn_decision` | `state_json` | `state_json` | `runtime_sessions.last_turn_decision_json` |
| `governance_log` | `state_json` | `state_json` | `runtime_sessions.governance_log_json` |

## Миграция и совместимость

1. v15 → v16: только `ALTER TABLE ... ADD COLUMN`, идемпотентно, без
   переписывания строк и без обязательного backfill.
2. Первый `save_state` после обновления заполняет новые колонки; старые
   строки читаются через fallback.
3. `doctor` добавляет проверку:
   - новые колонки и `state_json` совпадают, пока mirror включён;
   - `turn_count` колонки равен `dialogue_json.turn_count`;
   - число legacy-строк видно в отчёте.
4. Повреждённый JSON в новой колонке — fail-closed ошибка загрузки, как и
   сейчас для нормализованных колонок; fallback на `state_json` для этой
   строки не маскирует повреждение.
5. Бэкап/restore и `verify-diary` обязаны работать на v16 без изменения
   replay-дайджестов.

## Тесты и приёмка

- Фикстура БД v15: загрузка идёт через fallback, состояние валидно.
- v16-строка с заполненными колонками: `state_json` не парсится
  (instrumented test / счётчик вызовов).
- Dual-write: после сохранения колонки и mirror семантически равны.
- `turn_count` mismatch и повреждённая колонка отклоняются.
- Round-trip всех полей `SystemState` на v16.
- `provisional_atoms` переживают два отдельных процесса без `state_json`.
- Бэкап v15 → restore → v16 → load идентичен.
- Load p99 не хуже v15; на длинных сессиях ожидается лучше за счёт
  отсутствия парсинга графа.
- v17: размер `state_json` для новых строк ≈ 0, размер БД на длинной
  сессии падает не менее чем на 25% без роста latency.

## Нон-цели

- Не менять семантику хода, формат ответов, replay-дайджесты и публичный
  контур.
- Не удалять `state_json` в v16: сначала compatibility window.
- Не делать backfill «в лоб» на старте: это заблокирует большие БД.
- Не смешивать миграцию с изменением `SystemState` или новыми полями.

## Реализация v17 (2026-12-16)

- Миграция v16 → v17 пересобирает `runtime_sessions`: `state_json` становится
  nullable (`PRAGMA foreign_keys` отключается на время транзакции, дочерние
  таблицы сохраняются, после пересборки проверяется `foreign_key_check`).
  Историческая колонка `started_at`, если она есть, сохраняется.
- `save_state` больше не сериализует и не пишет `state_json`; при обновлении
  legacy-строки существующий blob очищается (`state_json = NULL`).
- Полностью заполненные колонки загружаются без чтения `state_json`; строки
  с отсутствующей колонкой по-прежнему используют ленивый fallback, а
  повреждённый или отсутствующий fallback даёт fail-closed ошибку.
- `state_storage_audit`/`doctor` ("State storage v17") сообщают
  `column_rows`, `legacy_rows`, `legacy_blob_rows` (строки с оставшимся
  non-NULL `state_json`) и проверяют только авторитетные колонки.
- `state_json` физически удаляется в v18 после перезаписи всех сессий.
  Откат v17 → v15 без бэкапа не поддерживается.
  Конкретный план v18 (preflight legacy-строк, offline-нормализация без
  блокирующего backfill и матрица тестов v15/v16/v17 → v18) — в ADR-0048.
- Замер на 30-ходовом diagnostic soak (`scripts/diagnostic-soak-1000.sh`):
  `database_bytes` 950 272 → 561 152 байт (~41% меньше), в `runtime_sessions`
  `state_json IS NULL` для всех новых строк, `turn_failures=0`,
  `slow_turns=0`, `final_doctor_ok=1`.
