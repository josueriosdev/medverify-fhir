"""The frozen 2026 Q3/Q4 evaluation catalogs, both label sets, the rejection fixtures and the
compiled ICD-10-CM set."""

from __future__ import annotations

import csv
import hashlib
import json
import os
import subprocess
import sys
from pathlib import Path

import pytest

ROOT = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(ROOT / "scripts"))
import prepare_eval

EVAL = ROOT / "data" / "eval"
MANIFEST = json.loads((EVAL / "manifest.json").read_text())
QUARTERS = {"2026q3": "2026-07-01", "2026q4": "2026-10-01"}
EXE = ".exe" if os.name == "nt" else ""


def rows(quarter: str, kind: str) -> list[dict[str, str]]:
    with (EVAL / quarter / f"ncci_{kind}_synthetic.csv").open(newline="") as stream:
        return list(csv.DictReader(stream))


def active(row: dict[str, str], day: str) -> bool:
    return row["effective"] <= day and (not row["end_exclusive"] or day < row["end_exclusive"])


@pytest.fixture(scope="module")
def index_binary() -> Path:
    # Built once, serially, so Windows never replaces a running executable.
    return prepare_eval.index_binary()


def test_checked_in_catalog_is_reproducible() -> None:
    for path, text in prepare_eval.catalog_files().items():
        assert path.read_bytes() == text.encode(), path
    result = subprocess.run(
        [sys.executable, "scripts/prepare_eval.py", "catalog", "--check"],
        cwd=ROOT, capture_output=True, text=True, check=False,
    )
    assert (result.returncode, result.stdout) == (0, "evaluation catalog is current\n"), result.stderr


@pytest.mark.parametrize("quarter", QUARTERS)
def test_each_snapshot_has_500_pairs_and_full_mue_coverage(quarter: str) -> None:
    day = QUARTERS[quarter]
    ptp = rows(quarter, "ptp")
    pairs = {(row["col1"], row["col2"]) for row in ptp}
    active_pairs = {(row["col1"], row["col2"]) for row in ptp if active(row, day) and row["ccmi"] != "9"}
    assert len(pairs) >= 500 and len(active_pairs) >= 500
    assert MANIFEST["snapshots"][quarter]["ptp_distinct_ordered_pairs"] == len(pairs)
    codes = {f"Y{n}" for n in range(9001, 9121)}
    assert {code for pair in pairs for code in pair} <= codes
    assert {row["setting"] for row in ptp} == {"practitioner", "hospital"}
    assert {row["ccmi"] for row in ptp} == {"0", "1", "9"}
    assert {row["prior_1996"] for row in ptp} == {"0", "1"}

    mue = rows(quarter, "mue")
    for setting in ("practitioner", "hospital", "dme"):
        current = [row for row in mue if row["setting"] == setting and active(row, day)]
        assert sorted(row["code"] for row in current) == sorted(codes), setting
        assert {row["mai"] for row in current} == {"1", "2", "3"}, setting


def test_quarters_differ_by_additions_retirements_reversals_and_indicator_changes() -> None:
    q3 = rows("2026q3", "ptp")
    q4 = rows("2026q4", "ptp")
    def live(table: list[dict[str, str]], day: str) -> dict[tuple[str, str, str], str]:
        return {(r["col1"], r["col2"], r["setting"]): r["ccmi"] for r in table if active(r, day) and r["ccmi"] != "9"}
    before, after = live(q3, "2026-07-01"), live(q4, "2026-10-01")
    added = after.keys() - before.keys()
    retired = before.keys() - after.keys()
    changed = {key for key in before.keys() & after.keys() if before[key] != after[key]}
    reversed_pairs = {(a, b, s) for (a, b, s) in added if (b, a, s) in retired}
    assert len(added) >= 10 and len(retired) >= 10 and len(changed) >= 10 and reversed_pairs
    # Setting-dependent indicators: the same pair with different indicators by setting.
    by_pair: dict[tuple[str, str], set[str]] = {}
    for (one, two, _), indicator in after.items():
        by_pair.setdefault((one, two), set()).add(indicator)
    assert any(len(indicators) == 2 for indicators in by_pair.values())
    # Q4 keeps the Q3 history: every Q3 row's key and start survive.
    q4_starts = {(r["col1"], r["col2"], r["setting"], r["effective"]) for r in q4}
    assert all((r["col1"], r["col2"], r["setting"], r["effective"]) in q4_starts for r in q3)
    mue_q3, mue_q4 = rows("2026q3", "mue"), rows("2026q4", "mue")
    changed_limits = {
        (r["code"], r["setting"]) for r in mue_q4 if r["effective"] == "2026-10-01"
    }
    assert len(changed_limits) >= 10 and len(mue_q4) > len(mue_q3)


