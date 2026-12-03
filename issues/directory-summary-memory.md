---
status: unshaped
kind: feature
appetite: small
---

# Bound the crawler's directory-summary memory on partitions with millions of directories

> **Pre-shaped candidate, not a contract.** `/xdu-feature` promotes this into `spec/{slug}/GOAL.md`,
> where appetite, non-goals and the R-IDs get negotiated. Do not copy it verbatim.

## Problem

`summary::DirRollup` holds every directory of the partition a driver is writing until the
partition finishes, then sorts and encodes them (`spec/directory-summary/PLAN.md` §2.2). Measured
on the `support` partition of the project snapshot index (22.1M files, 2.83M directory rows): 160
bytes per directory, 453 MB, plus the 71 MB encoded summary at the end. A partition of 20 million
directories, the size the largest recorded partition implies (192M files, `src/bin/xdu.rs`),
holds about 3.2 GB per driver writing one. A crawl of such a partition on a small allocation,
which works without summaries, can now be killed for memory.

The cycle's bench A/B (`bench/results/comparison-directory-summary-{s5,s1,s4}.json`) found peak RSS within
±10% of `main` on every shape, but the bench trees hold few directories per partition, so they do
not exercise this cost.

## Why it was deferred

The cycle measured hold-and-sort against writing rows in walk order and kept hold-and-sort: walk
order read 3.5–10× the row groups per lookup. Bounding memory needs sorted runs spilled to disk and
merged, which locally fits the `.partial` but over S3 conflicts with the writer's rule that nothing
is staged on local disk; that trade wants its own cycle.

## Outcome / vision

A driver's summary memory has a ceiling independent of the partition's directory count, the
summary stays sorted, and an S3 build either streams the merge as a multipart upload or states
where it stages.

## Sketch of the acceptance criteria

- **R1** — WHILE a partition holds more directories than a threshold, the crawler SHALL hold no
  more than a fixed number of summary rows in memory.
- **R2** — The summary written SHALL read the same rows in the same order as an unbounded build.
- **R3** — The peak RSS SHALL be measured on a bench shape with millions of directories in one
  partition (a new scenario), against `main`.

## Notes

- Related: [`directory-summary.md`](directory-summary.md); `spec/directory-summary/PLAN.md` §2.2
  and §5.
- Found by: `directory-summary` P6.
