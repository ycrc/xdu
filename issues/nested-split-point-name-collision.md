---
status: unshaped
kind: fix
appetite: small
---

# A nested split point named like a chunk lands on its parent partition's chunk

> **Pre-shaped candidate, not a contract.** `/xdu-feature` promotes this into `spec/{slug}/GOAL.md`,
> where appetite, non-goals and the R-IDs get negotiated. Do not copy it verbatim.

## Problem

A nested partition is a directory inside its parent partition's index directory: `projects/big`
is `<index>/projects/big/`, beside `<index>/projects/000000.parquet`. A source directory named
`projects/000000.parquet` and made a split point (`--split projects/000000.parquet`, or any
`--split-depth 2` over such a tree) would need `<index>/projects/000000.parquet/` to be a
directory where the parent partition writes its first chunk, and the run fails or the two
clobber each other depending on which is written first. `RESERVED_INDEX_NAMES` and
`crawl::build_split_work_queue` guard only names at the index root.

The `directory-summary` cycle added the same guard for its own names: `resolve_split_points`
refuses a split point below the top level named `.xdu-dirs` or `.xdu-dirs.partial`
(`src/layout.rs`). Chunk names (`NNNNNN.parquet`, `NNNNNN.parquet.partial`) have no such guard.

## Why it was deferred

Pre-existing since nested partitions landed; found while adding the summary's guard, whose
appetite did not cover chunk names. Real trees rarely hold a directory named like a chunk.

## Outcome / vision

A split point below the top level whose name is a chunk name is refused before the marker is
cleared, with an error naming it, as the summary's names are.

## Sketch of the acceptance criteria

- **R1** — IF a split point below the top level is named `NNNNNN.parquet` or
  `NNNNNN.parquet.partial`, THEN `xdu` SHALL refuse the run before the marker is cleared, naming
  the split point.

## Notes

- Related: `layout::resolve_split_points`'s summary-name refusal; `lib::RESERVED_INDEX_NAMES`.
- Found by: `directory-summary` P2.
