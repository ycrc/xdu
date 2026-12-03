---
status: unshaped
kind: feature
appetite: small
---

# Directory summaries for the readers the first cycle left out

> **Pre-shaped candidate, not a contract.** `/xdu-feature` promotes this into `spec/{slug}/GOAL.md`,
> where appetite, non-goals and the R-IDs get negotiated. Do not copy it verbatim.

## Problem

`spec/directory-summary/` writes `<partition>/.xdu-dirs` for every partition and routes `xdu-du`
and unfiltered `xdu-view` listings through it (`du::DuIndex`, `view_query::partitions_routed`,
`view_query::directory_routed`). Four readers that answer per-directory questions still scan every
file row below the directory, and one `xdu-view` statement does too:

- `xdu-report cold DAYS` finds the highest directories whose every file is older than DAYS by
  `--time`. The summary holds the newest atime, mtime and ctime of each directory, so the choice of
  directories is a summary query; the largest owner of each chosen directory still needs the file
  rows, but only below the chosen directories (`src/report.rs`).
- `xdu-diff`'s default per-directory mode and `xdu-view --compare` report size and count deltas per
  directory; those are a join of two indexes' summaries. The added/removed/modified counts match
  files by path and still need the file join (`src/diff.rs`, `view_query::Compare`).
- `xdu-inspect` reads per-partition file counts from Parquet footers and needs `--scan` for bytes;
  the crawl-root row of each summary holds both (`src/inspect.rs`).
- `xdu-query --group-by dir(N)` with `count`/`sum` and no filter is a summary query, but its
  grammar routes to one source today (`src/query.rs`).
- Over S3, `xdu-view`'s partition root is the directory of the shortest file path
  (`view_query::partition_root`), a full partition scan. With summaries the crawl root is known
  (`summary::summary_source_s3`), so the root is `<root>/<partition>` as it is locally.

## Why it was deferred

The first cycle's GOAL limited readers to `xdu-du` and `xdu-view`'s unfiltered listings to keep
the appetite; these were named as non-goals there. Pre-existing behaviour: each reader works, at
the cost of a scan.

## Outcome / vision

Each of these answers an unfiltered per-directory question from the summaries, falls back to the
file rows on the same rules (`Source::Rows`), and prints what the scan prints.

## Sketch of the acceptance criteria

- **R1** — WHEN `xdu-report cold` runs with no filter on an index whose marker claims summaries,
  it SHALL choose directories from the summaries and print what the file-row statement prints.
- **R2** — WHEN `xdu-diff` runs without `--files`, size and count deltas SHALL come from both
  indexes' summaries where both claim them.
- **R3** — `xdu-inspect` SHALL report per-partition bytes without `--scan` when summaries exist.
- **R4** — Over S3, `xdu-view` SHALL open a partition at `<root>/<partition>` when summaries give
  the root.

## Notes

- Related: [`directory-summary.md`](directory-summary.md) (the shaped first cycle),
  `spec/directory-summary/GOAL.md` non-goals.
- Found by: `directory-summary` P6 deferral ledger.
