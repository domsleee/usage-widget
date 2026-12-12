# Checking drag performance

## Windows

Run this from the repository root on Windows with the native Rust build tools.
The first build may download Cargo dependencies.

```powershell
cargo test --release --locked -- --ignored --exact dpi::tests::profile::profile_hidden_drag --nocapture
```

Run this test alone. The monitor test creates another winit event loop,
and winit permits only one per process. Avoid `--include-ignored`.

Expect one passing test named `dpi::tests::profile::profile_hidden_drag`.
Other platforms compile it out, so a report with zero tests gives no result.

The test creates one hidden, inactive window outside the taskbar. It moves only
that window, without sending input, capturing the mouse or opening the installed
widget. A synthetic Claude card replaces the provider worker. No account, saved
settings, update checks or instance lock are involved.

Two warm-up sweeps precede 60 timed sweeps of 120 two-pixel moves. Each move
must deliver exactly one winit position event at the target. The widget must
defer content sizing until release, stay hidden and unfocused, and keep its
size. The run reports median and p95 wall time for three parts of the check.

- **Native placement** covers hidden-window position changes and event dispatch.
- **Widget draw** covers window styling, egui layout and tessellation at scale 1.0.
- **Complete step** covers both. Release builds fail if p95 reaches
  8.33 ms, the time between updates at 120 Hz.

The check also reports UI thread cycles per 120 moves. Compare repeated release
runs on the same PC under similar load. Cycle counts depend on the processor.
The test runs as fast as possible and does one draw per move. It excludes mouse
pickup, GPU presentation, compositor latency and mixed-DPI monitor crossings.

## macOS

`cargo test --locked drag` checks input handling without a visible window.
It includes a missing mouse-up followed by hover, refresh and another drag.

The separate [native drag profiler](../scripts/profile-macos.py) **moves the
system pointer**. Use it only on an idle desktop with Accessibility access.
`--show-window` adds a temporary menu bar icon and can move focus to the test
widget. The default check stays windowless.

```sh
python3 scripts/profile-macos.py target/widget-before target/release/usage-widget \
    --show-window --drag --seconds 1 --runs 3 --save-drag-cpu 25
```

Save a copy of the earlier release binary as `target/widget-before` before
rebuilding. The example requires a 25% median CPU saving. CPU and window
tracking cover the same 120 moves over one second, excluding startup, the
initial press and settling. Rebuild the baseline measurements with the same
driver when comparing with older results.

The driver checks for hardware input throughout the run. If interrupted, it
releases the synthetic button and skips cursor restoration. It rejects a run
over 1.05 seconds or more than six samples late by a full 120 Hz interval.
Window positions measure tracking accuracy. They cannot establish how
smoothly frames reached the display.
