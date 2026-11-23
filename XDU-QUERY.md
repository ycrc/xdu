# xdu-query — syntax and semantics

Status: implemented on `feature/xdu-query`. `doc/xdu-query.1.scd` is the reference for the
shipped behaviour; this file records the design and why. Departures from the plan as first
written:

- Dates are UTC, not local time: every xdu tool prints times in UTC, and a filter read in another
  zone would disagree with the output by hours at each day's edge.
- `xdu-report`'s commit (`e1340da`) was cherry-picked onto this branch, and the query reuses its
  `Cell`, formatters and extension classifier; `Cell` gained `Time`, `Int`, `Number` and `Null`.
- Set `XDU_QUERY_SHOW_SQL=1` to print the generated statement on stderr.

## Context

`xdu-find` can filter and list files, but only with fixed flags (`--min-size`, `--older-than`,
`--owner`, …). It can't compare every column both ways, and it can't group or aggregate. The new
binary `xdu-query`, on branch `feature/xdu-query` (cut from `nested-partitions`), adds:

- a comparison filter on every metadata column;
- SQL-like grouping and aggregation.

This plan settles the syntax and semantics before any code is written. The implementation is
outlined at the end; it will get its own plan once the syntax is agreed.

## Can the existing Parquet files support this efficiently? Yes.

- **No index change is needed.** Every query becomes one DuckDB `SELECT … FROM read_parquet(...)
  WHERE … GROUP BY … HAVING … ORDER BY … LIMIT`, using the same source as `xdu-find`
  (`lib::parquet_source`).
- **DuckDB reads only the columns a query names.** Queries that don't touch `path` (uid, gid, size
  and the times) read only small INT64 columns. Measured on the 949M-file project index with
  `xdu-report`, as wall times:

  | Query | Wall time | Memory |
  |---|---|---|
  | group by uid, sum(size) | 9–19 s | 6.6 GB |
  | group by extension (reads `path`) | 55 s | 18 GB |
  | directory-prefix grouping | about 3.5 min | 21 GB |

- **Row-group statistics skip little.** Chunks are in walk order, so their size and time ranges are
  wide. A filter's main saving is the rows it drops before aggregating. `-u` narrows the glob, and
  that is the real cut.
- **Exact median and quantiles cost the most.** DuckDB keeps every value of each group. Over 949M
  sizes that is about 8 GB; it spills to disk rather than failing. An `--approx` switch uses
  DuckDB's `approx_quantile`, a t-digest with small fixed memory.

## Command shape

```
xdu-query [-i INDEX] [FILTERS...] [-g/--group-by KEYS] [-s/--select COLUMNS]
          [--having 'EXPR OP:VALUE']... [--sort KEYS] [-l/--limit N] [--total]
          [-f/--format table|csv|tsv|json] [--approx]
```

Your example, in this syntax:

```
xdu-query -i IDX --gid 777 --size gt:10G -g uid -s 'uid,sum(size)'
```

Two changes from your sketch:

- **`-s/--select` names the output columns**, the way SQL's `SELECT` does. `-f/--format` keeps
  the meaning it has in `xdu-report`: the output format.
- **Columns are comma-separated.** Function calls already contain parentheses, so commas parse
  without ambiguity. Spaces are also accepted, so `-s 'uid sum(size)'` works too.

## Filters

Every filter is a flag named after a column. Each value is `OP:VALUE`, a bare value (meaning
equality), or a range `A..B`.

- **Combining filters:** different flags AND together, and so does repeating one flag:
  `--size ge:1G --size lt:10G`.
- **Lists:** a comma list is OR, i.e. SQL `IN`: `--uid alice,bob,1003`.
- **Negation:** `not:` negates a value or a list: `--gid not:0`, `--uid not:root,daemon`.

### Numeric columns: size, uid, gid

- **Operators:** `eq ne gt ge lt le`, plus the range `A..B`, meaning `A ≤ x < B`. Either end may be
  left out: `--size 1G..` and `--size ..4K`.
- **Sizes:**
  - Sizes are parsed by the existing `lib::parse_size`, case-insensitively. `10g`, `10G` and
    `10GiB` are all 10×1024³; units are powers of 1024, as everywhere in xdu.
  - The value is the size the index recorded. That is apparent or disk size, whichever the crawl
    used (`_xdu.json`).
- **uid and gid:** values take a name or a number, resolved by `lib::resolve_user` and
  `resolve_group`, as in `xdu-find`. A name that doesn't resolve is an error, not an empty result.
  `--owner` and `--group` are kept as aliases of `--uid` and `--gid`, for `xdu-find` habits.

### Time columns: atime, mtime, ctime

