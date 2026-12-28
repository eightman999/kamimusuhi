"""Offline checks. No remote service, production database, or credentials required."""
import argparse
import csv
import hashlib
import json
import re
import subprocess
from collections import Counter
from decimal import Decimal
from pathlib import Path

ROOT = Path(__file__).resolve().parent


def rows(name):
    with (ROOT / name).open(encoding="utf-8", newline="") as f:
        return list(csv.DictReader(f, delimiter="\t"))


def digest(data):
    return hashlib.sha256(data).hexdigest()


def manifests():
    papers = rows("pdf-scans.tsv")
    sources = rows("sources.tsv")
    refs = {r["identifier"] for r in sources}
    assert len(sources) == len(refs) == 777
    assert len({r["sha256"] for r in papers}) == len(papers) == 892
    assert {r["identifier"] for r in papers} <= refs
    main = {r["pdf_key"] for r in papers if r["group"] == "main"}
    assert main == {r["pdf_key"] for r in sources if r["pdf_key"]}
    earlier = {r["pdf_key"] for r in papers if r["group"] == "earlier"}
    assert {r["initial_estimate"] for r in rows("versions.tsv")} <= earlier
    assert len(rows("versions.tsv")) == 160
    assert sum(int(v["title_change"]) for v in rows("versions.tsv")) == 29
    docs = rows("surveys.tsv")
    assert len(docs) == 185 and sum(r["state"] == "body" for r in docs) == 182
    assert {k for r in docs for k in r["identifiers"].split()} <= refs
    assert len({k for r in docs for k in r["identifiers"].split()}) == 690
    for r in docs:
        assert int(r["source_ids"]) == len(set(r["identifiers"].split()))
    pairs = rows("figure-candidates.tsv")
    counts = Counter((r["group"], r["pdf_key"], r["scanner"]) for r in pairs)
    assert len(pairs) == 1592
    limits = {(r["group"], r["pdf_key"]): int(r["pages"]) for r in papers}
    for pair in pairs:
        for field in ("page_a", "page_b"):
            assert 1 <= int(pair[field]) <= limits[pair["group"], pair["pdf_key"]]
    for r in papers:
        for kind in ["chart", "roc"]:
            assert counts[r["group"], r["pdf_key"], kind] == int(r[kind + "_hits"])
    for group in ("main", "earlier"):
        sample = [r for r in papers if r["group"] == group]
        print(group, len(sample), {k: sum(int(r[k]) for r in sample)
              for k in ("pages", "charts", "chart_hits", "roc_hits", "p_tests", "p_hits")})
    return papers


def compare_tables(forage, memory):
    import pymupdf
    # The two files use different headings but the same 15 numeric positions per row.
    def table(path, sha, last_header):
        assert digest(path.read_bytes()) == sha
        with pymupdf.open(path) as pdf:
            page = pdf[5].get_text().split("Table 1: Evaluation")[0]
        cells = re.findall(r"\b\d{1,2}\.\d\d\b", page.split(last_header)[-1])
        assert len(cells) == 210
        return [list(map(Decimal, cells[n:n+15])) for n in range(0, 210, 15)]

    x = table(forage, "24296b17d166374fd494fa0a6170ac380701469e55d9a16e2fb699b4785869d1", "BLEU ACC")
    y = table(memory, "35f4f543501f2e2d1c8cc95503bae81a31b87c550e84c8977380b5ad3985a80e", "Overall")
    different = Counter()
    for a, b in zip([0, 1, 2, 3, 5, 7, 8, 9, 10, 12], [0, 1, 2, 3, 6, 7, 8, 9, 10, 13]):
        for j in range(15):
            if x[a][j] != y[b][j]:
                different[j % 3] += 1
    assert different == {2: 22}
    gap = [x[9][i] - x[3][i] for i in [2, 5, 8, 11, 14]]
    assert min(gap[:-1]) - gap[-1] == Decimal("2.82")
    print("F1/B1/J differing cells", [different[j] for j in range(3)])
    print("ACC gaps, four categories then overall", list(map(str, gap)))
    print("Overall F1/ACC gains", x[13][12]-x[12][12], x[13][14]-x[12][14])
    # Test an explicit model: a binary verdict per question, no exclusions,
    # identical class sizes for the ten baseline rows, rounded to 0.01%.
    def fits(pct, n):
        raw = pct*n/100
        return abs(raw - round(raw))*100 <= Decimal("0.005")*n

    baseline = [0, 1, 2, 3, 5, 7, 8, 9, 10, 12]
    sizes = [next(n for n in range(1, 1308) if all(fits(x[i][j], n) for i in baseline))
             for j in (2, 5, 8, 11)]
    assert sizes == [727, 83, 239, 258] and sum(sizes) == 1307
    discrepancies = 0
    for i in baseline:
        successes = sum(round(p*n/100) for p, n in zip(x[i][2:12:3], sizes))
        assert fits(x[i][14], 1307)
        discrepancies += successes != round(x[i][14]*1307/100)
    assert discrepancies == 10
    print("Conditional ACC denominators", sizes, "inconsistent totals", discrepancies)


