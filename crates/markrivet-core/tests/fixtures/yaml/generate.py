#!/usr/bin/env python3
"""Regenerate `block-scalars.json`, PyYAML's reading of block scalars.

Each case is a frontmatter payload whose first key `k` opens a block scalar,
with the text PyYAML decodes for `k`, or null where PyYAML refuses the payload.
Rivet's tests read the JSON; they never run Python.

    python3 generate.py

Requires PyYAML. No payload holds a blank line: frontmatter recognition ends
at one, so the reader never sees it.
"""
import json
from pathlib import Path

import yaml

HEADERS = [
    f"{style}{indicators}"
    for style in "|>"
    for indicators in ("", "-", "+", "1", "2", "3", "2-", "-2", "2+", "+2")
]
ODD_HEADERS = [
    "| # note", ">-  # a: b", "|  ", "|0", "|10", "|--", "|-+", "|22", "|#x", "> text",
    "|\t", ">-\t# note",
]
BODIES = {
    "one line": ["  one"],
    "two lines": ["  one", "  two"],
    "looks like keys and entries": ["  key: value", "  - entry", "  after: 2", "  -"],
    "looks like comments": ["  # first", "  text", "  # last"],
    "looks like fences and indicators": ["  ---", "  ...", "  | x", "  &a *b !c", "  'q"],
    "more indented": ["  one", "    deeper", "    still", "  back", "  end"],
    "first line deepest": ["    one", "  two"],
    "first line a comment lookalike, deeper": ["    # one", "  # two"],
    "one space": [" one", " two"],
    "tab after indentation": ["  one", "  \ttab", "  two"],
    "tab first": ["  \tone", "  two"],
    "tab as indentation": ["\tone"],
    "tab as later indentation": ["  one", "\ttwo"],
    "tab inside indentation": ["  one", " \ttwo"],
    "trailing spaces": ["  one  ", "  two\t", "  three "],
    "unicode": ["  é ü", "  😀 x"],
    "empty": [],
    "comment at column zero": ["# c"],
    "comment then text": ["# c", "  text"],
    "trailing comments": ["  one", "# c", "  # d"],
    "less indented comment": ["    one", "  # c"],
    "text after a trailing comment": ["  one", "# c", "  two"],
    "entry at column zero": ["  one", "- two"],
}


# What stands before the header; the key still decodes as `k`.
ODD_KEYS = ["k : ", "k:  ", "'k': ", '"k" : ', "k\t: ", "k:\t", "'k'\t: ", "'k':\t"]


def case(header, body, tail, key="k: "):
    payload = "\n".join([key + header, *body, *tail]) + "\n"
    try:
        loaded = yaml.load(payload, yaml.BaseLoader)
        value = loaded["k"]
        assert isinstance(value, str) and loaded.get("after", "1") == "1", payload
    except yaml.YAMLError:
        value = None
    return {"payload": payload, "value": value}


cases = []
for body in BODIES.values():
    for header in HEADERS:
        # As the last field, and with a key after it.
        tail = ["after: 1"] if len(cases) % 2 else []
        cases.append(case(header, body, tail))
for header in ODD_HEADERS:
    for tail in ([], ["after: 1"]):
        cases.append(case(header, ["  one", "  two"], tail))
for key in ODD_KEYS:
    for header in ("|", ">-"):
        cases.append(case(header, ["  one", "  two"], ["after: 1"], key))

out = Path(__file__).with_name("block-scalars.json")
lines = ",\n".join("  " + json.dumps(c, ensure_ascii=False) for c in cases)
out.write_text(f'{{"pyyaml": "{yaml.__version__}", "cases": [\n{lines}\n]}}\n', encoding="utf-8")
print(len(cases), "cases,", sum(c["value"] is None for c in cases), "refused")
