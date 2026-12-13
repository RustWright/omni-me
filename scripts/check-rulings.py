#!/usr/bin/env python3
"""Fail when a ruling citation points at a number RULINGS.md no longer has.

Also fails on a number listed twice. Scans every tracked text file, so a cleanup that
drops a cited ruling cannot pass without changing the code that depends on it.
"""

import re
import subprocess
import sys

LISTED = re.compile(r"^- \*\*(\d+)\.\*\*", re.MULTILINE)
# Every form in use, case-insensitive: "ruling 39 (RULINGS.md)", "(ruling 107)",
# "rulings 124, 136 and 137", "rulings 96–117, 125–126". A date ("ruling 2026-10-10") is not one.
ONE = r"\d+\b(?!-\d\d-)(?:\s*[-–]\s*\d+\b)?"
SEP = r"(?:,\s*(?:and\s+|or\s+)?|\s+(?:and|or)\s+)"
CITED = re.compile(rf"\brulings?\s+({ONE}(?:{SEP}{ONE})*)", re.IGNORECASE)
NUMBER = re.compile(r"(\d+)(?:\s*[-–]\s*(\d+))?")


def numbers_in(citation: str) -> list[int]:
    out = []
    for low, high in NUMBER.findall(citation):
        out.extend(range(int(low), int(high or low) + 1))
    return out


def main() -> int:
    rulings = open("RULINGS.md", encoding="utf-8").read()
    numbers = [int(n) for n in LISTED.findall(rulings)]
    errors = [f"RULINGS.md: number {n} is listed twice" for n in sorted(set(numbers))
              if numbers.count(n) > 1]

    files = subprocess.run(["git", "ls-files"], capture_output=True, text=True,
                           check=True).stdout.split("\n")
    cited = 0
    for path in filter(None, files):
        if path == "RULINGS.md":
            continue
        try:
            text = open(path, encoding="utf-8").read()
        except (UnicodeDecodeError, IsADirectoryError, FileNotFoundError):
            continue
        for m in CITED.finditer(text):
            for n in numbers_in(m.group(1)):
                cited += 1
                if n not in numbers:
                    line = text.count("\n", 0, m.start()) + 1
                    errors.append(f"{path}:{line}: cites ruling {n}, not in RULINGS.md")

    for e in errors:
        print(e, file=sys.stderr)
    print(f"{len(numbers)} rulings, {cited} citations, {len(errors)} errors")
    return 1 if errors else 0


if __name__ == "__main__":
    sys.exit(main())
