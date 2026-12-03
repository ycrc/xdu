# 01 — Writer side of the directory summary

Read-only research on `feature/directory-summary` at `c90b283`. Line numbers are against that
commit.

## How a partition is produced today

- **Work items.** `crawl::build_split_work_queue` (`src/crawl.rs:1019`) turns split points into
  one `WorkItem` per partition, sorted, with `__root__` first. `__root__` is `max_depth(1)` when
  every top-level directory is a split point, else unbounded (`crawl.rs:1103-1114`). The reserved
  name check (`crawl.rs:1035-1057`) compares **top-level entries only** against
  `RESERVED_INDEX_NAMES` (`src/lib.rs:73`: `__root__`, `.xdu-complete`, `_xdu.json`).
- **Walk.** Each driver thread (`src/bin/xdu.rs:206-316`) builds a jwalk walker on the shared
  pool; `process_read_dir` lstat's files on the pool and drops split points below the item
  (`SplitSkip`, `crawl.rs:903`) and snapshot dirs. So partition `projects` holds the files under
  `projects/` **minus** the `projects/big` subtree, and the recursive totals of `projects` (and of
  the crawl root) span several partitions. No partition owns a directory exclusively.
- **Buffer.** The driver calls `PartitionBuffer::add(&path_str, …)` (`xdu.rs:469`,
  `crawl.rs:1215`) with the *lossy* stored path; `flush` (`crawl.rs:1245`) encodes a chunk into a
  `Vec<u8>` and calls `sink.put_chunk`; after the walk `buffer.flush()` + `buffer.finalize()`
  (`xdu.rs:554-555`) call `sink.finalize_partition(partition, chunk_counter)` (`crawl.rs:1278`).
- **`IndexSink`** (`crawl.rs:123-159`): `preflight`, `check_top_level`, `clear_marker`,
  `put_chunk`, `finalize_partition`, `write_marker`, `access_notes`, `marker_location`.
- **`LocalSink`**: `put_chunk` (`crawl.rs:698`) creates the partition dir (mirrored:
  `prepare_partition_dir`, `crawl.rs:484`), writes `NNNNNN.parquet.partial`, then
  `apply_file_access`. `finalize_partition` (`crawl.rs:719-750`) renames 0..count and prunes
  higher ids up to the first gap. A zero-file partition calls it with `count = 0`, which prunes
  every old chunk and leaves a directory that `list_partitions` no longer counts.
- **`S3Sink`** (`src/s3.rs:1294`): `put_chunk` is one PUT at the final key (`s3.rs:1590`);
  `finalize_partition` LISTs the partition (`chunk_ids`, `s3.rs:1396`) and DELETEs every id
  `>= count` past gaps (`s3.rs:1600`). S3 is flat-only and has **no stale-partition sweep**.
- **After the crawl** (`xdu.rs:966-991`): only a full local run calls `remove_stale_partition`
  (`crawl.rs:777`) for keys in `list_partitions` (dirs holding a `*.parquet`, `layout.rs:612`,
  `691-711`) that are no longer split points. It deletes only `is_chunk_file` names
  (`crawl.rs:764`) and then `rmdir`s upward while directories are empty. Then the manifest
  (`xdu.rs:993-1006`, `apply_file_access` on it), then the marker last (`xdu.rs:1074`). The marker
  is cleared before any write (`xdu.rs:133`), so every intermediate state is unattested.
- **`--partition`** runs only the named items; other partitions keep their chunks; the marker is
  rewritten from this run's stats (known limitation, `xdu.rs:1060-1065`).

## Measured scale (this repo's real indexes)

`xdu-query -u P -s 'count(),distinct(dir)' --approx` on
`XDU_Indexes/project_snap_GMT-2026.11.13-06.32.02_15984510`:

| partition | files | directories holding files |
|---|---|---|
| support | 22,104,530 | 2,472,966 |
| zhao | 19,115,785 | 2,113,693 |
| gerstein | 17,381,179 | 1,678,340 |

About 9 files per directory. `xdu.rs:275` records a 192M-file GPFS partition, so ~20M directories
in one partition is plausible. Ancestors holding only subdirectories add a little to these counts.

## Computing the summary: recommendation