`gt` and `lt` aren't accepted on times. "mtime greater than 30 days" reads as both "newer" and
"older", and either reading would surprise someone. Four words are used instead:

| Value | Means |
|---|---|
| `older:2y` | last changed more than 2 years ago (`mtime < now − 2y`) |
| `newer:30d` | within the last 30 days (`mtime ≥ now − 30d`) |
| `before:2024-01-01` | before that date, 00:00 UTC |
| `after:2024-06-30` | on or after that date |
| `2024-01-01..2024-07-01` | in that date range, as `after:` and `before:` together |

- **Durations:** a number with a unit: `h`, `d`, `w` or `y`, where `y` is 365 days. A bare number
  is days, matching `xdu-find`'s `DAYS`.
- **Dates:** `YYYY-MM-DD`, or `YYYY-MM-DDTHH:MM`.
- **"now"** is fixed once, at startup, so every row and every age is measured from the same
  instant.

`gt` and `lt` give an error that names the four words.

### Mode

`--mode` uses `xdu-find`'s spec, `lib::parse_mode_spec`, over the permission bits, which is all
the index stores:

| Spec | Matches |
|---|---|
| `644` | exactly those bits |
| `/002` | any of the bits set |
| `&4000` | all of the bits set |

It is repeatable, and `not:` applies, e.g. `--mode not:/002`.

### Path

- `-p/--pattern GLOB`, with `--regex`, and `-u/--partition NAME` work as in `xdu-find`.
- **New: `--ext fastq.gz,bam`.** This matches the classified extension (the same classifier as the
  `ext` key below). `not:` applies.

## Expressions in --group-by, --select, --having and --sort

There is one small grammar; it is not SQL text.

### Columns
- `path`, `size`, `uid`, `gid`, `mode`, `atime`, `mtime` and `ctime`.

### Derived keys (computed per file)
| Key | Value |
|---|---|
| `user`, `group` | The owner and group *name*. The query groups by number and resolves names on output, so a deleted account shows as its number. |
| `ext` | Classified extension: compound `tar.gz` and `fastq.gz`; hash-like suffixes and dotfiles count as `(none)`. |
| `dir` | The file's directory. |
| `dir(N)` | The first N components below the crawl root. |
| `partition` | The partition holding the file. |
| `top` | The top-level directory. |
| `year(T)`, `month(T)` | Calendar bucket of a time column, e.g. `year(mtime)` gives `2023`. |
| `age(T)` | Age in whole days. |
| `age(T, 30, 90, 365)` | Age buckets, labelled `<30d`, `30-90d`, `90-365d`, `>=365d`. |
| `sizeclass` | Power-of-4 size bucket: `<1K`, `1K-4K`, `4K-16K`, …, `>=1T`. |
| `oct(mode)` | Mode as octal text (`0644`). |

### Aggregates
| Aggregate | Meaning |
|---|---|
| `count()` | number of files |
| `sum(X)` | total |
| `min(X)`, `max(X)` | smallest and largest value |
| `mean(X)` | average; `avg` is an alias |
| `median(X)` | middle value |
| `p(X, Q)` | the Q-th percentile, e.g. `p(size, 90)` |
| `stddev(X)` | standard deviation |
| `distinct(X)` | number of distinct values |
| `share(X)` | the group's `sum(X)` as a fraction of the whole result's sum, i.e. % of total |

`X` is a column or a numeric derived key. `sum(age(mtime))` is meaningless but allowed;
`mean(age(atime))` is useful. `median` and `p` are exact unless `--approx` is given.

## Semantics

1. **Listing mode: no `-g` and no aggregate in `-s`.** One row per file, like `xdu-find`. The
   default select is `path`; `-s path,size,user,mtime` picks the columns. This makes `xdu-query`
   a superset of `xdu-find`'s listing.
2. **Whole-result aggregate: aggregates in `-s`, no `-g`.** One row over every matching file:
   `-s 'count(),sum(size),median(size)'`.
3. **Grouped:**
   - Example: `-g user,ext`.
   - **Rows:** one row per distinct key tuple.
   - **Default select:** the keys, then `count(),sum(size)`.
   - **Errors:** an `-s` column that is neither a group key nor an aggregate is an error, as in SQL.
4. **`--having 'EXPR OP:VALUE'`:**
   - **What it filters:** groups, after aggregation.
   - **Values:** they take the same forms as filters, e.g. `--having 'sum(size) gt:1T'` and
     `--having 'count() ge:1000'`.
   - **Repetition:** repeating it ANDs.
   - **Validity:** only allowed with `-g`, or with aggregates.
