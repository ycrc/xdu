# PLAN — Directory summary: per-directory rollups written with the index

> **Status:** Draft for review · **Last updated:** 2026-12-02
> **Authoritative technical design.** The *how*. Vision/contract is [`GOAL.md`](GOAL.md);
> the phased executable roadmap is [`TECH.md`](TECH.md). Backing detail is in
> [`research/`](research/). Every design element traces to a GOAL R-ID.

## 1. Summary

The crawler folds each file into a stack of open directories as the depth-first walk delivers it,
and at partition finalize writes `<partition>/.xdu-dirs`: Parquet, one row of partial totals per
directory of that partition and per ancestor up to the crawl root, sorted by path. Readers merge
rows with `GROUP BY path`. `xdu-du` and unfiltered `xdu-view` directory entries read the summaries
when the marker carries `dir_summary=1` and every partition in scope has one, and fall back to the
file rows otherwise. The chunk schema, the chunk files, and the format version are untouched.

## 2. Design

### 2.1 The summary file

- **Location:** `<index>/<partition>/.xdu-dirs`, local or under the S3 prefix; staged locally as
  `.xdu-dirs.partial`. Never ends in `.parquet`, so `index_glob_tail`'s `**/*.parquet`,
  `walk_partitions`, `partition_key_sql`, `diff::partition_only_glob` and `inspect`'s chunk lists
  never see it (03).
- **Columns** (all non-null; `path` Utf8, the rest Int64): `path`, `depth`, `files`, `bytes`,
  `newest_atime`, `newest_mtime`, `newest_ctime`, `oldest_atime`, `min_uid`, `max_uid`, `min_gid`,
  `max_gid`, `min_mode`. `files` and `bytes` are recursive within the partition. `depth` is the
  number of `/`-separated components of `path`. `summary::summary_schema` in `src/summary.rs`
  (not `lib::get_schema`, which stays the one chunk contract).
- **Rows:** one per directory that holds a file of the partition or is an ancestor of one, up to
  and including the crawl root. A row is a partial total; a directory spanning partitions (the
  crawl root, `projects` above `projects/big`) has one row in each, and readers sum them.
- **Encoding:** `summary::encode_summary`, rows in preorder with siblings ordered by name with
  `/` appended, which is byte order of `path + '/'`: every subtree is one contiguous run and the
  `path` minimum and maximum of a row group stay tight. Row groups of 32k rows (16k and 64k gave
  the same 1.04 groups per lookup, §2.2), statistics truncation off, Snappy.

### 2.2 Writer (`src/summary.rs`, `src/crawl.rs`, `src/s3.rs`, `src/bin/xdu.rs`)

- **`summary::DirRollup`** (`src/summary.rs`, a module of its own rather than more of the
  1,800-line `crawl.rs`), a pure type: `add(path, size, uid, gid, mode, atime, mtime, ctime)` keeps
  a stack of open directories; when a file's directory leaves the current chain, the closed
  directories fold their totals into their parent. Every directory ever opened is kept as a name
  in one shared byte buffer, its parent's id, and its totals, not as a full path; `finish` orders
  the ids and `encode_summary` rebuilds each path from its parent chain one row group at a time.
  Correct for any arrival order (an out-of-order file reopens its directory as a second entry,
  which readers merge by path); depth-first order keeps one entry per directory. Unit-tested
  against a brute-force aggregation over random trees in walk and shuffled order.
- **Measured in P1: hold the tree and sort at finish; do not stream in walk order.** On the
  `support` partition of the project snapshot index (22,104,530 files, 2,830,680 directory rows,
  mean path 155 bytes), read in chunk order, which is walk order:

  | | |
  |---|---|
  | held by `DirRollup` | 160 B/row (453 MB), against ~267 B/row as a `String` plus totals per row |
  | `add` | 65 ns/file (1.4 s of the 10.6 s spent reading the chunks) |
  | `finish` + `encode_summary` | 0.2 s + 2.5 s; 71 MB encoded, 25 B/row |

  Row groups touched per lookup, 1,000 random directories, 32k-row groups (87 groups):

  | row order | `path = ?` | child listing |
  |---|---|---|
  | preorder, siblings by name + `/` (chosen) | 1.04 | 1.04 |
  | walk order, as written on close | 10.40 | 10.40 |
  | walk order, siblings sorted by jwalk | 3.67 | 3.67 |

  Streaming rows on close would need no held tree but reads 3.5–10× the row groups, and sorting
  siblings in the walker cost 2.3× the walk on a flat 800k-file directory (`s2`, 0.44 s to
  1.05 s) and 15–20% on `s1` and `s5` (local disk, walk only). At 160 B/row the largest partition
  recorded (~20M directories) holds ~3.2 GB until its summary is written.
