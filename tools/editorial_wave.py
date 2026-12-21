#!/usr/bin/env python3
"""Validate, apply, check and report an editorial wave ledger.

An editorial wave starts from an immutable promotion overlay feed and a human
verdict ledger. The ledger records one decision per overlay predicate: admit
(with an admitted human surface, canonical triple and rationale), refuse or
defer. Only canonical triples enter the target pack; human surfaces stay in
the ledger/review documents and are never written into pack files.

Commands:

  validate <ledger>   validate ledger shape and overlay binding
  apply <ledger>      merge admitted verdicts into the target pack and refresh
                      derived pack/catalog/corpus/replay manifests
  check <ledger>      verify the working tree matches the ledger and that the
                      derived manifests are internally consistent
  report <ledger>     print the Markdown verdict table and merge summary
"""

from __future__ import annotations

import argparse
import hashlib
import json
import re
import subprocess
import sys
from pathlib import Path

DEFAULT_REPO = Path(__file__).resolve().parents[1]

SCHEMA = "qxfx0.editorial-wave-ledger.v1"
SCOPE_BACKGROUND_FACTS = "curated_background_facts"
DECISIONS = {"admit", "refuse", "defer"}
FACT_KINDS = {
    "definition",
    "interpretive_claim",
    "empirical_claim",
    "normative_claim",
    "hypothesis",
}
PACK_FILES = ("concepts.json", "facts.json", "relations.json")
OVERLAY_RELATION_TO_CANONICAL = {"is_a": "RelIsA"}
PREDICATE_REF_RE = re.compile(r"^[a-z0-9_]+(?:\.[a-z0-9_]+)*$")
CONCEPT_FIELDS = (
    "concept_id",
    "graph_atom_id",
    "canonical_lemma",
    "aliases",
    "ontology_kind",
    "status",
    "source_pack",
    "source_ref",
    "version",
)


class LedgerError(ValueError):
    pass


def require(condition: bool, message: str) -> None:
    if not condition:
        raise LedgerError(message)


def load_json(path: Path):
    return json.loads(path.read_text(encoding="utf-8"))


def write_json(path: Path, value) -> None:
    path.write_text(
        json.dumps(value, ensure_ascii=False, indent=2) + "\n",
        encoding="utf-8",
    )


def sha256_file(path: Path) -> str:
    return hashlib.sha256(path.read_bytes()).hexdigest()


def canonical_compact_digest(value) -> str:
    encoded = json.dumps(
        value, ensure_ascii=False, sort_keys=True, separators=(",", ":")
    ).encode("utf-8")
    return hashlib.sha256(encoded).hexdigest()


def repo_relative_path(repo: Path, relative: str, field: str) -> Path:
    require(isinstance(relative, str) and relative, f"{field} must be a non-empty string")
    candidate = Path(relative)
    require(not candidate.is_absolute(), f"{field} must be relative to the repository")
    resolved = (repo / candidate).resolve()
    require(
        resolved == repo or repo in resolved.parents,
        f"{field} escapes the repository: {relative}",
    )
    return resolved


def expected_fact_record(target_pack: str, verdict: dict) -> dict:
    canonical = verdict["canonical"]
    predicate_ref = canonical["predicate_ref"]
    return {
        "predicate_ref": predicate_ref,
        "record": {
            "id": f"fact.{predicate_ref}",
            "subject": canonical["subject"],
            "relation": canonical["relation"],
            "object": canonical["object"],
            "kind": canonical["kind"],
            "conditions": [],
            "confidence_basis_points": canonical["confidence_basis_points"],
            "source_pack": target_pack,
            "source_ref": f"predicate:{predicate_ref}",
            "valid_from": None,
            "valid_to": None,
            "status": "curated",
        },
    }


def canonical_concept(entry: dict) -> dict:
    return {field: entry[field] for field in CONCEPT_FIELDS}


