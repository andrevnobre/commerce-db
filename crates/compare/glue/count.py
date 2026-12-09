#!/usr/bin/env python3
"""Counts the code each system needed for the comparison's shop (#125).

Three groups, counted the same way on both sides:

- freshness: code that exists only because the data has several copies
  that must agree: the sync worker, the search document it builds, the
  cache's reads, owner sets and invalidation;
- reading and writing: what a shop's backend needs to answer the five
  surfaces and change a price, besides the freshness code: queries,
  types, connections, errors;
- configuration: what starts and wires the parts.

Not counted on either side: tests, and the benchmark's own tools (the
catalog file and its loaders, the probe and its two targets, the
comparison's commands), which a shop would not have.

A line counts when it is not blank and not only a comment (`//` in
Rust, `#` in YAML, shell, Dockerfiles and Redis's configuration, `--` in
SQL). A Rust file stops at its `#[cfg(test)]` module. An entry
`file::name` is every item of the file called `name`: the `fn`,
`struct` or `enum`, and its `impl` blocks, each from its first line to
its closing brace.

    python3 crates/compare/glue/count.py          # from the repository's root
"""

import re
import sys

GROUPS = {
    "stack": {
        "freshness": [
            "crates/stack/src/sync.rs",
            "crates/stack/src/doc.rs",
            "crates/stack/src/app.rs::tolerated",
            "crates/stack/src/app.rs::cached",
            "crates/stack/src/app.rs::forget",
            "crates/stack/src/app.rs::owned",
            "crates/stack/src/app.rs::delete",
        ],
        "reading and writing": [
            "crates/stack/src/app.rs",   # less the freshness items above
            "crates/stack/src/lib.rs",
        ],
        "configuration": [
            "stack/compose.yaml",
            "stack/run.sh",
            "stack/sync.Dockerfile",
            "stack/postgres/schema.sql",
            "stack/debezium/postgres.json",
            "stack/redis/redis.conf",
        ],
    },
    "engine": {
        "freshness": [],
        "reading and writing": [
            # The clients with the credential: the calls themselves are
            # in the probe's target, as the stack's are in its own.
            "crates/compare/src/engine.rs::Bearer",
            "crates/compare/src/engine.rs::Server",
            "crates/compare/src/engine.rs::Clients",
        ],
        "configuration": [
            "Dockerfile",
            "compose.yaml",
        ],
    },
}


def comment_marker(path):
    if path.endswith(".rs"):
        return "//"
    if path.endswith(".sql"):
        return "--"
    if path.endswith(".json"):
        return None
    return "#"


def source(path):
    lines = open(path).read().split("\n")
    if path.endswith(".rs"):
        for i, line in enumerate(lines):
            if line.strip() == "#[cfg(test)]" and i + 1 < len(lines) and "mod tests {" in lines[i + 1]:
                return lines[:i]
    return lines


def items(lines, name):
    """Every item called `name`: the type and its impl blocks."""
    found = set()
    pattern = re.compile(r"^\s*(pub(\([a-z]+\))?\s+)?(async\s+)?(fn|struct|enum)\s+" + re.escape(name) + r"\b"
                         r"|^\s*impl\b[^{]*\b" + re.escape(name) + r"\b")
    starts = [i for i, l in enumerate(lines) if pattern.match(l)]
    if not starts:
        raise SystemExit(f"no item {name}")
    for start in starts:
        depth, opened = 0, False
        for end in range(start, len(lines)):
            depth += lines[end].count("{") - lines[end].count("}")
            opened = opened or "{" in lines[end]
            if (opened and depth == 0) or (not opened and lines[end].rstrip().endswith(";")):
                found |= set(range(start, end + 1))
                break
    return found


def counted(path, numbers, lines):
    marker = comment_marker(path)
    n = 0
    for i in numbers:
        text = lines[i].strip()
        if not text or (marker and text.startswith(marker)):
            continue
        n += 1
    return n


def count(entries, taken):
    total, detail = 0, []
    by_file = {}
    for entry in entries:
        path, _, name = entry.partition("::")
        by_file.setdefault(path, []).append(name)
    for path, names in by_file.items():
        lines = source(path)
        if names == [""]:
            numbers = set(range(len(lines))) - taken.get(path, set())
        else:
            numbers = set()
            for name in names:
                numbers |= items(lines, name)
            taken.setdefault(path, set()).update(numbers)
        n = counted(path, sorted(numbers), lines)
        detail.append((path + ("" if names == [""] else " (" + ", ".join(names) + ")"), n))
        total += n
    return total, detail


def main():
    for system, groups in GROUPS.items():
        taken = {}
        print(system)
        for group in ["freshness", "reading and writing", "configuration"]:
            total, detail = count(groups[group], taken)
            print(f"  {group:<20} {total:>5}")
            for path, n in detail:
                print(f"    {n:>5}  {path}")


if __name__ == "__main__":
    sys.exit(main())
