#!/usr/bin/env python3
"""Compare macOS release binaries with the same offline Claude fixture.

    cargo build --release --locked
    cp target/release/usage-widget target/widget-before
    # Make changes and rebuild, then run
    python3 scripts/profile-macos.py target/widget-before target/release/usage-widget --save-mib 5

Each run briefly opens a separate widget. Leave the pointer outside it.
Use --seconds 75 to include clock changes. Add --cached-responses 100000 to
exercise peak memory when both scanner caches already contain response IDs.
The separate log benchmark runs
without a window and checks the totals on every iteration.

    cargo test --release --locked profile_logs -- --ignored --nocapture --test-threads=1
"""
import argparse
import ctypes as c
import json
import os
from pathlib import Path
import shutil
from statistics import median
import subprocess
import sys
import tempfile
import time


# sys/resource.h, rusage_info_v4. CPU times are Mach ticks on Apple silicon.
class Usage(c.Structure):
    _fields_ = [("uuid", c.c_ubyte * 16)] + [
        (field, c.c_uint64) for field in (
            "user", "system", "idle", "interrupt", "pageins", "wired",
            "resident", "footprint", "started", "exited",
        )
    ] + [
        ("child_io_and_qos", c.c_uint64 * 18),
        ("lifetime_max_phys_footprint", c.c_uint64),
        ("counters", c.c_uint64 * 6),
    ]


def sample(process):
    info = Usage()
    if process.poll() is not None or lib.proc_pid_rusage(process.pid, 4, c.byref(info)):
        raise RuntimeError("Could not sample the test widget. Is the macOS desktop available?")
    seconds = (info.user + info.system) * timebase[0] / timebase[1] / 1e9
    return seconds, info.footprint / 2**20, info.lifetime_max_phys_footprint / 2**20


def fixture(home, cached_responses=0):
    settings = home / "Library/Application Support/usage-widget"
    settings.mkdir(parents=True)
    (settings / "config.toml").write_text(
        "[copilot]\nenabled=false\n[codex]\nenabled=false\n[claude]\napi=false\nestimate=true\n"
    )
    claude = home / ".claude"
    projects = claude / "projects"
    projects.mkdir(parents=True)
    # A local profile avoids querying the user's keychain.
    (claude / ".credentials.json").write_text('{"claudeAiOauth":{"subscriptionType":"pro"}}')
    now = int(time.time())
    if cached_responses:
        cache = home / "Library/Caches/usage-widget"
        cache.mkdir(parents=True)
        scan = {"files": {}, "seen": {f"msg_{i:024x}": now for i in range(cached_responses)}, "windows": {}}
        spend = {"window": now + 86400, "dollars": 0, "scan": scan}
        (cache / "claude-estimate.json").write_text(json.dumps(scan))
        (cache / "claude-spend.json").write_text(json.dumps(spend))
    (claude / "usage-widget-statusline.json").write_text(json.dumps({"rate_limits": {
        "five_hour": {"used_percentage": 42, "resets_at": now + 3600},
        "seven_day": {"used_percentage": 21, "resets_at": now + 86400},
    }}))
    (projects / "test.jsonl").write_text(json.dumps({
        "type": "assistant", "timestamp": time.strftime("%Y-%m-%dT%H:%M:%SZ", time.gmtime()),
        "message": {"id": "test", "model": "opus", "usage": {"input_tokens": 1000000}},
    }) + "\n")


def measure(binary, home, seconds, cached_responses):
    fixture(home, cached_responses)
    exe = shutil.copy2(binary, home / "usage-widget")
    env = dict(
        os.environ, HOME=str(home), TMPDIR=str(home),
        USAGE_WIDGET_AUTO_UPDATE="0", USAGE_WIDGET_REFRESH_MINS="5",
    )
    null = subprocess.DEVNULL  # A terminal makes a release build relaunch and detach.
    with subprocess.Popen([exe], env=env, stdin=null, stdout=null, stderr=null) as process:
        try:
            time.sleep(3)  # Let the first fetch, animations and graphics buffers settle.
            cpu, _, _ = sample(process)
            start = time.monotonic()
            memory = []
            while time.monotonic() - start < seconds:
                time.sleep(0.1)
                after, mib, peak = sample(process)
                memory.append(mib)
            idle = 100 * (after - cpu) / (time.monotonic() - start)
            cache = home / "Library/Caches/usage-widget"
            spend = json.loads((cache / "claude-spend.json").read_text())
            estimate = json.loads((cache / "claude-estimate.json").read_text())
            if (spend["dollars"] != 5 or "test" not in estimate["seen"]
                    or len(estimate["seen"]) != cached_responses + 1
                    or spend["scan"]["seen"] != estimate["seen"]):
                raise RuntimeError("The widget did not process the fixture")
            return median(memory), peak, cpu * 1000, idle
        finally:
            process.terminate()


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("before", type=Path)
    parser.add_argument("after", type=Path)
    parser.add_argument("--runs", type=int, default=3)
    parser.add_argument("--seconds", type=int, default=3, help="idle sample length per run")
    parser.add_argument("--cached-responses", type=int, default=0, help="preload both Claude caches")
    parser.add_argument("--save-mib", type=float, help="fail below this median footprint saving")
    args = parser.parse_args()
    if sys.platform != "darwin" or min(args.runs, args.seconds) < 1 or args.cached_responses < 0:
        parser.error("Requires macOS, positive runs and seconds, and a nonnegative cache size")
    lib = c.CDLL(None)
    timebase = (c.c_uint32 * 2)()
    lib.mach_timebase_info(timebase)
    results = [[], []]
    for run in range(args.runs):
        for i in [0, 1] if run % 2 == 0 else [1, 0]:
            binary = [args.before, args.after][i]
            with tempfile.TemporaryDirectory() as tmp:
                mib, peak, startup, idle = measure(binary, Path(tmp), args.seconds, args.cached_responses)
            results[i].append((mib, peak))
            print(
                f"{binary}   {mib:.2f} MiB   peak {peak:.2f} MiB   "
                f"first 3s CPU {startup:.1f} ms   idle CPU {idle:.3f}%",
                flush=True,
            )
    before, after = [list(map(median, zip(*runs))) for runs in results]
    saved = before[0] - after[0]
    print(f"Median physical footprint saving {saved:.2f} MiB, peak saving {before[1] - after[1]:.2f} MiB")
    if args.save_mib is not None and saved < args.save_mib:
        sys.exit(f"Expected at least {args.save_mib} MiB")