- **`PartitionBuffer`** feeds every record it accepts to its `DirRollup`; `finalize` encodes the
  rows and hands them to the sink after `finalize_partition`.
- **`IndexSink::put_summary(partition, Option<Vec<u8>>)`**: `LocalSink` writes `.partial`,
  `apply_file_access`, renames within the partition directory; `None` (a partition with no files)
  removes `.xdu-dirs`. `S3Sink` PUTs at the final key, or DELETEs for `None`.
- **`remove_stale_partition`** also removes `.xdu-dirs` and `.xdu-dirs.partial`, so the directory
  empties and no summary outlives its chunks.
- **Marker:** `completion_marker_body` gains `dir_summary=1` when the run is full, or when it is a
  `--partition` run and the marker read before the clear carried the key. Locally that read is the
  existing local marker read; `S3Sink` reads the marker it is about to delete (one GET, capped by
  `MARKER_READ_LIMIT`) during pre-flight. An older xdu's run rewrites the marker without the key,
  so readers stop trusting summaries until the next full run.
- **Collision guard:** `layout::resolve_split_points` refuses a split point below the top level
  whose last component is `.xdu-dirs` or `.xdu-dirs.partial`, before the marker is cleared.

### 2.3 Readers (`src/lib.rs`, `src/view_query.rs`, `src/bin/xdu-du.rs`, `src/bin/xdu-view.rs`)

- **`open_index`** also returns the marker body it already reads, so a reader can ask whether it
  carries `dir_summary=1` (`lib::marker_has_summaries`).
- **`lib::summary_source(index, partitions)`**, beside `parquet_source`: returns
  `read_parquet(?, hive_partitioning = false, filename = true)` text and the bound value(s) on both
  arms. Locally the summary list is built from `readable_partitions` (scoped by `-u`), so an
  unreadable partition is neither read nor named (R10); if any listed partition lacks `.xdu-dirs`,
  it returns `None`. Over S3, one bound `glob(?)` of `<prefix>/**/.xdu-dirs` (or the `-u` scope)
  checked against the partition list from the chunk glob. `parquet_source` is unchanged.
- **Routing:** a reader uses summaries when the marker has the key, the reader has no row filter
  (`QueryFilters::to_conditions().is_empty()`) and no `--compare`, and `summary_source` returns a
  source; any error from a summary statement falls back to the file-row statement. The decision is
  a value (`view_query::Source::{Summary, Rows}`) that tests can observe.
- **`xdu-du`:**
  - `-s`: `SUM(files)`/`SUM(bytes)` of rows with `path = <crawl root>` (from the manifest, else
    the scan's root discovery).
  - per top level: rows at `depth = root depth + 1`, `GROUP BY path`, plus a `__root__` line from
    the `__root__` partition's root row (`filename` column), matching today's ordering.
  - `PATH`: `SUM(bytes)` of rows with `path = ?`; no row matches (a file PATH, or one above the
    root) → today's statement, unchanged.
- **`xdu-view`:** the top-level partition list and every directory listing read child-directory
  entries as `GROUP BY path` over summary rows with `depth = d + 1` and `path` in the directory's
  range (`path > P || '/' AND path < P || '0'`), with size, count, newest times and
  `CASE WHEN MIN(min_uid) = MAX(max_uid) …` for uid/gid and `MIN(min_mode)`, unioned with the
  directory's direct files from the file rows of the partition that owns that directory (the
  deepest partition whose split path contains it), then today's `GROUP BY component`,
  `bool_or(is_dir)` and `ORDER BY` from `SortMode`. The `__root__` file listing and the S3
  partition-root lookup stay on file rows.

