#!/usr/bin/env python3
"""Release-binary quality gates (permanent CI gate).

Checks observable product invariants against the release binary instead of
relying only on unit tests:

1. Renderer diversity (`renderer-audit --opening-words 3 --json`):
   every audited topic renders a ready, unblocked plan with a unique
   response, a unique opening and zero repeated sentences.
2. Schema v18 state storage: a fresh database opens at schema version 18,
   the legacy `state_json` column is physically removed, split columns are
   NOT NULL and populated, and `doctor --json` reports the v18 storage check.
3. Offline legacy normalization (ADR-0048): a pending v17 row fails `doctor`
   closed with the offline command, `storage normalize-legacy --dry-run`
   classifies it read-only, and `storage normalize-legacy --batch-size N`
   restores the normalized tables and completes schema v18.

Usage:
    python3 scripts/check_quality_gates.py [--binary target/release/qxfx0]
"""

from __future__ import annotations

import argparse
import hashlib
import json
import pathlib
import sqlite3
import subprocess
import sys
import tempfile

REPO_ROOT = pathlib.Path(__file__).resolve().parent.parent
DEFAULT_BINARY = REPO_ROOT / "target" / "release" / "qxfx0"
CURRENT_SCHEMA_VERSION = 18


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


def verify_v18_schema(db: pathlib.Path) -> None:
    connection = sqlite3.connect(db)
    try:
        version = connection.execute("PRAGMA user_version").fetchone()[0]
        if version != CURRENT_SCHEMA_VERSION:
            fail(f"database schema version is {version}, expected {CURRENT_SCHEMA_VERSION}")
        columns = connection.execute("PRAGMA table_info('runtime_sessions')").fetchall()
        names = {column[1] for column in columns}
        if "state_json" in names:
            fail("runtime_sessions.state_json must be removed in schema v18")
        for column in (
            "dialogue_json",
            "last_turn_decision_json",
            "governance_log_json",
        ):
            row = connection.execute(
                "SELECT \"notnull\" FROM pragma_table_info('runtime_sessions') WHERE name = ?",
                (column,),
            ).fetchone()
            if not row or row[0] != 1:
                fail(f"runtime_sessions.{column} must be NOT NULL in schema v18")
        quick_check = connection.execute("PRAGMA quick_check").fetchall()
        if quick_check != [("ok",)]:
            fail(f"quick_check failed: {quick_check}")
        violations = connection.execute("PRAGMA foreign_key_check").fetchall()
        if violations:
            fail(f"database has foreign-key violations: {violations}")
    finally:
        connection.close()


def check_doctor_v18(
    binary: pathlib.Path,
    db: pathlib.Path,
    expected_sessions: int,
    expected_normalized: int,
) -> None:
    report = doctor_json(binary, db)
    if report.get("healthy") is not True:
        fail(f"doctor is unhealthy: {json.dumps(report, ensure_ascii=False)}")
    checks = {check.get("name"): check for check in report.get("checks", [])}
    sqlite_check = checks.get("SQLite")
    if not sqlite_check or sqlite_check.get("passed") is not True:
        fail(f"doctor SQLite check failed: {sqlite_check}")
    if f"schema v{CURRENT_SCHEMA_VERSION}" not in sqlite_check.get("details", ""):
        fail(f"doctor SQLite check does not report schema v{CURRENT_SCHEMA_VERSION}: {sqlite_check}")
    storage = checks.get("State storage v18")
    if not storage or storage.get("passed") is not True:
        fail(f"doctor State storage v18 check failed: {storage}")
    details = storage.get("details", "")
    expected = (
        f"{expected_sessions} sessions: {expected_normalized} normalized rows, "
        "state_json removed"
    )
    if expected not in details:
        fail(
            f"doctor State storage v18 details are unexpected:\n"
            f"  got:      {details}\n"
            f"  expected: {expected}"
        )


