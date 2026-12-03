---
status: unshaped
kind: fix
appetite: small
---

# `xdu-du PATH` from summaries drops a file whose lossy path names a directory too

> **Pre-shaped candidate, not a contract.** `/xdu-feature` promotes this into `spec/{slug}/GOAL.md`,
> where appetite, non-goals and the R-IDs get negotiated. Do not copy it verbatim.

## Problem

The index stores a non-UTF-8 name lossily, so distinct source names can share one stored path: a
file `b/bad\xfd` and directories `b/bad\xff/z1` and `b/bad\xfe/z2` are all stored under
`…/b/bad\u{FFFD}`. The file-row scan behind `xdu-du PATH` sums rows with
`path = ? OR starts_with(path, ?/)`, so it counts the file stored at exactly that path and the
files below the directories. The summary route, `DuIndex::summary_path` (`src/du.rs`), returns the
summed directory rows as soon as one summary row has `path = ?` and never adds the file row at
that path, because a summary describes directories only.

Measured on a 99-byte file and two directories under that collision: `xdu-du -c` on the path
prints 8192 from the summaries and 12288 from the file rows (a marker copy without `dir_summary`,
and the pre-feature build `c6e3089` on the same index). The `total` line differs by the same
amount, with and without `-u`, in the default and `--split` layouts. An `s3://` index admits the
same nested names. `xdu-view` is not affected: its listing unions file and directory entries by
name.

## Why it was deferred

Introduced by the `directory-summary` cycle (main answers 12288), found by its third review
(F3-1). It needs a non-UTF-8 file name and a non-UTF-8 directory name that collide under lossy
conversion in one directory, and the human accepted it as a known lossy-name limitation rather
than open a fourth build cycle. Lossy paths are already ambiguous in every reader: the stored
path names neither source entry exactly.

## Outcome / vision

`xdu-du PATH` prints the same bytes from the summaries as from the file rows when a stored path
names a file and a directory at once, either by adding the file rows at exactly that path to the
summary answer or by falling back to the file rows when such a row exists.

## Sketch of the acceptance criteria

- **R1** — WHEN `xdu-du` answers a PATH from summaries and a file row is stored at exactly that
  path, the printed size SHALL include that file, matching the file-row scan, on a local and an
  `s3://` index.
- **R2** — A test SHALL build the colliding tree (skipping where the filesystem rejects non-UTF-8
  names) and compare the two routes for that PATH and for `total`.

## Notes

- Related: `spec/directory-summary/REVIEW.md` cycle 3, F3-1; `du::DuIndex::paths`.
- Found by: `directory-summary` review cycle 3.
