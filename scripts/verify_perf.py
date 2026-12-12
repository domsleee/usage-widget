"""Compare offline release tests in fresh processes. See docs/performance.md."""
import argparse
import io
import json
import math
import os
from pathlib import Path
import platform
import shutil
from statistics import median
import subprocess
import sys
import tempfile
import zipfile

ROOT = Path(__file__).resolve().parents[1]
CASES = {"warm": 21, "growing": 21, "recent": 21, "large": 1, "populated": 3, "duplicates": 3}
# Relative allowance and minimum absolute allowance. See docs/performance.md.
LIMITS = {"cpu_ms": (0.20, 32), "peak_mib": (0.12, 3), "median_ms": (0.25, 3)}


def git(*args):
    return subprocess.check_output(["git", *args], cwd=ROOT)


def revision(ref):
    return git("rev-parse", "--verify", "--end-of-options", ref + "^{commit}").decode().strip()


def baseline():
    for ref in ("origin/main", "main"):
        if subprocess.run(["git", "rev-parse", "--quiet", "--verify", ref], cwd=ROOT,
                          stdout=subprocess.DEVNULL).returncode == 0:
            return git("merge-base", "HEAD", ref).decode().strip()
    raise RuntimeError("Pass --base REV or fetch origin/main")


def adapt_legacy(tree):
    """Give pre-harness snapshots the dev dependencies and isolated test paths."""
    src = tree / "src"
    for filename in ("Cargo.toml", "Cargo.lock"):
        shutil.copy2(ROOT / filename, tree / filename)
    main = src / "main.rs"
    code = main.read_text(encoding="utf-8").replace(
        '#![cfg_attr(not(debug_assertions), windows_subsystem',
        '#![cfg_attr(all(not(test), not(debug_assertions)), windows_subsystem',
    )
    if "mod log_tests;" not in code:
        code += "\n#[cfg(test)]\nmod log_tests;\n"
    code = code.replace("#[cfg(all(test, unix))]\nmod log_tests;", "#[cfg(test)]\nmod log_tests;")
    main.write_text(code, encoding="utf-8")

    # Windows known folders ignore HOME. Redirect only the test snapshot, leaving
    # its original read, write, scan and pricing functions in place.
    paths = src / "paths.rs"
    paths.rename(src / "native_paths.rs")
    paths.write_text('''#[allow(dead_code)]
#[path = "native_paths.rs"] mod native;
pub use native::*;
pub fn home_dir() -> Option<std::path::PathBuf> { Some(crate::log_tests::home().unwrap()) }
pub fn cache_dir() -> Option<std::path::PathBuf> { Some(home_dir()?.join("cache")) }
pub fn data_local_dir() -> Option<std::path::PathBuf> { Some(home_dir()?.join("data")) }
''')
    roots = ("logs.rs",) if (src / "logs.rs").exists() else ("claude_estimate.rs", "codex_estimate.rs")
    for name in roots:
        path = src / name
        code = path.read_text(encoding="utf-8")
        if "std::env::home_dir()" not in code:
            raise RuntimeError(f"Cannot isolate the transcript root in {name}")
        path.write_text(code.replace("std::env::home_dir()", "crate::paths::home_dir()"),
                        encoding="utf-8")
    adapter = ROOT / "src/log_tests/checks.rs"
    if "pub fn fractions(" in (src / "claude_estimate.rs").read_text(encoding="utf-8"):
        adapter = ROOT / "scripts/perf_legacy.rs"
    shutil.copy2(adapter, src / "log_tests/checks.rs")


def snapshot(rev, tree):
    archive = git("archive", "--format=zip", rev, "src", "assets", "Cargo.toml", "Cargo.lock", "scripts")
    with zipfile.ZipFile(io.BytesIO(archive)) as files:
        files.extractall(tree)
    # Run exactly the same fixture sizes and timing boundaries on both sides.
    harness = tree / "src/log_tests"
    harness.mkdir(exist_ok=True)
    legacy = not (harness / "resources.rs").exists()
    if legacy:
        adapt_legacy(tree)
    shutil.copy2(ROOT / "src/log_tests.rs", tree / "src/log_tests.rs")
    shutil.copy2(ROOT / "src/log_tests/resources.rs", harness / "resources.rs")

    # Distinct Cargo targets prevent a snapshot from replacing a local build.
    name = "usage-widget-perf-" + rev[:12]
    with (tree / "Cargo.toml").open("a", encoding="utf-8") as manifest:
        manifest.write(f'\n[[bin]]\nname = "{name}"\npath = "src/main.rs"\n')
    return name, legacy


def build(rev, directory):
    directory.mkdir()
    tree = directory / "source" if rev else ROOT
    name, legacy = snapshot(rev, tree) if rev else ("usage-widget", False)
    result = subprocess.check_output([
        "cargo", "test", "--release", "--no-run", "--locked", "--bin", name,
        "--message-format=json-render-diagnostics", "--target-dir", str(ROOT / "target"),
    ], cwd=tree, encoding="utf-8")
    executable, = [Path(m["executable"]) for m in map(json.loads, result.splitlines())
                   if m.get("executable") and m["profile"]["test"]]
    return Path(shutil.copy2(executable, directory / executable.name)), legacy