def hindsight(technical_report, demo):
    import pymupdf
    main = {r["pdf_key"]: r["sha256"] for r in rows("pdf-scans.tsv") if r["group"] == "main"}
    for key, path in (("2512.12818v1", technical_report), ("2026.acl-demo.27", demo)):
        assert digest(path.read_bytes()) == main[key]
    with pymupdf.open(technical_report) as pdf:
        intro = " ".join(pdf[1].get_text().split())
        table = " ".join(pdf[19].get_text().split())
        assert "20B backbone" in intro and "75.78% to 85.67% on LoCoMo" in intro
        assert re.search(r"OSS-20B\) (?:[\d.]+ ){4}83\.18", table)
        assert re.search(r"OSS-120B\) (?:[\d.]+ ){4}85\.67", table)
    with pymupdf.open(demo) as pdf:
        table = " ".join(pdf[5].get_text().split())
        assert "OSS-20B) 83.6 83.2" in table and "OSS-120B) 89.0 85.7" in table
    print("Hindsight LoCoMo 20B/120B: 83.18/85.67, ACL 83.2/85.7")


def shiu(path):
    import openpyxl
    assert digest(path.read_bytes()) == "6922e16825aa0c92a28e2a634b073dcad7641e9c9283c4b9d8ee1e34e6d9b8d9"
    book = openpyxl.load_workbook(path, read_only=True, data_only=True)
    try:
        data = list(book["Supp Table 10 Overall predictio"].values)
        assert data[4][1] == "2A"
        for omit, index in [(None, 11), (4, 13)]:
            a, b = [sum(data[i][c] for i in range(1, 11) if i != omit) for c in (2, 3)]
            assert (a, b) == data[index][2:4]
            print("Shiu", a, b, f"{100*a/b:.2f}%")
    finally:
        book.close()


def amatsukaze(repo):
    def snapshot(rev, path):
        return subprocess.run(["git", "-C", repo, "show", f"{rev}:{path}"],
                              stdout=subprocess.PIPE, stderr=subprocess.DEVNULL, check=False)

    orig = "7d860012a396d9a308e06486a24a323a5e8ef627"
    head = "f252198ad93854a7cf46fbab1673eb286ccc491f"
    prefix = "evaluation/fusion/"
    manifest = snapshot(head, prefix + "freeze.sha256").stdout.decode().splitlines()
    assert len(manifest) == 98
    for rev in (orig, head):
        counts = Counter()
        for line in manifest:
            sha, path = line.split(maxsplit=1)
            r = snapshot(rev, path)
            counts["missing" if r.returncode else "ok" if digest(r.stdout) == sha else "changed"] += 1
        print(rev[:7], dict(counts))
        assert counts == ({"ok": 98} if rev == orig else {"ok": 43, "changed": 21, "missing": 34})
    summary = json.loads((ROOT / "amatsukaze.json").read_text())
    data = json.loads(snapshot(head, prefix + "native-results.json").stdout)
    changes = Counter()
    for name in ("fusion", "verified"):
        outcomes = Counter()
        for key, case in data.items():
            assert digest(snapshot(head, prefix + key + ".tsv").stdout) == case["set_sha256"]
            assert digest(snapshot(head, "scripts/fusion/head.json").stdout) == case["head_sha256"]
            arm = case["verified"] if name == "verified" else case["arms"]["fusion"]
            for r, base in zip(arm["rows"], case["arms"]["fusion"]["rows"], strict=True):
                assert r["gold"] == base["gold"]
                p = r["prediction"]
                outcomes["ok" if p == r["gold"] else "miss" if p is None else "wrong"] += 1
                if name == "verified" and p != base["prediction"]:
                    assert r["base"] == base["prediction"] and p is None
                    if p == r["gold"]:
                        assert base["kind"] == "unknown"
                        changes[key, "fixed"] += 1
                    else:
                        assert base["prediction"] == r["gold"]
                        changes[key, "lost"] += 1
        assert sum(outcomes.values()) == 216
        assert all(n == summary["arms"][name][key] for key, n in outcomes.items())
        print(name, dict(outcomes))
    assert changes == {("audit", "fixed"): 5, ("audit", "lost"): 2,
                       ("blind", "lost"): 3, ("external", "lost"): 1, ("heldout", "lost"): 1}
    print("Transitions", dict(changes))


if __name__ == "__main__":
    parser = argparse.ArgumentParser()
    parser.add_argument("--tables", nargs=2, type=Path, metavar=("MEMFORAGE", "MEMORY_R1"))
    parser.add_argument("--shiu", type=Path)
    parser.add_argument("--hindsight", nargs=2, type=Path, metavar=("REPORT", "DEMO"))
    parser.add_argument("--amatsukaze", type=Path)
    args = parser.parse_args()
    manifests()
    if args.tables:
        compare_tables(*args.tables)
    if args.shiu:
        shiu(args.shiu)
    if args.hindsight:
        hindsight(*args.hindsight)
    if args.amatsukaze:
        amatsukaze(args.amatsukaze)
