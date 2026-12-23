#!/usr/bin/env python3
"""Check the local onboarding pages against the Rust resident. No network."""
import json
import re
import subprocess
import sys
import unicodedata
from collections import Counter
from functools import lru_cache
from pathlib import Path
from urllib.parse import unquote, urlsplit

ROOT = Path(__file__).resolve().parents[1]
WIKI = ROOT / "deepwiki"
SRC = ROOT / "crates/kamimusuhi-resident/src"
API = WIKI / "03-api-reference.md"
INDEX = WIKI / "README.md"
LINK = re.compile(r"\[[^\]\n]*\]\(([^)\s]+)(?:\s+\"[^\"]*\")?\)")
FENCE = re.compile(r"^\s{0,3}```([\w-]*)\s*$")


def resident_routes(source):
    """Extract the literal arms and the three guarded/catch-all arms."""
    handler = source.split("fn handle(shared:", 1)[-1].split("fn local_only(", 1)[0]
    routes = set()
    dynamic = {
        '("OPTIONS", _)': "OPTIONS *",
        '("GET", p) if static_asset(p).is_some()': "GET /assets/*",
        '("GET", p) if p.starts_with("/task/")': "GET /task/<id>",
    }
    for line in handler.splitlines():
        arm = line.strip().removeprefix("| ").split("=>", 1)[0].strip()
        if not re.match(r'^\("[A-Z]+",', arm):
            continue
        literal = re.fullmatch(r'\("([A-Z]+)",\s*"(/[^"]*)"\)', arm)
        if literal:
            routes.add(" ".join(literal.groups()))
        elif arm in dynamic:
            routes.add(dynamic[arm])
        else:
            raise ValueError("Unrecognized resident route, update check-docs.py: " + arm)
    if not routes:
        raise ValueError("No resident routes found")
    return routes


def cli_commands(source):
    help_text = source.split("const USAGE:", 1)[-1].split('";', 1)[0]
    names = set(re.findall(r"^kamimusuhi ([a-z-]+)\b", help_text, re.M))
    # setup has its own parser. Other public commands are top-level match arms.
    run = source.split("fn run()", 1)[-1].split("fn main()", 1)[0]
    arms = re.findall(r'^        ("[a-z-]+"(?: \| "[a-z-]+")*) =>', run, re.M)
    implemented = set(re.findall(r'"([a-z-]+)"', " ".join(arms)))
    implemented.difference_update({"--help", "-h", "help", "commitments"})  # aliases
    if 'Some("setup")' in run:
        implemented.add("setup")
    if not names or names != implemented:
        raise ValueError("CLI help and dispatch disagree: " + str(sorted(names ^ implemented)))
    return {"kamimusuhi " + name for name in names}


def check_tables(markdown, routes, commands):
    first_column = re.findall(r"^\|\s*`([^`]+)`\s*\|", markdown, re.M)
    seen = Counter(cell for cell in first_column if re.match(r"^(?:[A-Z]+|kamimusuhi) ", cell))
    expected = routes | commands
    errors = []
    for item in sorted(expected - seen.keys()):
        errors.append(f"missing entry {item}")
    for item in sorted(seen.keys() - expected):
        errors.append(f"stale entry {item}")
    for item, count in seen.items():
        if count > 1:
            errors.append(f"duplicate entry {item}")
    return errors


@lru_cache(maxsize=None)
def directory_names(directory):
    return {child.name for child in directory.iterdir()}


@lru_cache(maxsize=None)
def heading_ids(path):
    slugs = set()
    for heading in re.findall(r"^#{1,6} +(.+)$", path.read_text(encoding="utf-8"), re.M):
        title = LINK.sub(lambda m: m.group().split("](")[0][1:], heading).strip().lower()
        slug = "".join(c for c in title if c in " -_" or
                       unicodedata.category(c)[0] in "LMN").replace(" ", "-")
        candidate, suffix = slug, 0
        while candidate in slugs:
            suffix += 1
            candidate = f"{slug}-{suffix}"
        slugs.add(candidate)
    return slugs


def local_target(path, href):
    url = urlsplit(href)
    if url.scheme or url.netloc:
        return None
    target = path.parent if url.path else path
    for part in Path(unquote(url.path)).parts:
        if part == "..":
            target = target.parent
        elif target.is_dir() and part in directory_names(target):
            target = target / part
        else:
            raise ValueError("missing or incorrectly capitalized path " + href)
    if not target.resolve().is_relative_to(ROOT):
        raise ValueError("link escapes repository " + href)
    if url.fragment and target.suffix == ".md" and unquote(url.fragment) not in heading_ids(target):
        raise ValueError("missing section " + href)
    return target


def check_page(path, text, counts):
    errors, links = [], set()
    fence, block, start = None, [], 0
    for line_no, line in enumerate(text.splitlines(), 1):
        marker = FENCE.match(line)
        if fence is None and marker:
            fence, block, start = marker[1], [], line_no
        elif fence is not None:
            if not marker or marker[1]:
                block.append(line)
                continue
            source = "\n".join(block) + "\n"
            if fence == "json":
                counts["JSON"] += 1
                try:
                    json.loads(source)
                except ValueError as error:
                    errors.append(f"{start}: invalid JSON: {error}")
            if fence == "bash":
                counts["shell"] += 1
                result = subprocess.run(["bash", "--noprofile", "--norc", "-n"],
                                        input=source, text=True, capture_output=True, env={})
                if result.returncode:
                    errors.append(f"{start}: invalid shell example: {result.stderr.strip()}")
            fence = None
        else:
            for href in LINK.findall(line):
                try:
                    target = local_target(path, href)
                    if target is not None:
                        counts["links"] += 1
                        links.add(target)
                except ValueError as error:
                    errors.append(f"{line_no}: {error}")
    if fence is not None:
        errors.append(f"{start}: unclosed code fence")
    return errors, links


def main():
    wiki = sorted(WIKI.glob("*.md"))
    pages = [ROOT / name for name in ("README.md", "README.en.md", "docs/README.md",
                                      "deploy/resident/README.md",
                                      "docs/implementation/intercom.md",
                                      "docs/implementation/commitment-engine.md")]
    pages.extend(wiki)
    pages.extend(sorted((ROOT / "docs/verification").glob("v1-local-*.md")))
    errors, counts = [], Counter()
    for page in pages:
        problems, links = check_page(page, page.read_text(encoding="utf-8"), counts)
        if page == INDEX:
            for missing in sorted(set(wiki) - links - {INDEX}):
                problems.append(f"unindexed page {missing.name}")
        elif page in wiki and INDEX not in links:
            problems.append("missing link to Wiki index")
        errors.extend(f"{page.relative_to(ROOT)}:{problem}" for problem in problems)
    routes = resident_routes((SRC / "server.rs").read_text(encoding="utf-8"))
    commands = cli_commands((SRC / "main.rs").read_text(encoding="utf-8"))
    errors.extend(f"{API.name}: {error}" for error in
                  check_tables(API.read_text(encoding="utf-8"), routes, commands))
    if errors:
        print("\n".join(errors), file=sys.stderr)
        return 1
    print(f"PASS  {len(pages)} pages, {counts['links']} local links, {counts['JSON']} JSON "
          f"and {counts['shell']} shell examples, {len(routes)} HTTP routes, {len(commands)} commands")
    return 0


if __name__ == "__main__":
    try:
        sys.exit(main())
    except (OSError, ValueError) as problem:
        sys.exit(f"Documentation check failed: {problem}")
