---
status: shaped on feature/directory-summary (2026-12-02) — see spec/directory-summary/GOAL.md
kind: feature
appetite: big
---

# Directory summary: per-directory rollups written with the index

> **Pre-shaped candidate, not a contract.** `/xdu-feature` promotes this into `spec/{slug}/GOAL.md`,
> where appetite, non-goals and the R-IDs get negotiated. Do not copy it verbatim.

## Problem

The index holds one row per regular file and nothing about directories. Every directory total is
computed at query time by scanning the file rows below it: `xdu-du PATH` sums `size` over every
row whose path starts with the prefix, and each `xdu-view` listing groups the file rows of its
scope by child directory. The cost of an unfiltered answer is therefore proportional to the files
below the directory asked about, not to the directories shown.

On the project snapshot index (948,604,304 files in 1,001 partitions,
`XDU_Indexes/project_snap_GMT-2026.11.13-06.32.02_15984510`), `xdu-du` on one user's directory
took 2 s when scoped with `-u support` and reads all 1,001 partitions without it, and an
`xdu-view --compare` of two such indexes took 227 s. The views an operator opens first, the top
of a large tree with no filter set, are the ones that read the most rows.

Directories themselves are also invisible: an empty directory, and a directory's own owner, group
and mode, appear nowhere in the index.

## Why it was deferred

Raised in conversation on 2026-12-01 while explaining why `xdu-du` printed 0 for a live path
against a snapshot index; it is pre-existing behaviour, by design since the first index format,
and not a defect. It adds a second artifact to every partition, a new write step to both sinks,
and a reader path that must agree with the scan it replaces, so it wants its own cycle.

## Outcome / vision

Each partition carries a small table with one row per directory in it: direct and recursive file
counts and byte totals, and the newest mtime and oldest atime below it. Unfiltered directory
questions read that table; filtered ones scan the file rows as today; both give the same numbers.

**Schema (draft).** `path`, `files`, `bytes` (regular files directly in the directory),
`files_total`, `bytes_total` (everything below it), `newest_mtime`, `oldest_atime`. The
directory's own `uid`, `gid` and `mode` are a possible later addition, and need the walker to
report directories, which it does not today. Trees like project average tens of files per
directory, so the table is one to two orders of magnitude smaller than the file rows.

**Location.** A Parquet file needs one schema across every file a query reads, so the summary
cannot share the chunks' files, and it cannot end in `.parquet`: every reader globs
`<index>/**/*.parquet` or `<partition>/**/*.parquet` (`lib::index_glob_tail`), which would read
the summary as chunks and fail on the columns. A per-partition file such as
`<partition>/_dirs.xdusum`, Parquet inside and read by DuckDB by name, keeps the glob, the chunk
schema and `INDEX_FORMAT_VERSION` unchanged, so older readers never see it. Keeping it inside the
partition directory also keeps it under that directory's mirrored access
(`--mirror-permissions`); one index-wide summary file would publish every private partition's
directory names and sizes to anyone who can read the index root.

**Build.** After a partition's chunks are final and before the marker: DuckDB reads that
partition's file rows and groups them by parent directory for the direct totals, then Rust adds
them up the tree for the recursive ones, creating every ancestor, so a directory holding only
subdirectories still gets a row. This adds no work to the walker's hot path, at the cost of one
read of each partition after it is written. Directories above a nested split point (`projects`
above `projects/big`) take their totals at query time from the top rows of the partitions below,
a handful of rows.

**Maintenance.** A summary is rewritten whenever its partition is, through the same `.partial`
and rename as a chunk (`LocalSink::finalize_partition`) or one PUT (`S3Sink`), and removed with
its partition (`remove_stale_partition`). The completion marker is still written last and gains a
key such as `dir_summary=1`; a reader uses summaries only in an index whose marker is complete and
says they exist, and falls back to the scan otherwise, so an index built before this feature, or
a crash between chunks and summary, costs speed and never correctness.

**Readers.** `xdu-du PATH` becomes a lookup of one row. `xdu-view` with no filter set lists a
directory's children from the summary. Any filter (`-p`, sizes, ages, owners) answers from the
file rows, because the totals were computed over every file. An unfiltered `--compare` could
join two summaries for its directory deltas, leaving the file-row join to the file level.

## Sketch of the acceptance criteria

- **R1** — WHEN `xdu` finishes a partition, the sink SHALL publish that partition's directory
  summary atomically before the completion marker is written.
- **R2** — WHEN a summary exists, `xdu-du PATH` and an unfiltered `xdu-view` listing SHALL report
  the same counts and sizes as the scan of the file rows over the same scope.
- **R3** — WHEN any row filter is set, the readers SHALL answer from the file rows.
- **R4** — WHEN the marker is absent, incomplete, or does not record summaries, the readers SHALL
  answer from the file rows.
- **R5** — WHILE an index is mirrored, a partition's summary SHALL carry no wider access than its
  partition directory.
- **R6** — The readers' chunk glob SHALL NOT match a summary file.

## Notes

- Related: [`chunk-clustering-and-row-groups.md`](chunk-clustering-and-row-groups.md) (the
  filtered path this does not help), [`xdu-repack.md`](xdu-repack.md) (a rewrite of a partition's
  chunks must rewrite its summary), [`marker-scoped-run-attestation.md`](marker-scoped-run-attestation.md)
  (a `--partition` run's marker speaks for summaries it did not rewrite),
  [`shared-index-api-contract.md`](shared-index-api-contract.md) (prefix rollups are one of its
  operations).
- Open: whether summaries are always written or opt-in; whether recursive totals are stored or
  derived from direct totals at query time (smaller files, costlier reads); how `xdu-inspect`
  reports a partition whose summary is missing or older than its chunks.
- Found by: conversation, 2026-12-01.
