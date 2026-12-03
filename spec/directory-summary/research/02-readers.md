# 02 — Readers: where summaries can answer, and how to route

Read-only survey of `xdu-view` and `xdu-du` against GOAL R5–R11. Line numbers are at `c90b283`.

## What the readers send today

**xdu-view** issues four statement kinds, all in `src/view_query.rs`; the bin only routes
(`src/bin/xdu-view.rs:764-832`). There is no result cache: every navigation, sort change
(`confirm_sort`, :926) and tree column (`make_partition_column` :1226, `make_directory_column_tree`
:1251) re-queries. Only `--compare` materializes temp tables (`Compare::relation`, :580).

| Statement | Where | Source | Summary candidate? |
|---|---|---|---|
| partition list | `partitions_in_sql` :264 over `Relation::index_partitions` :155 | `**/*.parquet` with `filename=true`, grouped by `top_level_key_sql`, `__root__` excluded, `ORDER BY to_partition_order_by()` | **yes** |
| `__root__` files | `root_files_in_sql` :221 | `__root__/**/*.parquet` | no (file entries, non-goal) |
| partition root | `partition_root_sql` :312, S3 only (local uses `<crawl root>/<part>`, :852) | `ORDER BY length(path) LIMIT 1` | **no**: it opens at the directory of the shortest *file path*, which no summary row reproduces (a shorter dir with a longer file name loses). Keep on file rows; note it full-scans the partition on S3. |
| directory listing / tree column | `directory_in_sql` :342 | `<top>/**/*.parquet`, `starts_with(path, D/)`, component split, `GROUP BY component`, `INDEX_AGGREGATES` :94, `ORDER BY to_order_by(Name)` | **yes**, directory entries; the direct files stay on file rows |

`list_directory`/`tree_directory` are the same statement (:489). Sorting is SQL `ORDER BY` from
`SortMode::order_column` (`src/lib.rs:645`; age inversion `AgeDesc => latest_atime ASC`), except
that the partition list re-sorts in Rust with `sort_entries` (:638) only when `__root__` files are
merged in (`query_partition_entries`, bin :816-820). Non-name sorts have **no tie-breaker**, so tie
order is unspecified today; the existing parity tests already accept that (`assert_same_entries`,
`tests/view_tests.rs:249`; `sort_key`/`assert_same_view`, `tests/s3_tests.rs:2492-2533`).

Columns a directory entry needs, from `read_stats` (:186): `total_size`, `file_count`,
`latest_atime`/`mtime`/`ctime` (MAX — the *newest*; invariant 9 then inverts in `ORDER BY`),
`min_uid`/`min_gid` (`CASE WHEN MIN=MAX THEN MIN ELSE -1`), `min_mode`, then `total_size_old`,
`files_old`, `changed`, `size_delta` (= size, count, 0, 0 outside compare). Oldest atime is not
used by any reader this cycle. The common-or-`-1` uid/gid **combine** correctly across partitions
with the very same `CASE WHEN MIN(uid)=MAX(uid)` over per-partition values (a `-1` forces `MIN≠MAX`
unless all are `-1`), so a summary can store the collapsed value.

**Filter detection.** `App::is_filtered` (bin :790) = `filters.is_active()` (`src/lib.rs:1037`) or a
compare status filter. Gate summaries on `compare.is_none() && filters.to_conditions().is_empty()`
rather than `is_active()`: a field later added to `QueryFilters` but missed in `is_active` would
otherwise be silently ignored by the summary path. A unit test can assert the two agree.

**Nested split points.** The view navigates by top-level directory only; `Relation::index(top)`
globs `<top>/**/*.parquet`, so `projects` lists the files of `projects` *and* `projects/big`
together, and `-u projects/big` opens inside `projects` (bin :740-749). Each partition's rows hold
only its own files (walkers skip nested split points), so a directory's total is the sum over the
partitions holding rows for it. With `--split-depth 0` the `__root__` partition can own whole
deep subtrees (`crawl.rs:1090-1099`); its files then appear only as "loose files" in the
partition list, and the top-level entry for `projects` counts only nested partitions' files.
Summaries grouped by the *partition's* top-level key reproduce that exactly.

