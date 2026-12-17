# ADR-0048: State storage v18 — удалить `state_json` и нормализовать legacy-строки offline

- Status: accepted — schema v18 landed 2026-12-17 (persistence, CLI
  `storage normalize-legacy`, doctor/gates, restore-drill)
- Date: 2026-12-16
- Relates to: ADR-0047 (state storage v16/v17), ADR-0045 (C1,
  `provisional_atoms`), ADR-0043 (U1–U5)

## Контекст

После v17 `save_state` больше не пишет `state_json`, а при перезаписи
legacy-строки очищает старый blob. Однако колонка `state_json` остаётся
nullable, и загрузчик сохраняет ленивый fallback для строк, у которых не
заполнена хотя бы одна из пяти авторитетных колонок v16:

- `runtime_sessions.dialogue_json`;
- `runtime_sessions.last_turn_decision_json`;
- `runtime_sessions.governance_log_json`;
- `session_semantic.pack_set_fingerprint`;
- `session_semantic.provisional_atoms_json`.

Это оставляет в схеме мёртвую ветку и два несовместимых класса строк:

1. **Нормализованные строки** — все пять колонок заполнены; оставшийся
   `state_json` уже не читается и является только мусором до перезаписи.
2. **Legacy-fallback строки** — хотя бы одна колонка `NULL` (или отсутствуют
   нормализованные таблицы `session_graphs`/`session_semantic`); без
   `state_json` такие строки не загрузятся.

v18 должен физически удалить `state_json` (обещание ADR-0047), но не может
делать это «в лоб» на старте: тяжёлый backfill больших баз заблокирует
`open`/`turn`/`serve` и нарушит нон-цель ADR-0047. При этом нельзя потерять
ни одну legacy-строку или изменить replay-дайджесты.

## Решение

### 1. Схема v18

`runtime_sessions` пересобирается без колонки `state_json`. Авторитетные
колонки v16 сохраняются; после успешного preflight они становятся `NOT NULL`
как страховка от появления новых полу-мигрированных строк:

```sql
CREATE TABLE runtime_sessions (
    id TEXT PRIMARY KEY,
    last_active TEXT NOT NULL DEFAULT (datetime('now')),
    turn_count INTEGER NOT NULL DEFAULT 0,
    dialogue_json TEXT NOT NULL,
    last_turn_decision_json TEXT NOT NULL,
    governance_log_json TEXT NOT NULL
    -- started_at TEXT NOT NULL DEFAULT (datetime('now')) сохраняется,
    -- если историческая колонка присутствовала в таблице
);
```

- `session_graphs`, `session_semantic` и остальные таблицы не меняют схему;
  их строки и внешние ключи сохраняются.
- `state_json` физически удаляется из `runtime_sessions`.
- `CURRENT_SCHEMA_VERSION` становится `18`; маркер
  `<!-- qxfx0-current-schema-version: 18 -->` в `ops/README.md`
  синхронизируется в том же коммите.
- Старый бинарник v17 на v18-базе получает обычный `NewerSchema(18)` и
  отказывает fail-closed.

### 2. Preflight перед любой миграцией к v18

До изменения схемы (в той же транзакции, что и миграция, но до `DROP`/
`RENAME`) выполняется лёгкий SQL-preflight без парсинга JSON:

```sql
SELECT COUNT(*)
FROM runtime_sessions r
LEFT JOIN session_graphs g ON g.session_id = r.id
LEFT JOIN session_semantic s ON s.session_id = r.id
WHERE r.dialogue_json IS NULL
   OR r.last_turn_decision_json IS NULL
   OR r.governance_log_json IS NULL
   OR s.session_id IS NULL
   OR g.session_id IS NULL
   OR s.pack_set_fingerprint IS NULL
   OR s.provisional_atoms_json IS NULL;
```

Классификация строк:

| Класс | Условие | Действие v18 |
|---|---|---|
| `normalized` | все пять колонок и обе нормализованные таблицы есть | миграция безопасна; оставшийся blob игнорируется и удаляется вместе с колонкой |
| `safe_obsolete_blob` | то же, но `state_json IS NOT NULL` | blob не парсится и не проверяется; удаляется вместе с колонкой |
| `pending_legacy` | preflight-запрос `> 0` | миграция **отказывает** до изменения схемы; требуется offline-нормализация |
| `corrupt` | авторитетная колонка повреждена, fallback отсутствует/повреждён, состояние не проходит `validate()` | нормализация и миграция отказывают fail-closed; строка остаётся для диагностики/бэкапа |