def sample(binary, case):
    suffix = "" if case == "warm" else "_" + case
    output = subprocess.run(
        [binary, "--exact", "log_tests::profile_logs" + suffix, "--ignored", "--nocapture"],
        capture_output=True, encoding="utf-8", timeout=180,
    )
    if output.returncode:
        raise RuntimeError(output.stdout + output.stderr)
    records = [json.loads(line.split("WIDGET_PERF ", 1)[1])
               for line in output.stdout.splitlines() if "WIDGET_PERF " in line]
    if (len(records) != 1 or not isinstance(records[0], dict)
            or records[0].get("name") != case or records[0].get("samples") != CASES[case]):
        raise RuntimeError(f"Missing or unexpected benchmark result for {case}: {output.stdout}")
    record = records[0]
    for metric in LIMITS:
        value = record.get(metric)
        if type(value) not in (float, int) or not math.isfinite(value) or value <= 0:
            raise RuntimeError(f"Invalid {metric} for {case}")
    return record


def compare(pairs, metric):
    relative, floor = LIMITS[metric]
    base = [p["base"][metric] for p in pairs]
    candidate = [p["candidate"][metric] for p in pairs]
    deltas = [b - a for a, b in zip(base, candidate)]
    delta = median(deltas)
    allowance = max(floor, median(base) * relative)
    spread = median(abs(d - delta) for d in deltas)
    return {
        "base": median(base), "candidate": median(candidate),
        "base_range": [min(base), max(base)], "candidate_range": [min(candidate), max(candidate)],
        "paired_delta": delta, "paired_mad": spread, "allowance": allowance,
        "regressed": delta > allowance,
    }


def verify(args, report):
    base = revision(args.base) if args.base else baseline()
    candidate = revision(args.candidate) if args.candidate else None
    report.update(base=base, candidate=candidate or "working tree", head=revision("HEAD"),
                  platform=platform.platform(), runs=args.runs, cases={})
    print(f"Comparing {base[:12]} with {report['candidate']}", flush=True)
    failed = False
    # Windows virus scanners can briefly hold a test executable open after exit.
    cleanup = {"ignore_cleanup_errors": True} if os.name == "nt" and sys.version_info >= (3, 10) else {}
    with tempfile.TemporaryDirectory(prefix="widget-perf-", **cleanup) as temp:
        current, current_legacy = build(candidate, Path(temp) / "current")
        if not candidate:
            # Exclude the real Windows drag and unrelated Node subprocess tests.
            subprocess.run([
                current, "--quiet", "--skip", "dpi::tests::",
                "--skip", "renewal_lookup::process::",
            ], cwd=ROOT, check=True, timeout=180)
        if base == candidate:
            previous, base_legacy = current, current_legacy
        else:
            previous, base_legacy = build(base, Path(temp) / "base")
        report["legacy_adapted"] = current_legacy or base_legacy
        for case in [args.case] if args.case else CASES:
            pairs = []
            result = report["cases"][case] = {"pairs": pairs}
            for i in range(args.runs):
                order = [("base", previous), ("candidate", current)]
                if i % 2:
                    order.reverse()
                pairs.append({side: sample(binary, case) for side, binary in order})
            metrics = result["metrics"] = {m: compare(pairs, m) for m in LIMITS}
            for name, m in metrics.items():
                label = "FAIL" if m["regressed"] else "PASS"
                failed |= m["regressed"]
                print(f"{label} {case} {name}  {m['base']:.2f} -> {m['candidate']:.2f}  "
                      f"paired change {m['paired_delta']:+.2f}  MAD {m['paired_mad']:.2f}  "
                      f"limit +{m['allowance']:.2f}", flush=True)
    return int(failed)


def job_summary(report, stream):
    if report["status"] == "error":
        print("Performance verification failed before a valid comparison. See the job log.", file=stream)
        return
    if report["legacy_adapted"]:
        print("Legacy scanner comparison uses the current build settings and lockfile.", file=stream)
    print(f"### Scanner performance ({report['runs']} pairs per workload)", file=stream)
    print("| Workload | Metric | Base | Candidate | Paired change | Limit | Result |", file=stream)
    print("|---|---|---:|---:|---:|---:|---|", file=stream)
    for case, result in report["cases"].items():
        for name, m in result["metrics"].items():
            label = "**FAIL**" if m["regressed"] else "Pass"
            print(f"| {case} | {name} | {m['base']:.2f} | {m['candidate']:.2f} | "
                  f"{m['paired_delta']:+.2f} | +{m['allowance']:.2f} | {label} |", file=stream)
    print("\nMedians are shown. The JSON artifact includes every reading and range.", file=stream)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--base", help="Git revision (defaults to the merge base with origin/main or main)")
    parser.add_argument("--candidate", help="Replay a historical revision instead of the working tree")
    parser.add_argument("--case", choices=CASES, help="Run one workload instead of all six")
    parser.add_argument("--runs", type=int, default=5, help="Odd number of pairs per workload (default 5)")
    parser.add_argument("--output", type=Path, default=ROOT / "target/performance.json")
    args = parser.parse_args()
    if args.runs < 3 or args.runs % 2 == 0:
        parser.error("--runs must be odd and at least 3")
    report = {}
    try:
        status = verify(args, report)
    except (OSError, subprocess.SubprocessError, RuntimeError, ValueError, KeyError, TypeError) as error:
        print(f"Performance verification failed: {error}", file=sys.stderr)
        report["error"] = str(error)
        status = 2
    report["status"] = ["passed", "regressed", "error"][status]
    args.output.parent.mkdir(parents=True, exist_ok=True)
    args.output.write_text(json.dumps(report, indent=2) + "\n", encoding="utf-8")
    if os.environ.get("GITHUB_STEP_SUMMARY"):
        with open(os.environ["GITHUB_STEP_SUMMARY"], "a", encoding="utf-8") as stream:
            job_summary(report, stream)
    print(f"{report['status'].upper()} - {args.output}")
    return status


if __name__ == "__main__":
    sys.exit(main())
