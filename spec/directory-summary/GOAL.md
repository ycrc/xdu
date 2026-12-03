# GOAL — Directory summary: per-directory rollups written with the index

> **Origin spec.** The *what* and *why* — the locked contract `xdu-review` grades against.
> The *how* lives in [`PLAN.md`](PLAN.md) and [`TECH.md`](TECH.md) (written by `xdu-plan`).
> Keep this at the right altitude: solved and bounded, but not over-specified — leave design
> freedom for the plan. Edit requirements here; do **not** silently drift them during build.

- **slug:** directory-summary
- **kind:** feature
- **appetite:** big

## Problem

The index holds one row per regular file and nothing about directories, so every directory total
is computed at query time from the file rows below it. `xdu-du PATH` sums `size` over every row
whose path starts with the prefix (`src/bin/xdu-du.rs`), and every `xdu-view` listing groups the
file rows of its scope by child directory, aggregating size, count, the latest atime, mtime and
ctime, a common uid and gid, and the least mode (`src/view_query.rs:97-102`). The cost of an
unfiltered answer is proportional to the files below the directory asked about, not to the
directories shown, so the views an operator opens first, the top of a large tree with no filter
set, read the most rows.

On the project snapshot index (948,604,304 files in 1,001 partitions,
`XDU_Indexes/project_snap_GMT-2026.11.13-06.32.02_15984510`), `xdu-du` on one user's directory
took 2 s scoped with `-u support` and reads all 1,001 partitions without it. This is pre-existing
behaviour, by design since the first index format, not a defect.

## Outcome / vision

Every partition carries a small table with one row per directory in it, written by the crawler
beside the chunks and rewritten with them, local or in S3, with no flag. `xdu-du` and an unfiltered
`xdu-view` read that table instead of scanning the file rows below a directory, and print exactly
what the scan would. A filtered question, an index built before this feature, or an index whose
summaries cannot be trusted answers from the file rows as today. The chunk schema and the index
format version do not change, so an older xdu reads a summarized index exactly as before.

The table carries enough for the deferred readers too (the newest atime, mtime and ctime that
`xdu-report cold --time` judges by, and the oldest atime), so the follow-ups need no second format
change.

## Acceptance criteria (the contract)

- **R1** — WHEN `xdu` finishes writing a partition, into a local directory or an `s3://` prefix,
  the sink SHALL publish that partition's directory summary, a reader never seeing a partial one,
  before the completion marker is written, with no flag required.
- **R2** — WHEN a later run, full or `--partition`, rewrites or removes a partition, its summary
  SHALL be rewritten or removed with it, so a summary never describes rows other than its
  partition's current chunks.
- **R3** — The summary SHALL hold, per directory, its file count and byte total over everything
  below it, the newest atime, mtime and ctime and the oldest atime below it, and the values
  `xdu-view` shows for a directory row (common uid and gid, least mode), including directories
  that hold only subdirectories.
- **R4** — The readers' chunk glob SHALL NOT match a summary file, and `get_schema()` and
  `INDEX_FORMAT_VERSION` SHALL be unchanged.
- **R5** — The completion marker SHALL record that summaries were written; a reader SHALL use
  summaries only from an index whose marker passes its gates and records them.
- **R6** — WHEN `xdu-du` runs with PATH arguments or with none, with or without `-u`, on an index
  whose summaries it may use, it SHALL answer from the summaries and print the same lines the
  file-row scan prints, on a local and on an `s3://` index.
- **R7** — WHEN `xdu-view` shows a directory listing or the tree view with no row filter set, the
  directory entries' sizes, counts, times and owner, group and mode columns, and every sort over
  them, SHALL come from the summaries and match what the file-row scan shows, on a local and on an
  `s3://` index.
- **R8** — IF a row filter is set (`-p`, size, age, owner or mode filters), THEN the readers SHALL
  answer from the file rows.
- **R9** — IF an index has no summaries, its marker does not record them, or a partition's summary
  is missing or unreadable, THEN the readers SHALL answer from the file rows with the same result
  as today.
- **R10** — WHILE an index is mirrored (`--mirror-permissions`), a partition's summary SHALL carry
  no wider access than its partition directory, and no summary SHALL expose a partition's
  directory names to a reader who cannot open that partition.
- **R11** — Reading summaries over S3 SHALL follow the S3 readers' rules of invariant 5 (the URL a
  bound parameter, the one trust source, the bound secret), held by S3 wire-tier tests, and the
  added crawl cost of writing summaries SHALL be measured with `bench/` and reported.

## Non-goals (no-gos)

- `xdu-report cold`, `xdu-diff`'s per-directory mode, `xdu-view --compare` deltas, and
  `xdu-inspect` byte totals reading summaries; follow-ups once this lands. `cold` would choose
  directories from summaries and still read each chosen directory's largest owner from file rows;
  `xdu-diff` and `--compare` would take size deltas only, since status counts need the file join.
- `xdu-query`, including `--group-by dir(N)`; routing its general grammar to two sources is out of
  scope.
- `xdu-find`, `xdu-rm`, `xdu-cp`, `xdu-mv`, and `xdu-report ext`, `owner` and `age`, which answer
  about files or non-directory keys and gain nothing.
- Answering any filtered question from summaries.
- The file entries of an `xdu-view` listing: the files directly in a directory still come from file
  rows; only the directory entries' aggregates move to summaries.
- Empty directories and a directory's own owner, group and mode, which need the walker to report
  directories.
- Any change to the chunk schema, the chunk files, or the index format version.

## Clarifications

- **Q:** Which readers does the first version cover? — **A:** the writer, `xdu-du`, and `xdu-view`'s
  unfiltered listings, tree view and sorts; `cold`, `xdu-diff`, `--compare` and `xdu-inspect` are
  follow-ups (resolved 2026-12-02).
- **Q:** Always written, or behind a crawl flag? — **A:** always written; readers fall back to file
  rows on an index without them (resolved 2026-12-02).
- **Q:** Does an `s3://` crawl write summaries in this cycle? — **A:** yes, local and S3, with the
  S3 readers using them (resolved 2026-12-02).

## Related materials

- Seed: [`issues/directory-summary.md`](../../issues/directory-summary.md)
- `src/lib.rs` `index_glob_tail` (the readers' `**/*.parquet` glob); `src/crawl.rs`
  `LocalSink::finalize_partition`, `remove_stale_partition`; `src/s3.rs` `S3Sink`;
  `src/view_query.rs` (directory rows); `src/bin/xdu-du.rs`.
- Related seeds: [`chunk-clustering-and-row-groups.md`](../../issues/chunk-clustering-and-row-groups.md),
  [`xdu-repack.md`](../../issues/xdu-repack.md) (a repack must rewrite summaries),
  [`marker-scoped-run-attestation.md`](../../issues/marker-scoped-run-attestation.md).
