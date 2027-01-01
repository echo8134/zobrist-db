"""Compare the committed checklist with public paths in the candidate's Rustdoc."""
from collections import Counter
import re
from pathlib import Path
import subprocess as sp
from check import HERE, compare, require


def public(doc):
    for crate in ("core", "store"):
        for page in sorted((doc / f"zobrist_{crate}").rglob("*.*.html")):
            html = page.read_text()
            if 'id="main-content"' not in html:  # Redirect from a private module.
                continue
            kind, name, ext = page.name.split(".")
            parent = "::".join((crate, *page.parent.relative_to(doc).parts[1:]))
            yield kind, parent, name
            # Exclude trait implementations (including auto and blanket impls).
            body = re.split('id="(?:trait-implementations|synthetic-implementations|blanket-implementations)"', html)[0]
            for member, field in re.findall('id="(method|tymethod|associatedconstant|structfield|variant)\\.([^"]+)"', body):
                if not field.endswith(".fields"):
                    yield member, f"{parent}::{name}", field


def checklist(path):
    entries = {}
    for number, line in enumerate(path.read_text().splitlines(), 1):
        if line and not line.startswith("#"):
            area, kind, parent, *names = line.split()
            require(names and area in AREAS, f"invalid inventory line {number}")
            for name in names:
                key = kind, parent, name
                require(key not in entries, f"duplicate inventory entry {key}")
                entries[key] = area
    return entries


AREAS = set("games trees questions sizes history legacy pages names comparisons "
            "editing files notation downloads studies recovery sequences rules "
            "-indirect -error -unused -unsupported".split())


def verify(doc):
    entries = checklist(HERE / "inventory.txt")
    api = {key for key in entries if key[0] != "pgn"}
    actual = set(public(doc))
    compare(sorted(actual - api), [], "unlisted public items")
    compare(sorted(api - actual), [], "stale public items")
    for group, kinds in (("functions", {"fn", "method", "tymethod"}), ("PGN inputs", {"pgn"}),
                         ("types and options", {k for k, _, _ in api} - {"fn", "method", "tymethod"})):
        counts = Counter(area.startswith("-") for (kind, _, _), area in entries.items() if kind in kinds)
        require(counts.total(), f"empty {group} inventory")
        print(f"inventory: {counts[False]}/{counts.total()} {group} compared", flush=True)


def check(root, env, release=True):
    sp.run(["cargo", "doc", "--workspace", "--no-deps", "--offline", "--locked", *(["--release"] if release else [])],
           cwd=root, env=env, check=True)
    verify(Path(env["CARGO_TARGET_DIR"]) / "doc")
