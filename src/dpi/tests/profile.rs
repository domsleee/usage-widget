//! Offline Windows drag workload. See docs/drag-performance.md.
use super::*;
use crate::{
    App, Provider,
    display_tests::{personal_slot, widget_ctx},
    egui, load_logos,
};
use std::time::{Duration, Instant};
use windows_sys::Win32::System::{
    Threading::GetCurrentThread, WindowsProgramming::QueryThreadCycleTime,
};
use winit::platform::pump_events::EventLoopExtPumpEvents;

#[derive(Default)]
struct Replay {
    window: Option<Window>,
    moves: Vec<PhysicalPosition<i32>>,
}

impl ApplicationHandler for Replay {
    fn resumed(&mut self, el: &ActiveEventLoop) {
        let window = hidden_window(el, PhysicalSize::new(250, 160));
        install(crate::hwnd(&window).unwrap());
        self.window = Some(window);
    }

    fn window_event(&mut self, _: &ActiveEventLoop, _: WindowId, event: WindowEvent) {
        match event {
            WindowEvent::Moved(pos) => self.moves.push(pos),
            WindowEvent::Focused(true) => panic!("hidden test window received focus"),
            _ => {}
        }
    }
}

// GetThreadTimes was too coarse for short bursts between native moves.
// Compare cycles on the same machine, without assuming a clock frequency.
fn thread_cycles() -> u64 {
    let mut cycles = 0;
    // SAFETY: this thread owns the pseudo-handle and the output is writable.
    unsafe { assert_ne!(QueryThreadCycleTime(GetCurrentThread(), &mut cycles), 0) };
    cycles
}

#[test]
#[ignore = "run alone with cargo test --release --locked -- --ignored --exact dpi::tests::profile::profile_hidden_drag --nocapture"]
fn profile_hidden_drag() {
    const STEPS: usize = 120;
    const SWEEPS: usize = 60;
    let mut event_loop = EventLoop::builder().with_any_thread(true).build().unwrap();
    let mut replay = Replay::default();
    let mut pump = |replay: &mut Replay| {
        event_loop.pump_app_events(Some(Duration::ZERO), replay);
    };
    pump(&mut replay);
    let window = replay.window.as_ref().unwrap();
    let handle = crate::hwnd(window).unwrap();
    let size = window.outer_size();
    let monitor = window.current_monitor().unwrap();
    let center = monitor.position().x + monitor.size().width as i32 / 2;
    let y = monitor.position().y + monitor.size().height as i32 / 2 - size.height as i32 / 2;
    let x = center - size.width as i32 / 2 - STEPS as i32;
    window.set_outer_position(PhysicalPosition::new(x, y));
    pump(&mut replay);

    let ctx = widget_ctx();
    let (mut app, _, _) = App::for_test(vec![Provider::Claude]);
    app.slots.insert(Provider::Claude, personal_slot());
    app.logos = load_logos(&ctx);
    let inner = replay.window.as_ref().unwrap().inner_size();
    let card = egui::vec2(inner.width as f32, inner.height as f32);
    let mut draw = |window: &Window| {
        let input = egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, card)),
            ..Default::default()
        };
        let mut output = ctx.run_ui(input, |ui| app.draw_widget(ui, window));
        output.textures_delta.clear();
        let primitives = ctx.tessellate(output.shapes, output.pixels_per_point);
        assert!(!primitives.is_empty());
        output.viewport_output[&egui::ViewportId::ROOT]
            .commands
            .iter()
            .any(|cmd| matches!(cmd, egui::ViewportCommand::InnerSize(_)))
    };
    // Extra height makes sizing observable on either side of the move loop.
    assert!(draw(replay.window.as_ref().unwrap()));
    pump(&mut replay);
    let mut steps = Vec::with_capacity(STEPS * (SWEEPS + 2));
    let mut placement = Vec::with_capacity(steps.capacity());
    let mut drawing = Vec::with_capacity(steps.capacity());

    // Never call drag_window here: it releases mouse capture. Only our hidden
    // HWND receives these notifications; movement uses SWP_NOACTIVATE.
    unsafe { SendMessageW(handle as HWND, WM_ENTERSIZEMOVE, 0, 0) };
    assert!(moving(handle));
    let mut sweep = |forward: bool| {
        for step in 1..=STEPS {
            let offset = if forward { step } else { STEPS - step };
            let target = PhysicalPosition::new(x + 2 * offset as i32, y);
            replay.moves.clear();
            let start = Instant::now();
            replay.window.as_ref().unwrap().set_outer_position(target);
            pump(&mut replay);
            let moved = Instant::now();
            assert_eq!(replay.moves, [target], "expected exactly one native move");

            // Run the normal style, layout and tessellation work once per
            // move. No GL surface, presentation, worker or persisted state.
            assert!(!draw(replay.window.as_ref().unwrap()), "resized mid-drag");
            let done = Instant::now();
            placement.push(moved - start);
            drawing.push(done - moved);
            steps.push(done - start);
        }
        let window = replay.window.as_ref().unwrap();
        assert_eq!(window.outer_position().unwrap(), replay.moves[0]);
        assert_eq!(window.outer_size(), size);
        assert_eq!(window.is_visible(), Some(false));
        assert!(!window.has_focus());
    };
    sweep(true);
    sweep(false);
    let before = thread_cycles();
    for i in 0..SWEEPS {
        sweep(i % 2 == 0);
    }
    let cycles = thread_cycles() - before;
    unsafe { SendMessageW(handle as HWND, WM_EXITSIZEMOVE, 0, 0) };
    assert!(!moving(handle));
    assert!(
        draw(replay.window.as_ref().unwrap()),
        "sizing did not resume"
    );
    assert!(cycles > 0);
    println!(
        "Hidden drag: {} moves, {:.2} million UI thread cycles per 120 moves",
        STEPS * SWEEPS,
        cycles as f64 / SWEEPS as f64 / 1e6,
    );
    let report = |name: &str, samples: &mut [Duration]| {
        let timed = &mut samples[2 * STEPS..]; // discard two warm-up sweeps
        timed.sort_unstable();
        let median = timed[timed.len() / 2];
        let p95 = timed[timed.len() * 95 / 100 - 1];
        println!("{name}: median {median:?}, p95 {p95:?}");
        p95
    };
    report("Native placement", &mut placement);
    report("Widget draw", &mut drawing);
    let p95 = report("Complete step", &mut steps);
    if !cfg!(debug_assertions) {
        assert!(
            p95 < Duration::from_secs_f64(1.0 / 120.0),
            "missed the 120 Hz step budget"
        );
    }
}