**Recommended: (a) in Rust, as rows stream through `PartitionBuffer::add`, but as a depth-first
stack, not a whole-partition HashMap.** jwalk 0.8.1 yields entries "in strict depth first order"
(`jwalk-0.8.1/src/lib.rs:105-113`), so a subtree's files arrive contiguously. Keep a stack of open
directory frames keyed by the stored path's parent (`path_str[..rfind('/')]`): on each row, pop
and emit frames that are not ancestors of the row's directory (folding each into its parent frame),
push the missing components, and update the top frame. Memory is O(depth) accumulators plus the
emitted rows; CPU is one string compare and eleven integer updates per file, in the driver thread,
beside a `stat` that dominates. Nothing touches the rayon pool or the `thread::scope` model
(invariant 7). Put the type (`DirRollup`) in `crawl.rs` beside `PartitionBuffer` so unit tests
reach it (invariant 11).

Two properties make it safe:

- **Rows are partial aggregates, merged by key.** Every column is mergeable (sum, count, max, min,
  min/max of uid and gid). If DFS order ever broke, a directory would be emitted twice and still
  merge to the right answer. The same merge handles two lossy-equal directory names, which the
  file-row scan also groups together, since the key is the stored lossy string.
- **Each partition emits rows for every ancestor up to the crawl root** (canonicalized,
  `xdu.rs:782-784`), not only from its walk root down. Then a directory's value is
  `GROUP BY dir` over the rows of every partition, and `projects` = rows from partition `projects`
  + the `projects` row carried by `projects/big`. Flat layout: one extra row per partition (the
  crawl root). `__root__` at depth 1: one row. Decide the crawl root `/` edge case explicitly.

Suggested columns: `dir` (Utf8), `files`, `bytes`, `max_atime`, `max_mtime`, `max_ctime`,
`min_atime`, `min_uid`, `max_uid`, `min_gid`, `max_gid`, `min_mode` (all non-null Int64). Store
min and max of uid/gid rather than the collapsed `-1`, so cross-partition merges reproduce
`CASE WHEN MIN(uid) = MAX(uid)` (`src/view_query.rs:97-102`) exactly. Direct (non-recursive)
counts are optional and cheap to add now.

Emitted rows go into Arrow builders flushed as row groups into one `ArrowWriter` over a `Vec<u8>`,
so only the encoded bytes accumulate. Estimate ~40-100 B/row encoded: ~100-250 MB for
`support`'s 2.5M directories, and several hundred MB to ~2 GB for a 20M-directory partition, per
concurrently finishing driver. Measure RSS with `bench/` (R11). If it is too large, write the
local summary straight to its `.partial` file and use object_store `put_multipart` for S3 (the
object becomes visible only on completion), with no format change.

**Rejected: whole-partition HashMap.** ~200 B per directory (path String + 12 values + table
overhead) is ~0.5 GB for `support` and ~4 GB for 20M directories, multiplied by `--jobs`.

**Rejected: (b) post-pass over the finished chunks.** It re-reads every byte just written. With
DuckDB, expanding each file to its ~10 ancestors is a GROUP BY over ~220M rows for `support`. Each
connection takes 80% of the cgroup memory by default (`engine.rs`), and several drivers can run it
at once. Its threads compete with the walker pool. Over S3 it would need `httpfs` in the crawler,
which today needs no extension, or a re-download of every chunk. The `parquet`/`arrow` crates
avoid DuckDB but not the re-read. The seed (`issues/directory-summary.md` "Build") proposed this;
the stack is cheaper on every axis.

## Publishing and removal

- Add a sink method, e.g. `put_summary(partition, Option<Vec<u8>>)`, called by
  `PartitionBuffer::finalize` **after** `finalize_partition`. Then a visible summary always sits
  beside final chunks. `None` (zero files) removes it.