def check_state_storage_v18(binary: pathlib.Path, db: pathlib.Path) -> None:
    run_checked(
        binary,
        ["--db", str(db), "--session-id", "quality-gate", "turn", "что такое свобода?"],
    )
    verify_v18_schema(db)
    connection = sqlite3.connect(db)
    try:
        row = connection.execute(
            "SELECT dialogue_json, last_turn_decision_json, governance_log_json "
            "FROM runtime_sessions WHERE id = 'quality-gate'"
        ).fetchone()
        if row is None:
            fail("quality-gate session row was not persisted")
        if any(value is None for value in row):
            fail(f"schema v18 save left a split column NULL: {row}")
        semantic = connection.execute(
            "SELECT pack_set_fingerprint, provisional_atoms_json "
            "FROM session_semantic WHERE session_id = 'quality-gate'"
        ).fetchone()
        if semantic is None or any(value is None for value in semantic):
            fail(f"schema v18 save left a semantic split column NULL: {semantic}")
        graph = connection.execute(
            "SELECT atoms_json, edges_json FROM session_graphs WHERE session_id = 'quality-gate'"
        ).fetchone()
        if graph is None:
            fail("schema v18 save did not persist session_graphs")
    finally:
        connection.close()

    check_doctor_v18(binary, db, expected_sessions=1, expected_normalized=1)
    print(
        "quality-gates: state storage v18 OK "
        "(state_json removed, split columns NOT NULL, v18 audit clean)"
    )


