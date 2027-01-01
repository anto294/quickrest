#!/usr/bin/env python3
# ---------------------------
#   licenses.py
# ---------------------------
"""Collect the license texts of what is in QuickRest's programs, to go with every copy of them.

    packaging/licenses.py --target x86_64-unknown-linux-musl [--engine target/engine] FOLDER

writes in FOLDER:

- crates.txt: the crates compiled in quickrest and the C library it is linked with;
- rust-library.html: Rust's standard library, as Rust itself documents it;
- engine.txt (with --engine, a folder engine/build.sh filled): restic, rclone, and every
  other Go module in the engine, with Go's own library.

Each text is taken from the sources the programs are built from, and is there once, after the
names of what comes with it. Something that comes with no license text is an error, never
left out: a release without one is not made.
"""

import argparse
import hashlib
import json
import os
import re
import shutil
import subprocess
import sys
from pathlib import Path

HERE = Path(__file__).resolve().parent
ROOT = HERE.parent

# The names of the files that hold a license or a notice, and the endings of those that do not.
LICENSE_FILE = re.compile(r"^(licen[cs]es?|copying|copyright|notices?|patents|unlicense)([-._].*)?$", re.IGNORECASE)
SOURCE_FILE = re.compile(r"\.(rs|go|c|h|cc|cpp|py|js|json|toml|ya?ml|sh|html|tmpl)$", re.IGNORECASE)

# The MIT license, for the crates that name it and hold no file with it.
MIT = """Copyright (c) {authors}

Permission is hereby granted, free of charge, to any person obtaining a copy
of this software and associated documentation files (the "Software"), to deal
in the Software without restriction, including without limitation the rights
to use, copy, modify, merge, publish, distribute, sublicense, and/or sell
copies of the Software, and to permit persons to whom the Software is
furnished to do so, subject to the following conditions:

The above copyright notice and this permission notice shall be included in all
copies or substantial portions of the Software.

THE SOFTWARE IS PROVIDED "AS IS", WITHOUT WARRANTY OF ANY KIND, EXPRESS OR
IMPLIED, INCLUDING BUT NOT LIMITED TO THE WARRANTIES OF MERCHANTABILITY,
FITNESS FOR A PARTICULAR PURPOSE AND NONINFRINGEMENT. IN NO EVENT SHALL THE
AUTHORS OR COPYRIGHT HOLDERS BE LIABLE FOR ANY CLAIM, DAMAGES OR OTHER
LIABILITY, WHETHER IN AN ACTION OF CONTRACT, TORT OR OTHERWISE, ARISING FROM,
OUT OF OR IN CONNECTION WITH THE SOFTWARE OR THE USE OR OTHER DEALINGS IN THE
SOFTWARE.
"""


# ---------------------------
#   output_of
# ---------------------------
def output_of(*command, cwd=ROOT, env=None):
    """What a command prints; an error of it ends the script."""
    done = subprocess.run(command, cwd=cwd, env=env, check=True, stdout=subprocess.PIPE)
    return done.stdout.decode()


# ---------------------------
#   license_texts
# ---------------------------
def license_texts(folder, inside=False):
    """The texts of the license files of a folder, and with inside of the folders in it too."""
    found = []
    for path in sorted(folder.rglob("*") if inside else folder.iterdir()):
        named = LICENSE_FILE.match(path.name) or path.parent.name.upper() == "LICENSES"
        if path.is_file() and named and not SOURCE_FILE.search(path.name):
            found.append(path.read_text(encoding="utf-8", errors="replace"))
    return found


# ---------------------------
#   document
# ---------------------------
def document(title, items):
    """The text of a file: items are (name, what the list says of it, its texts)."""
    missing = [name for name, _, texts in items if not any(text.strip() for text in texts)]
    if missing:
        sys.exit("no license text for: " + ", ".join(missing))
    items = sorted(items, key=lambda item: item[0].lower())
    texts, names = {}, {}
    for name, _, own in items:
        for text in own:
            if not text.strip():
                continue
            # The same text with other spaces is the same text.
            key = hashlib.sha256(" ".join(text.split()).encode()).hexdigest()
            texts.setdefault(key, text.strip("\r\n").replace("\r\n", "\n"))
            if name not in names.setdefault(key, []):
                names[key].append(name)
    lines = [title.strip(), "", "What is in it", "-------------", ""]
    lines += [f"{name}  {about}".rstrip() for name, about, _ in items]
    for key, text in texts.items():
        lines += ["", "=" * 78, "", *names[key], "", "-" * 78, "", text]
    return "\n".join(lines) + "\n"


