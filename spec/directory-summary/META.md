# META — Directory summary: per-directory rollups written with the index

> **Harness feedback log** for this feature — the producer artifact of the factory's self-improvement
> loop. Written by the lifecycle skills (`xdu-feature` / `xdu-plan` / `xdu-build` / `xdu-review`) when the
> **skillset itself** costs something; read by `xdu-publish` (surfaced in the PR) and applied by
> `/xdu-harness`. This file is **orthogonal** to the `GOAL → PLAN → TECH → REVIEW` spine — it is about
> the *toolchain*, not the feature — and is retained on merge like the rest of `spec/{slug}/`.
>
> **Silence is the default.** The bar for a finding is one test: *was this the **skill's** fault — not
> mine, not the task's?* A merely-hard task, a self-inflicted error, or a one-off content/code issue
> (that belongs in `GOAL.md` / `REVIEW.md`) is **not** a finding. The blind `xdu-review` correctness
> reviewer never reads this file — it would leak author intent.

- **slug:** directory-summary

## What worked well

- `xdu-build` Step 2.3 (scope the class, not the instance) found a second site of review F1, the
  unscoped directory listing in `directory_routed`, which the review had not named.

## Friction findings

Zero or more findings, appended below — each a markdown **section** so appending is a low-corruption
operation and a stdlib parser reads them (`uv run --with pyyaml python .agents/factory/bin/meta_status.py
spec/{slug}/META.md`). Skills always write `status=open`; only `/xdu-harness` flips it. `target` is a
best-guess file with **no line number** (re-derive the exact edit at apply time to avoid staleness). If
an equivalent finding already exists, append "· seen again" to its title instead of duplicating —
recurrence is signal, not bloat.

Field enums — `severity`: `high` (a safety / gate / correctness gap) `| medium | low`; `category`:
`instruction | steering | tooling | template | missing-guidance`; `status`: `open` (written by skills)
`| applied | rejected | deferred` (written by `/xdu-harness`).

Schema (copy one block per finding, appending it **after** this fence — the fence is illustrative and
is skipped by the parser):

```markdown
## F1 — <one-line title of the skillset problem>
`origin=<skill>:<step> severity=<high|medium|low> category=<instruction|steering|tooling|template|missing-guidance> status=open target=<best-guess file>`
- **What happened:** <what the skill made you do, or fail to do>.
- **Skill cause:** <why this is the instructions' fault — not yours, not the task's>.
- **Recommended fix:** <the concrete change to the skill / template / script>.
- **Confidence:** <high|med|low> · **Effort:** <small|medium|large>
```

<!-- Real findings are appended below this line by the lifecycle skills. -->

## F1 — Build commit step stages untracked files with `git add -A` · seen again
`origin=xdu-build:7 severity=low category=instruction status=open target=.agents/skills/xdu-build/SKILL.md`
- **What happened:** Step 7 says `git add -A`; this clone holds untracked operator data at the root
  (`Examples/`, `Indexes/`, `RUNS/` with binaries and indexes, `slurm-*.out`), which that command
  would have committed into the branch. Staged with `git add -u` plus the new file instead.
- **Skill cause:** the instruction is unconditional and assumes every untracked file is the
  phase's own; Step 1's clean-tree check reads the injected status, untracked entries included,
  and does not say whether they block.
- **Recommended fix:** stage the phase's touched paths (or `git add -u` plus named new files), and
  show `git status --porcelain` before the commit.
- **Confidence:** high · **Effort:** small
