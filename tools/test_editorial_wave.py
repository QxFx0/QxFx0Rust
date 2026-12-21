#!/usr/bin/env python3

import hashlib
import json
import shutil
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path

REPO = Path(__file__).resolve().parents[1]
TOOL = REPO / "tools" / "editorial_wave.py"
WAVE_DIR = "docs/operations/editorial-wave-1"
LEDGER = f"{WAVE_DIR}/ledger.json"
FEED = f"{WAVE_DIR}/overlay-2aa2a46b.json"
CORE = "data/packs/philosophy-core-v1"
WAVE_FACTS = {
    "fact.vlast_poriadok",
    "fact.doverie_vozmozhnost",
    "fact.dolg_dolzhenstvovanie",
    "fact.zhizn_protsess",
}
WAVE_CONCEPT = "concept.возможность"
ARTIFACTS = (
    f"{CORE}/concepts.json",
    f"{CORE}/facts.json",
    f"{CORE}/manifest.json",
    "data/packs/catalog-v1/catalog.json",
    "data/packs/catalog-v1/manifest.json",
    "data/gates/response-plan-v2/audited-corpus-manifest.json",
    "data/gates/response-plan-v2/replay-manifest.json",
)
FIXTURE_FILES = (
    "scripts/build_thematic_packs.py",
    "tools/gen_audited_corpus_manifest.py",
    "data/verb_lexemes.json",
    "data/adjective_lexemes.json",
    "qxfx0-semantic/assets/argued_topics.tsv",
    "qxfx0-plan-v2/assets/valency_frames.tsv",
    f"{CORE}/concepts.json",
    f"{CORE}/facts.json",
    f"{CORE}/relations.json",
    f"{CORE}/manifest.json",
    "data/gates/response-plan-v2/audited-corpus-manifest.json",
    "data/gates/response-plan-v2/replay-manifest.json",
    LEDGER,
    FEED,
)


def write_json(path: Path, value) -> None:
    path.write_text(
        json.dumps(value, ensure_ascii=False, indent=2) + "\n",
        encoding="utf-8",
    )


def make_pre_wave_fixture(root: Path) -> Path:
    for relative in FIXTURE_FILES:
        destination = root / relative
        destination.parent.mkdir(parents=True, exist_ok=True)
        shutil.copy2(REPO / relative, destination)
    pack = root / CORE
    concepts = json.loads((pack / "concepts.json").read_text(encoding="utf-8"))
    concepts = [item for item in concepts if item["concept_id"] != WAVE_CONCEPT]
    write_json(pack / "concepts.json", concepts)
    facts = json.loads((pack / "facts.json").read_text(encoding="utf-8"))
    facts = [item for item in facts if item["record"]["id"] not in WAVE_FACTS]
    write_json(pack / "facts.json", facts)
    manifest = json.loads((pack / "manifest.json").read_text(encoding="utf-8"))
    manifest["files"] = {
        name: hashlib.sha256((pack / name).read_bytes()).hexdigest()
        for name in sorted(manifest["files"])
    }
    write_json(pack / "manifest.json", manifest)
    return root


def run_tool(repo: Path, *args: str) -> subprocess.CompletedProcess[str]:
    return subprocess.run(
        [sys.executable, str(TOOL), "--repo", str(repo), *args],
        capture_output=True,
        text=True,
    )


