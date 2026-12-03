# 03 — Summary file format, name, and the consumers that would see it

Measured 2026-12-02 with DuckDB **1.4.4** (the Python wheel, the bundled engine's version) against
a scratch tree in `/tmp`, and against a 500,000-row sample of the read-only
`XDU_Indexes/bench_new_batista_15673206`. The S3 claims are reasoned, not measured.

## 1. Name: `.xdu-dirs`, published from `.xdu-dirs.partial`

DuckDB's local glob **matches dotfiles and descends dot-directories**, for `*` and `**` alike.
Scratch index holding chunks, `alice/.hidden.parquet`, `.dotdir/000000.parquet`,
`alice/.xdu-dirs`, `alice/_dirs.xdusum`, `alice/_dirs.parquet.sum`, `alice/x.parquet.partial`:

| glob | matched |
|---|---|
| `**/*.parquet` | both chunks, `.dotdir/000000.parquet`, **`alice/.hidden.parquet`** |
| `**/.xdu-dirs` | `alice/.xdu-dirs`, `projects/big/.xdu-dirs` (nested partition included) |
| `*/.xdu-dirs` | `alice/.xdu-dirs` only |
| `**/_dirs.xdusum` | `alice/_dirs.xdusum` |

So a leading dot hides nothing from DuckDB: the **only** property that keeps a summary out of the
chunk glob is that its name does not end in `.parquet`. `_dirs.parquet.sum`, `.xdu-dirs` and
`*.partial` are all safe; `.dirs.parquet` or `_dirs.parquet` are not. `read_parquet` reads a file
by content, whatever its name (`read_parquet('…/alice/.xdu-dirs')` returned its row).

Recommend **`.xdu-dirs`**: it follows the `.xdu-complete` convention, has no `Path::extension`
(so every `extension == "parquet"` test in the tree ignores it), and Spark and pyarrow datasets
skip `.`-prefixed files by default, so a third-party reader pointed at the index also ignores it.
Stage it as `.xdu-dirs.partial` locally, `fs::rename` in `finalize_partition`; over S3, one PUT at
the final key, as chunks do.

Two DuckDB behaviours the reader design must respect:

- `read_parquet` over an **explicit list** with one missing file fails the whole statement (`IO
  Error: No files found that match the pattern …/nobody/.xdu-dirs`). Per-partition fallback (R9)
  therefore wants a glob (absent files are simply not returned) plus `filename = true` to learn
  which partitions answered, or a per-file existence check before listing.
- A glob silently skips a directory the process cannot open, as for chunks. With a summary inside
  its partition directory and the directory's access governing it, R10 follows by placement, and
  `lib::note_unreadable` already reports what was skipped.

**S3** (reasoned, medium confidence): httpfs globs by LISTing the longest literal prefix with no
delimiter and matching each key with the same matcher, so `s3://b/p/**/.xdu-dirs` costs one
recursive LIST of the whole index (~1 request per 1,000 keys, chunks included) and should match the
dotfile. A wire-tier test must hold that the summary glob returns the summary keys and the chunk
glob does not. The URL goes through `parquet_source`-style binding (invariant 5).

**Name-collision hazard.** Under nested partitions a partition directory also holds child partition
directories named after source directories. A split point named `.xdu-dirs` (possible under
`--split-depth`, which enumerates dot-directories unless they are snapshot dirs) would collide with
its parent's summary file. The same latent collision exists today for a source directory named
`000000.parquet`. `layout::resolve_split_points` should refuse a split point whose last component
is `.xdu-dirs`; if any summary is ever written at the index root, add it to
`RESERVED_INDEX_NAMES` as well.

## 2. Consumers that list a partition or the index

| Consumer | What it does with `.xdu-dirs` | Change |
|---|---|---|
| readers' chunk glob (`lib::index_glob_tail`, `parquet_source`, `select.rs`, `xdu-rm`, `view_query`, `xdu-du`) | not matched | none; add a test that the glob ignores it |
| `diff::partition_only_glob` (`<key>/*.parquet`) | not matched | none |
| `inspect::local_chunks` (`read_dir` + `extension == "parquet"`); `inspect` S3 path (`glob(**/*.parquet)`) | ignored | none now; the follow-up that reads summaries adds it. `xdu-inspect`'s "size on disk" will not count summaries unless told to |
| `layout::walk_partitions` (`list_partitions`, `readable_partitions`) | ignored; a directory is a partition only if it holds a `*.parquet` | none. A directory holding **only** a summary is not listed, which hides a stale summary from partition-driven readers but **not** from a `**/.xdu-dirs` glob |
| `LocalSink::finalize_partition` | untouched | must publish (rename) the new summary, and remove it when the run wrote 0 chunks |
| `crawl::remove_stale_partition` | **left in place**, so the directory is not empty and `remove_dir` stops: a stale summary survives with no chunks, and a glob reader double-counts it | must remove `.xdu-dirs` (and `.xdu-dirs.partial`) beside the chunks |
| `S3Sink::chunk_ids` / `finalize_partition` | `chunk_id(".xdu-dirs")` is `None`, so it is neither listed nor pruned | PUT it in `finalize_partition` (or a new sink method); DELETE it when `count == 0`. There is no S3 stale-partition sweep today |
| README raw-DuckDB examples (`**/*.parquet`, lines 747–763) | not matched | none; optionally document the summary for hand queries |
| `bench/run.sh` row check (`xdu-find --count`) | not matched | none |

**Consistency.** Chunks are renamed before the summary, so a crash between them leaves new chunks
and an old summary, but the marker was cleared at pre-flight, so every reader refuses the index.
The hole is version skew: an older xdu running `--partition A` on a summarized index rewrites A's
chunks, leaves A's old summary, and writes a marker without the summaries key; a later new-xdu
`--partition B` run then writes a marker claiming summaries while A's is stale (the
`marker-scoped-run-attestation` class). Cheap guard: put the partition's chunk count and row
count in the summary's Parquet key-value metadata (arrow-rs `WriterProperties::set_key_value_
metadata`) and have the reader compare them to the chunks it globbed (footer row counts, as
`xdu-inspect` reads them in 0.4 s for 7,606 chunks), falling back per partition on mismatch.

## 3. Layout inside the file

Measured on 500,000 batista files (5 chunks): **60,129 directories** (8.3 files per dir, denser
than the files/20 planning figure), average absolute path 152 bytes, all under
`/gpfs/gibbs/pi/batista`. Written sorted by `path`, Snappy:

| columns | bytes | per dir |
|---|---|---|
| path, depth, parent, 8 aggregates | 2,029,590 | 33.8 |
| path + 8 aggregates (no parent, no depth) | 1,328,450 | 22.1 |
| chunks for the same files | 9,614,276 | 19.2 per file |

So a summary is 1.2–1.8 bytes per indexed file here (6–9% of the chunks at files/20, 14–21% at
this tree's density). For the 948M-file snapshot that is roughly 1–2 GB beside a ~18 GB index.

- **Sort by `path`** (byte order; DuckDB's default VARCHAR comparison is binary). One directory is
  `path = ?`; its children are `path > P || '/' AND path < P || '0' AND depth = d` (`'0'` is the
  byte after `/`), which is a contiguous range and prunes on row-group min/max.
- **Store `depth`, not `parent`.** `depth` is a near-free INT; `parent` cost +50% of the file, and
  in path order it is not monotone (`a/b`, `a/b-x`, `a/b/c`, `a/b0` give parents `a, a, a/b, a`),
  so its stats prune worse than the path range. `starts_with(path, ?)` was pushed into the scan;
  `path LIKE ?` was not (filtered above it, 59,774 rows), so the reader must not use `LIKE`.
- **Turn off statistics truncation.** parquet 56 truncates min/max to 64 bytes
  (`DEFAULT_STATISTICS_TRUNCATE_LENGTH`). With 152-byte paths sharing a 23-byte prefix, simulated
  pruning of `path = ?` over row groups of 2,000 rows touches **12.6 of 31** groups at 64 bytes and
  exactly 1 untruncated (10,000 rows: 2.9 of 7 vs 1). Set
  `set_statistics_truncate_length(None)` (and column-index truncation) for the summary writer.
  DuckDB 1.4 prunes on row-group statistics, not the page index, so the row group is the unit.
- **Row group size:** 32,768 rows (~1 MB of path). Large enough that a 2.5M-directory partition
  has ~76 groups and a modest footer (untruncated path min/max per group), small enough that one
  lookup reads ~1 MB. Measure 16k/64k in the plan before fixing it.
- **Reuse:** `crawl::encode_chunk` is the one chunk encoder and takes a `RecordBatch`; add a sibling
  `encode_summary` with its own `WriterProperties` (Snappy, `max_row_group_size`, no truncation)
  rather than parameterizing `encode_chunk`, whose properties are a format contract. The sink seam
  is `IndexSink`; `PartitionBuffer` already tracks per-partition counts and is where a
  `HashMap<dir, Agg>` would accumulate each file's parent before rolling up to ancestors at
  `finalize`. Memory is one entry per directory per driver: ~60k entries per 500k files here, so a
  50M-file partition holds ~6M entries (~1.5 GB at ~250 B each) while it is open, times `--jobs`.
  That cost belongs in the plan.

## 4. Measuring the crawl cost (R11)

`bench/run.sh` A/B in one invocation: build the pre-feature `xdu` in a `git worktree` at the
branch point, then from the feature tree

```sh
sh bench/run.sh s5 --scale 8 --jobs "1 4" --reps 5 \
  --compare-bin /path/to/worktree/target/release/xdu --compare-worktree /path/to/worktree \
  --out bench/results/directory-summary-ab.json
```

`s5` (mixed, 32 partitions, depth 3) is the documented default for comparisons. Add `s1`
(deep-narrow, depth 8: most ancestors per file, the rollup's worst case per file) and `s4`
(one 200k-file partition beside 500 tiny ones: the largest single summary and its memory). Report
the paired per-rep deltas and peak RSS from the document, never medians from two documents, and
always pass `--out` (the `baseline` mode overwrites `results/baseline.json`). The runner's row
check uses `xdu-find --count`, which the summary does not change, so `smoke` stays a valid
self-check; it does not assert the summary exists, which the plan may want to add.
