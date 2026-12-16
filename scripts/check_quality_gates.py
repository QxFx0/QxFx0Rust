#!/usr/bin/env python3
"""Release-binary quality gates (permanent CI gate).

Checks observable product invariants against the release binary instead of
relying only on unit tests:

1. Renderer diversity (`renderer-audit --opening-words 3 --json`):
   every audited topic renders a ready, unblocked plan with a unique
   response, a unique opening and zero repeated sentences.
2. Schema v17 state storage: a fresh database opens at schema version 17,
   the first turn writes authoritative split columns with `state_json IS
   NULL`, `doctor --json` reports the v17 storage check, a leftover
   `state_json` blob is surfaced as a legacy blob (not a failure), and the
   next turn rewrite clears it.

Usage:
    python3 scripts/check_quality_gates.py [--binary target/release/qxfx0]
"""

from __future__ import annotations

import argparse
import json
import pathlib
import sqlite3
import subprocess
import sys
import tempfile

REPO_ROOT = pathlib.Path(__file__).resolve().parent.parent
DEFAULT_BINARY = REPO_ROOT / "target" / "release" / "qxfx0"
CURRENT_SCHEMA_VERSION = 17


def fail(message: str) -> None:
    print(f"quality-gates FAIL: {message}")
    raise SystemExit(1)


def run_checked(binary: pathlib.Path, args: list[str]) -> subprocess.CompletedProcess:
    result = subprocess.run([str(binary), *args], capture_output=True, text=True)
    if result.returncode != 0:
        fail(
            f"`{' '.join(args)}` exited {result.returncode}\n"
            f"stdout: {result.stdout.strip()}\n"
            f"stderr: {result.stderr.strip()}"
        )
    return result


def check_renderer_diversity(binary: pathlib.Path) -> None:
    result = run_checked(binary, ["renderer-audit", "--opening-words", "3", "--json"])
    try:
        report = json.loads(result.stdout)
    except json.JSONDecodeError as error:
        fail(f"renderer-audit did not emit valid JSON: {error}")

    audited = report.get("audited_topics", 0)
    if audited <= 0:
        fail("renderer-audit audited zero topics")
    if report.get("ready_plans") != audited:
        fail(f"renderer-audit ready_plans={report.get('ready_plans')} != audited_topics={audited}")
    if report.get("blocked_topics"):
        fail(f"renderer-audit reported blocked topics: {report['blocked_topics']}")
    if len(report.get("topics", [])) != audited:
        fail("renderer-audit topics array does not match audited_topics")
    if report.get("unique_responses") != audited:
        fail(
            f"renderer-audit unique_responses={report.get('unique_responses')} != "
            f"audited_topics={audited}"
        )
    total_sentences = report.get("total_sentences", 0)
    if total_sentences <= 0:
        fail("renderer-audit recorded zero sentences")
    if report.get("unique_sentences") != total_sentences:
        fail(
            f"renderer-audit repeated sentences: unique_sentences={report.get('unique_sentences')} "
            f"!= total_sentences={total_sentences}"
        )
    if report.get("repeated_sentence_kinds") != 0:
        fail(f"renderer-audit repeated_sentence_kinds={report.get('repeated_sentence_kinds')}")
    if report.get("repeated_sentence_occurrences") != 0:
        fail(
            "renderer-audit repeated_sentence_occurrences="
            f"{report.get('repeated_sentence_occurrences')}"
        )
    max_sentence = report.get("max_repeated_sentence")
    if max_sentence is not None and max_sentence.get("count", 0) > 1:
        fail(f"renderer-audit max_repeated_sentence={max_sentence}")
    if report.get("unique_normalized_openings") != audited:
        fail(
            "renderer-audit unique_normalized_openings="
            f"{report.get('unique_normalized_openings')} != audited_topics={audited}"
        )
    max_opening = report.get("max_repeated_normalized_opening")
    if max_opening is not None and max_opening.get("count", 0) > 1:
        fail(f"renderer-audit max_repeated_normalized_opening={max_opening}")

    print(
        "quality-gates: renderer diversity OK "
        f"({audited} topics, {report['unique_responses']} unique responses, "
        f"{report['unique_sentences']}/{total_sentences} unique sentences, "
        "0 repeated sentence kinds)"
    )


def doctor_json(binary: pathlib.Path, db: pathlib.Path) -> dict:
    result = run_checked(binary, ["--db", str(db), "doctor", "--json"])
    try:
        return json.loads(result.stdout)
    except json.JSONDecodeError as error:
        fail(f"doctor --json did not emit valid JSON: {error}")
        raise AssertionError("unreachable")


