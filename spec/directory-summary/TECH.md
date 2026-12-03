---
slug: directory-summary
title: 'Directory summary: per-directory rollups written with the index'
kind: feature
appetite: big
status: done
branch: feature/directory-summary
base: main
current_phase: done
last_updated: '2026-12-03'
phases:
- id: P1
  name: 'DirRollup and encode_summary: the summary rows, pure and unit-tested'
  status: done
  satisfies:
  - R3
  depends_on: []
  parallel: false
  hammerable: false
  hill: uphill
  verify: cargo test --lib dir_rollup && cargo test --lib encode_summary
- id: P2
  name: 'Local writer: publish, prune, marker key, nested-name guard'
  status: done
  satisfies:
  - R1
  - R2
  - R4
  - R5
  - R10
  depends_on:
  - P1
  parallel: false
  hammerable: false
  hill: uphill
  verify: cargo test --test crawl_tests summary && cargo test --test nested_tests
    summary && .agents/factory/bin/temp_index.sh sh -c 'test -f "$XDU_INDEX"/alice/.xdu-dirs
    && grep -q dir_summary=1 "$XDU_INDEX"/.xdu-complete'
- id: P3
  name: Reader gate and xdu-du on summaries (local)
  status: done
  satisfies:
  - R5
  - R6
  - R8
  - R9
  - R10
  depends_on:
  - P2
  parallel: false
  hammerable: false
  hill: uphill
  verify: cargo test --test du_tests && cargo test --lib summary_source && .agents/factory/bin/temp_index.sh
    sh -c 'xdu-du -i "$XDU_INDEX" -s'
- id: P4
  name: xdu-view listings and sorts on summaries (local)
  status: done
  satisfies:
  - R7
  - R8
  - R9
  depends_on:
  - P3
  parallel: false
  hammerable: false
  hill: uphill
  verify: cargo test --test view_tests summary && cargo test --lib view_query
- id: P5
  name: 'S3: write, gate and read summaries over s3://'
  status: done
  satisfies:
  - R1
  - R2
  - R5
  - R6
  - R7
  - R11
  depends_on:
  - P4
  parallel: false
  hammerable: false
  hill: uphill
  verify: XDU_TEST_EXTENSION_DIR=target/test-ext sh tests/s3-wire.sh "" 61
- id: P6
  name: Bench A/B, docs and the deferral ledger
  status: done
  satisfies:
  - R11
  depends_on:
  - P5
  parallel: false
  hammerable: false
  hill: crest
  verify: for s in s5 s1 s4; do test -s bench/results/comparison-directory-summary-$s.json
    || exit 1; done && test -f issues/directory-summary-readers.md && test -f issues/nested-split-point-name-collision.md
    && grep -q directory-summary-readers ROADMAP.md
review:
  last_reviewed_commit: 6ccda07ef92e850c8527de9822bd0ee0f36bd1dd
  verdict: approved
  blocked_reason: ''
  cycle: 4
---
# TECH.md — Directory summary: per-directory rollups written with the index

The **context engine and finite-state machine** for building this feature. The YAML
frontmatter above is the resume ground-truth (read it with
`uv run --with pyyaml python .agents/factory/bin/next_phase.py spec/directory-summary/TECH.md`); the
per-phase checklists below are the work. `xdu-build` executes the next actionable phase, runs its
`verify:` command, updates state via
`uv run --with pyyaml python .agents/factory/bin/set_phase.py …`, and makes one atomic code+state
commit.

- **Vision / requirements (locked):** [`GOAL.md`](GOAL.md) — R-IDs are the contract.
- **Authoritative design:** [`PLAN.md`](PLAN.md).
- **Backing research:** [`research/00-digest.md`](research/00-digest.md) + briefs.

## Frontmatter field reference

See [`.agents/factory/templates/TECH.md`](../../.agents/factory/templates/TECH.md).

## Conventions (apply to every phase)

- Commit conventions, code style, and load-bearing invariants come from
  [`AGENTS.md`](../../AGENTS.md). Consult
  [`.agents/factory/invariants.md`](../../.agents/factory/invariants.md) §1, §2, §2b, §3, §5, §7,
  §9 and §11 for this change.
- One phase per `xdu-build` invocation; one atomic commit containing both the code and the
  `TECH.md` state change, subject `[feature] Build directory-summary P<n>: …`.
