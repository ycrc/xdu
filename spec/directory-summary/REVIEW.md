# REVIEW — Directory summary: per-directory rollups written with the index

> Adversarial QA by `xdu-review`, run in an isolated/clean context. The correctness pass grades the
> branch diff against [`GOAL.md`](GOAL.md) + the AGENTS.md invariants **only** — it does not see
> `PLAN.md`/`TECH.md` (avoids grading-its-own-homework / plan-sycophancy). Every finding cites an
> **executed** command, not an assertion.

- **Reviewed commit:** b87246d912e7f0f0ac4b2c179f1e9e385f02ae37  ·  **Base:** main  ·  **Date:** 2026-12-02
- **Verdict:** changes-requested
- **Cycle:** 1 of ≤3 — mirrors `review.cycle` in `TECH.md` (escalate to human on non-convergence)

Contract drift: none. `GOAL.md` has one commit on the branch, the shaping commit `c90b283`.

## Verification run

Run by the blind reviewer, in the repo with the pinned pixi toolchain (`target/debug`, DuckDB not
rebuilt):

- `cargo fmt --all -- --check` → exit 0.
- `cargo clippy --locked --all-targets --all-features -- -D warnings` → clean.
- `cargo test --locked --no-fail-fast` → all targets pass except three environmental failures,
  `lchown` EINVAL in the container (`a_refused_owner_still_carries_the_group` in lib,
  `cp_carries_owner_and_group_when_permitted` and
  `cp_safe_skips_a_file_that_no_longer_matches_each_filter` in `cp_tests`). None of their files is in
  the diff.
- `XDU_TEST_EXTENSION_DIR=/tmp/xdu-test-ext sh tests/s3-wire.sh "" 61` → 61 of 61 passed (pinned
  `httpfs` v1.4.4 fetched to a scratch dir, removed afterwards). `test.yaml`'s count was raised from
  56 to 61 to match.
- CLI drives on scratch trees under `/tmp`, each compared against a copy whose marker had the
  `dir_summary` line removed (the file-row route):
  - default and nested (`--split projects/big`) layouts, with a quote, spaces, `%` and `_` in names.
    `xdu-du` with no PATH, PATHs, `-s`, `-c`, and `-u` on a top-level, nested and `__root__`
    partition matched every time. With chunks truncated to 0 bytes `xdu-du` still printed correct
    totals, so the summaries really were read.
  - `xdu-view` through a pty: 9 sorts by 9 navigations, uid, gid and mode columns, the time column
    cycled, tree view. Only the order of tied entries differed, and that differs between runs on the
    file-row route alone, on `main` too.
  - R2: add a file then `-p alice`; delete a source directory then a full run; empty a partition;
    `-p bob` by the pre-feature build `RUNS/bin/c6e3089` (claim withdrawn, readers fall back), then a
    new `-p alice` (claim stays withdrawn), then a new full run (claim restored).
  - R9: a summary at mode 000, a missing summary, a garbage summary, a partition directory at mode
    000. Each gave the file-row answer.
  - R4: `c6e3089`'s `xdu-find --count` and `xdu-du` read a summarized index unchanged.
  - R10: `--mirror-permissions=chown` and `=acl` leave `.xdu-dirs` at 0644 inside the mirrored
    partition directory, like the chunks.
- **Not observed:** the `scdoc`/`mandoc` render of `doc/xdu.1.scd`, `doc/xdu-du.1.scd` and
  `doc/xdu-view.1.scd`. Neither tool is installed on this host. No literal was confirmed by any form
  and **this is an unclosed gap**: install `scdoc` (AGENTS.md § Commands) and run the render and the
  counting assertions before publishing. Also not observed: access as a second uid (one uid on this
  host), the cross-filesystem tier (not touched by the diff), and CI.

## Requirement → evidence matrix