def check_doctor(binary: pathlib.Path, db: pathlib.Path, expected_blobs: int) -> None:
    report = doctor_json(binary, db)
    if report.get("healthy") is not True:
        fail(f"doctor is unhealthy: {json.dumps(report, ensure_ascii=False)}")
    checks = {check.get("name"): check for check in report.get("checks", [])}
    sqlite_check = checks.get("SQLite")
    if not sqlite_check or sqlite_check.get("passed") is not True:
        fail(f"doctor SQLite check failed: {sqlite_check}")
    if f"schema v{CURRENT_SCHEMA_VERSION}" not in sqlite_check.get("details", ""):
        fail(f"doctor SQLite check does not report schema v{CURRENT_SCHEMA_VERSION}: {sqlite_check}")
    storage = checks.get("State storage v17")
    if not storage or storage.get("passed") is not True:
        fail(f"doctor State storage v17 check failed: {storage}")
    details = storage.get("details", "")
    expected = (
        f"1 sessions: 1 column rows, 0 legacy fallback rows, "
        f"{expected_blobs} remaining state_json legacy blobs"
    )
    if expected not in details:
        fail(f"doctor State storage v17 details are unexpected:\n  got:      {details}\n  expected: {expected}")


def check_state_storage_v17(binary: pathlib.Path, db: pathlib.Path) -> None:
    run_checked(
        binary,
        ["--db", str(db), "--session-id", "quality-gate", "turn", "что такое свобода?"],
    )

    connection = sqlite3.connect(db)
    try:
        version = connection.execute("PRAGMA user_version").fetchone()[0]
        if version != CURRENT_SCHEMA_VERSION:
            fail(f"fresh database schema version is {version}, expected {CURRENT_SCHEMA_VERSION}")
        not_null = connection.execute(
            "SELECT \"notnull\" FROM pragma_table_info('runtime_sessions') WHERE name = 'state_json'"
        ).fetchone()
        if not not_null or not_null[0] != 0:
            fail("runtime_sessions.state_json must be nullable in schema v17")
        row = connection.execute(
            "SELECT state_json, dialogue_json, last_turn_decision_json, governance_log_json "
            "FROM runtime_sessions WHERE id = 'quality-gate'"
        ).fetchone()
        if row is None:
            fail("quality-gate session row was not persisted")
        if row[0] is not None:
            fail("schema v17 save wrote a non-NULL state_json mirror")
        if any(value is None for value in row[1:]):
            fail(f"schema v17 save left a split column NULL: {row[1:]}")
        semantic = connection.execute(
            "SELECT pack_set_fingerprint, provisional_atoms_json "
            "FROM session_semantic WHERE session_id = 'quality-gate'"
        ).fetchone()
        if semantic is None or any(value is None for value in semantic):
            fail(f"schema v17 save left a semantic split column NULL: {semantic}")
        violations = connection.execute("PRAGMA foreign_key_check").fetchall()
        if violations:
            fail(f"fresh database has foreign-key violations: {violations}")
    finally:
        connection.close()

    check_doctor(binary, db, expected_blobs=0)

    connection = sqlite3.connect(db)
    try:
        connection.execute(
            "UPDATE runtime_sessions SET state_json = ? WHERE id = 'quality-gate'",
            ("{not-valid-json}",),
        )
        connection.commit()
    finally:
        connection.close()

    check_doctor(binary, db, expected_blobs=1)

    run_checked(
        binary,
        ["--db", str(db), "--session-id", "quality-gate", "turn", "что такое свобода?"],
    )
    connection = sqlite3.connect(db)
    try:
        blob = connection.execute(
            "SELECT state_json FROM runtime_sessions WHERE id = 'quality-gate'"
        ).fetchone()[0]
        if blob is not None:
            fail("schema v17 rewrite did not clear the leftover state_json blob")
    finally:
        connection.close()
    check_doctor(binary, db, expected_blobs=0)

    print(
        "quality-gates: state storage v17 OK "
        "(state_json NULL for new rows, legacy blob surfaced and cleared on rewrite)"
    )


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument(
        "--binary",
        type=pathlib.Path,
        default=DEFAULT_BINARY,
        help="qxfx0 release binary built from the current tree",
    )
    args = parser.parse_args()
    if not args.binary.is_file():
        fail(
            f"binary not found: {args.binary} "
            "(build with cargo build --locked --workspace --release)"
        )

    check_renderer_diversity(args.binary)
    with tempfile.TemporaryDirectory(prefix="qxfx0-quality-gates-") as tmp:
        check_state_storage_v17(args.binary, pathlib.Path(tmp) / "quality-gate.db")
    print("quality-gates OK")
    return 0


if __name__ == "__main__":
    sys.exit(main())
