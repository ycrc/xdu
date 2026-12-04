# REVIEW — Record directory modes; report files any user can read

> Adversarial QA by `xdu-review`. The correctness pass ran in a fresh subagent that saw only the
> spec-excluded diff, `invariants.md`, `review-rubric.md` and the contract below. Every finding
> cites an executed command.

- **Reviewed commit:** a2dbfd4  ·  **Base:** main (aafdee3)  ·  **Date:** 2026-12-04
- **Verdict:** changes-requested
- **Cycle:** 1. This branch was built outside the lifecycle: there is no `GOAL.md`, `PLAN.md` or
  `TECH.md`, so no `review` block was updated and `/xdu-publish`'s verdict gate has nothing to
  read.

## Contract used

No `GOAL.md` exists. The orchestrator wrote these requirements from the requester's two asks:
"fix xdu to record the mode of directories in the directory table (if it doesn't already)", and
whether the world-readable count "can be modified to only count files that are truly world
readable, i.e. all parent dirs are also world readable".

- R1. The crawler records each directory's own permission bits in `<partition>/.xdu-dirs` for
  every row, including directories between the crawl root and a walk root, and under nested
  split points.
- R2. A row whose directory was never stat'd is distinguishable from a real mode; merging a
  directory's partial rows yields the real mode.
- R3. `xdu-report open` counts exactly the files with o+r whose every directory from the crawl
  root down has o+x, in flat and nested layouts, respecting `-u` and the common filters.
- R4. On an index without directory modes, `open` refuses with a clear error rather than
  printing wrong numbers.
- R5. No regression: file-row schema unchanged; `xdu-du` and `xdu-view` work on old and new
  summaries; directory stats run on the shared pool.
- R6. The CLI change is documented in `doc/*.scd` in the same commit; AGENTS.md is updated.

Non-goals: ACLs, group access, `open` over `s3://`.

## Verification run

- `cargo fmt --all -- --check` → pass.
- `cargo clippy --all-targets --all-features -- -D warnings` → pass.
- `cargo test --no-fail-fast` → all pass except 3 container-environmental failures (`lchown`/
  `chgrp` EINVAL): `atomic_fs::tests::a_refused_owner_still_carries_the_group`,
  `cp_carries_owner_and_group_when_permitted`,
  `cp_safe_skips_a_file_that_no_longer_matches_each_filter`. None touches this diff.
- Throwaway crawls (flat, `--split proj/big`, `--split-depth 2`), `.xdu-dirs` dumped with the
  DuckDB CLI, `xdu-report open` driven with `-u`, `-p --regex`, and on synthesized old and mixed
  summaries.
- `scdoc` on `doc/xdu-report.1.scd` and `doc/xdu.1.scd` → exit 0; roff read by eye.
- **Not run:** `mandoc` is unavailable here, so the rendered-text and literal-count forms from
  AGENTS.md's Commands section were not run (the diff touches no asserted literal). The S3 wire
  tier (`tests/s3-wire.sh "" 61`) and the cross-filesystem tier were not run; the summary format
  changed and `tests/s3_tests.rs` reads `.xdu-dirs`, so the S3 tier is an open gap. CI state:
  **not observed**.

Separately, the orchestrator found that `doc/xdu-query.1.scd:176` on `main` (since 52dd027)
begins with `'` after its indent, which CI's roff-control-line check rejects. It predates this
branch and is not graded here.

## Requirement → evidence matrix

| R-ID | Implemented by | Verified how (by the reviewer) | Status |
|------|----------------|--------------------------------|--------|
| R1 | `summary.rs` `note_dir`, `bin/xdu.rs` pool lstat + root-chain stat | `.xdu-dirs` dumps, flat and `--split`; unit test `dir_rollup_records_directory_modes` | ✅ |
| R2 | `DIR_MODE_UNKNOWN`, readers take `max` | unit test asserts a -1 row | ✅ |
| R3 | `report.rs` `open_files` | throwaway trees, flat and nested, `-u` on each partition; `report_tests` | ⚠️ F1, F2 |
| R4 | `bin/xdu-report.rs` marker/summary/probe gates | integration test; synthesized all-old and mixed summaries | ⚠️ F3 |
| R5 | — | `get_schema` untouched; `du`/`view`/`nested` suites; `xdu-du` on old, new, mixed | ✅ |
| R6 | `doc/xdu-report.1.scd`, `doc/xdu.1.scd`, AGENTS.md | diff read; scdoc exit 0 | ✅ (mandoc not run) |

Unmapped changes: none.

## Findings

### [MEDIUM/CONFIRMED] F1. A newline in a directory name drops the files below it from `open`
- **Where:** `src/report.rs:566` `parent_sql`, `regexp_extract(path, '^(.*)/[^/]*$', 1)`.
- **Failure scenario:** RE2's `.` does not match `\n`, so for a path with a newline in any
  directory name the extract fails and the parent falls back to `/`; the file's directory is not
  in `reach` and the file is not counted. With crawl root `/` (PLAUSIBLE, not reproduced) the
  fallback parent is the root itself, so a file under a closed directory would be counted.
- **Evidence:** `/r/open/a\nb/f` mode 644 under 755 directories: `xdu-find -p 'a\sb/f' --regex
  --count` → 1; `xdu-report open -p 'a\sb/f' --regex` → `0 of 1 files`. DuckDB CLI:
  `regexp_extract('/r/a'||chr(10)||'b/f','^(.*)/[^/]*$',1)` → `/`.
