# Research digest — directory-summary

Three briefs: [`01-writer.md`](01-writer.md), [`02-readers.md`](02-readers.md),
[`03-format.md`](03-format.md). Where they disagree, the decision below is the one the plan uses.

## Decisions

**Name: `.xdu-dirs`, staged as `.xdu-dirs.partial`.** The briefs proposed `.xdu-dirs` (03) and
`_xdu-dirs` (01); the seed had `_dirs.xdusum`. DuckDB 1.4.4's `*` and `**` match dotfiles and
descend dot-directories (03, measured), so the dot hides nothing from a glob; the only rule is that
the name must not end in `.parquet`. The dot matches `.xdu-complete`, keeps the file out of a
plain `ls`, and makes a source directory of that name, the one collision, unlikely.

**Computation: streamed in `PartitionBuffer::add`, in the driver thread (01).** A post-pass re-reads
every byte just written, needs DuckDB in the crawler, and over S3 needs `httpfs`, which the writer
has never needed. jwalk yields in depth-first order, so a stack of open directories closes each
subtree when the walk leaves it; per-file work is O(1) amortized and the rayon pool is untouched
(invariant 7). The rows must still be sorted by path before encoding (03), so the partition's
summary rows are held until finalize: about 2.5M rows for `support` (22.1M files), about 20M for
the largest partition recorded (192M files, `src/bin/xdu.rs:275`). Measured in the bench phase.

**Rows are partial totals merged by key (01), and every partition writes its ancestors (01, not
02's `is_top`).** Each partition emits a row for every directory holding its files and every
ancestor up to the crawl root; a reader gets a directory's totals with `GROUP BY path` over every
summary in scope. That covers nested split points (`projects` gets rows from `projects` and
`projects/big`), `__root__`, and the crawl root without a flag column, and stays correct if the walk
order ever broke or two non-UTF-8 names collapsed to one key. Ancestors above a partition cost depth
rows per partition, trivial against the rest.

**Columns.** `path` (directory, absolute, as stored), `depth` (components, for child lookups),
`files`, `bytes`, `newest_atime`, `newest_mtime`, `newest_ctime`, `oldest_atime`, `min_uid`,
`max_uid`, `min_gid`, `max_gid`, `min_mode`. Min and max rather than a collapsed `-1` (01), so
rows merge to xdu-view's `CASE WHEN MIN(uid) = MAX(uid)` exactly. No `parent` column (03: 50%
larger, prunes poorly); no `direct_files` (02's proposal): the owning partition of a directory's
direct files follows from the partition list.

**Encoding (03).** `encode_summary` beside `encode_chunk`, rows sorted by `path` in byte order,
row groups of about 32k rows (16k and 64k measured before fixing it), statistics truncation off
(`set_statistics_truncate_length(None)`; at 64 bytes a lookup touched 12.6 of 31 row groups
instead of 1). Child lookups use a range on `path` plus `depth`, never `LIKE`, which DuckDB does
not push into the scan.

**Publishing.** A sink method called after `finalize_partition`: locally `.partial`,
`apply_file_access`, rename; over S3 one PUT. A partition with no files deletes its summary.
`remove_stale_partition` deletes `.xdu-dirs` and `.xdu-dirs.partial` (03, 01: today it would leave
the directory non-empty and the summary stale).

**Trust: a marker key, written only when every partition is known to carry a current summary.**
Both 01 and 02 found the mixed-version case: an older xdu's `--partition A` leaves A's old summary.
That older xdu also rewrites the marker without the key, so the rule is: write `dir_summary=1` on
a full run, or on a `--partition` run whose previous marker (read before it is cleared) carried
it. An older run anywhere drops the key until the next full run. This replaces the per-summary
row-count metadata check both briefs offered as a second guard; it costs no footer reads.

**Reader gate (02).** Summaries only with no row filter (`to_conditions().is_empty()`, not
`is_active()`, so a future filter cannot be silently ignored) and no `--compare`, a marker passing
its gates and carrying the key (so `open_index` returns the marker body), and a summary present for
every partition in scope; otherwise the file rows, as today. Locally the summary list comes from
`readable_partitions`, so unreadable partitions are hidden and unnamed exactly as now (R10); over
S3 one bound `glob(?)`. Any summary read error falls back to the file rows.

**Invariant 5 (02).** A `summary_source` helper beside `parquet_source` binds the summary
location on **both** arms: the local raw-glob exception is not extended. `parquet_source` and every
file-row statement stay byte-for-byte; `test_parquet_source_keeps_local_sql_byte_for_byte` pins it.

**Collision guard (01, 03).** A nested split point named `.xdu-dirs` or `.xdu-dirs.partial` would
land on its parent partition's summary. `resolve_split_points` refuses it. Top-level names need no
entry: no summary lives at the index root. The same latent clash exists today for a nested split
point named like a chunk (`projects/000000.parquet`); it is pre-existing and is recorded as an
`issues/` seed, not fixed here.

**What stays on file rows (02).** The `__root__` file listing and the direct files of a listed
directory (non-goal), the S3 partition-root lookup (the directory of the shortest file path, which
no summary row gives), and `xdu-du PATH` when no summary row matches (a file PATH, or one above the
crawl root), which runs today's statement unchanged.

**Tests (02).** `compare_views` (`tests/view_tests.rs`) and `ViewParity` (`tests/s3_tests.rs`)
drive `view_query` without a terminal; each gains a run forced to file rows for equivalence, plus
proof the summary path ran (an exposed routing decision; a proxied GET of a summary key on S3) and a
tampered-summary case. `xdu-du` has no S3 wire tests; a `du_` family is added, and the CI count
(`.github/workflows/test.yaml:155`) is raised with it.

**Bench (03).** One interleaved A/B per scenario: `sh bench/run.sh s5 --scale 8 --jobs "1 4"
--compare-bin <worktree xdu> --compare-worktree <wt> --out bench/results/directory-summary-ab.json`,
plus `s1` (deepest tree) and `s4` (largest single summary, peak RSS). Always `--out`.