| R-ID | Implemented by | Verified how (by whom) | Status |
|------|----------------|------------------------|--------|
| R1 | `crawl.rs` `put_summary`/`finalize`, `xdu.rs`, `s3.rs` `S3Sink::put_summary` | fresh index has `.xdu-dirs` per partition and `dir_summary=1`; wire test `write_summaries_go_up_with_the_chunks_and_the_marker_claims_them` (reviewer) | ✅ |
| R2 | `crawl.rs` summary removal, `remove_stale_partition`, `marker_claims_summaries` | the four rewrite/remove drives above (reviewer) | ✅ |
| R3 | `summary.rs` `DirRollup`, `summary_schema` | lib unit tests incl. brute-force rollup comparisons; xdu-view columns matched (reviewer) | ✅ |
| R4 | `.xdu-dirs` name; `layout.rs` nested-name refusal | `get_schema`/`INDEX_FORMAT_VERSION` untouched; old build reads the index (reviewer) | ✅ |
| R5 | `lib.rs` `open_index_marked` | marker-stripped copies fall back; wire test `du_without_the_marker_key_reads_the_file_rows` (reviewer) | ✅ |
| R6 | `du.rs`, `bin/xdu-du.rs` | drives above and S3 wire tests (reviewer) | ❌ F1: wrong on an index whose top-level directories are not all split points |
| R7 | `view_query.rs` routed listings, `bin/xdu-view.rs` | pty drives and wire test `view_summary_listings_match_local_for_every_sort` (reviewer) | ❌ F1, same layout |
| R8 | `partitions_routed`/`directory_routed` require no conditions | code read; xdu-du has no row filters (reviewer) | ✅ |
| R9 | per-partition fallback in `summary_source` | the four R9 drives (reviewer) | ✅ |
| R10 | `LocalSink` gives the summary the chunks' access; readers bind `readable_partitions` only | mirrored drives (reviewer); second-uid access not observed | ✅ (partly observed) |
| R11 | bound summary URLs/paths in `summary_source_s3`; `bench/results/comparison-directory-summary-{s1,s4,s5}.json` | S3 wire tier 61/61 (reviewer); bench documents read and medians recomputed (orchestrator) | ✅ |

R11's crawl-cost half was graded by the orchestrator from the committed documents (Slurm job
16958929, A = `1ecf35b` with summaries, B = `c6e3089`, 5 reps, interleaved). Median wall: s5 1.75 s
against 1.72 s at `-j 1`, s4 4.48 s against 4.36 s, the rest inside the noise; the commit body's
"2–4% slower single-threaded" holds. Its "peak RSS within 10%" does not hold everywhere, but the
outliers favour the feature: s5 `-j 4` 30.0 MB against 42.7 MB, `-j 8` 69.6 against 88.6, s1 `-j 8`
55.8 against 65.3. (The reviewer read those as growth; the documents show A, the feature build,
lower.) No finding.

Unmapped changes (possible scope creep): none. The `bench/run.sh` log fix serves R11; the three
`issues/` seeds and their ROADMAP entries are deferrals; the `layout.rs` name refusal serves R4.

## Findings

### [HIGH/CONFIRMED] Top-level listings from summaries double-count when `__root__` is walked unbounded
- **Where:** `src/du.rs:88` (`summary_top_level`) and `src/view_query.rs:452`
  (`partitions_from_summary_sql`).
- **Failure scenario:** with `--split-depth 0 --split X` (or any spec leaving a top-level directory
  that is not a split point), `crawl.rs` walks `__root__` with no depth limit
  (`root_has_unsplit_dirs`, `crawl.rs:1101-1163`), so the `__root__` summary holds rows one level
  below the root for `alice`, `bob` and the files of `projects/` outside the split point. Both
  statements take every row at `root_depth + 1` and label it a top-level partition, while the
  `__root__` line, from the root row, already counts those files. The file-row statements label by
  partition key and do not.
- **Evidence (reviewer, executed):** a 10-file, 7067-byte tree indexed with
  `xdu tree -o idx --apparent-size --split-depth 0 --split 'projects/big/*'`, marker
  `dir_summary=1`, against a copy without the line:
  `xdu-du -i idx` printed `1067 __root__ / 600 alice / 400 bob / 6057 projects` against
  `1067 __root__ / 6000 projects`; `xdu-du -c` totalled 8124 against the true 7067;
  `xdu-du -u __root__` printed four lines against one; `xdu-view -s size-desc` showed
  `projects 5 files`, `alice`, `bob` and `__root__`'s files again (10 entries) against
  `projects 3 files` and the loose files (8 entries). `-s` and PATH arguments matched. The
  orchestrator confirmed both statements select `depth = root_depth + 1` without regard to which
  partition a row came from.