Preflight намеренно не читает `state_json` и не валидирует `SystemState`:
он не должен превращаться в скрытый backfill или тяжёлый проход на старте.
Повреждённые данные обнаруживаются существующим `doctor`/загрузчиком и
оффлайн-нормализацией.

Если `pending_legacy > 0`, `apply_migrations` возвращает типизированную
ошибку `MigrationError::LegacyRowsPending { count }`, транзакция
откатывается, `PRAGMA user_version` и схема не меняются. Текст ошибки
содержит число строк, требование сначала сделать `backup` и точную команду
offline-нормализации. То же поведение действует для v15/v16-баз: обычный
`open` не должен оставлять частично мигрированную базу.

### 3. Миграция v17 → v18

1. Выполнить preflight. При `pending_legacy > 0` — откат и
   `LegacyRowsPending` без записи.
2. Для `normalized`/`safe_obsolete_blob` пересобрать `runtime_sessions`
   без `state_json`, скопировав все остальные колонки (включая
   историческую `started_at`, если она есть).
3. Выполнять пересборку так же, как v17: `PRAGMA foreign_keys = OFF` вне
   транзакции, `CREATE TABLE runtime_sessions_v18`, `INSERT ... SELECT`,
   `DROP TABLE runtime_sessions`, `ALTER TABLE ... RENAME`, затем
   `PRAGMA foreign_key_check` внутри транзакции; любое нарушение — откат и
   `MigrationError::Integrity`.
4. Установить `user_version = 18` и включить `foreign_keys` обратно.
5. Миграция идемпотентна: повторный `open` на v18 — no-op; отсутствие
   колонки `state_json` на v18 не является ошибкой.

Для v15/v16 путь до v17 остаётся общим (`apply_migrations_through(17)`):
либо транзакция доходит до v18, либо при `pending_legacy` откатывается
целиком. Отдельный внутренний вход `migrate_to_v17` нужен offline-команде:
сначала довести базу до v17, затем нормализовать строки и только потом
завершить v18.

### 4. Offline-нормализация legacy-строк

Добавляется явная CLI-команда (останавливать все писатели обязательно, как
и для любой миграции):

```bash
qxfx0 --db /var/lib/qxfx0/qxfx0.db storage normalize-legacy --dry-run
qxfx0 --db /var/lib/qxfx0/qxfx0.db storage normalize-legacy --batch-size 100
```

Поведение:

- **`--dry-run`** — только читает базу (не применяет миграции и не пишет),
  классифицирует строки по правилам preflight и печатает счётчики
  `total`, `normalized`, `pending_legacy`, `issues`; завершает работу без
  мутации.
- **Основной режим**:
  1. открывает базу в режиме «миграция до v17» (для v15/v16 добавляет
     колонки v16 и делает `state_json` nullable, если это требуется v17);
  2. находит `pending_legacy`-сессии;
  3. обрабатывает их пакетами (`--batch-size`, по умолчанию 100, значение
     должно быть положительным и ограниченным разумным максимумом), по
     одной транзакции на пакет; для каждой строки загружает состояние
     через существующий fallback `load_state`, валидирует его, записывает
     все пять авторитетных колонок и очищает `state_json`,
     восстанавливая отсутствующие `session_graphs`/`session_semantic`
     (строки state_json-only), затем перечитывает состояние и сравнивает
     его с исходным значением;
  4. при ошибке любой строки откатывает только текущий пакет, оставляет
     ранее завершённые пакеты и выходит ненулевым кодом с id сессии;
     повторный запуск продолжает с оставшихся `pending_legacy` (операция
     идемпотентна и прерываема);
  5. когда `pending_legacy == 0`, применяет v18-миграцию (удаление
     `state_json`) и печатает итог: сколько строк нормализовано и что схема
     теперь v18.

Нормализация не меняет `SystemState`, не пересобирает ответы и не трогает
replay-дайджесты. `state_json`-only строки восстанавливают нормализованные
таблицы из полного состояния через те же правила, что и `load_state`.

### 5. Audit и doctor

`StateStorageAudit` для v18 упрощается до:

- `total_sessions`;
- `normalized_rows` (все строки v18 обязаны быть нормализованы);
- `issues` (повреждённые/несогласованные авторитетные колонки и
  `turn_count` mismatch).

Проверка doctor называется `State storage v18`; при успехе выводит
`"{total} sessions: {normalized} normalized rows, state_json removed"`.
Если открытие упирается в `LegacyRowsPending`, doctor показывает
неуспешную проверку `State storage v18` с числом pending-строк и командой
`storage normalize-legacy`, а не общий «SQLite failed». Машинные ожидания
в `scripts/check_quality_gates.py` и CLI-тестах обновляются в том же
коммите.