- **No `Co-Authored-By` trailer.**
- A CLI-visible change updates its `doc/*.scd` in the same commit; AGENTS.md and `invariants.md`
  change in lockstep with the behaviour they describe.
- In this container, cargo runs through `RUNS/test.sh` (the pinned pixi env); the `verify:`
  commands are written for a plain toolchain.

---

## Phase P1 — DirRollup and encode_summary
**Satisfies:** R3 · **Depends on:** —
**Goal:** the summary rows exist as a pure library type with an encoder, proven equal to a
brute-force aggregation, before anything writes them.

- [x] `summary::DirRollup` (`src/summary.rs`): `add(record)` over a stack of open directories keyed by the stored
      path's parent; closed directories emit a row and fold into their parent; `finish(root)`
      closes to the crawl root and returns rows sorted by `path` in byte order. Columns per
      PLAN §2.1 (`path`, `depth`, `files`, `bytes`, newest atime/mtime/ctime, `oldest_atime`,
      min/max uid, min/max gid, `min_mode`).
- [x] Compact held rows: paths in one shared byte buffer with offsets, numeric columns in packed
      vectors, sort by permuting an index array (PLAN §2.2).
- [x] Measure hold-and-sort against walk-order writing (PLAN §2.2) on the `support` partition of
      `XDU_Indexes/project_snap_GMT-2026.11.13-06.32.02_15984510`, read only (its chunks are in
      walk order): held bytes per row; row groups touched by a `path = ?` lookup and by a child
      listing for sorted, walk order, and walk order with sorted siblings; and, on a bench tree,
      the crawl-time cost of having jwalk sort each directory's entries. Record the numbers and the
      choice in the commit body, and amend PLAN §2.2 and P2 to the choice before P2 starts. The
      measurement is a throwaway probe (an example or an `#[ignore]`d test), not shipped code.
- [x] `summary::summary_schema` and `summary::encode_summary(rows)`: Snappy, ~32k-row row groups,
      `set_statistics_truncate_length(None)`; not `get_schema`, which stays the chunk contract.
- [x] Unit tests `dir_rollup_*`: equal to a `HashMap` aggregation (merged by path) over random
      trees in depth-first and shuffled order; ancestors up to the root; crawl root `/`; a
      directory holding only subdirectories; lossy non-UTF-8 parents; a single file.
- [x] Unit test `encode_summary_*`: round trip through the `parquet` reader; row-group count;
      untruncated statistics. Record the 16k/32k/64k row-groups-touched measurement for a
      `path = ?` lookup in the commit body.
- **Verify:** `cargo test --lib dir_rollup && cargo test --lib encode_summary`.
- **Touches:** `src/summary.rs`, `src/lib.rs`, `AGENTS.md` (repository map),
  `spec/directory-summary/PLAN.md` (the recorded choice).
- **Done:** hold-and-sort kept (PLAN §2.2: 160 B/row, 1.04 row groups per lookup against
  3.67–10.40 in walk order); the module is `src/summary.rs`, so P2's `DirRollup` and
  `encode_summary` come from `summary::`, not `crawl::`.

## Phase P2 — Local writer
**Satisfies:** R1, R2, R4, R5, R10 · **Depends on:** P1
**Goal:** every local crawl publishes `<partition>/.xdu-dirs` atomically before the marker, keeps
it in step with its partition, and records `dir_summary=1` only when every summary is current.

- [x] `PartitionBuffer` feeds each accepted record to a `DirRollup`; `finalize` encodes and calls
      `IndexSink::put_summary(partition, Some(bytes))` after `finalize_partition`, or
      `put_summary(partition, None)` for a partition with no files.
- [x] `LocalSink::put_summary`: write `.xdu-dirs.partial`, `apply_file_access`, rename within the
      partition directory; `None` removes `.xdu-dirs`.
- [x] `remove_stale_partition` removes `.xdu-dirs` and `.xdu-dirs.partial`.
- [x] Marker key: `dir_summary=1` on a full run, or on a `--partition` run whose marker, read
      before the clear, carried it (`src/bin/xdu.rs`, `completion_marker_body`).
- [x] `layout::resolve_split_points` refuses a split point below the top level whose last
      component is `.xdu-dirs` or `.xdu-dirs.partial`, before the marker is cleared.
- [x] Integration tests `summary_*` in `tests/crawl_tests.rs` and `tests/nested_tests.rs`: the
      file exists per partition and its merged rows equal a DuckDB aggregation of the chunks;
      `__root__`; a re-run with fewer files; a partition removed by a full run takes its summary;
      the marker rule (full run, `--partition` after a keyed marker, `--partition` after a marker
      without the key); the refused nested name; under `--mirror-permissions` the summary has the
      chunks' mode and owner.