def validate_concept(entry, target_pack: str, label: str) -> dict:
    require(isinstance(entry, dict), f"{label} must be an object")
    require(
        set(entry) == set(CONCEPT_FIELDS),
        f"{label} fields must be exactly {list(CONCEPT_FIELDS)}, got {sorted(entry)}",
    )
    for field in ("concept_id", "graph_atom_id", "canonical_lemma", "ontology_kind", "source_ref"):
        require(
            isinstance(entry[field], str) and entry[field].strip(),
            f"{label}.{field} must be a non-empty string",
        )
    require(
        entry["concept_id"] == f"concept.{entry['graph_atom_id']}",
        f"{label}.concept_id must be concept.<graph_atom_id>",
    )
    require(
        isinstance(entry["aliases"], list)
        and all(isinstance(alias, str) and alias.strip() for alias in entry["aliases"]),
        f"{label}.aliases must be a list of non-empty strings",
    )
    require(entry["status"] == "curated", f"{label}.status must be curated")
    require(
        entry["source_pack"] == target_pack,
        f"{label}.source_pack must be {target_pack}",
    )
    require(
        entry["source_ref"].startswith("concept:"),
        f"{label}.source_ref must start with concept:",
    )
    require(
        isinstance(entry["version"], int)
        and not isinstance(entry["version"], bool)
        and entry["version"] >= 1,
        f"{label}.version must be a positive integer",
    )
    return canonical_concept(entry)


def audited_profile_fact_ids(audited: dict) -> set[str]:
    fact_ids = set()
    for topic in audited.get("topics", {}).values():
        for claim in topic.get("claims", {}).values():
            fact_ids.add(claim["fact_id"])
    return fact_ids