### Requirement → design map

| R-ID | Design element(s) that satisfy it |
|------|-----------------------------------|
| R1   | `DirRollup` in `PartitionBuffer`; `IndexSink::put_summary` on `LocalSink` (`.partial` + rename) and `S3Sink` (one PUT), called after `finalize_partition`, before `write_marker` |
| R2   | `put_summary(None)` for an emptied partition; `remove_stale_partition` removes `.xdu-dirs`; every run that writes a partition rewrites its summary |
| R3   | summary columns (§2.1); ancestor rows up to the crawl root; min/max uid and gid |
| R4   | name `.xdu-dirs`; `get_schema`, `INDEX_FORMAT_VERSION`, `parquet_source` unchanged; nested-name guard |
| R5   | `dir_summary=1` rule (§2.2); `open_index` returns the marker; `marker_has_summaries` |
| R6   | `xdu-du` routing (§2.3), local and S3 |
| R7   | `xdu-view` routing (§2.3), local and S3 |
| R8   | routing requires `to_conditions().is_empty()` and no `--compare` |
| R9   | routing requires the key and a summary for every partition in scope; summary errors fall back |
| R10  | summary inside the partition directory with `apply_file_access`; local summary list from `readable_partitions` |
| R11  | `summary_source` binds on both arms; `du_`/`view_` wire tests; bench A/B in P6 |

## 3. Invariant gate (AGENTS.md constitution check)

Checked against [`.agents/factory/invariants.md`](../../.agents/factory/invariants.md) before
research and again after this design was drafted.

- **§1 schema** — `get_schema()` and `INDEX_FORMAT_VERSION` are unchanged; the summary has its own
  schema function and is never read by a chunk glob. No reader's `read_parquet` column list changes.
- **§2 atomic finalization** — the summary is published like a chunk: `.partial`, same-directory
  rename; on S3 one PUT at the final key, nothing staged locally. It is written after
  `finalize_partition`, so a summary never precedes its chunks.
- **§2b marker** — summaries are published before the marker is written, the marker is still
  written only on success, and the new key is additive (every parser takes known keys and ignores
  others). The S3 marker GET happens in pre-flight, before the DELETE that remains the first write.
- **§3 partition scheme** — no new name at the index root, so `RESERVED_INDEX_NAMES` is unchanged;
  the new name lives inside partition directories and is guarded at nested split points.
- **§5 injection** — summary statements bind their locations on both arms; `parquet_source` and its
  byte-for-byte test are untouched; every new statement carries `hive_partitioning = false`.
- **§7 concurrency** — the rollup runs in the driver thread that already owns the `PartitionBuffer`;
  the rayon pool and `thread::scope` shape are unchanged.
- **§9 age inversion** — the summary-backed listing feeds the same `SortMode` order columns
  (`latest_atime` from `MAX(newest_atime)`), so the inversion is applied by the same code.
- **§11 altitude** — `DirRollup`, `encode_summary`, `summary_source` and the routed statements live
  in the library; bins only choose and print.
- **§12 TUI safety** — no terminal-handling change.
- **§13 conventions** — `doc/xdu.1.scd` (layout, the refused name), `doc/xdu-du.1.scd` and
  `doc/xdu-view.1.scd` (summaries and fallback) change with their phases; AGENTS.md and
  `invariants.md` in lockstep.

### Deviation justifications

| Deviation | Why needed | Simpler alternative rejected because |
|-----------|-----------|--------------------------------------|
| Summary rows are partial totals, so one directory can have several rows | Lets every partition write its ancestors, which makes nested split points, `__root__` and the crawl root fall out of one `GROUP BY` | One row per directory needs a cross-partition merge at crawl time, which concurrent drivers cannot do without coordination; `is_top` flags (02) need special cases per reader |
| Readers hold a second statement shape per query | Unfiltered questions must not scan file rows | Replacing the file-row statements would break the filtered path and the byte-for-byte pins |