def check_pending_legacy_normalization(binary: pathlib.Path, db: pathlib.Path) -> None:
    legacy_state = {
        "session_id": "quality-legacy",
        "dialogue": {
            "turn_count": 0,
            "history": [],
            "last_family": "CMGround",
            "last_topic": None,
        },
        "semantic": {
            "field": {
                "resonance": 0.5,
                "atmosphere": {"valence": 0.0, "arousal": 0.4},
                "confidence": 0.5,
                "consolidation": 0.5,
                "counterfactual": 0.5,
            },
            "runtime_graph": {
                "atoms": {},
                "edges": [],
                "edges_from": {},
                "edges_to": {},
            },
            "semantic_commitments": None,
            "essence": {},
            "adjunction": {
                "holistic_value": 0.5,
                "formal_value": 0.5,
                "reconciled_value": 0.5,
                "holistic_dominant": False,
            },
            "perspective": {
                "opinions": {},
                "episodes": [],
                "next_episode_id": 0,
            },
        },
        "last_turn_decision": None,
        "governance_log": {"events": []},
    }
    connection = sqlite3.connect(db)
    try:
        connection.executescript(
            """
            PRAGMA user_version = 17;
            CREATE TABLE runtime_sessions (
                id TEXT PRIMARY KEY,
                state_json TEXT,
                last_active TEXT NOT NULL DEFAULT (datetime('now')),
                turn_count INTEGER NOT NULL DEFAULT 0,
                dialogue_json TEXT,
                last_turn_decision_json TEXT,
                governance_log_json TEXT
            );
            CREATE TABLE session_graphs (
                session_id TEXT PRIMARY KEY,
                atoms_json TEXT NOT NULL,
                edges_json TEXT NOT NULL,
                FOREIGN KEY (session_id) REFERENCES runtime_sessions(id) ON DELETE CASCADE
            );
            CREATE TABLE session_semantic (
                session_id TEXT PRIMARY KEY,
                field_json TEXT NOT NULL,
                essence_json TEXT NOT NULL,
                adjunction_json TEXT NOT NULL,
                commitments_json TEXT,
                stance_provenance_json TEXT,
                perspective_json TEXT,
                thesis_state_json TEXT,
                essence_v2_json TEXT,
                blanket_v2_json TEXT,
                pack_set_fingerprint TEXT,
                provisional_atoms_json TEXT,
                FOREIGN KEY (session_id) REFERENCES runtime_sessions(id) ON DELETE CASCADE
            );
            """
        )
        connection.execute(
            "INSERT INTO runtime_sessions (id, state_json, turn_count) VALUES (?, ?, 0)",
            ("quality-legacy", json.dumps(legacy_state)),
        )
        connection.commit()
    finally:
        connection.close()

    original_digest = hashlib.sha256(db.read_bytes()).hexdigest()

    doctor = subprocess.run(
        [str(binary), "--db", str(db), "doctor", "--json"],
        capture_output=True,
        text=True,
    )
    if doctor.returncode == 0:
        fail("doctor must fail closed on a pending legacy row")
    if hashlib.sha256(db.read_bytes()).hexdigest() != original_digest:
        fail("failed doctor mutated the pending legacy database")
    try:
        report = json.loads(doctor.stdout)
    except json.JSONDecodeError as error:
        fail(f"pending doctor --json did not emit valid JSON: {error}\n{doctor.stdout}")
        raise AssertionError("unreachable")
    if report.get("healthy") is not False:
        fail(f"pending doctor unexpectedly healthy: {report}")
    checks = report.get("checks", [])
    if any(check.get("name") == "SQLite" for check in checks):
        fail("pending legacy rows must not be reported as a generic SQLite failure")
    storage = next(
        (check for check in checks if check.get("name") == "State storage v18"), None
    )
    if not storage or storage.get("passed") is not False:
        fail(f"pending doctor must fail State storage v18: {storage}")
    details = storage.get("details", "")
    if "1 legacy session row(s) pending offline normalization" not in details:
        fail(f"pending doctor did not report the pending count: {details}")
    if "storage normalize-legacy" not in details:
        fail(f"pending doctor did not name storage normalize-legacy: {details}")

    dry_run = run_checked(binary, ["--db", str(db), "storage", "normalize-legacy", "--dry-run"])
    try:
        dry = json.loads(dry_run.stdout)
    except json.JSONDecodeError as error:
        fail(f"normalize-legacy --dry-run did not emit JSON: {error}")
    expected_dry = {
        "schema_version": 17,
        "total": 1,
        "normalized": 0,
        "pending_legacy": 1,
        "issues": [],
    }
    if dry != expected_dry:
        fail(f"unexpected dry-run status: {dry} != {expected_dry}")
    if hashlib.sha256(db.read_bytes()).hexdigest() != original_digest:
        fail("normalize-legacy --dry-run mutated the database")

    normalize = run_checked(
        binary,
        ["--db", str(db), "storage", "normalize-legacy", "--batch-size", "10"],
    )
    try:
        outcome = json.loads(normalize.stdout)
    except json.JSONDecodeError as error:
        fail(f"normalize-legacy did not emit JSON: {error}")
    expected_outcome = {
        "schema_version_before": 17,
        "schema_version_after": 18,
        "total_sessions": 1,
        "normalized_rows": 1,
        "pending_before": 1,
        "pending_after": 0,
        "batches": 1,
    }
    if outcome != expected_outcome:
        fail(f"unexpected normalization outcome: {outcome} != {expected_outcome}")

    verify_v18_schema(db)
    connection = sqlite3.connect(db)
    try:
        children = {
            table: connection.execute(
                f"SELECT COUNT(*) FROM {table} WHERE session_id = 'quality-legacy'"
            ).fetchone()[0]
            for table in ("session_graphs", "session_semantic")
        }
        if children != {"session_graphs": 1, "session_semantic": 1}:
            fail(f"normalization did not restore normalized child rows: {children}")
        provisional = connection.execute(
            "SELECT provisional_atoms_json FROM session_semantic WHERE session_id = 'quality-legacy'"
        ).fetchone()
        if not provisional or provisional[0] is None:
            fail(f"normalization left provisional_atoms_json NULL: {provisional}")
    finally:
        connection.close()
    check_doctor_v18(binary, db, expected_sessions=1, expected_normalized=1)
    print(
        "quality-gates: legacy normalization OK "
        "(doctor fail-closed, dry-run read-only, batch 17->18, children restored)"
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
        tmp_path = pathlib.Path(tmp)
        check_state_storage_v18(args.binary, tmp_path / "quality-gate.db")
        check_pending_legacy_normalization(args.binary, tmp_path / "legacy-pending.db")
    print("quality-gates OK")
    return 0


if __name__ == "__main__":
    sys.exit(main())
