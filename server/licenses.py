#!/usr/bin/env python3
"""Writes src/web/licenses.txt, which Settings shows: the licenses of everything built in.

Run it after a change of Cargo.lock.
"""
import json
import os
import subprocess

here = os.path.dirname(os.path.abspath(__file__))
os.chdir(here)
command = ["cargo", "metadata", "--locked", "--format-version=1"]
command += ["--filter-platform", "x86_64-unknown-linux-musl"]
data = json.loads(subprocess.run(command, check=True, capture_output=True).stdout)
packages = {p["id"]: p for p in data["packages"]}
needs = {
    node["id"]: [d["pkg"] for d in node["deps"] if any(k["kind"] is None for k in d["dep_kinds"])]
    for node in data["resolve"]["nodes"]
}
built, todo = set(), [data["resolve"]["root"]]
while todo:
    package = todo.pop()
    if package not in built:
        built.add(package)
        todo += needs[package]

texts = {}  # by what they say, whatever the line breaks


def add(name, *path):
    with open(os.path.join(*path), encoding="utf-8", errors="replace") as file:
        text = file.read()
    texts.setdefault(" ".join(text.split()), (text.strip(), []))[1].append(name)


add("brenReader Server", "LICENSE")
for package in sorted((packages[p] for p in built), key=lambda p: (p["name"], p["version"])):
    folder = os.path.dirname(package["manifest_path"])
    if package["source"] is None:
        continue
    files = sorted(f for f in os.listdir(folder) if f.startswith(("LICENSE", "COPYING")))
    # Where there is a choice it is the short one, MIT, and what comes on top of it.
    chosen = [f for f in files if "MIT" in f or "IJG" in f]
    for file in chosen or [f for f in files if "APACHE" not in f] or files:
        add(package["name"], folder, file)

with open("src/web/licenses.txt", "w", encoding="utf-8") as out:
    print("""brenReader Server is free software under the GNU Affero General Public License, version 3 or \
later. Its source is at https://github.com/Magneedo/brenReader

It is built with the software below, with SQLite (public domain), and with the Rust standard \
library (MIT, The Rust Project Contributors); the static program also holds musl (MIT, Rich \
Felker and others). Icons are Google's Material Icons (Apache 2.0). This software is based in part \
on the work of the Independent JPEG Group.""", file=out)
    for text, names in sorted(texts.values(), key=lambda t: (len(t[0]) > 5000, t[1])):
        print(f"\n\n{', '.join(dict.fromkeys(names))}\n\n{text}", file=out)
