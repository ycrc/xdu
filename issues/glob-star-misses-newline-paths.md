---
status: unshaped
kind: fix
appetite: small
---

# A glob's `*` and `?` match no path holding a newline

> **Pre-shaped candidate, not a contract.** `/xdu-feature` promotes this into `spec/{slug}/GOAL.md`,
> where appetite, non-goals and the R-IDs get negotiated. Do not copy it verbatim.

## Problem

`lib::glob_to_regex` turns `*` into `.*` and `?` into `.`, and DuckDB's RE2 `.` does not match a
newline. So no `-p` glob matches a path holding one, in any tool that takes `-p`: `xdu-find`,
`xdu-query`, `xdu-report`, `xdu-view`, `xdu-rm`, `xdu-cp`, `xdu-mv` and `xdu-diff`. `find -name`
and `fnmatch` match them. On the 3 December 2026 project index (952,756,821 files), `xdu-find
-p '*' --count` gives 952,756,706, and `--regex -p '\n' --count` gives exactly the 115 missing.
For `xdu-rm` this errs toward deleting less than asked, never more.

The fix is `(?s)` at the head of the generated regex, which a build on `feature/directory-mode`
showed works: a test tree with two newline paths counted 5 of 7 files under `-p '*'` without it
and 7 with it.

## Why it was deferred

Pre-existing on `main`. The `(?s)` fix exposes a DuckDB 1.4.4 bug, and the human chose to split
it out of `directory-mode` rather than ship either a red CI or an engine-wide workaround.

With `(?s)`, `cp_accepts_every_xdu_find_filter` and `mv_accepts_every_xdu_find_filter` abort in
the debug build, on their case combining `-u`, `-p '*.log'`, both size bounds, both atime and
mtime bounds, `--owner`, `--group` and `--mode 644`:

```
compress_integral.cpp:20: ... TemplatedIntegralCompress<INPUT_TYPE, RESULT_TYPE>::Operation ... [with INPUT_TYPE = long int; RESULT_TYPE = short unsigned int]: Assertion `min_val <= input' failed
```

The assertion is in DuckDB's compressed-materialization optimizer, which packs an INT64 column
into a u16 offset from the column's minimum. `main` reaches it too: the same case with the glob
written by hand as `--regex -p '(?s)^(?:.*\.log)$'` aborts the same way. Without `(?s)` the
pattern stays inside what DuckDB rewrites into a cheaper string match, and the plan never
reaches that operator; that is the likely reason, not checked. A 2,048-byte five-file tree
driven by hand with the same flags did not reproduce it, so it depends on something in the
fixture's values.

A release build compiles the assertion out. What it does with the same input is unknown: if it
packs a value below the minimum anyway, the column comes back wrong without an error.

## Outcome / vision

Every glob matches paths holding newlines, as `fnmatch` does, and no query xdu issues reaches
the assertion, in debug or release.

## Sketch of the acceptance criteria

- **R1** — WHEN a `-p` glob's `*` or `?` stands where a path holds a newline, every tool taking
  `-p` SHALL match that path.
- **R2** — WHEN the `cp`/`mv` filter-combination tests run in a debug build, they SHALL pass with
  R1 in place.
- **R3** — The release-build behavior on the failing statement SHALL be established: correct
  rows, or wrong rows that a regression test then holds fixed.

## Notes

- Options, none tried: turn off the optimizer on every connection in `engine::open_connection`
  (`SET disabled_optimizers = 'compressed_materialization'`; measure Q3 and Q13 of
  `RUNS/sample_queries.sh` before and after, since the optimizer exists to cut sort memory);
  move to a DuckDB release that fixes it, if one does; reproduce outside xdu and report it
  upstream.
- The directory-part regexes had the same newline flaw and were fixed on `feature/directory-mode`
  (`lib::PARENT_DIR_REGEX`, `layout::partition_key_sql`); they did not trip the assertion in the
  suites run.
- Found by: `directory-mode` review cycle 1 (F1), while fixing the parent-directory regex.
