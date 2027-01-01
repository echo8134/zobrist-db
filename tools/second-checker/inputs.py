"""Populate a cache from the public Lichess database and fetch the locked Rust dependencies."""
import argparse
from pathlib import Path
import subprocess as sp
import tempfile

from check import CORPUS, HERE, input_file, resolve, snapshot


def download(directory):
    directory.mkdir(parents=True, exist_ok=True)
    for name, checksum in CORPUS.items():
        dest = directory / f"lichess_db_{name}.pgn.zst"
        if not dest.exists():
            category = name.split("_", 1)[0]
            url = f"https://database.lichess.org/{category}/{dest.name}"
            with tempfile.TemporaryDirectory(dir=directory) as work:
                partial = Path(work) / dest.name
                sp.run(["curl", "--fail", "--location", "--retry", "4", "--max-time", "240",
                        "--silent", "--show-error", "--output", partial, url], check=True)
                input_file(partial, checksum)
                partial.rename(dest)
        input_file(dest, checksum)


def fetch(path):
    sp.run(["cargo", "fetch", "--locked"], cwd=path, check=True)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--data", type=Path, required=True)
    parser.add_argument("revisions", nargs="*", default=["HEAD"])
    args = parser.parse_args()
    download(args.data)
    fetch(HERE)
    for rev in sorted({resolve(r) for r in args.revisions}):
        with tempfile.TemporaryDirectory() as work:
            root = Path(work) / "library"
            snapshot(rev, root)
            fetch(root)
