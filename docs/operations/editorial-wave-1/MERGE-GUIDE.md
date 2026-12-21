# Волна-1: инструкция по merge (только человек)

Вердикты зафиксированы в `REVIEW.md` 2026-09-16: #1–#3 admit с
переформулировками, #4 admit as-is; основания записаны. Этот файл —
как перенести admitted в pack-источники и проверить. Машина дальше
не идёт.

## Шаг 0. Закройте вердикты — выполнено

1. В `REVIEW.md` записаны основания для всех четырёх: #1–#3
   «утверждение более логичное», #4 «утверждение логично».
2. #4 (жизнь) решён: admit as-is. Неоткрытых вердиктов нет.

## Шаг 1. Новые факты в authority-пак — выполнено 2026-12-20

Admitted — это новые курируемые тезисы. Каждый оформлен как факт в
`data/packs/philosophy-core-v1/facts.json` (было 291, стало 295):

- `id`: `fact.<предикат>` (латиница, как `fact.freedom_choice`);
- `subject` / `object`: `concept.<атом>` (все концепты есть в
  `concepts.json` пака; добавлен `concept.возможность` как
  `semantic_object`);
- `relation`: `RelIsA` — уже был в `relations.json`, модель не
  расширялась;
- `kind`: `interpretive_claim` для всех четырёх;
- `confidence_basis_points`: 9000;
- `source_pack`: `philosophy-core-v1`, `source_ref`:
  `predicate:<предикат>`, `status`: `curated`.

`rendered_ru` из вердикта — редакторская поверхность, она живёт в
`REVIEW.md`; в пак ложится каноническая тройка
(subject/relation/object), которая её несёт.

## Шаг 2. Пак-получатель — выбран `philosophy-core-v1`

Решение (записано в `REVIEW.md`): все четыре факта живут в
`philosophy-core-v1` как authority/background facts вне audited
профиля. `agency-responsibility-v1` не расширялся, новый тематический
пак в `SPECS` не добавлялся; `relations.json` не расширялся. Каталог
пересобран только из-за смены manifest digest ядра. Один вердикт —
одно место: в паки легли только канонические тройки.

## Шаг 3. Пересборка и контрольные суммы

Паки вшиты в бинарь (`include_bytes`), манифесты — sha256 байтов
файлов. После правок:

```sh
# если правили philosophy-core-v1 вручную — пересчитайте его manifest:
python3 -c "
import hashlib, json, pathlib
p = pathlib.Path('data/packs/philosophy-core-v1')
m = json.loads((p/'manifest.json').read_text())
m['files'] = {n: hashlib.sha256((p/n).read_bytes()).hexdigest() for n in sorted(m['files'])}
(p/'manifest.json').write_text(json.dumps(m, ensure_ascii=False, indent=2) + '\n')
"
# тематические паки и каталог — только скриптом, не руками:
python3 scripts/build_thematic_packs.py
```

## Шаг 4. Гейты (все, без послаблений)

```sh
export PATH="/home/liskil/.rustup/toolchains/1.93.1-x86_64-unknown-linux-gnu/bin:$PATH"
cargo build --locked --workspace --release
cargo test --locked --workspace --all-targets   # парсит все паки, уронит битые
python3 scripts/generate_census.py --binary target/release/qxfx0  # регенерировать!
python3 scripts/generate_census.py --check --binary target/release/qxfx0
./target/release/qxfx0 --db /tmp/opencode/merge-check.db doctor
```

Census обязан измениться (Knowledge pack и Curated FactRegistry
291 → 295; Content plan assets остаётся 291) — коммитить
`data/census.json` вместе с паками, иначе CI упадёт на `--check`.
`doctor` — Status: OK.

## Шаг 4a. Воспроизводимый ledger волны

Машинная запись вердиктов и канонических троек — `ledger.json`
(`qxfx0.editorial-wave-ledger.v1`), который пинит overlay feed по
SHA-256. Проверка и повторное применение:

```sh
python3 tools/editorial_wave.py validate docs/operations/editorial-wave-1/ledger.json
python3 tools/editorial_wave.py check docs/operations/editorial-wave-1/ledger.json
python3 tools/editorial_wave.py report docs/operations/editorial-wave-1/ledger.json
```

`apply` пересобирает manifest пака, каталог, audited-corpus/replay
манифесты и (с `--binary`) census; человеческие поверхности остаются
в ledger/REVIEW. Тест `tools/test_editorial_wave.py` доказывает, что
`apply` с нуля байт-в-байт воспроизводит пакет и артефакты волны-1.

## Шаг 5. Фиксация разбора — выполнено

`REVIEW.md` фиксирует вошедшее (файлы, id фактов, канонические
тройки и поверхности), отсутствие отказов/переносов и выбор
пака-получателя. Паки, пересобранные манифесты/каталог, census,
гейт-манифесты и `REVIEW.md` коммитятся вместе.

## Запрещено

- Править `overlay-2aa2a46b.json` (свидетельство машины, см. урок
  в `REVIEW.md`).
- Расширять `relations.json` (модель отношений) ради одной волны.
- Мержить любой предикат без записанного вердикта (по всем четырём
  вердикты записаны).
