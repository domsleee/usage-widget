//! WindowServer moves the existing surface. Forwarding every position and raw
//! mouse delta to egui-winit also schedules a full layout and OpenGL swap.

use eframe::{EframeWinitApplication, UserEvent};
use objc2_app_kit::NSEvent;
use std::cell::Cell;
use winit::application::ApplicationHandler;
use winit::event::{DeviceEvent, DeviceId, MouseButton, StartCause, WindowEvent};
use winit::event_loop::{ActiveEventLoop, EventLoop};
use winit::platform::macos::{ActivationPolicy, EventLoopBuilderExtMacOS};
use winit::platform::run_on_demand::EventLoopExtRunOnDemand;
use winit::window::WindowId;

thread_local! {
    // The widget and winit both run on the main thread. Only a background
    // press starts a window drag. A press on a control still needs motion.
    static MOVING: Cell<bool> = const { Cell::new(false) };
}

pub(super) fn start() {
    MOVING.set(true);
}

fn left_down() -> bool {
    NSEvent::pressedMouseButtons() & 1 != 0
}

fn skip_motion(event: &WindowEvent, pressed: impl FnOnce() -> bool) -> bool {
    if !MOVING.get() {
        return false;
    }
    match event {
        WindowEvent::Moved(_) | WindowEvent::CursorMoved { .. } => {
            // AppKit may consume mouse-up after performWindowDragWithEvent.
            MOVING.set(pressed());
            MOVING.get()
        }
        WindowEvent::Focused(false)
        | WindowEvent::MouseInput {
            button: MouseButton::Left,
            ..
        } => {
            MOVING.set(false);
            false
        }
        _ => false,
    }
}

pub(super) fn run_native(
    name: &str,
    options: eframe::NativeOptions,
    creator: eframe::AppCreator<'_>,
) -> eframe::Result {
    // The menu bar icon stands in for the Dock and Cmd+Tab entries.
    let mut event_loop = EventLoop::with_user_event()
        .with_activation_policy(ActivationPolicy::Accessory)
        .build()?;
    // create_native keeps renderer errors private. Still return a failure if
    // initialization exits before eframe hands us the window.
    let mut created = false;
    let app = eframe::create_native(
        name,
        options,
        Box::new(|cc| {
            let app = creator(cc)?;
            created = true;
            Ok(app)
        }),
        &event_loop,
    );
    event_loop.run_app_on_demand(&mut Widget(app))?;
    if !created {
        return Err(eframe::Error::AppCreation(
            "could not open the widget".into(),
        ));
    }
    Ok(())
}

struct Widget<'a>(EframeWinitApplication<'a>);

impl ApplicationHandler<UserEvent> for Widget<'_> {
    fn window_event(&mut self, el: &ActiveEventLoop, id: WindowId, event: WindowEvent) {
        if !skip_motion(&event, left_down) {
            self.0.window_event(el, id, event);
        }
    }

    fn device_event(&mut self, el: &ActiveEventLoop, id: DeviceId, event: DeviceEvent) {
        match event {
            // winit sends this before the next click's CursorMoved and MouseInput.
            // Keep the new click's position even if the prior mouse-up was lost.
            DeviceEvent::Button { button: 0, .. } => MOVING.set(false),
            DeviceEvent::MouseMotion { .. } if MOVING.get() && left_down() => return,
            _ => {}
        }
        self.0.device_event(el, id, event);
    }

    fn new_events(&mut self, el: &ActiveEventLoop, cause: StartCause) {
        self.0.new_events(el, cause);
    }

    fn user_event(&mut self, el: &ActiveEventLoop, event: UserEvent) {
        self.0.user_event(el, event);
    }

    fn resumed(&mut self, el: &ActiveEventLoop) {
        self.0.resumed(el);
    }

    fn suspended(&mut self, el: &ActiveEventLoop) {
        self.0.suspended(el);
    }

    fn about_to_wait(&mut self, el: &ActiveEventLoop) {
        self.0.about_to_wait(el);
    }

    fn exiting(&mut self, el: &ActiveEventLoop) {
        self.0.exiting(el);
    }

    fn memory_warning(&mut self, el: &ActiveEventLoop) {
        self.0.memory_warning(el);
    }
}

#[test]
fn only_background_drags_suppress_motion_and_always_resume_hover() {
    use winit::event::ElementState;
    let cursor = WindowEvent::CursorMoved {
        device_id: DeviceId::dummy(),
        position: (10., 20.).into(),
    };
    let button = |state| WindowEvent::MouseInput {
        device_id: DeviceId::dummy(),
        button: MouseButton::Left,
        state,
    };

    assert!(!skip_motion(&button(ElementState::Pressed), || true));
    assert!(!skip_motion(&cursor, || true)); // a button or link
    for end in [
        button(ElementState::Released),
        WindowEvent::Focused(false),
        cursor.clone(),
    ] {
        start();
        assert!(skip_motion(&cursor, || true));
        assert!(!skip_motion(&WindowEvent::RedrawRequested, || true));
        assert!(!skip_motion(
            &WindowEvent::Resized((250, 70).into()),
            || true
        ));
        assert!(skip_motion(&WindowEvent::Moved((50, 80).into()), || true));
        // The first hover after a missing mouse-up must also get through.
        assert!(!skip_motion(&end, || false));
        assert!(!skip_motion(&cursor, || true));
    }
}