- **Local:** write `<dir>/<SUMMARY>.partial`, call `self.apply_file_access` exactly as
  `put_chunk` does (`crawl.rs:470`, `520`: file mode from the run's `Access`, and 0:0 under root),
  then `fs::rename` within the directory. The directory's mirrored access gates it as it gates
  chunks (R10). `None`: `remove_file`, tolerating `NotFound`, which also covers a partition dir
  that was never created.
- **S3:** one PUT at `<prefix>/<partition>/<SUMMARY>`; `None` is a DELETE tolerating `NotFound`.
  Both ends are covered by the marker being absent during the run (`s3.rs:1581`).
- **`remove_stale_partition`** must also delete the summary and its `.partial`. Otherwise the
  directory never empties and a stale summary survives with no chunks beside it. It already leaves
  a crashed `NNNNNN.parquet.partial` behind, which is a pre-existing gap.
- **Orphans.** `list_partitions` only knows directories holding `*.parquet`. A summary in a
  directory without chunks is invisible to the sweep: an older xdu pruning a partition to zero, or
  an older xdu's `remove_stale_partition`. Either readers bind summaries to listed partitions,
  never a free `**/<SUMMARY>` glob, or a full run also sweeps summaries in chunkless directories.
  Flag for the reader researcher.
- **`--partition`** rewrites only the selected partitions' summaries, which is correct for them.
  See the marker section for the cross-version hazard.

## Name and collision

A nested partition's directory sits inside its parent partition's directory
(`layout.rs:5-9`), so a split point at depth >= 2 named like a partition-level file collides with
it. `RESERVED_INDEX_NAMES` and its guard cover the index root only. The same collision **already
exists for chunks**: a split point `projects/000000.parquet` would make the directory
`<index>/projects/000000.parquet/` where partition `projects` writes chunk 0, and nothing guards
it.

Proposal:

- Name the summary `_xdu-dirs`: Parquet inside, no `.parquet` suffix, so `index_glob_tail`
  (`lib.rs:175`), `list_partitions`' extension test and `chunk_id` never match it. It survives as
  an S3 key segment. The underscore prefix follows `_xdu.json`.
- Add `RESERVED_PARTITION_FILE_NAMES` plus a predicate `is_partition_file_name(name)` covering
  `_xdu-dirs`, `_xdu-dirs.partial` and the chunk final/partial patterns.
- In `build_split_work_queue`, refuse unconditionally any split point at depth >= 2 whose last
  component matches, as the root check does. Iterate the list so the rule holds by construction.

A dotfile such as `.xdu-dirs` also works for the writer, but whether DuckDB's glob or
`read_parquet` treats dot-names specially is open for the reader researcher. `ls` hiding it is a
minor cost.

## Marker key

Readers parse the marker as `key=value` and take the first matching key, ignoring unknown keys
(`completion_marker_errors` `lib.rs:94`, `completion_marker_format` `lib.rs:159`, `MarkerFields`
`src/inspect.rs:255`). Appending `dir_summary=1` in `completion_marker_contents_for`
(`crawl.rs:89-105`) is invisible to older readers and needs no format bump.

**Hazard: a mixed-version `--partition` run.** An older xdu `--partition` run rewrites a
partition's chunks, leaves its now-stale summary, and writes a marker without the key. That part
is safe. A later new-xdu `--partition` run on a *different* partition would then write
`dir_summary=1`, re-attesting the stale summary. The same applies to a new `--partition` run over
an index built before this feature, whose other partitions have no summaries; that case is benign
only if readers fall back per partition (R9).

Recommended rule: write `dir_summary=1` only on a full run, or on a `--partition` run whose
**previous** marker, read before `clear_marker`, already carried it. This needs a
`previous_marker()` read on the sink. Local: `lib::read_completion_marker`. S3:
`read_completion_marker_s3` goes through DuckDB/httpfs, so `S3Sink` would need its own
size-capped GET.

A stronger option: also bind each summary to its chunks by recording the chunk count, rows and
bytes in the Parquet key-value metadata, for readers or `xdu-inspect` to check against chunk
footers.

## Open risks

1. Summary RSS on the largest partitions with `--jobs` drivers finishing together. Measure
   before choosing between in-memory and streamed output.
2. Driver-thread CPU added per file. The driver is the serial consumer; bench the
   `flat-wide`/`deep-narrow` shapes (R11).
3. The DFS-order assumption. A violation is size-only because of key-merge, but test with a
   shuffled feed.
4. Orphaned and stale summaries from older xdu runs (sweep or reader binding, marker chaining
   above).
5. The new split-point guard can reject a tree that indexes today, if a directory is named like a
   chunk or summary. That is a user-visible refusal; document it in `doc/xdu.1.scd`.
6. Lossy paths and a crawl root of `/` in the ancestor walk.
