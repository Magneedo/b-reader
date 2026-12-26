#!/usr/bin/env python3
"""Prints the licenses of everything built into brenReader.

Usage: licenses.py TARGET [OPTIONS FOR CARGO] > licenses.txt   (such as aarch64-apple-ios)

Settings shows the file, which lies next to the program.
"""
import json
import os
import subprocess
import sys

command = ["cargo", "metadata", "--locked", "--format-version=1", "--filter-platform", *sys.argv[1:]]
data = json.loads(subprocess.run(command, check=True, capture_output=True).stdout)
packages = {p["id"]: p for p in data["packages"]}
needs = {
    node["id"]: [d["pkg"] for d in node["deps"] if any(k["kind"] is None for k in d["dep_kinds"])]
    for node in data["resolve"]["nodes"]
}
built, todo = set(), [data["resolve"]["root"]]
while todo:
    package = todo.pop()
    # Macros only run while brenReader is built.
    if package not in built and packages[package]["targets"][0]["kind"] != ["proc-macro"]:
        built.add(package)
        todo += needs[package]

texts = {}  # by what they say, whatever the line breaks


def add(name, text):
    texts.setdefault(" ".join(text.split()), (text.strip(), []))[1].append(name)


def read(*path):
    with open(os.path.join(*path), encoding="utf-8", errors="replace") as file:
        return file.read()


here = os.path.dirname(os.path.abspath(__file__))
add("brenReader, MuPDF", read(here, "../LICENSE"))
for package in sorted((packages[p] for p in built), key=lambda p: p["name"]):
    folder = os.path.dirname(package["manifest_path"])
    if package["name"] == "mupdf-sys":
        for part in "freetype", "lcms2", "openjpeg", "zlib":
            thirdparty = os.path.join(folder, "mupdf/thirdparty", part)
            file = next(f for f in os.listdir(thirdparty) if f.startswith("LICENSE"))
            add(part, read(thirdparty, file))
    if package["source"] is None or package["license"].startswith("AGPL"):
        continue
    files = [f for f in os.listdir(folder) if f.startswith(("LICENSE", "COPYING"))]
    # Where there is a choice it is the short one, MIT.
    chosen = [f for f in files if "MIT" in f] or [f for f in files if "APACHE" not in f] or files
    for file in chosen:
        add(package["name"], read(folder, file))

print("""brenReader is free software under the GNU Affero General Public License, version 3 or later. \
Its source is at https://github.com/Magneedo/brenReader

It is built with the software below, with jbig2dec (AGPL) and SQLite (public domain), and with the \
Rust standard library (MIT, The Rust Project Contributors). Icons are from Google's Material \
Symbols (Apache 2.0). Fonts for PDFs are from URW++ (AGPL). This software is based in part on the \
work of the Independent JPEG Group. Portions of this software are copyright The FreeType Project \
(www.freetype.org).""")
for text, names in sorted(texts.values(), key=lambda t: (len(t[0]) > 5000, t[1])):
    print(f"\n\n{', '.join(dict.fromkeys(names))}\n\n{text}")