- **Touches invariant / requirement:** R6, R7. No test covers this layout.

## Human-gate triggers

- **Triggered.** F1 is CONFIRMED and touches `src/view_query.rs`, on the high-blast-radius list.
  Human sign-off is required before any further step.

## Review cycle 2 — changes-requested (2026-12-02)

- **Reviewed commit:** 100c9184cc9aeb9487a2bec86a1dfec2d46db58a · **Mode:** fresh blind pass over
  the full spec-excluded diff (not scoped to F1's remediation). The reviewer was not shown this
  file, the remediation, or commit bodies.
- **Contract drift:** none (`GOAL.md` still has only `c90b283`).

### Verification run (blind reviewer, executed)

- `cargo fmt --all -- --check` → exit 0; `cargo clippy --all-targets --all-features -- -D warnings`
  → exit 0.
- `cargo test --no-fail-fast` → all pass but the three container `lchown` EINVAL failures noted in
  cycle 1 (du_tests 5, view_tests 5, crawl_tests 40, nested_tests 12 among them).
- `sh tests/s3-wire.sh "" 61` → 61 of 61 passed.
- `xdu-du` parity, summaries against a marker-stripped copy, over none, `-s`, `-c`, `-s -c -h`,
  every directory and file as PATH, `/`, the root's parent, a missing path, and `-u` on every
  partition key, top-level name, `__root__`, a missing name and `a/`, `./a`, `a//b` spellings, in
  ten layouts: default, `--split-depth 2` and `3`, `--split a/b,big/two`,
  `--split-depth 0 --split a/b`, `--split 'a/*'`, nested `a,a/b,a/b/d,big/two/three`, lossy
  non-UTF-8 names, and re-run indexes. A copy with chunk sizes ×1000 proved the summary route
  answered.
- `xdu-view` parity through `partitions_routed`/`directory_routed` against
  `partitions_in`/`directory_in`: 9 indexes × 13 sorts, every directory from every top-level name
  and partition key, 3,668 listings, 0 mismatches outside finding C2-1's partition names.
- R2 rewrites by full, `-p`, `-p -r` runs and by the pre-feature build `RUNS/bin/c6e3089`; R9 with
  no marker key, a mode-000, garbage and deleted summary (byte-identical output by sha256); R10
  under `chown` and `acl` mirroring and mode-000 partitions.
- **Not observed:** the `scdoc`/`mandoc` render (still not installed; the `.scd` hunks were checked
  by eye only: no CLI change, no line starting with `.`, the counted `.partial suffix` not
  duplicated). This gap remains open from cycle 1. Also not observed: the xfs tier, a second uid,
  CI.
- F1 (cycle 1) is closed: the unsplit `--split-depth 0` layouts match on every `xdu-du` mode and
  every `xdu-view` listing.

### Requirement → evidence matrix (cycle 2)

| R-ID | Status | Verified by |
|------|--------|-------------|
| R1 | ✅ | reviewer: 7 layouts, wire test `write_summaries_go_up_with_the_chunks_and_the_marker_claims_them` |
| R2 | ✅ | reviewer: rewrite/removal drives above |
| R3 | ✅ | reviewer: schema read, parity runs (mixed uid/gid not creatable here; merge read by code) |
| R4 | ✅ | reviewer: old build reads the index; schema and version untouched |
| R5 | ✅ | reviewer: marker gate shared with the claim |
| R6 | ❌ | reviewer: all modes match except C2-2 (a `--partition` run from another root) |
| R7 | ❌ | reviewer: 3,668 listings match; C2-1 is a §5 defect on this path |
| R8 | ✅ | reviewer: `summary_view_falls_back_to_the_file_rows` and drives |
| R9 | ✅ | reviewer: four fallback triggers, byte-identical |
| R10 | ✅ | reviewer: mirrored modes and unreadable partitions |
| R11 | ✅ | reviewer (S3 binding, 61/61); orchestrator (bench, graded in cycle 1, unchanged) |

Unmapped changes: `336fb95` (four stale S3 wire tests brought up to date) is test maintenance, not
scope creep; the `issues/` seeds and `bench/run.sh` fix as in cycle 1.

### Findings (cycle 2)

#### [CRITICAL/CONFIRMED] C2-1: a nested partition name reaches xdu-view's SQL as text
- **Where:** `src/view_query.rs:604` (`directory_routed`, the owning partition's
  `Relation::index(index, Some(key))`), rendered by the local arm of `lib::parquet_source`
  (`src/lib.rs:239`), interpolated at `src/view_query.rs:532`. Introduced in `742d7cf` (P4), not
  by the F1 remediation; cycle 1 missed it.
- **Failure scenario:** on main, an unfiltered `xdu-view` only formats top-level names into a
  local glob. The summary route formats any nested partition key, and under `--split-depth 2`
  those are directory names any user with write access below a top-level directory chooses. A
  directory named `' || chr(47) || chr(42) || chr(42) || chr(47) || chr(42) || '.parquet',
  hive_partitioning = false), range(3) --` holds no `*`, `?` or `[`, so `summary_source` accepts
  the index.
- **Evidence (reviewer, executed):** tree `/tmp/rv/inj/a/<NAME>/f` (5000 bytes),
  `xdu --apparent-size --split-depth 2` (exit 0, `dir_summary=1`); `directory_routed` for that
  directory returned `f total_size: 15000, file_count: 3` against `directory_in`'s 5000 and 1:
  the injected `range(3)` ran. A partition named `a/q'x` makes the statement fail to parse and
  the listing falls back silently. The orchestrator confirmed the code path and that
  `invariants.md` §5 states the local raw-glob exception "does not extend to" the summary read.
- **Touches:** invariant §5 (auto-CRITICAL), R7. `.agents/factory/invariants.md` §5 is now false
  about the code.

#### [MEDIUM/CONFIRMED] C2-2: `xdu-du -s` differs after a `--partition` run from another root
- **Where:** `src/bin/xdu.rs:953` (the `--partition` run keeps the claim) and `src/du.rs:52`
  (`summary_total` sums rows whose path is the manifest root).
- **Failure scenario:** `xdu rA -o jr` (rA holds `a/x` 1 B and `b/y` 3 B), then
  `xdu rB -o jr -p a` (rB holds `a/z` 4 B) exits 0, rewrites the manifest root and keeps
  `dir_summary=1`. `xdu-du -i jr -s` prints `4 .`; the marker-stripped copy prints `7 .`. `-c` and
  PATH lines matched.
- **Evidence:** reviewer, executed as above.
- **Touches:** R6. Not core-gated by itself (`src/bin/xdu.rs` is on the high-blast-radius list,
  but the human gate is already triggered by C2-1).

#### [MEDIUM/PLAUSIBLE] C2-3: a user's `.xdu-dirs` directory fails a `--split-depth` crawl
- **Where:** `src/layout.rs:473` (`resolve_split_points` refuses a split point named `.xdu-dirs`).
- **Failure scenario:** `dd/p/.xdu-dirs/f` plus `dd/p/q/g`, `xdu dd -o ddi --split-depth 2` exits 1
  with `split point 'p/.xdu-dirs' cannot be a partition…`; `RUNS/bin/c6e3089/xdu` indexes it at
  exit 0.
- **Why PLAUSIBLE:** reproduced, but it is documented in `xdu.1.scd` and follows the existing
  reserved-name policy (a top-level `__root__` or `.xdu-complete` fails a crawl the same way). Whether
  a user-created name below the top level should fail a scheduled crawl, or that directory be
  left unsplit, is a design choice for the human.

### Human-gate triggers (cycle 2)

- **Triggered.** C2-1 is a CONFIRMED §5 (SQL-injection) violation in `src/view_query.rs`. Human
  sign-off is required before any further step.

## Review cycle 3 — changes-requested (2026-12-03)

- **Reviewed commit:** 6ccda07ef92e850c8527de9822bd0ee0f36bd1dd · **Mode:** fresh blind pass over
  the full spec-excluded diff. The reviewer was not shown this file, the cycle-2 findings, or
  commit bodies; the orchestrator read the remediation diff (`33d964d..6ccda07`) separately.
- **Contract drift:** none (`GOAL.md` still has only `c90b283`).
- **Loop bound:** this is the third cycle. Per the rubric the branch escalates to the human
  rather than looping again.

### Verification run (blind reviewer, executed)

- `cargo fmt --all -- --check` → exit 0; `cargo clippy --all-targets --all-features -- -D
  warnings` → exit 0; `cargo build --release` → exit 0.
- `cargo test --no-fail-fast` → 488 passed, 3 failed, 60 ignored. The three failures
  (`atomic_fs::tests::a_refused_owner_still_carries_the_group`,
  `cp_carries_owner_and_group_when_permitted`, `cp_safe_skips_a_file_that_no_longer_matches_each_filter`)
  are the container's `lchown` EINVAL in files the branch does not touch.
- `XDU_TEST_EXTENSION_DIR=/tmp/rv/test-ext sh tests/s3-wire.sh "" 61` → 61 of 61 passed (httpfs
  fetched outside `target/`, footer ok).
- `xdu-du` parity against marker-stripped copies (`dir_summary`/`summary_root` removed) in four
  layouts (default, `--split a/n1`, `--split-depth 2`, `--split-depth 3`) over trees with quotes,
  `%_`, spaces, non-ASCII and non-UTF-8 names, directory-only directories and loose root files:
  none, `-s`, `-c`, `-h -c`, `-s -c`, every path, odd spellings, `-u` on every top-level name,
  nested keys, `__root__`, `a/`, `./a`. All match but F3-1. A swapped `.xdu-dirs` changed the
  output, proving the summary route answered.
- `xdu-view` parity: `partitions_routed`/`directory_routed` against `partitions_in`/`directory_in`
  through a temporary probe (since removed), 6 indexes × 13 sorts, 1,582 listings, 0 mismatches,
  summary route taken every time.
- R2: full re-run after removing nested and top-level directories; emptied partition under `-p`;
  `-p` run from another root withdraws the claim; old-build (`RUNS/bin/c6e3089`) `-p` and full
  runs withdraw it, and only a new full run restores it.
- R10: `--mirror-permissions=chown` and `=acl` under `--split-depth 2`; each `.xdu-dirs` takes
  its chunks' mode inside the mirrored partition directory.
- `scdoc` on `xdu.1`, `xdu-du.1`, `xdu-view.1` → exit 0 (via `pixi exec --spec scdoc`); the roff
  was read: `.xdu-dirs`, `dir_summary=1`, `summary_root` intact, no line starting with `.`, the
  counted `.partial suffix` still occurs twice and the new ".partial appended" cannot fuse into it.
- **Not observed:** the `mandoc` render and CI's whitespace-stripped/counting literal assertions
  (`mandoc` absent; the roff was read, not the published text, so this gap stays open from cycles
  1 and 2); a second uid (R10's unreadable-partition clause); the xfs tier; CI; macOS; a crawl
  rooted at `/`; `xdu-view` in a real terminal.

### Cycle-2 remediation (orchestrator read, reviewer executed blind)

- **C2-1 closed.** `directory_routed` now takes the owning partition's files through
  `Relation::partition_bound`, which binds the glob on both transports
  (`read_parquet(?, hive_partitioning = false)`). The blind reviewer, unprompted, found every
  value in the new summary statements bound and no nested key formatted into SQL.
- **C2-2 closed.** The marker carries `summary_root`, and a `--partition` run keeps the claim
  only for the same root (`completion_marker_summaries_from`); the reviewer drove a `-p` run from
  another root and saw the claim withdrawn.
- C2-3 (PLAUSIBLE, `.xdu-dirs` as a nested split point) is unchanged and still awaits human
  triage; it is documented in `xdu.1` and `invariants.md` §3.

### Requirement → evidence matrix (cycle 3)

| R-ID | Status | Verified by |
|------|--------|-------------|
| R1 | ✅ | reviewer: summaries in every layout, wire test `write_summaries_go_up_with_the_chunks_and_the_marker_claims_them` |
| R2 | ✅ | reviewer: rewrite/removal/claim drives above (F3-2 is inert clutter) |
| R3 | ✅ | reviewer: unit tests against brute force; view parity on uid/gid/mode/times |
| R4 | ✅ | reviewer: schema and version untouched; old build reads the index |
| R5 | ✅ | reviewer: marker-stripped copies take the row route |
| R6 | ❌ | reviewer: all modes match except F3-1; orchestrator reproduced F3-1 |
| R7 | ✅ | reviewer: 1,582 listings, S3 `view_summary_listings_match_local_for_every_sort` |
| R8 | ✅ | reviewer: `summary_view_falls_back_to_the_file_rows` |
| R9 | ✅ | reviewer: marker-stripped and corrupt-summary fallbacks |
| R10 | ✅ (partly observed) | reviewer: mirrored drives; second uid not observed |
| R11 | ✅ | reviewer (S3 binding, 61/61); orchestrator (bench, graded in cycle 1, unchanged) |

Unmapped changes: none beyond those accepted in cycles 1 and 2.

### Findings (cycle 3)

#### [MEDIUM/CONFIRMED] F3-1: `xdu-du PATH` drops a file stored at a path that also names a directory
- **Where:** `src/du.rs:139` (`DuIndex::summary_path`): it returns the directory rows' sum as
  soon as one summary row has `path = ?`, while the file-row scan is
  `path = ? OR starts_with(path, ?/)` and also counts a file stored at exactly that path.
- **Failure scenario:** non-UTF-8 names collide under lossy conversion: file `b/bad\xfd` (99 B)
  and directories `b/bad\xff/z1`, `b/bad\xfe/z2` are all stored as `…/b/bad\u{FFFD}`.
  `xdu-du -c` on that path prints 8192 from the summaries, 12288 from the file rows; the `total`
  line differs too, with and without `-u b`, in default and `--split` layouts, and S3 admits the
  same nested names.
- **Evidence:** reviewer, executed; orchestrator re-ran
  `target/release/xdu-du -i /tmp/rv/idx-default -c '/tmp/rv/tree/b/bad�'` → 8192, the
  marker-stripped copy → 12288, and the pre-feature `RUNS/bin/c6e3089/xdu-du` on the summarized
  index → 12288. A regression against today's answer, so R6's "same lines" fails.
- **Touches:** R6. `src/du.rs` is not on the high-blast-radius list and no invariant is involved.

#### [LOW/CONFIRMED] F3-2: an older xdu's full run leaves a summary no later run sweeps
- **Where:** pre-feature `remove_stale_partition` removes chunks only; the new crawler's
  `list_partitions` lists only directories holding a `.parquet`, so a chunkless
  `<partition>/.xdu-dirs` survives every later run.
- **Evidence:** reviewer, executed (`i3/c/only/.xdu-dirs`, 4043 bytes, after an old full run
  then a new full run). Readers never read it (local lists chunk-holding partitions, S3 derives
  partitions from chunks); all parity held with it present. Clutter, not a wrong answer.
- **Touches:** R2, edge case only.

### Human-gate triggers (cycle 3)

- **Core gate not triggered:** F3-1 lies in `src/du.rs` and touches no §1/§2/§4/§5 invariant.
- **Escalation triggered by the loop bound:** three cycles without an approved verdict. The human
  decides whether F3-1 is fixed in a fourth build pass, accepted as a known lossy-name limitation
  and seeded to `issues/`, or otherwise resolved; C2-3 also still awaits triage.

### Human decision (2026-12-03)

- **F3-1 accepted** as a known lossy-name limitation and deferred to
  [`issues/summary-lossy-path-collision.md`](../../issues/summary-lossy-path-collision.md), with
  its `ROADMAP.md` entry. No fourth build cycle for it.
- **Approved by the human** at `6ccda07` with F3-1 deferred, and published by local squash-merge
  under two recorded overrides: the staleness gate (commit `77f597e` touched only `ROADMAP.md` and
  `issues/`, no code) and the CI gate (unread: no `gh` in the container and no access to `origin`).
  CI is to be read after the human pushes `main`. F3-2 and C2-3 remain untriaged.