def validate(repo: Path, ledger_path: Path | str) -> dict:
    repo = repo.resolve()
    ledger_file = Path(ledger_path)
    if not ledger_file.is_absolute():
        ledger_file = repo / ledger_file
    require(ledger_file.is_file(), f"ledger not found: {ledger_file}")
    ledger = load_json(ledger_file)
    require(isinstance(ledger, dict), "ledger must be a JSON object")
    require(ledger.get("schema") == SCHEMA, f"ledger schema must be {SCHEMA}")
    require(
        isinstance(ledger.get("wave_id"), str) and ledger["wave_id"].strip(),
        "ledger.wave_id must be a non-empty string",
    )
    for field in ("reviewed_at", "merged_at"):
        require(
            isinstance(ledger.get(field), str) and ledger[field].strip(),
            f"ledger.{field} must be a non-empty string",
        )
    target_pack = ledger.get("target_pack")
    require(
        isinstance(target_pack, str) and target_pack.strip(),
        "ledger.target_pack must be a non-empty string",
    )
    require(
        ledger.get("scope") == SCOPE_BACKGROUND_FACTS,
        f"ledger.scope must be {SCOPE_BACKGROUND_FACTS}",
    )

    feed_spec = ledger.get("feed")
    require(isinstance(feed_spec, dict), "ledger.feed must be an object")
    feed_path = repo_relative_path(repo, feed_spec.get("path"), "feed.path")
    require(feed_path.is_file(), f"feed file not found: {feed_path}")
    actual_feed_sha = sha256_file(feed_path)
    require(
        feed_spec.get("sha256") == actual_feed_sha,
        f"feed sha256 drift: ledger={feed_spec.get('sha256')} actual={actual_feed_sha}",
    )
    feed = load_json(feed_path)
    require(isinstance(feed, dict), "feed must be a JSON object")
    for field in ("schema", "overlay_version", "overlay_checksum"):
        require(
            feed_spec.get(field) == feed.get(field),
            f"feed.{field} drift: ledger={feed_spec.get(field)!r} feed={feed.get(field)!r}",
        )
    feed_predicates = feed.get("predicates")
    require(
        isinstance(feed_predicates, list) and feed_predicates,
        "feed.predicates must be a non-empty list",
    )

    pack_dir = repo / "data" / "packs" / target_pack
    require(pack_dir.is_dir(), f"target pack not found: {pack_dir}")
    for name in (*PACK_FILES, "manifest.json"):
        require((pack_dir / name).is_file(), f"target pack missing {name}")
    relations = {
        item["semantic_id"] for item in load_json(pack_dir / "relations.json")
    }
    existing_concepts = load_json(pack_dir / "concepts.json")
    require(isinstance(existing_concepts, list), "pack concepts.json must be a list")
    existing_concepts_by_id = {item["concept_id"]: item for item in existing_concepts}
    existing_atoms = {
        item["graph_atom_id"]: item["concept_id"] for item in existing_concepts
    }

    audited_path = repo / "data" / "gates" / "response-plan-v2" / "audited-corpus-manifest.json"
    require(audited_path.is_file(), f"audited corpus manifest not found: {audited_path}")
    audited = load_json(audited_path)
    diagnostics = audited.get("diagnostics", {})
    profile = ledger.get("audited_profile")
    require(isinstance(profile, dict), "ledger.audited_profile must be an object")
    require(profile.get("unchanged") is True, "audited_profile.unchanged must be true")
    require(
        profile.get("topics_total") == diagnostics.get("topics_total"),
        "audited_profile.topics_total does not match the audited corpus manifest",
    )
    require(
        profile.get("statements_total") == diagnostics.get("claims_total"),
        "audited_profile.statements_total does not match the audited corpus manifest",
    )
    profile_fact_ids = audited_profile_fact_ids(audited)

    new_concepts = []
    seen_concept_ids = set()
    for position, entry in enumerate(ledger.get("new_concepts", [])):
        label = f"new_concepts[{position}]"
        concept = validate_concept(entry, target_pack, label)
        concept_id = concept["concept_id"]
        require(concept_id not in seen_concept_ids, f"duplicate new concept {concept_id}")
        seen_concept_ids.add(concept_id)
        if concept_id in existing_concepts_by_id:
            require(
                existing_concepts_by_id[concept_id] == concept,
                f"{concept_id} already exists with different content",
            )
        else:
            atom_owner = existing_atoms.get(concept["graph_atom_id"])
            require(
                atom_owner is None,
                f"{concept_id} graph atom {concept['graph_atom_id']} is owned by {atom_owner}",
            )
        new_concepts.append(concept)

    verdicts = ledger.get("verdicts")
    require(isinstance(verdicts, list) and verdicts, "ledger.verdicts must be a non-empty list")
    seen_indices = set()
    seen_overlay_indices = set()
    seen_predicate_refs = set()
    seen_triples = set()
    admitted = []
    for position, verdict in enumerate(verdicts):
        label = f"verdicts[{position}]"
        require(isinstance(verdict, dict), f"{label} must be an object")
        index = verdict.get("index")
        require(
            isinstance(index, int) and not isinstance(index, bool) and index >= 1,
            f"{label}.index must be a positive integer",
        )
        require(index not in seen_indices, f"duplicate verdict index {index}")
        seen_indices.add(index)
        overlay_index = verdict.get("overlay_index")
        require(
            isinstance(overlay_index, int)
            and not isinstance(overlay_index, bool)
            and 1 <= overlay_index <= len(feed_predicates),
            f"{label}.overlay_index out of range: {overlay_index!r}",
        )
        require(
            overlay_index not in seen_overlay_indices,
            f"duplicate overlay_index {overlay_index}",
        )
        seen_overlay_indices.add(overlay_index)
        predicate = feed_predicates[overlay_index - 1]
        require(
            verdict.get("topic") == predicate.get("topic"),
            f"{label}.topic does not match overlay predicate #{overlay_index}",
        )
        if "source_line" in verdict:
            source_line = verdict["source_line"]
            require(
                isinstance(source_line, int)
                and not isinstance(source_line, bool)
                and source_line >= 1,
                f"{label}.source_line must be a positive integer",
            )
        decision = verdict.get("decision")
        require(decision in DECISIONS, f"{label}.decision must be one of {sorted(DECISIONS)}")
        require(
            isinstance(verdict.get("reason"), str) and verdict["reason"].strip(),
            f"{label}.reason must be a non-empty string",
        )
        if decision != "admit":
            require(
                "canonical" not in verdict and "admitted_surface" not in verdict,
                f"{label}: {decision} verdicts must not carry canonical or admitted_surface",
            )
            continue
        require(
            isinstance(verdict.get("admitted_surface"), str)
            and verdict["admitted_surface"].strip(),
            f"{label}.admitted_surface must be a non-empty string",
        )
        canonical = verdict.get("canonical")
        require(isinstance(canonical, dict), f"{label}.canonical must be an object")
        expected_subject = f"concept.{predicate['subject']}"
        expected_object = f"concept.{predicate['object']}"
        require(
            canonical.get("subject") == expected_subject,
            f"{label}.canonical.subject must be {expected_subject}",
        )
        require(
            canonical.get("object") == expected_object,
            f"{label}.canonical.object must be {expected_object}",
        )
        mapped_relation = OVERLAY_RELATION_TO_CANONICAL.get(predicate.get("relation"))
        require(
            mapped_relation is not None,
            f"{label}: unsupported overlay relation {predicate.get('relation')!r}",
        )
        require(
            canonical.get("relation") == mapped_relation,
            f"{label}.canonical.relation must be {mapped_relation}",
        )
        require(
            canonical.get("relation") in relations,
            f"{label}.canonical.relation {canonical.get('relation')!r} is absent from relations.json",
        )
        require(
            canonical.get("kind") in FACT_KINDS,
            f"{label}.canonical.kind must be one of {sorted(FACT_KINDS)}",
        )
        confidence = canonical.get("confidence_basis_points")
        require(
            isinstance(confidence, int)
            and not isinstance(confidence, bool)
            and 0 <= confidence <= 10_000,
            f"{label}.canonical.confidence_basis_points must be 0..=10000",
        )
        predicate_ref = canonical.get("predicate_ref")
        require(
            isinstance(predicate_ref, str) and PREDICATE_REF_RE.fullmatch(predicate_ref),
            f"{label}.canonical.predicate_ref must be an ASCII slug",
        )
        require(
            predicate_ref not in seen_predicate_refs,
            f"duplicate predicate_ref {predicate_ref}",
        )
        seen_predicate_refs.add(predicate_ref)
        triple = (canonical["subject"], canonical["relation"], canonical["object"])
        require(triple not in seen_triples, f"duplicate admitted canonical triple {triple}")
        seen_triples.add(triple)
        if ledger["scope"] == SCOPE_BACKGROUND_FACTS:
            fact_id = f"fact.{predicate_ref}"
            require(
                fact_id not in profile_fact_ids,
                f"{fact_id} leaked into the audited corpus profile",
            )
        available_concepts = set(existing_concepts_by_id) | {
            item["concept_id"] for item in new_concepts
        }
        require(
            canonical["subject"] in available_concepts,
            f"{label}: subject concept {canonical['subject']} is missing from the pack",
        )
        require(
            canonical["object"] in available_concepts,
            f"{label}: object concept {canonical['object']} is missing from the pack",
        )
        admitted.append(verdict)

    require(
        seen_overlay_indices == set(range(1, len(feed_predicates) + 1)),
        "every overlay predicate needs exactly one verdict "
        f"(covered={sorted(seen_overlay_indices)})",
    )

    return {
        "repo": repo,
        "ledger_file": ledger_file,
        "ledger": ledger,
        "feed": feed,
        "feed_path": feed_path,
        "target_pack": target_pack,
        "pack_dir": pack_dir,
        "relations": relations,
        "audited_path": audited_path,
        "audited": audited,
        "new_concepts": new_concepts,
        "admitted": admitted,
    }