- [x] Docs: `doc/xdu.1.scd` (the summary in the index layout, the refused split-point name);
      AGENTS.md (index layout, marker keys) and `invariants.md` §2/§2b/§3 in lockstep.
- **Verify:** `cargo test --test crawl_tests summary && cargo test --test nested_tests summary`
  and a `temp_index.sh` drive checking `alice/.xdu-dirs` and the marker key.
- **Touches:** `src/crawl.rs`, `src/layout.rs`, `src/bin/xdu.rs`, `tests/`, `doc/xdu.1.scd`,
  `AGENTS.md`, `.agents/factory/invariants.md`.
- **Done:** the sink gained `writes_summaries`, `marker_claims_summaries` and `put_summary`
  (defaults off, so `S3Sink` writes none and its marker claims none until P5);
  `lib::completion_marker_summaries` reads the key and P3 reuses it. `tests/common` holds
  `summary_totals`/`chunk_totals`, which P3–P5 reuse for equivalence. `doc/xdu.1.scd` states the
  measured ~160 B per directory.

## Phase P3 — Reader gate and xdu-du (local)
**Satisfies:** R5, R6, R8, R9, R10 · **Depends on:** P2
**Goal:** `xdu-du` answers from summaries on a local index that may use them, with output equal to
the scan, and falls back otherwise.

- [x] `open_index` returns the marker body; `lib::marker_has_summaries`.
- [x] `lib::summary_source(index, scope)`, local arm: summary paths from `readable_partitions`
      (scoped by `-u`), bound as parameters with `hive_partitioning = false, filename = true`;
      `None` when any listed partition lacks `.xdu-dirs`. `parquet_source` is unchanged.