class EditorialWaveTests(unittest.TestCase):
    def setUp(self) -> None:
        self.temp = tempfile.TemporaryDirectory()
        self.repo = make_pre_wave_fixture(Path(self.temp.name))

    def tearDown(self) -> None:
        self.temp.cleanup()

    def test_apply_reproduces_wave1_artifacts_byte_for_byte(self) -> None:
        result = run_tool(self.repo, "apply", LEDGER)
        self.assertEqual(result.returncode, 0, result.stderr)
        for relative in ARTIFACTS:
            self.assertEqual(
                (self.repo / relative).read_bytes(),
                (REPO / relative).read_bytes(),
                f"{relative} drifted after apply",
            )
        check = run_tool(self.repo, "check", LEDGER)
        self.assertEqual(check.returncode, 0, check.stderr)
        report = run_tool(self.repo, "report", LEDGER)
        self.assertEqual(report.returncode, 0, report.stderr)
        self.assertIn("admit (reworded)", report.stdout)
        self.assertIn("admit (as-is)", report.stdout)
        self.assertIn("fact `zhizn_protsess` -> `fact.zhizn_protsess`", report.stdout)
        self.assertIn("141 topics / 291 statements (unchanged)", report.stdout)

    def test_apply_is_idempotent(self) -> None:
        first = run_tool(self.repo, "apply", LEDGER)
        self.assertEqual(first.returncode, 0, first.stderr)
        before = (self.repo / ARTIFACTS[0]).read_bytes()
        second = run_tool(self.repo, "apply", LEDGER)
        self.assertEqual(second.returncode, 0, second.stderr)
        self.assertEqual(before, (self.repo / ARTIFACTS[0]).read_bytes())

    def test_rejects_missing_and_duplicate_verdicts(self) -> None:
        ledger_path = self.repo / LEDGER
        original = json.loads(ledger_path.read_text(encoding="utf-8"))
        missing = json.loads(json.dumps(original))
        missing["verdicts"].pop()
        write_json(ledger_path, missing)
        result = run_tool(self.repo, "validate", LEDGER)
        self.assertEqual(result.returncode, 1)
        self.assertIn("every overlay predicate needs exactly one verdict", result.stderr)

        duplicate = json.loads(json.dumps(original))
        duplicate["verdicts"][1]["canonical"]["predicate_ref"] = duplicate["verdicts"][0][
            "canonical"
        ]["predicate_ref"]
        write_json(ledger_path, duplicate)
        result = run_tool(self.repo, "validate", LEDGER)
        self.assertEqual(result.returncode, 1)
        self.assertIn("duplicate predicate_ref", result.stderr)

    def test_rejects_feed_drift_and_profile_drift(self) -> None:
        ledger_path = self.repo / LEDGER
        original = json.loads(ledger_path.read_text(encoding="utf-8"))
        drifted = json.loads(json.dumps(original))
        drifted["feed"]["sha256"] = "0" * 64
        write_json(ledger_path, drifted)
        result = run_tool(self.repo, "validate", LEDGER)
        self.assertEqual(result.returncode, 1)
        self.assertIn("feed sha256 drift", result.stderr)

        profile = json.loads(json.dumps(original))
        profile["audited_profile"]["statements_total"] = 292
        write_json(ledger_path, profile)
        result = run_tool(self.repo, "validate", LEDGER)
        self.assertEqual(result.returncode, 1)
        self.assertIn("audited_profile.statements_total", result.stderr)

    def test_rejects_background_fact_leaking_into_audited_profile(self) -> None:
        audited_path = (
            self.repo / "data" / "gates" / "response-plan-v2" / "audited-corpus-manifest.json"
        )
        audited = json.loads(audited_path.read_text(encoding="utf-8"))
        first_topic = next(iter(audited["topics"].values()))
        first_claim = next(iter(first_topic["claims"].values()))
        first_claim["fact_id"] = "fact.zhizn_protsess"
        write_json(audited_path, audited)
        result = run_tool(self.repo, "validate", LEDGER)
        self.assertEqual(result.returncode, 1)
        self.assertIn("leaked into the audited corpus profile", result.stderr)

    def test_refused_or_deferred_verdict_stays_out_of_pack(self) -> None:
        ledger_path = self.repo / LEDGER
        ledger = json.loads(ledger_path.read_text(encoding="utf-8"))
        deferred = ledger["verdicts"][-1]
        deferred["decision"] = "defer"
        deferred.pop("canonical")
        deferred.pop("admitted_surface")
        deferred["reason"] = "needs another review"
        write_json(ledger_path, ledger)
        result = run_tool(self.repo, "apply", LEDGER)
        self.assertEqual(result.returncode, 0, result.stderr)
        facts = json.loads((self.repo / CORE / "facts.json").read_text(encoding="utf-8"))
        self.assertNotIn("fact.zhizn_protsess", {item["record"]["id"] for item in facts})
        report = run_tool(self.repo, "report", LEDGER)
        self.assertEqual(report.returncode, 0, report.stderr)
        self.assertIn("admitted: 3; refused: 0; deferred: 1", report.stdout)


if __name__ == "__main__":
    unittest.main()