def apply(repo: Path, ledger_path: Path | str, binary: Path | None = None) -> None:
    context = validate(repo, ledger_path)
    repo = context["repo"]
    ledger = context["ledger"]
    pack_dir = context["pack_dir"]
    target_pack = context["target_pack"]

    concepts_path = pack_dir / "concepts.json"
    facts_path = pack_dir / "facts.json"
    concepts = load_json(concepts_path)
    facts = load_json(facts_path)
    concepts_by_id = {item["concept_id"]: item for item in concepts}
    require(len(concepts_by_id) == len(concepts), "pack concepts.json contains duplicate ids")
    facts_by_id = {item["record"]["id"]: item for item in facts}
    require(len(facts_by_id) == len(facts), "pack facts.json contains duplicate ids")

    for concept in context["new_concepts"]:
        concept_id = concept["concept_id"]
        if concept_id in concepts_by_id:
            require(
                concepts_by_id[concept_id] == concept,
                f"{concept_id} already exists with different content",
            )
        else:
            concepts.append(concept)
            concepts_by_id[concept_id] = concept

    for verdict in context["admitted"]:
        expected = expected_fact_record(target_pack, verdict)
        fact_id = expected["record"]["id"]
        if fact_id in facts_by_id:
            require(
                facts_by_id[fact_id] == expected,
                f"{fact_id} already exists with different content",
            )
        else:
            predicate_ref = expected["predicate_ref"]
            require(
                not any(item.get("predicate_ref") == predicate_ref for item in facts),
                f"predicate_ref {predicate_ref} is already used by another fact id",
            )
            facts.append(expected)
            facts_by_id[fact_id] = expected

    concepts.sort(key=lambda item: item["concept_id"])
    facts.sort(key=lambda item: item["record"]["id"])
    write_json(concepts_path, concepts)
    write_json(facts_path, facts)

    manifest_path = pack_dir / "manifest.json"
    manifest = load_json(manifest_path)
    require(
        set(manifest.get("files", {})) == set(PACK_FILES),
        f"pack manifest must pin exactly {list(PACK_FILES)}",
    )
    manifest["files"] = {
        name: sha256_file(pack_dir / name) for name in sorted(manifest["files"])
    }
    write_json(manifest_path, manifest)

    build_script = repo / "scripts" / "build_thematic_packs.py"
    require(build_script.is_file(), f"missing generator: {build_script}")
    subprocess.run(
        [sys.executable, str(build_script), "--repo", str(repo)],
        check=True,
    )

    corpus_script = repo / "tools" / "gen_audited_corpus_manifest.py"
    require(corpus_script.is_file(), f"missing generator: {corpus_script}")
    subprocess.run(
        [sys.executable, str(corpus_script)],
        cwd=repo,
        check=True,
    )

    audited_path = context["audited_path"]
    audited = load_json(audited_path)
    replay_path = repo / "data" / "gates" / "response-plan-v2" / "replay-manifest.json"
    require(replay_path.is_file(), f"replay manifest not found: {replay_path}")
    replay = load_json(replay_path)
    require(isinstance(replay, dict), "replay manifest must be an object")
    require("manifest_digest" in replay, "replay manifest is missing manifest_digest")
    replay.pop("manifest_digest")
    replay["corpus_manifest_id"] = audited["manifest_id"]
    replay["corpus_manifest_digest"] = audited["manifest_digest"]
    replay["manifest_digest"] = canonical_compact_digest(replay)
    write_json(replay_path, replay)

    if binary is not None:
        census_script = repo / "scripts" / "generate_census.py"
        require(census_script.is_file(), f"missing generator: {census_script}")
        subprocess.run(
            [sys.executable, str(census_script), "--binary", str(Path(binary).resolve())],
            cwd=repo,
            check=True,
        )

    counts = {
        "admitted": len(context["admitted"]),
        "new_concepts": len(context["new_concepts"]),
        "refused": sum(1 for v in ledger["verdicts"] if v["decision"] == "refuse"),
        "deferred": sum(1 for v in ledger["verdicts"] if v["decision"] == "defer"),
    }
    print(f"editorial wave applied: {ledger['wave_id']} -> {target_pack} {counts}")