def test_label_sets_share_keys_and_pass_the_scan() -> None:
    for label_set in MANIFEST["label_sets"].values():
        path = ROOT / label_set["file"]
        assert hashlib.sha256(path.read_bytes()).hexdigest() == label_set["sha256"]
        assert prepare_eval.scan_labels(path) == []
    def labels(path: Path) -> dict[str, str]:
        with path.open(newline="") as stream:
            return {row["code"]: row["label"] for row in csv.DictReader(stream)}
    opaque = labels(ROOT / "data" / "procedures_synthetic.csv")
    clinical = labels(EVAL / "procedures_clinical.csv")
    assert list(opaque) == list(clinical) == [f"Y{n}" for n in range(9001, 9121)]
    # The opaque labels are the original Phase C control set.
    assert opaque["Y9001"] == "Amber tile intake" and opaque["Y9011"] == "Cedar block intake"
    assert set(opaque.values()).isdisjoint(clinical.values())
    # Clinical labels follow the WISeR categories of the synthetic aliases.
    for code, word in [("Y9001", "knee"), ("Y9003", "vagus"), ("Y9010", "epidural"), ("Y9011", "cervical"),
                       ("Y9012", "hypoglossal"), ("Y9013", "skin substitute"), ("Y9014", "deep brain"),
                       ("Y9016", "guidance"), ("Y9017", "cervical")]:
        assert word in clinical[code].lower(), code
    assert "not copied or adapted from AMA CPT descriptors" in MANIFEST["authorship"]


def test_scan_rejects_descriptor_like_labels(tmp_path: Path) -> None:
    path = tmp_path / "labels.csv"
    good = [["code", "label"]] + [[f"Y{n}", f"Synthetic service {n}"] for n in range(9001, 9121)]
    for label, rule in [
        ("Arthroscopy, knee; with meniscectomy", "semicolon"),
        ("Removal per CPT guidance", "CPT"),
        ("Same as 29881", "procedure code"),
    ]:
        rows_out = [row[:] for row in good]
        rows_out[1][1] = label
        with path.open("w", newline="") as stream:
            csv.writer(stream).writerows(rows_out)
        assert any(rule in problem for problem in prepare_eval.scan_labels(path)), label


@pytest.mark.parametrize("quarter", QUARTERS)
def test_both_label_sets_compile_to_the_same_edit_graph(tmp_path: Path, index_binary: Path, quarter: str) -> None:
    outputs = []
    for labels in ("data/procedures_synthetic.csv", "data/eval/procedures_clinical.csv"):
        out = tmp_path / Path(labels).stem
        subprocess.run(
            [index_binary, "synthetic", "--data", EVAL / quarter, "--procedures", ROOT / labels, "--out", out],
            cwd=ROOT, check=True, capture_output=True,
        )
        outputs.append([(out / name).read_bytes() for name in ("ncci_ptp.bin", "ncci_mue.bin")])
    assert outputs[0] == outputs[1]
    ptp = [[r[k] for k in prepare_eval.PTP_HEADER] for r in rows(quarter, "ptp")]
    mue = [[r[k] for k in prepare_eval.MUE_HEADER] for r in rows(quarter, "mue")]
    assert prepare_eval.edit_graph_sha256(ptp, mue) == MANIFEST["snapshots"][quarter]["edit_graph_sha256"]


