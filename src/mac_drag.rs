//! WindowServer moves the existing surface. Forwarding every position and raw
//! mouse delta to egui-winit also schedules a full layout and OpenGL swap.

use eframe::egui::{self, Event, PointerButton};
use eframe::{EframeWinitApplication, UserEvent};
use objc2::rc::Retained;
use objc2_app_kit::{NSApplication, NSEvent, NSEventType};
use objc2_foundation::MainThreadMarker;
use std::cell::Cell;
use winit::application::ApplicationHandler;
use winit::event::{DeviceEvent, DeviceId, ElementState, MouseButton, StartCause, WindowEvent};
use winit::event_loop::{ActiveEventLoop, EventLoop};
use winit::platform::run_on_demand::EventLoopExtRunOnDemand;
use winit::window::WindowId;

#[derive(Clone, Copy, PartialEq)]
enum Drag {
    Idle,
    Moving,
    Released,
}

thread_local! {
    // Deliver motion to egui until it hands the gesture off to WindowServer.
    static DRAG: Cell<Drag> = const { Cell::new(Drag::Idle) };
    static MOUSE_DOWN: Cell<Option<Retained<NSEvent>>> = const { Cell::new(None) };
}

pub(super) fn start(ctx: &egui::Context) {
    DRAG.set(Drag::Moving);
    // AppKit wants the original mouse-down. By the time a link or button
    // becomes a drag, winit's currentEvent is usually a mouse-dragged event.
    if let Some(down) = MOUSE_DOWN.take()
        && let Some(mtm) = MainThreadMarker::new()
        && let Some(window) = down.window(mtm)
    {
        window.performWindowDragWithEvent(&down);
    } else {
        ctx.send_viewport_cmd(egui::ViewportCommand::StartDrag);
    }
}

fn released() {
    MOUSE_DOWN.set(None);
    if DRAG.get() == Drag::Moving {
        DRAG.set(Drag::Released);
    }
}

// AppKit can consume mouse-up. egui still owns the press until
// it sees a release, even if the user has since pressed a different button.
pub(super) fn finish_input(ctx: &egui::Context, input: &mut egui::RawInput) {
    if DRAG.get() != Drag::Released {
        return;
    }
    DRAG.set(Drag::Idle);
    let (down, mut pos, modifiers) = ctx.input(|i| {
        (
            i.pointer.primary_down(),
            i.pointer.latest_pos(),
            i.modifiers,
        )
    });
    if !down {
        return;
    }
    // Let egui account for motion before the release. Releasing at the
    // old position can turn the drag into a click and suppress hover.
    let mut index = 0;
    for (i, event) in input.events.iter().enumerate() {
        match event {
            Event::PointerButton {
                button: PointerButton::Primary,
                pressed: false,
                ..
            } => return,
            Event::PointerButton { .. } => break,
            Event::PointerMoved(at) => {
                pos = Some(*at);
                index = i + 1;
            }
            _ => {}
        }
    }
    if pos.is_none() {
        input.events.insert(index, Event::PointerGone);
    }
    input.events.insert(
        index,
        Event::PointerButton {
            pos: pos.unwrap_or_default(),
            button: PointerButton::Primary,
            pressed: false,
            modifiers,
        },
    );
}

fn left_down() -> bool {
    NSEvent::pressedMouseButtons() & 1 != 0
}

fn still_moving(pressed: impl FnOnce() -> bool) -> bool {
    if DRAG.get() != Drag::Moving {
        return false;
    }
    if pressed() {
        return true;
    }
    released();
    false
}

pub(super) fn skip_motion(event: &WindowEvent, pressed: impl FnOnce() -> bool) -> bool {
    match event {
        WindowEvent::Moved(_) | WindowEvent::CursorMoved { .. } => return still_moving(pressed),
        WindowEvent::Focused(false)
        | WindowEvent::MouseInput {
            button: MouseButton::Left,
            ..
        } => released(),
        _ => {}
    }
    false
}

pub(super) fn run_native(
    name: &str,
    mut options: eframe::NativeOptions,
    creator: eframe::AppCreator<'_>,
) -> eframe::Result {
    // create_native takes an existing event loop. Apply the same options
    // as run_native so the widget stays a menu bar app.
    let mut builder = EventLoop::with_user_event();
    if let Some(configure) = options.event_loop_builder.take() {
        configure(&mut builder);
    }
    let mut event_loop = builder.build()?;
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
    let mut widget = Widget {
        app,
        redraw_failed: false,
    };
    event_loop.run_app_on_demand(&mut widget)?;
    if widget.redraw_failed {
        return Err(eframe::Error::OpenGL(
            String::from("eframe exited unexpectedly during redraw").into(),
        ));
    }
    drop(widget);
    if !created {
        return Err(eframe::Error::AppCreation(
            "could not open the widget".into(),
        ));
    }
    Ok(())
}

struct Widget<'a> {
    app: EframeWinitApplication<'a>,
    redraw_failed: bool,
}

impl ApplicationHandler<UserEvent> for Widget<'_> {
    fn window_event(&mut self, el: &ActiveEventLoop, id: WindowId, event: WindowEvent) {
        if skip_motion(&event, left_down) {
            return;
        }
        if let WindowEvent::MouseInput {
            button: MouseButton::Left,
            state: ElementState::Pressed,
            ..
        } = event
            && let Some(mtm) = MainThreadMarker::new()
        {
            let down = NSApplication::sharedApplication(mtm)
                .currentEvent()
                .filter(|e| e.r#type() == NSEventType::LeftMouseDown);
            MOUSE_DOWN.set(down);
        }
        // eframe 0.36 handles normal closes by dropping the window. During
        // redraw only a paint error asks winit to exit immediately.
        let drawing = matches!(event, WindowEvent::RedrawRequested) && !el.exiting();
        self.app.window_event(el, id, event);
        self.redraw_failed |= drawing && el.exiting();
    }

    fn device_event(&mut self, el: &ActiveEventLoop, id: DeviceId, event: DeviceEvent) {
        match event {
            // winit sends this before the next click's CursorMoved and MouseInput.
            // Keep the new click's position even if the prior mouse-up was lost.
            DeviceEvent::Button { button: 0, .. } => released(),
            DeviceEvent::MouseMotion { .. } if still_moving(left_down) => return,
            _ => {}
        }
        self.app.device_event(el, id, event);
    }

    fn new_events(&mut self, el: &ActiveEventLoop, cause: StartCause) {
        self.app.new_events(el, cause);
    }

    fn user_event(&mut self, el: &ActiveEventLoop, event: UserEvent) {
        self.app.user_event(el, event);
    }

    fn resumed(&mut self, el: &ActiveEventLoop) {
        self.app.resumed(el);
    }

    fn suspended(&mut self, el: &ActiveEventLoop) {
        self.app.suspended(el);
    }

    fn about_to_wait(&mut self, el: &ActiveEventLoop) {
        self.app.about_to_wait(el);
    }

    fn exiting(&mut self, el: &ActiveEventLoop) {
        self.app.exiting(el);
    }

    fn memory_warning(&mut self, el: &ActiveEventLoop) {
        self.app.memory_warning(el);
    }
}

#[test]
fn only_native_drags_suppress_motion_and_always_resume_hover() {
    let ctx = egui::Context::default();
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
        start(&ctx);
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