def check(repo: Path, ledger_path: Path | str, binary: Path | None = None) -> None:
    context = validate(repo, ledger_path)
    repo = context["repo"]
    ledger = context["ledger"]
    pack_dir = context["pack_dir"]
    target_pack = context["target_pack"]

    concepts = load_json(pack_dir / "concepts.json")
    concepts_by_id = {item["concept_id"]: item for item in concepts}
    require(len(concepts_by_id) == len(concepts), "pack concepts.json contains duplicate ids")
    for concept in context["new_concepts"]:
        concept_id = concept["concept_id"]
        require(concept_id in concepts_by_id, f"missing new concept {concept_id}")
        require(
            concepts_by_id[concept_id] == concept,
            f"new concept {concept_id} drifted from the ledger",
        )

    facts = load_json(pack_dir / "facts.json")
    for verdict in context["admitted"]:
        expected = expected_fact_record(target_pack, verdict)
        fact_id = expected["record"]["id"]
        matches = [item for item in facts if item["record"]["id"] == fact_id]
        require(len(matches) == 1, f"expected exactly one fact {fact_id}, found {len(matches)}")
        require(matches[0] == expected, f"fact {fact_id} drifted from the ledger")
        predicate_matches = [
            item for item in facts if item.get("predicate_ref") == expected["predicate_ref"]
        ]
        require(
            len(predicate_matches) == 1,
            f"predicate_ref {expected['predicate_ref']} is not unique in facts.json",
        )

    manifest = load_json(pack_dir / "manifest.json")
    require(
        set(manifest.get("files", {})) == set(PACK_FILES),
        f"pack manifest must pin exactly {list(PACK_FILES)}",
    )
    for name in PACK_FILES:
        actual = sha256_file(pack_dir / name)
        require(
            manifest["files"].get(name) == actual,
            f"pack manifest digest drift for {name}: recorded={manifest['files'].get(name)} actual={actual}",
        )

    build_script = repo / "scripts" / "build_thematic_packs.py"
    require(build_script.is_file(), f"missing generator: {build_script}")
    result = subprocess.run(
        [sys.executable, str(build_script), "--repo", str(repo), "--check"],
        capture_output=True,
        text=True,
    )
    require(
        result.returncode == 0,
        "thematic pack/catalog check failed: "
        + (result.stderr.strip() or result.stdout.strip()),
    )

    audited = context["audited"]
    source_files = audited.get("source_files", {})
    for name in PACK_FILES:
        actual = sha256_file(pack_dir / name)
        require(
            source_files.get(name) == actual,
            f"audited-corpus-manifest source_files drift for {name}: "
            f"recorded={source_files.get(name)} actual={actual}",
        )

    replay_path = repo / "data" / "gates" / "response-plan-v2" / "replay-manifest.json"
    require(replay_path.is_file(), f"replay manifest not found: {replay_path}")
    replay = load_json(replay_path)
    require(isinstance(replay, dict), "replay manifest must be an object")
    recorded_digest = replay.get("manifest_digest")
    without_digest = dict(replay)
    without_digest.pop("manifest_digest", None)
    actual_digest = canonical_compact_digest(without_digest)
    require(
        recorded_digest == actual_digest,
        f"replay manifest digest drift: recorded={recorded_digest} actual={actual_digest}",
    )
    require(
        replay.get("corpus_manifest_digest") == audited.get("manifest_digest"),
        "replay manifest is not bound to the audited corpus manifest",
    )
    require(
        replay.get("claims_total") == audited.get("diagnostics", {}).get("claims_total"),
        "replay manifest claims_total drifted from the audited corpus manifest",
    )

    if binary is not None:
        census_script = repo / "scripts" / "generate_census.py"
        require(census_script.is_file(), f"missing generator: {census_script}")
        subprocess.run(
            [
                sys.executable,
                str(census_script),
                "--check",
                "--binary",
                str(Path(binary).resolve()),
            ],
            cwd=repo,
            check=True,
        )

    print(
        f"editorial wave check OK: {ledger['wave_id']} "
        f"({len(context['admitted'])} admitted, {len(context['new_concepts'])} new concepts)"
    )