**xdu-du** (`src/bin/xdu-du.rs`) has three statements, all through `parquet_source` with `-u` as
the scope:
- `-s`, no PATH (:37-42): `COALESCE(SUM(size),0)::BIGINT`, prints `0\t.` on an empty scope.
- no PATH (:43-66): grouped by `top_level_key_sql`, `HAVING partition != ''`, `ORDER BY partition`;
  **`__root__` is included** (unlike the view; `tests/nested_tests.rs:236`).
- PATH list (:67-104): `WHERE path = ? OR starts_with(path, ?)`, both bound; `Manifest::locate`
  (`src/layout.rs:335`) rewrites a live path to its snapshot copy first (local only). `path = ?`
  is what makes a *file* PATH report its size; `"/"` binds `"/"` as prefix and so sums everything,
  including when the crawl root is deeper (locate says Outside, the scan still answers).

## Summary row the readers need

Per partition, one row per directory at or below the partition's own top: `path`, `files`,
`bytes` (recursive, this partition only), `max_atime`, `max_mtime`, `max_ctime`, `uid`, `gid`
(common or -1), `min_mode`, plus **`is_top`** (or `depth`, 0 = the split-point directory; `__root__`'s
top is the crawl root) and **`direct_files`** (files directly in the directory). The writer must
emit the top row even when the top holds no direct files (R3). `min_atime` rides along for the
follow-ups. Readers should ignore rows with `files = 0` so a summary of an empty partition cannot
produce a group the scan never would.

With `is_top`, every directory total is one expression, whatever the nesting:

```
rows WHERE path = :dir                       -- the owning partition's row, if any
     OR (is_top AND starts_with(path, :dir/)) -- whole partitions nested below :dir
```
A partition whose top is `:dir` matches once (an `OR` on one row), and no partition has a row
above its own top, so nothing double-counts. This one rule covers PATH = crawl root, PATH above
the crawl root (`/`), PATH above or between nested split points, and `-u` (the glob scope).

## Recommended routing

**Gate (R5, R9).** `open_index` (`src/lib.rs:239`) reads the marker and throws the body away;
the local gates re-read it twice (`index_version_error` :461, `index_completion_warning` :422).
Have `open_index` return the `MarkerRead` (or a `Summaries` flag) beside the connection, parsed by a
`completion_marker_summaries(body)` mirroring `completion_marker_format` (:159, first key wins). Then
check presence **per partition**: a marker key alone is not enough, because a new `xdu --partition
alice` over an index an older xdu built writes one summary and a marker saying summaries exist.
Locally, extend `layout::walk_partitions` (`src/layout.rs:684`) to record, for each readable
partition, whether its summary file is a readable regular file; it already skips the directories
DuckDB's glob skips, so a summary read hides exactly the partitions a chunk read hides and names
none it cannot open (R10). Over S3, one `glob(?)` of `prefix/**/<summary name>` against the
partitions of `prefix/**/*.parquet` (keys only, no GETs). Use summaries for a statement only when
every partition in its scope has one; otherwise send today's statement unchanged. Any error from a
summary statement falls back to the file-row statement, which reports a real fault itself.

**Sourcing (invariant 5).** Add a `summary_source(index, scope, filename)` beside `parquet_source`
(`src/lib.rs:212`) sharing a generalized `index_glob_tail` with the summary file name in place of
`*.parquet`, and **bind the glob on both arms** (`read_parquet(?, hive_partitioning = false)`), as
`select::selection_sql` already does for a local glob. New statements need not inherit the local
raw-`format!` exception. `partition_key_sql` (`src/layout.rs:726`) hardcodes `\.parquet$` and needs
a suffix argument. Leave `parquet_source`, `index_glob`, `index_glob_s3` and every file-row
statement untouched: `lib::tests::test_parquet_source_keeps_local_sql_byte_for_byte` (`src/lib.rs:2596`)
pins `parquet_source` exactly, and `view_query::tests::local_view_sql_names_the_glob_and_quotes_the_prefix`
/ `s3_view_sql_binds_the_glob_and_the_directory_prefix` (:704, :740) pin fragments of the view
SQL. (The test named `local_view_sql_is_byte_for_byte_what_xdu_view_sent` does not exist.)
`select::checked_glob`'s refusals (glob metacharacters in the index path or partition) apply to a
summary glob too.