5. **`--sort KEY[,KEY]`:**
   - Each key is an expression from `-s` or `-g`.
   - A leading `-` sorts descending: `--sort -sum(size)`.
   - **Default when grouped:** the first aggregate of sizes (else the first aggregate),
     descending, then the keys ascending. That puts
     "largest" first, the common question.
   - **Default for a listing:** `path`.
   - **Tiebreak:** the sort always ends with the group keys, or with `path` for a listing, so
     `--limit` is deterministic.
6. **`-l/--limit N`:** applied after sorting. The default is unlimited for a grouped query or an
   aggregate. A listing keeps `xdu-find`'s default of none.
7. **`--total`:** adds a final row of aggregates over all groups. That is computed over all the
   files, not over the limited rows. `median` and `p` are recomputed, not averaged.
8. **Rendering**, through `xdu-report`'s `Table`/`Cell` (`src/report.rs`):
   - **`table`, the default:** sizes and sums of size print as human sizes (`4.30 GiB`), and times
     as dates. Shares print as percentages. Names are resolved.
   - **`csv`, `tsv` and `json`:** raw values: bytes, epoch seconds, fractions. `json` is an array
     of objects.
   - **Headers:** the expression text as written, e.g. `sum(size)`.
9. **Readability:** the marker gates and `note_unreadable` apply as in every reader. A partition
   the user can't read is left out, with the usual note.
10. **Empty result:** headers only, exit 0. A filter value that can't be parsed exits 2 with a
    message naming the flag.

## Safety: no raw SQL

- **No SQL text passes through.** `--group-by`, `--select`, `--having` and `--sort` are parsed
  by a small recursive-descent parser into an expression tree (column, derived key, aggregate,
  literal). SQL is generated only from that tree, from a fixed whitelist.
- **Numbers and regexes are bound or rendered from parsed values, never copied text.** This keeps
  invariant 5. A `--where 'raw SQL'` escape hatch is deliberately left out: DuckDB SQL can
  `COPY … TO` a file or `read_csv` any file the user can read.

## Examples

```
# Usage per user in group 777, files over 10 GiB
xdu-query --gid 777 --size gt:10G -g user

# Median and p90 file size per extension, top 20 by bytes
xdu-query -g ext -s 'ext,count(),sum(size),median(size),p(size,90)' -l 20

# Users whose data is >= 1 TiB and mostly untouched for 2 years
xdu-query --mtime older:2y -g user --having 'sum(size) ge:1T'

# Bytes by year of last modification, one project
xdu-query -u gerstein -g 'year(mtime)' --sort 'year(mtime)'

# World-writable files, listed
xdu-query --mode /002 -s path,user,oct(mode),size

# Directories two levels down, with their newest file
xdu-query -g 'dir(2)' -s 'dir(2),sum(size),max(mtime)' -l 50
```

## Implementation outline, for the follow-up plan

- **`src/cli.rs`:** `XduQueryArgs`. Filter flags take `Vec<String>` so they can repeat. A filter
  value parser is used through `value_parser`.
- **`src/query.rs`, the new module:**
  - the expression grammar and parser;
  - the filter value parser (`OP:VALUE`, lists, `not:`, ranges, durations, dates);
  - the SQL builder, the default sort and the validation (non-grouped columns, `--having` without
    grouping);
  - unit tests for every form.
- **Reuse:**
  - `lib::parse_size`, `parse_mode_spec`, `resolve_user`/`resolve_group`, `parquet_source`,
    `open_index` and `note_unreadable`;
  - `report.rs`'s `Table`/`Cell` and its extension classifier (`classified_extension_sql`).
- **Branch dependency:** `report.rs` lives on `feature/reporting`. Either cherry-pick `e1340da`
  onto this branch first, or move `Table`/`Cell` and the classifier into a shared module. Cherry-
  picking is simpler and keeps one copy.
- **New and updated files:**
  - `src/bin/xdu-query.rs`, a thin binary;
  - a `Cargo.toml` `[[bin]]` entry;
  - `gen-completions`, and `tests/common` `binary_path`;
  - `tests/query_tests.rs`, over a hand-built tree with known answers, like `report_tests.rs`;
  - `doc/xdu-query.1.scd`, README, AGENTS.md (eleven binaries) and ARCHITECTURE.md.

## Verification, once built

- **Tests:** unit tests for the parser and filter values, plus integration tests:
  - every filter form;
  - each of the three modes;
  - `--having`, `--total`, the sort default and a deterministic `--limit`;
  - an unreadable partition being left out.
- **Gates:** `RUNS/test.sh`, i.e. fmt, clippy and the full suite. scdoc render check.
- **Real-index check:** a Slurm timing job like `RUNS/report_timing.sh`, on partition admintest,
  over the 11.13 index. It compares `xdu-query -g user` with `xdu-report owner` for equal numbers,
  and times `median` against `--approx`.
