#!/usr/bin/env python3
"""Fail on a SurrealQL `LIMIT $param` or `START $param` in Rust source.

SurrealDB 3.3 serves `ORDER BY … LIMIT n` with a bounded heap only when n is a literal;
a bound parameter sorts every matching row in memory first. Why: `docs/src/queries.md`.
"""

import re
import subprocess
import sys

BOUND = re.compile(r"\b(LIMIT|START)\s+\$\w+")


def main() -> int:
    files = subprocess.run(["git", "ls-files", "*.rs"], capture_output=True, text=True,
                           check=True).stdout.split("\n")
    errors = []
    for path in filter(None, files):
        with open(path, encoding="utf-8") as f:
            for n, line in enumerate(f, 1):
                if BOUND.search(line):
                    errors.append(f"{path}:{n}: {line.strip()}")
    if errors:
        print("A bound LIMIT/START sorts the whole table in memory; write the number into "
              "the query instead (docs/src/queries.md):")
        print("\n".join(errors))
        return 1
    print(f"{len(files) - 1} Rust files, no bound LIMIT or START")
    return 0


if __name__ == "__main__":
    sys.exit(main())