**Statements.**
- *du `-s`*: `SUM(bytes) WHERE is_top`. *du per top*: `WHERE is_top GROUP BY top_level(partition
  key from filename)`, `ORDER BY partition`, same `HAVING`. *du PATH*: the expression above with
  the same two bound values, plus `count(*)`; **zero matched rows falls back to today's statement**,
  which is how a file PATH (no directory row) or a nonexistent one gets the scan's answer.
- *view partition list*: `WHERE is_top AND key != '__root__'`, grouped by top-level key, with a
  `SUMMARY_AGGREGATES` (`SUM(bytes)`, `SUM(files)` in place of `COUNT(*)`, the same MAX/CASE/MIN),
  same `ORDER BY`. `__root__` files and the Rust merge stay as they are.
- *view directory listing*: one statement whose `components` CTE is a `UNION ALL` of (a) summary
  rows under `:dir` by the expression above, component = first name after `:dir/`, `is_dir` true,
  and (b) file rows directly in `:dir` with `files = 1`, then the **same** `GROUP BY component`,
  `bool_or(is_dir)` and `ORDER BY sort_mode.to_order_by(...)`. Grouping the union, not
  concatenating results, keeps today's merging of lossy (non-UTF-8) names that collide, including a
  file and a directory that collapse onto one name.
- *direct files*: at most one partition has a row at `:dir` (the owner); if none, or its
  `direct_files` is 0, part (b) is empty. Otherwise read only `<owner>/*.parquet` (non-recursive,
  a new glob tail) rather than `<top>/**`. Without this a listing still scans every path in the
  top-level partition and much of the gain is lost.

Carry the choice as data: a `Relation`-level `summary: Option<…>` or a source enum, so tests can
assert which path ran.

## Testing both arms

`tests/view_tests.rs::compare_views` (:267) calls `view_query::{partitions, root_files,
partition_root, list_directory, tree_directory}` with a `Connection` and no terminal, for every
`SortMode` and filter set; the S3 tier's `ViewParity` (`tests/s3_tests.rs:2372-2490`) does the same
over a local index seeded into the loopback endpoint (`seed_index` copies every file, so summaries
ride along). An equivalence test runs each call once routed to summaries and once forced to file
rows and compares with the existing tie-tolerant helpers. It must also prove the summary path ran:
assert the routing decision, and over S3 that the proxy recorded a GET of a summary key
(`range_fetched_keys`, :70, and `assert_no_whole_parquet_get` filter on `.parquet` and will not
see them). A tampered-summary test (rewrite one summary, observe the answer change) catches a
silent fallback. `xdu-du` has **no wire test today**; R6 needs a new family (`du_`), and
`.github/workflows/test.yaml:155`'s `56` must be raised with it.

## Risks

- **Silent fallback** passes every equivalence test; the routing must be observable.
- **Partial adoption**: per-partition presence is required, not optional (see Gate).
- **Name collision**: the summary file must not end in `.parquet` (glob, `walk_partitions` :704,
  `partition_key_sql`), and a nested split point named like it would put a directory where the
  file goes; the writer needs a reservation alongside `RESERVED_INDEX_NAMES`.
- **DuckDB glob behaviour** for `**/<literal name>` and a non-`.parquet` name, locally and through
  `httpfs`, should be confirmed by a spike before the plan commits to it.
- **Tie order** cannot be byte-identical for non-name sorts in either path today; the contract is
  the sort-key sequence plus the entry set, as the existing tests already define it.
- `partition_root` on S3 keeps a full partition scan; replacing it with the top row would change
  where a partition opens, so it is out of scope unless GOAL says otherwise.
