# Checking drag performance

## Windows

Run this from the repository root on Windows with the native Rust build tools.
The first build may download Cargo dependencies.

```powershell
cargo test --release --locked profile_hidden_drag -- --ignored --nocapture --test-threads=1
```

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

- **Native placement** covers the Windows position change and event dispatch.
- **Widget draw** covers window styling, egui layout and tessellation.
- **Complete step** covers both. The check fails if p95 reaches 8.33 ms, the
  time between updates at 120 Hz.

The check also reports UI thread cycles per 120 moves. Compare repeated release
runs on the same PC under similar load. Cycle counts depend on the processor.
The test runs as fast as possible and does one draw per move. It excludes mouse
pickup, GPU presentation, compositor latency and mixed-DPI monitor crossings.