@pytest.mark.parametrize("fixture", ["ptp_overlap", "mue_overlap"])
def test_contradictory_overlaps_are_rejected_by_the_compiler(tmp_path: Path, index_binary: Path, fixture: str) -> None:
    result = subprocess.run(
        [index_binary, "synthetic", "--data", EVAL / "rejection" / fixture,
         "--procedures", ROOT / "data" / "procedures_synthetic.csv", "--out", tmp_path / "out"],
        cwd=ROOT, capture_output=True, text=True, check=False,
    )
    assert (result.returncode, result.stderr.strip()) == (1, "conflicting overlapping edits")
    assert not (tmp_path / "out").exists()


def test_compiled_icd10_set_is_pinned_and_tamper_evident(tmp_path: Path, index_binary: Path) -> None:
    source = prepare_eval.cdc_codes()
    out = tmp_path / "icd10.bin"
    result = subprocess.run(
        [index_binary, "icd10", "--source", source, "--release", "FY2027", "--out", out],
        cwd=ROOT, capture_output=True, text=True, check=True,
    )
    assert result.stdout.startswith("FY2027: 74879 ICD-10-CM codes; payload SHA-256 5d09afda")
    data = out.read_bytes()
    assert data[:8] == b"MVICD101" and data[16:22] == b"FY2027"
    assert len(data) == 64 + 8 * 74_879
    codes = sorted(line.split()[0].encode() for line in source.read_text().splitlines())
    assert data[64:] == b"".join(code.ljust(8, b"\0") for code in codes)

    # A substituted, truncated or wrong-release source is refused before publication.
    lines = source.read_text().splitlines()
    for name, variant in [
        ("truncated", lines[:-1]),
        ("duplicated", lines[:-1] + [lines[0]]),
        ("substituted", ["Z9999   Synthetic replacement"] + lines[1:]),
    ]:
        bad = tmp_path / f"{name}.txt"
        bad.write_text("\n".join(variant) + "\n")
        target = tmp_path / f"{name}.bin"
        result = subprocess.run(
            [index_binary, "icd10", "--source", bad, "--release", "FY2027", "--out", target],
            cwd=ROOT, capture_output=True, text=True, check=False,
        )
        assert result.returncode == 1 and not target.exists(), name
    result = subprocess.run(
        [index_binary, "icd10", "--source", source, "--release", "FY2026", "--out", tmp_path / "old.bin"],
        cwd=ROOT, capture_output=True, text=True, check=False,
    )
    assert result.returncode == 1


def test_byte_compared_inputs_are_pinned_to_lf_in_every_checkout() -> None:
    """Regression: a Windows CRLF checkout pinned a digest that Linux checkouts never match."""
    paths = [
        p.relative_to(ROOT).as_posix()
        for p in [*sorted((ROOT / "data").rglob("*")), *sorted((ROOT / "policy").glob("*.toml"))]
        if p.is_file()
    ]
    result = subprocess.run(
        ["git", "check-attr", "eol", "--", *paths], cwd=ROOT, capture_output=True, text=True, check=True
    )
    attributes = dict(line.rsplit(": eol: ", 1) for line in result.stdout.splitlines())
    assert all(attributes[path] == "lf" for path in paths), attributes
    for path in paths:
        assert b"\r" not in (ROOT / path).read_bytes(), path
    # The manifest pins the bytes Git stores, which every checkout now reproduces.
    blob = subprocess.run(
        ["git", "show", "HEAD:data/procedures_synthetic.csv"], cwd=ROOT, capture_output=True, check=True
    ).stdout
    assert hashlib.sha256(blob).hexdigest() == MANIFEST["label_sets"]["opaque"]["sha256"]


def test_prepared_quarters_match_the_pins_the_daemon_serves() -> None:
    pins = json.loads((EVAL / "index_pins.json").read_text())
    assert sorted(pins) == sorted(QUARTERS)
    layer1 = ROOT / ".cache" / "eval" / "layer1"
    for quarter, files in pins.items():
        for name, digest in files.items():
            assert hashlib.sha256((layer1 / quarter / f"{name}.bin").read_bytes()).hexdigest() == digest
