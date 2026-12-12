#!/usr/bin/env python3
"""Compare macOS release binaries with the same offline Claude fixture.

    cargo build --release --locked
    cp target/release/usage-widget target/widget-before
    # Make changes and rebuild, then run
    python3 scripts/profile-macos.py target/widget-before target/release/usage-widget

By default this runs the windowless usage command, which updates spend only.
Add --cached-responses 100000 to exercise populated caches. To measure the GUI
and both scanners, pass --show-window. This opens one widget per run.
Use --seconds 75 to include clock changes. Only set --save-mib when
testing a specific memory target.
Add --drag to move the system pointer for a one-second, 240-point drag per
run. Requires Accessibility access and an idle desktop. Reports widget CPU,
observed position changes and p95 distance from the target at 120 Hz.
CPU covers motion only. The Windows check uses a separate hidden window.
See docs/drag-performance.md for its command and measurement limits.

    python3 scripts/profile-macos.py target/widget-before target/release/usage-widget \
        --show-window --drag --seconds 1 --save-drag-cpu 25

The log tests exercise both scanners without opening a window.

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


def measure_cli(exe, env, cache, cached_responses):
    null = subprocess.DEVNULL
    with subprocess.Popen([exe, "usage"], env=env, stdin=null, stdout=null) as process:
        _, status, usage = os.wait4(process.pid, 0)
        process.returncode = os.waitstatus_to_exitcode(status)
        if process.returncode:
            raise subprocess.CalledProcessError(process.returncode, process.args)
    spend = json.loads((cache / "claude-spend.json").read_text())
    seen = spend["scan"]["seen"]
    if spend["dollars"] != 5 or "test" not in seen or len(seen) != cached_responses + 1:
        raise RuntimeError("The usage command did not process the fixture")
    # Darwin reports ru_maxrss in bytes. This includes shared resident pages.
    return usage.ru_maxrss / 2**20, (usage.ru_utime + usage.ru_stime) * 1000


def measure_window(exe, env, cache, cached_responses, seconds, driver):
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
            spend = json.loads((cache / "claude-spend.json").read_text())
            estimate = json.loads((cache / "claude-estimate.json").read_text())
            if (spend["dollars"] != 5 or "test" not in estimate["seen"]
                    or len(estimate["seen"]) != cached_responses + 1
                    or spend["scan"]["seen"] != estimate["seen"]):
                raise RuntimeError("The widget did not process the fixture")
            result = median(memory), peak, cpu * 1000, idle
            if driver:
                run = subprocess.run([driver, str(process.pid)], stdout=subprocess.PIPE)
                if run.returncode:
                    sys.exit("No drag comparison recorded")
                drag_cpu, changes, error, elapsed, missed = run.stdout.split()
                result += float(drag_cpu), int(changes), float(error), float(elapsed), int(missed)
            return result
        finally:
            process.terminate()


def compare(args, driver):
    results = [[], []]
    for run in range(args.runs):
        for i in [0, 1] if run % 2 == 0 else [1, 0]:
            binary = [args.before, args.after][i]
            with tempfile.TemporaryDirectory() as tmp:
                home = Path(tmp)
                fixture(home, args.cached_responses)
                exe = shutil.copy2(binary, home / "usage-widget")
                env = dict(os.environ, HOME=tmp, TMPDIR=tmp, USAGE_WIDGET_AUTO_UPDATE="0",
                           USAGE_WIDGET_REFRESH_MINS="5")
                cache = home / "Library/Caches/usage-widget"
                if args.show_window:
                    result = measure_window(exe, env, cache, args.cached_responses, args.seconds, driver)
                    detail = "{:.2f} MiB   peak {:.2f} MiB   first 3s CPU {:.1f} ms   idle CPU {:.3f}%"
                    if args.drag:
                        detail += ("   drag CPU {:.1f} ms   {} moves   p95 error {:.1f} pt"
                                   "   motion {:.1f} ms   {} missed deadlines")
                else:
                    result = measure_cli(exe, env, cache, args.cached_responses)
                    detail = "CLI peak RSS {:.2f} MiB   CPU {:.1f} ms"
            results[i].append(result)
            print(f"{binary}   {detail.format(*result)}", flush=True)
    before, after = [list(map(median, zip(*runs))) for runs in results]
    saved = before[0] - after[0]
    if args.show_window:
        print(f"Median physical footprint saving {saved:.2f} MiB, peak saving {before[1] - after[1]:.2f} MiB")
        if args.drag:
            reduction = 100 * (1 - after[4] / before[4])
            print(f"Median drag CPU {before[4]:.1f} -> {after[4]:.1f} ms ({reduction:.1f}% saved)")
            if args.save_drag_cpu is not None and reduction < args.save_drag_cpu:
                sys.exit(f"Expected at least {args.save_drag_cpu}% less drag CPU")
    else:
        print(f"Median CLI peak RSS saving {saved:.2f} MiB, CPU saving {before[1] - after[1]:.1f} ms")
    if args.save_mib is not None and saved < args.save_mib:
        sys.exit(f"Expected at least {args.save_mib} MiB")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("before", type=Path)
    parser.add_argument("after", type=Path)
    parser.add_argument("--show-window", action="store_true", help="launch visible GUI instances")
    parser.add_argument("--drag", action="store_true", help="move the system pointer to drag each test widget")
    parser.add_argument("--save-drag-cpu", type=float, help="required median drag CPU reduction in percent")
    parser.add_argument("--runs", type=int, default=3)
    parser.add_argument("--seconds", type=int, default=3, help="idle sample length per run")
    parser.add_argument("--cached-responses", type=int, default=0, help="preload both Claude caches")
    parser.add_argument("--save-mib", type=float, help="fail below this median memory saving")
    args = parser.parse_args()
    if sys.platform != "darwin" or min(args.runs, args.seconds) < 1 or args.cached_responses < 0:
        parser.error("Requires macOS, positive runs and seconds, and a nonnegative cache size")
    if args.drag and not args.show_window:
        parser.error("--drag requires --show-window")
    if args.save_drag_cpu is not None and not (args.drag and 0 <= args.save_drag_cpu <= 100):
        parser.error("--save-drag-cpu requires --drag and a percentage between 0 and 100")
    if args.show_window:
        lib = c.CDLL(None)
        timebase = (c.c_uint32 * 2)()
        lib.mach_timebase_info(timebase)
    if args.drag:
        with tempfile.TemporaryDirectory() as tmp:
            driver = Path(tmp) / "drag"
            subprocess.run(["clang", "-fobjc-arc", "-framework", "Foundation", "-framework", "CoreGraphics",
                            Path(__file__).with_name("drag-macos.m"), "-o", driver], check=True)
            compare(args, driver)
    else:
        compare(args, None)
