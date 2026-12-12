# Checking scanner performance

Run `python scripts/verify_perf.py` on Windows or `python3 scripts/verify_perf.py`
on macOS from a Git checkout. Use Python 3.9 or later and stable Rust with the
native build tools. Cargo may download dependencies on the first build.

The command runs the release tests and compares your working tree with its
merge base with `origin/main` (or local `main`). Use `--base REV` to choose a
different commit. Both builds use the same fixtures on the same machine. The
runner extracts the reference into a temporary directory, leaving your checkout
in place. For the original scanner it also supplies the current build manifest,
test paths and a small adapter to call its separate estimate and spend APIs.
The report marks these runs with `legacy_adapted: true`. They compare scanner
code using the same dependencies and release settings. Use two revisions
with native benchmark support to measure changes to the build itself.

The checks use synthetic transcripts and temporary caches. They need no
accounts, API calls, agents or model tokens. They run without showing the
widget or moving the pointer. The runner skips the Windows monitor
drag test and the Node.js process tests. Startup, idle GUI memory, GPU usage
and network time are outside this check.

## What counts as a regression

The runner measures each workload in a fresh process five times per build,
alternating which build runs first in each pair. For each metric it subtracts
the base value from the candidate in each pair. The check fails if the median
of those changes exceeds **both** limits in its row. The percentage applies to
the baseline median. One slow run cannot fail the check on its own.

| Metric | Relative limit | Minimum increase |
| --- | ---: | ---: |
| Process CPU time across the measured operations | 20% | 32 ms |
| Peak resident memory | 12% | 3 MiB |
| Median elapsed time per operation | 25% | 3 ms |

These are initial widget budgets. In a five-pair same-build run on Apple
silicon the largest absolute median changes across workloads were 17.2 ms
of CPU, 0.1 MiB of memory and 1.1 ms of elapsed time, rounded up. The floors
leave room for timer precision, allocator variation and scheduling noise.
Check a new runner with `--base HEAD --candidate HEAD` before adjusting the
limits. Use `--runs 9` for a closer call.

CPU includes user and kernel time in the measured blocks. Memory includes
setup through the last block, measured by peak working set on Windows and
maximum RSS on macOS. File generation for the large fixtures happens outside
the timed blocks. The tests check actual spend, history, cache contents and
file offsets so missing work cannot masquerade as a speedup.

| Workload | Work per process |
| --- | --- |
| `warm` | 21 unchanged refreshes with 2 active files and 2,000 expired files |
| `growing` | Same tree, appending 1,000 events per provider before each refresh |
| `recent` | 21 unchanged refreshes with all 2,002 files recent |
| `large` | One sequence of reads, partial lines, updates and rollover with 128 MiB of extra logs |
| `populated` | Three refreshes with 100,000 Claude IDs already cached |
| `duplicates` | Same cache plus a new file replaying all 100,000 IDs |

The last two workloads add one billable response. Their median time mostly
reflects the two unchanged refreshes. CPU and peak memory cover the replay too.

## Results and CI

Exit code 0 means all checks passed, 1 means a regression, and 2 means the
run failed to produce valid evidence. The default report in
`target/performance.json` contains every pair, both medians and ranges,
the median paired change, its median absolute deviation and the limit used.
Use `--output PATH` to keep a separate report.

[GitHub Actions](../.github/workflows/performance.yml) runs the same check on
Windows and macOS for pull requests and merge queues. A pull request compares
the tested merge commit with its first parent. A merge queue supplies its own
base. Each job shows a summary and saves the JSON artifact.

Keep both jobs advisory while calibrating the budgets. Once the workflow is
on the default branch, run it manually several times with base `HEAD`. Check
the paired changes and their spread on both platforms before requiring these
jobs for merges.

Run `python -B scripts/test_verify_perf.py` for fast checks of the decision
logic. Use `--case duplicates` for just the replay workload. To check whether
a past change would trigger a failure, set `--base` to the known good revision
and `--candidate` to the suspected regression.

`--candidate` uses a committed snapshot and only runs the requested
benchmarks. Omit it for the ordinary release tests and working-tree changes.