## Матрица тестов v15/v16/v17 → v18

| # | Фикстура | Ожидание |
|---|---|---|
| 1 | v15: нормализованные таблицы + `state_json`, все v16-колонки отсутствуют | обычный `open` → `LegacyRowsPending`; схема и `user_version=15` не меняются; `dry-run` показывает `pending_legacy=1`; после `storage normalize-legacy` → v18, `state_json` удалён, состояние и digest совпадают |
| 2 | v15 с исторической `started_at` | после нормализации и v18 `started_at` сохранён; дочерние строки `session_graphs`/`session_semantic` на месте |
| 3 | v15: только `runtime_sessions.state_json` без нормализованных таблиц | нормализация восстанавливает `session_graphs` и `session_semantic`, затем v18; состояние идентично исходному |
| 4 | v16: все пять колонок заполнены + mirror blob | `open` мигрирует в v18 без fallback; blob (даже повреждённый) не парсится; колонка удалена; строки и FK сохранены |
| 5 | v16: часть колонок `NULL` + blob | `open` → `LegacyRowsPending`; нормализация заполняет недостающие колонки и завершает v18 |
| 6 | v17: новая строка без blob, все колонки заполнены | `open` сразу v18; данные, `turn_count`, дочерние таблицы и `started_at` сохранены |
| 7 | v17: `pending_legacy` строка со старым blob | `open` → `LegacyRowsPending`; после нормализации v18, audit чистый |
| 8 | v17: NULL-колонка без blob или повреждённый JSON/невалидное состояние | preflight/нормализация отказывают fail-closed; `user_version=17`, строка не удалена; doctor/ошибка называет сессию |
| 9 | v9/v15/v16/v17 с `schema_version`-таблицей и дочерними FK | миграция идемпотентна, `quick_check` = `ok`, `foreign_key_check` = 0, `schema_version` не тронута |
| 10 | Нормализация с прерыванием между пакетами | завершённые пакеты сохранены на v17, повторный запуск доводит оставшиеся строки и v18 |
| 11 | Бэкап v15/v16/v17 → restore → v18 | `backup` не мигрирует источник; restore проходит нормализацию/миграцию; `sessions`, продолжение хода и `verify-diary` совпадают |
| 12 | v18 fresh + повторный `apply_migrations` | no-op, `state_json` отсутствует в `pragma_table_info`, все существующие CLI/pipeline/serve/soak-гейты зелёные |

## Приёмка

- В схеме v18 нет `state_json`; `schema_version = 18`; `quick_check` = `ok`;
  `foreign_key_check` = 0.
- Ни одна v15/v16/v17-строка не теряется: состояние и replay-дайджесты
  совпадают до/после нормализации и миграции.
- Обычный `open` никогда не парсит и не backfill'ит legacy-строки: либо
  безопасная пересборка без чтения blob, либо отказ без мутации.
- `storage normalize-legacy` идемпотентна, прерываема по пакетам и
  обрабатывает state_json-only строки.
- `doctor` check `State storage v18`, `scripts/check_quality_gates.py`,
  README/ops-маркер и тесты обновлены в одном срезе.
- Полный релиз-гейт (fmt, clippy, все тесты, release build, census,
  quality gates, 30-turn soak, offline `cargo deny check`) зелёный; размер
  БД не растёт, latency не деградирует.
- Rollback v18 → v17 — только из бэкапа; это фиксируется в runbook и
  README.

## Нон-цели

- Не менять `SystemState`, семантику хода, формат ответов, replay-дайджесты
  и публичный контур.
- Не делать автоматический backfill/парсинг `state_json` на `open`, `turn`,
  `serve` или в `doctor`.
- Не мигрировать повреждённые строки «догадками»: только fail-closed и
  диагностика с бэкапом.
- Не менять нормализованные таблицы, кроме восстановления отсутствующих
  строк при offline-нормализации.
- Не трогать legacy-таблицу `schema_version`.

## Последовательность реализации

1. **Persistence:** разделить миграции на `through(17)` и финальную v18,
   добавить preflight, `LegacyRowsPending`, пересборку без `state_json`,
   audit v18 и тесты 1–9, 12.
2. **CLI:** `storage normalize-legacy` (`--dry-run`, `--batch-size`),
   пакетная идемпотентная нормализация, тесты 1–5, 7–8, 10.
3. **Doctor/gates/ops:** проверка `State storage v18`,
   `scripts/check_quality_gates.py`, `ops/README.md` schema-маркер,
   README/ADR, restore-drill и runbook; тест 11 и полный релиз-гейт.