- [x] `xdu-du` routing per PLAN §2.3: `-s`, per top level (with `__root__`), and `PATH` (no row
      matched → today's statement); a summary statement error falls back.
- [x] Tests in `tests/du_tests.rs`: every mode, flat and nested, with `-u`, summary answer equals
      the forced file-row answer and the summary route was taken; fallback with the key stripped,
      one `.xdu-dirs` deleted, and one corrupted; an unreadable partition is neither counted nor
      named; a file PATH and a PATH above the root.
- [x] Unit test `summary_source_*`: binds on the local arm; never interpolates the path.
- [x] Docs: `doc/xdu-du.1.scd`.
- **Verify:** `cargo test --test du_tests && cargo test --lib summary_source` and a
  `temp_index.sh` drive of `xdu-du -s`.
- **Touches:** `src/lib.rs`, `src/du.rs`, `src/summary.rs`, `src/bin/xdu-du.rs`,
  `tests/du_tests.rs`, `doc/xdu-du.1.scd`, `AGENTS.md`, `.agents/factory/invariants.md`.
- **Done (amended):** `open_index` keeps its signature and `open_index_marked` adds the claim,
  read from the same marker the gates checked; `summary_source` lives in `src/summary.rs`, not
  `lib.rs`; `xdu-du`'s statements moved into `src/du.rs` (`DuIndex`, `Source`) so tests compare
  the two routes and see which answered. A `PATH` falls back per path, a failed summary
  statement per statement.

## Phase P4 — xdu-view on summaries (local)
**Satisfies:** R7, R8, R9 · **Depends on:** P3
**Goal:** an unfiltered `xdu-view` lists directories from summaries, identical to the scan in
entries, columns and every sort.

- [x] `view_query`: the partition list and directory listings take child-directory entries from
      summary rows (`depth = d + 1`, `path` range, `GROUP BY path`), unioned with the direct files
      of the owning partition from the file rows, then today's grouping and `SortMode` order.
      `view_query::Source::{Summary, Rows}` records the route.
- [x] Routing in `src/bin/xdu-view.rs`: summaries only with the marker key, no row filter
      (`to_conditions().is_empty()`), no `--compare`; errors fall back.
- [x] Tests `summary_*` in `tests/view_tests.rs` through `compare_views`: every sort mode,
      nested split points, `__root__`, directories with mixed and uniform owners; summary route
      taken; the file-row statements' existing pins still pass.
- [x] Docs: `doc/xdu-view.1.scd`.
- **Verify:** `cargo test --test view_tests summary && cargo test --lib view_query`.
- **Touches:** `src/view_query.rs`, `src/bin/xdu-view.rs`, `src/summary.rs`, `src/du.rs`,
  `tests/view_tests.rs`, `doc/xdu-view.1.scd`, `AGENTS.md`.
- **Done (amended):** routing is per query (`partitions_routed`, `directory_routed`), since
  filters change inside the TUI; `Source` moved to `summary.rs` for both readers, and
  `SummarySource` carries its partition keys for `owning_partition`. xdu-view has no
  non-interactive drive, so the tests are the CLI evidence. Uid and gid collapse to -1 only for
  mixed owners, which a non-root test cannot create; the mode column is exercised.
- **Remediation (review cycle 1, F1; P3 and P4 reopened and committed together):** the
  top-level lines of `xdu-du` and `xdu-view` took every summary row one level below the root as
  a top-level entry, which double-counts when a top-level directory is not a split point and
  `__root__` is walked to full depth. They now group each partition's root row by its top-level
  key (`SummarySource::top_level_key_sql`), as the file rows group. The sweep found the same
  class one level down: `directory_routed` read every partition's summaries where the file
  rows read only the browsed partition's, so entering `projects` would list `projects/small`
  from `__root__`; it now takes the partition and reads `SummarySource::scoped`. Tests add the
  `--split-depth 0 --split …/*` layout to both summary tests and `-u __root__` and a nested
  `-u` to `xdu-du`'s; both mutations (old top-level SQL, unscoped listing) were seen red.
  PLAN §3's `depth = d + 1` top-level design is superseded by this; PLAN is left as written.
- **Remediation (review cycle 2, C2-1 and C2-2; P3 and P4 reopened and committed together,
  since both change the lockstep pair `AGENTS.md`/`invariants.md`):** C2-1, the owning
  partition's files were read through `Relation::index`, whose local arm formats the key into
  the statement; under a nested split the key is a user-chosen directory name. They are now
  read through `Relation::partition_bound`, the glob bound on both transports. The sweep found
  no other site on the summary route that formats a key: every other `Relation::index` and
  `parquet_source` call takes a top-level name or `-u`, the known local exception of
  invariant 5. C2-2, a `--partition` run from another root kept the claim while its summaries
  reached a different root; the marker now records `summary_root` beside `dir_summary=1`, and a
  `--partition` run keeps the claim only when that root is its own (both transports, so no
  reliance on the local manifest). C2-3 is left as is: no decision was given, and refusing a
  reserved name is the existing policy. Tests: `summary_view_binds_a_nested_partition_key`,
  `test_summary_after_a_partition_run_from_another_root`, the cross-root step in
  `test_summary_marker_key_needs_every_partition_current`, `lib` and `S3Sink` unit tests; all
  three integration tests were seen red with the old relation and a root-blind claim.

## Phase P5 — S3
**Satisfies:** R1, R2, R5, R6, R7, R11 · **Depends on:** P4
**Goal:** an `s3://` crawl writes summaries and the S3 readers use them under invariant 5.

- [x] `S3Sink::put_summary`: one PUT at `<prefix>/<partition>/.xdu-dirs`, DELETE for `None`;
      pre-flight GET of the existing marker (capped) for the key rule, before the marker DELETE.
- [x] `summary_source` S3 arm: one bound `glob(?)` of `**/.xdu-dirs` in scope, checked against the
      partitions of the chunk glob; read bound.
- [x] Wire tests: a `du_` family (every `xdu-du` mode, parity with local) and `view_summary_*`
      cases in `ViewParity`, each asserting a proxied GET of a `.xdu-dirs` key; a quote in the
      prefix; fallback with the key absent. Raise the count in `.github/workflows/test.yaml` and
      in this phase's `verify:` to the listed total in the same commit.
- **Verify:** `XDU_TEST_EXTENSION_DIR=target/test-ext sh tests/s3-wire.sh "" N`, N the new listed
  count (update the frontmatter `verify:` when the count is known).
- **Touches:** `src/s3.rs`, `src/summary.rs`, `src/bin/xdu-du.rs`, `src/bin/xdu-view.rs`,
  `tests/s3_tests.rs`, `tests/common/s3.rs`, `.github/workflows/test.yaml`, `doc/*.scd`,
  `AGENTS.md`, `.agents/factory/invariants.md`.
- **Done (amended):** the S3 reader is `summary::summary_source_s3`, which takes the crawl root
  from the shallowest summary row since an `s3://` index has no manifest. The tier was red on
  `main` before this phase: four tests were stale (`_xdu.json` in local builds, 16 sort modes);
  they were fixed in their own commit (`[test] Bring four stale S3 wire tests up to date`), and
  two write tests that list exact keys gained the summary keys here. 61 of 61 pass; CI's count
  is 61.

## Phase P6 — Bench, docs and the deferral ledger
**Satisfies:** R11 · **Depends on:** P5
**Goal:** the crawl cost is measured and reported, and every deferral has a home.

- [x] Interleaved A/B against a `main` worktree, one document: `sh bench/run.sh s5 --scale 8
      --jobs "1 4" --compare-bin <main xdu> --compare-worktree <wt> --out
      bench/results/comparison-directory-summary-s5.json`, plus `s1` and `s4` (peak RSS); needs a
      multi-core Slurm job on admintest, submitted by the user. Report per-scenario deltas in
      the commit body. This R-ID's evidence is an artifact under `bench/results/`, graded by
      the orchestrator, not the blind reviewer.
- [x] Seeds plus ROADMAP entries: `issues/directory-summary-readers.md` (`xdu-report cold`,
      `xdu-diff`, `--compare`, `xdu-inspect`, `xdu-query` on summaries; the S3 partition-root
      lookup) and `issues/nested-split-point-name-collision.md` (a nested split point named like
      a chunk, pre-existing). If P6 measures crawler memory out of budget, a third seed for
      spilled sorted runs.
- [x] Deferral ledger: walk P1–P5 bodies and commits for "do not fix here", "known limitation",
      "follow-up"; each has an `issues/` file and a ROADMAP entry.
- [x] README: the index layout mentions `.xdu-dirs`.
- **Verify:** the three bench documents and both seeds exist, and ROADMAP links the readers
  seed.
- **Progress (amended):** the bench runs as `RUNS/bench_dirsummary.sh`, a Slurm job on
  admintest (8 cores, node-local trees, `/usr/bin/time` for peak RSS): `s5`, `s1` and `s4` at
  `--scale 8`, `-j 1 4 8`, 5 reps, A = `RUNS/bin/1ecf35b`, B = `RUNS/bin/c6e3089`, whose crawler
  sources match `main`'s. One document per scenario,
  `bench/results/comparison-directory-summary-{s5,s1,s4}.json`. `bench/run.sh` could not parse the
  timestamped log on `main` either and was fixed in its own commit
  (`[fix] Find the bench's Completed line after the log's timestamp`); a dry run of the A/B here
  produced a document. The ledger walk found no deferral outside this phase's two seeds; the
  spilled-runs seed waits on the s4 peak RSS.
- **Done:** Slurm job 16958929 (admintest, 8 cores, node-local trees), A = `1ecf35b`, B =
  `c6e3089`; positive delta means A finished faster, walls are 10 ms ticks.

  | scenario (files) | -j 1 | -j 4 | -j 8 |
  |---|---|---|---|
  | s5 (819k) | −2.4% (0/5 faster) | 0.0% (1/5) | +3.4% (4/5) |
  | s4 (2.0M, one giant partition) | −3.9% (0/5) | −0.5% (1/5) | +5.0% (5/5) |
  | s1 (131k, deep) | 0.0% (2/5) | −7.7% (0.14 s vs 0.13 s) | −8.3% (±20% noise) |

  Single-threaded, the rollup costs 2–4% of the crawl; at 4 and 8 jobs it is inside the noise.
  Peak RSS is within ±10% either way everywhere (s4 -j 8: 599 MB against 603 MB), but these trees
  hold few directories per partition, so the per-directory cost stands on P1's measurement (160
  B/row, 453 MB for `support`); hold-and-sort is kept and spilled runs are seeded as
  `issues/directory-summary-memory.md`.
- **Touches:** `bench/results/`, `issues/`, `ROADMAP.md`, `README.md`.

---

## How `xdu-build` drives this

1. `next_phase.py` prints the next actionable phase.
2. Pre-flight: clean tree, on `branch`, `base` reachable.
3. Execute every `[ ]` in the phase (consult `PLAN.md` / `research/` for detail).
4. Run the phase's `verify:` command — never advance on a checkbox alone.
5. Amend this file if reality diverges; STOP and escalate only on a `GOAL.md` contradiction.
6. Mark the phase `done`, advance `current_phase`, `--touch`; one `[feature]` commit; stop.