## 4. Rabbit holes (resolved)

- Does DuckDB read and glob a non-`.parquet`, dot-named Parquet file? → yes, locally measured on
  1.4.4; `*` and `**` include dotfiles ([`03-format.md`](research/03-format.md)). S3 globbing of
  the dotfile is reasoned, and the first S3 phase's wire test confirms it.
- Memory and cost of computing the summary at scale → streamed rollup in the driver, compact held
  rows; hold-and-sort chosen over walk-order writing by P1's measurement on the `support`
  partition, peak RSS measured in P6 ([`01-writer.md`](research/01-writer.md)).
- Directories spanning partitions → partial rows plus ancestors, merged by `GROUP BY`
  ([`00-digest.md`](research/00-digest.md)).
- Stale summaries from an older xdu → the marker-key rule ([`01-writer.md`](research/01-writer.md),
  [`02-readers.md`](research/02-readers.md)).
- Lookup pruning → sort by path, statistics untruncated, range predicates not `LIKE`
  ([`03-format.md`](research/03-format.md)).
- Which xdu-view statements can move → partition list and directory listings; not the `__root__`
  files or the S3 partition root ([`02-readers.md`](research/02-readers.md)).

## 5. Risks & open questions

- **Crawl cost (measured in P6).** Interleaved A/B against `main`'s crawler on `s5`, `s4` and
  `s1` at scale 8: 2–4% slower single-threaded, within noise at 4 and 8 jobs; peak RSS within
  ±10% (TECH.md P6).
- **Crawler memory on the largest partitions.** A driver holds 160 B per directory of the
  partition it is writing until finalize (measured, §2.2): 453 MB for `support`, ~3.2 GB for a
  20M-directory partition, plus the encoded summary (25 B/row) at the end. The project snapshot
  crawls already peaked at 25.8 GB with 32 drivers; the risk is one huge partition crawled on a
  small allocation, which works today. P6 measures peak RSS on `s4`, `doc/xdu.1.scd` states the
  per-directory cost, and spilled sorted runs become an `issues/` seed rather than work here.
- **Direct files of a deep directory still scan the owning partition's paths** (a non-goal); the
  top of an index gets the whole gain, a deep directory in a huge partition less.
- **S3 `**/.xdu-dirs` LIST cost** is one recursive LIST of the prefix, chunks included; acceptable
  next to the chunk glob the reader already performs, confirmed in the S3 wire phase.
- **Nested split point named like a chunk** (`projects/000000.parquet`) collides today; recorded as
  a seed in P6, not fixed.

## 6. Verification strategy

- **Unit:** `DirRollup` against a brute-force aggregation (random trees, shuffled order, non-UTF-8
  lossy paths, root `/`); `encode_summary` round trip; marker-key rule; the nested-name refusal.
- **Integration, local (`tests/du_tests.rs`, `tests/view_tests.rs`, `tests/nested_tests.rs`):**
  build an index (flat, nested, with `__root__`), then for every `xdu-du` mode and every
  `view_query` listing and sort compare the summary-routed answer with the one forced to file rows,
  and assert the summary route was taken. Mixed-version cases: delete one `.xdu-dirs`, strip the
  marker key, corrupt a summary — each falls back with the same answer. Mirrored index: the
  summary's access follows its partition; an unreadable partition is neither counted nor named.
- **S3 wire tier (`tests/s3_tests.rs`):** a `du_` family and summary cases in the `view_` family,
  asserting a proxied GET of a `.xdu-dirs` key and parity with the local answers; the CI count
  raised in the same commit.
- **CLI drive:** `.agents/factory/bin/temp_index.sh sh -c 'test -f "$XDU_INDEX"/alice/.xdu-dirs &&
  xdu-du -i "$XDU_INDEX" -s'`.
- **Bench (R11):** interleaved A/B per scenario (`s5`, `s1`, `s4`) with `--compare-bin` against a
  `main` worktree and an explicit `--out`; report the per-scenario delta and peak RSS.

---

*Backing research: [`research/00-digest.md`](research/00-digest.md).*