# ---------------------------
#   crates
# ---------------------------
def crates(target):
    """The crates compiled in quickrest for a target: not those of its tests and of its build."""
    metadata = json.loads(output_of("cargo", "metadata", "--locked", "--format-version=1", f"--filter-platform={target}"))
    packages = {package["id"]: package for package in metadata["packages"]}
    nodes = {node["id"]: node for node in metadata["resolve"]["nodes"]}
    root = metadata["resolve"]["root"]
    seen, waiting = set(), [root]
    while waiting:
        one = waiting.pop()
        if one in seen:
            continue
        seen.add(one)
        waiting += [d["pkg"] for d in nodes[one]["deps"] if any(kind["kind"] is None for kind in d["dep_kinds"])]
    items = []
    for one in seen - {root}:
        package = packages[one]
        texts = license_texts(Path(package["manifest_path"]).parent, inside=True)
        if not texts and "MIT" in re.split(r"[^\w.-]+", package["license"] or ""):
            authors = ", ".join(re.sub(r"\s*<.*?>", "", author) for author in package["authors"])
            texts = [MIT.format(authors=authors or f"the authors of {package['name']}")]
        items.append((f"{package['name']} {package['version']}", f"({package['license']}) {package['repository'] or ''}", texts))
    return items


# ---------------------------
#   modules
# ---------------------------
def modules(engine):
    """The Go modules compiled in the engine, and Go's own library."""
    source = engine / "src"
    version = re.search(r"^GO_VERSION=(\S+)$", (ROOT / "engine/versions").read_text(), re.MULTILINE).group(1)
    # As engine/build.sh: the modules of another platform or with cgo would be others.
    env = {**os.environ, "GOTOOLCHAIN": f"go{version}", "CGO_ENABLED": "0", "GOFLAGS": "-modcacherw"}
    form = "{{with .Module}}{{.Path}}\t{{.Version}}\t{{.Dir}}\t{{$.Dir}}{{end}}"
    folders = {}
    for line in output_of("go", "list", "-deps", "-f", form, "./cmd/restic", cwd=source, env=env).splitlines():
        path, number, top, package = line.split("\t")
        # The files of the package's folder, and of every one above it up to the module's: a part
        # taken from elsewhere has a license of its own.
        found = folders.setdefault((path, number, Path(top)), {Path(top)})
        folder = Path(package)
        while folder != Path(top):
            found.add(folder)
            folder = folder.parent
    items = [
        (f"{path} {number}".strip(), "", [text for folder in sorted(found) for text in license_texts(folder)])
        for (path, number, _), found in folders.items()
    ]
    # Every module the engine itself says it holds is there.
    listed = {path for path, _, _ in folders}
    inside = output_of("go", "version", "-m", str(engine / "quickrest-engine"), env=env)
    lost = [line.split("\t")[2] for line in inside.splitlines() if line.startswith("\tdep\t") and line.split("\t")[2] not in listed]
    if lost:
        sys.exit("modules of the engine not found in its sources: " + ", ".join(lost))
    library = Path(output_of("go", "env", "GOROOT", cwd=source, env=env).strip())
    items.append((f"Go's standard library {version}", "https://go.dev", license_texts(library)))
    return items


# ---------------------------
#   main
# ---------------------------
def main():
    """Write the files."""
    parser = argparse.ArgumentParser(description=__doc__.split("\n", maxsplit=1)[0])
    parser.add_argument("--target", required=True, help="the target quickrest is built for")
    parser.add_argument("--engine", type=Path, help="the folder engine/build.sh filled: target/engine")
    parser.add_argument("folder", type=Path, help="where the files are written")
    args = parser.parse_args()
    items = crates(args.target)
    items.append(("musl", "(MIT) https://musl.libc.org", [(HERE / "musl-COPYRIGHT.txt").read_text(encoding="utf-8")]))
    written = {
        "crates.txt": document(
            "QuickRest is free software under the GNU General Public License, version 3 or later (LICENSE).\n"
            "Its program, quickrest, holds the work of others too, under the licenses below. Rust's standard\n"
            "library, in it as well, has a file of its own: rust-library.html. The logos of the services in\n"
            "the page come from Simple Icons, which gives them to the public domain (CC0-1.0).",
            items,
        )
    }
    if args.engine:
        items = modules(args.engine.resolve())
        written["engine.txt"] = document(
            "The engine of QuickRest, quickrest-engine, is restic with rclone built in, and the Go modules\n"
            "they are made of, under the licenses below. restic is built with the corrections that are in\n"
            "engine/patches of QuickRest's sources: each comes from restic itself.",
            items,
        )
    library = Path(output_of("rustc", "--print", "sysroot").strip()) / "share/doc/rust/COPYRIGHT-library.html"
    args.folder.mkdir(parents=True, exist_ok=True)
    shutil.copyfile(library, args.folder / "rust-library.html")
    for name, text in written.items():
        (args.folder / name).write_text(text, encoding="utf-8")
    for path in args.folder.iterdir():
        path.chmod(0o644)


if __name__ == "__main__":
    main()