def markdown_cell(value) -> str:
    return str(value).replace("|", "\\|").replace("\n", " ")


def report(repo: Path, ledger_path: Path | str) -> str:
    context = validate(repo, ledger_path)
    ledger = context["ledger"]
    feed_predicates = context["feed"]["predicates"]
    lines = [
        f"## Editorial wave ledger — {ledger['wave_id']}",
        "",
        f"- reviewed: {ledger['reviewed_at']}; merged: {ledger['merged_at']}",
        f"- target pack: `{ledger['target_pack']}` (`{ledger['scope']}`)",
        f"- feed: `{ledger['feed']['path']}` "
        f"(`{ledger['feed']['overlay_version']}`, sha256 `{ledger['feed']['sha256']}`)",
        "",
        "| # | topic | triple | source surface | source | verdict | admitted surface | reason |",
        "|---|-------|--------|----------------|--------|---------|------------------|--------|",
    ]
    for verdict in sorted(ledger["verdicts"], key=lambda item: item["index"]):
        predicate = feed_predicates[verdict["overlay_index"] - 1]
        triple = f"{predicate['subject']} {predicate['relation']} {predicate['object']}"
        source = (
            f"quarantine line {verdict['source_line']}"
            if "source_line" in verdict
            else f"overlay #{verdict['overlay_index']}"
        )
        if verdict["decision"] != "admit":
            decision = verdict["decision"]
            surface = "—"
        elif verdict["admitted_surface"] == predicate.get("rendered_ru"):
            decision = "admit (as-is)"
            surface = f"«{verdict['admitted_surface']}»"
        else:
            decision = "admit (reworded)"
            surface = f"«{verdict['admitted_surface']}»"
        lines.append(
            "| "
            + " | ".join(
                markdown_cell(value)
                for value in (
                    verdict["index"],
                    verdict["topic"],
                    triple,
                    f"«{predicate.get('rendered_ru', '')}»",
                    source,
                    decision,
                    surface,
                    verdict["reason"],
                )
            )
            + " |"
        )
    admitted = context["admitted"]
    refused = [v for v in ledger["verdicts"] if v["decision"] == "refuse"]
    deferred = [v for v in ledger["verdicts"] if v["decision"] == "defer"]
    lines.extend(
        [
            "",
            "### Merge outcome",
            "",
            f"- admitted: {len(admitted)}; refused: {len(refused)}; deferred: {len(deferred)}",
            f"- new concepts: "
            + (", ".join(f"`{item['concept_id']}`" for item in context["new_concepts"]) or "none"),
            f"- audited profile: {ledger['audited_profile']['topics_total']} topics / "
            f"{ledger['audited_profile']['statements_total']} statements (unchanged)",
        ]
    )
    for verdict in admitted:
        canonical = verdict["canonical"]
        predicate_ref = canonical["predicate_ref"]
        lines.append(
            f"- fact `{predicate_ref}` -> `fact.{predicate_ref}`: "
            f"`{canonical['subject']} {canonical['relation']} {canonical['object']}`"
        )
    return "\n".join(lines) + "\n"


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument(
        "--repo",
        type=Path,
        default=DEFAULT_REPO,
        help="repository root (defaults to this checkout)",
    )
    subparsers = parser.add_subparsers(dest="command", required=True)
    for name in ("validate", "apply", "check", "report"):
        sub = subparsers.add_parser(name)
        sub.add_argument("ledger", type=Path)
        if name in ("apply", "check"):
            sub.add_argument(
                "--binary",
                type=Path,
                default=None,
                help="release binary for census regeneration/verification",
            )
    args = parser.parse_args(argv)
    repo = args.repo.resolve()
    try:
        if args.command == "validate":
            context = validate(repo, args.ledger)
            print(
                f"editorial wave ledger valid: {context['ledger']['wave_id']} "
                f"({len(context['admitted'])} admit / {len(context['ledger']['verdicts'])} verdicts)"
            )
        elif args.command == "apply":
            apply(repo, args.ledger, args.binary)
        elif args.command == "check":
            check(repo, args.ledger, args.binary)
        elif args.command == "report":
            sys.stdout.write(report(repo, args.ledger))
        else:  # pragma: no cover - argparse enforces the choices
            parser.error(f"unknown command {args.command}")
    except LedgerError as error:
        print(f"editorial-wave FAIL: {error}", file=sys.stderr)
        return 1
    except subprocess.CalledProcessError as error:
        print(f"editorial-wave FAIL: subprocess failed: {error}", file=sys.stderr)
        return 1
    return 0


if __name__ == "__main__":
    sys.exit(main())
