#!/usr/bin/env python3
"""Makes the offline dictionary from the Open English WordNet.

Usage: dictionary.py english-wordnet-2025.xml.gz english.dict
The list is at https://en-word.net (CC BY 4.0).
"""
import gzip
import os
import sqlite3
import sys
import xml.etree.ElementTree as xml

KINDS = {"n": "Noun", "v": "Verb", "a": "Adjective", "s": "Adjective", "r": "Adverb"}
MOST = 6  # meanings of a word as one kind

source, target = sys.argv[1:]
meanings, entries, forms = {}, {}, set()
with gzip.open(source) as file:
    for _, item in xml.iterparse(file):
        if item.tag == "LexicalEntry":
            lemma = item.find("Lemma")
            word, kind = lemma.get("writtenForm"), KINDS[lemma.get("partOfSpeech")]
            senses = [s.get("synset") for s in item.iter("Sense")]
            entries.setdefault((word, kind), []).extend(senses)
            forms.update((f.get("writtenForm").lower(), word, kind) for f in item.iter("Form"))
            item.clear()
        elif item.tag == "Synset":
            text = " ".join(item.findtext("Definition").split())
            example = item.find("Example")
            if example is not None and example.text:
                text += f": “{' '.join(example.text.split()).strip('“”\"')}”"
            meanings[item.get("id")] = text
            item.clear()

if os.path.exists(target):
    os.remove(target)
db = sqlite3.connect(target)
db.executescript("""
    PRAGMA page_size = 4096;
    CREATE TABLE words(key TEXT, word TEXT, kind TEXT, meanings TEXT, PRIMARY KEY(key, word, kind)) WITHOUT ROWID;
    CREATE TABLE forms(form TEXT, word TEXT, kind TEXT, PRIMARY KEY(form, word, kind)) WITHOUT ROWID;
""")
db.executemany(
    "INSERT INTO words VALUES (?, ?, ?, ?)",
    ((w.lower(), w, k, "\n".join(meanings[s] for s in dict.fromkeys(all[:MOST]))) for (w, k), all in sorted(entries.items())),
)
db.executemany("INSERT INTO forms VALUES (?, ?, ?)", sorted(f for f in forms if f[0] != f[1].lower()))
db.commit()
db.execute("VACUUM")
print(len(entries), "words,", len(forms), "forms,", os.path.getsize(target) // 1000, "kB")
