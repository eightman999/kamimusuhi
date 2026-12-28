"""Run the selected science-audit scanners on individual local files (POSIX)."""
import argparse
import hashlib
import json
import signal
import sys
import tempfile
from collections import Counter
from pathlib import Path


def pdf_scan(path, sha):
    import pymupdf
    from tools.scanners import pdf_vector_chart_dotplot_xobject_forensics_scanner as vector
    from tools.scanners import pdf_vector_roc_km_scatter_closure_scanner as roc
    from tools.scanners import statcheck_continuous_pooled_closure_scanner as stat

    row = {"path": str(path), "sha": sha}
    signal.signal(signal.SIGALRM, vector.timeout)
    with tempfile.TemporaryDirectory() as scratch:
        vector.CACHE = Path(scratch)
        ex = vector.extract(row)
        scan = vector.scan(row)
    counts = Counter()
    stats = []
    with pymupdf.open(path) as doc:
        for n, page in enumerate(doc, 1):
            text = " ".join(page.get_text().split())
            stats.extend({"page": n, **hit} for hit in stat.statcheck(text, counts=counts))
    points = roc.scan(str(path))
    return {"extract": ex, "charts": scan["charts"], "chart_hits": len(scan["hits"]),
            "roc_hits": len(points["hits"]), "p_tests": sum(counts.values()),
            "p_hits": stats, "chart_errors": scan["errors"], "error": scan.get("error")}


def scan_file(path):
    with path.open("rb") as f:
        sha = hashlib.file_digest(f, "sha256").hexdigest()
    if path.suffix.lower() == ".pdf":
        info = pdf_scan(path, sha)
    elif path.suffix.lower() == ".xlsx":
        from tools.scanners import ooxml_formula_hidden_forensics_scanner as xl
        from tools.scanners import workbook_recompute_audit_scanner as book
        o = xl.analyze(xl.extract(path))
        b = book.scan(book.extract(path), path)
        info = {"ooxml": o["counts"], "ooxml_hits": len(o["hits"]),
                "workbook": b["counts"], "workbook_hits": len(b["hits"])}
    elif path.suffix.lower() == ".xml":
        from tools.scanners import ml_diagnostic_closure_scanner as ml
        counts = Counter()
        hits = ml.scan_xml(path.read_bytes(), counts)
        info = {"counts": counts, "hits": len(hits)}
    else:
        raise ValueError("Expected .pdf, .xml, or .xlsx")
    return {"file": path.name, "sha256": sha, **info}


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("engine", type=Path, help="Trusted checkout of marcusbuffett/science-audit")
    parser.add_argument("files", type=Path, nargs="+")
    args = parser.parse_args()
    sys.path.insert(0, str(args.engine.resolve() / "python"))
    for source in args.files:
        print(json.dumps(scan_file(source), ensure_ascii=False, default=str))