- **Touches:** R3. The same pattern is in `cold_directories` (`report.rs`, on `main`).

### [MEDIUM/CONFIRMED] F2. One glob-metacharacter path makes `open` refuse the whole index, blaming its age
- **Where:** `src/bin/xdu-report.rs:113`, `summary_source(...).ok_or_else(unavailable)`.
- **Failure scenario:** `summary_source` returns `None` when a partition or index path holds
  `*?[{\`; other readers fall back to file rows, but `open` reports "re-index it with this
  version of xdu", which cannot help.
- **Evidence:** a fresh index with top-level `a` and `b[old]` (`dir_summary=1`,
  `b[old]/.xdu-dirs` present): `xdu-report open` exits 1 with the re-index message; `-u a` works.
  An index under `idx[5]/i` fails the same way.
- **Touches:** R3, R4.

### [LOW/CONFIRMED] F3. Mixed old and new summaries give a raw DuckDB error, depending on file order
- **Where:** `src/bin/xdu-report.rs:115`, the `SELECT dir_mode ... LIMIT 0` probe reads the first
  file's schema only.
- **Failure scenario:** a full run by aafdee3, then a `--partition` run by this build, keeps the
  marker's claim with mixed summaries. With an old file bound last, `open` fails with DuckDB's
  `schema mismatch in glob: column "dir_mode" ... try setting union_by_name=True`.
- **Evidence:** one partition's `.xdu-dirs` rewritten without `dir_mode`
  (`COPY ... EXCLUDE (dir_mode)`): old-last → raw error, exit 1; old-first → the clean refusal.
  No wrong numbers in either order.
- **Touches:** R4 (wording only).

## Human-gate triggers

- Not triggered. The findings are in `src/report.rs` and `src/bin/xdu-report.rs`, outside the
  high-blast-radius list, and none touches invariants §1, §2, §4 or §5.

## Review cycle 2 — changes-requested, then remediated (2026-12-04)

Mode: a fresh blind pass over the full spec-excluded diff at d39ae7a/9b79172, against the cycle 1
contract with the human's non-goals added (a glob `-p`'s `*` not matching a newline, split to
`issues/glob-star-misses-newline-paths.md`; glob metacharacters in the index path; a backslash
beside `* ? [`, refused by design). The cycle 1 findings F1–F3 were verified fixed.

### Verification run (reviewer)

- fmt clean; clippy clean; `--lib` 280/281 (the known `lchown` failure); `report_tests` 12/12,
  `du_tests` 6/6, `view_tests` 6/6, `nested_tests` 12/12, `query_tests` 11/11, `crawl_tests`
  40/40; scdoc exit 0 on every page. Not run: full `cargo test`, `find`/`cp`/`mv` suites, S3 and
  cross-filesystem tiers, `mandoc`.
- R1–R4 met on every input driven, including a top-level partition named `n\nl` and closed
  directories between the crawl root and a split point in three layouts. R5 met except F2-1.
  R6 met except F2-2.

### Findings

#### [HIGH/CONFIRMED] F2-1. `xdu-view` reads a sibling's chunks for a nested partition named with `[`
- **Where:** `src/view_query.rs` `Relation::partition_bound`, from `directory_routed`.
- **Failure scenario:** once `summary_source` escaped summary paths, a key like `proj/b[old]`
  reached `partition_bound`, which globbed it raw. With a sibling partition `proj/bo`, the listing
  of `b[old]` read `bo`'s chunks and silently left out `b[old]/f1`.
- **Evidence:** `xdu t1 -o i3 --split 'proj/b[old],proj/bo'`; `directory_routed` on
  `…/proj/b[old]` returned `[sub]` from the summaries against `[sub, f1]` from the file rows.
- **Touches:** R5. Introduced by the cycle 1 remediation.

#### [HIGH/CONFIRMED] F2-2. `invariants.md` §5 still said summary paths with metacharacters are refused
- **Where:** `.agents/factory/invariants.md` §5.
- **Touches:** R6.

#### [LOW/CONFIRMED] F2-3. `xdu-report open -u nosuch` asks for a re-index
- **Where:** `src/bin/xdu-report.rs`, the `open` arm: an empty partition list made
  `summary_source` return `None`.
- **Touches:** R4 (wording).

The reviewer also noted that `-u` naming a partition holding `[`, `*` or `?` fails in every local
reader on `main` (raw glob in `parquet_source`); `issues/local-reader-bound-parameters.md` R2
already covers partition names, so nothing new was filed.

### Remediation (orchestrator, after the verdict)

- F2-1: `partition_bound` escapes its local directory part with `glob_literal`. New test
  `view_tests::summary_view_reads_a_partition_named_with_glob_characters` passes, and fails with
  the raw glob restored (`f1` missing from the `b[old]` listing, as the reviewer reported).
- F2-2: §5 rewritten to the escaping rule; AGENTS.md's `partition_bound` passage updated.
- F2-3: `open` names the missing partition; test
  `test_open_names_a_partition_that_does_not_exist`.

### Human-gate triggers

- **Triggered by F2-1:** `src/view_query.rs` is on the high-blast-radius list and the fix touches
  the invariant §5 binding rule. Human sign-off required before merge.
