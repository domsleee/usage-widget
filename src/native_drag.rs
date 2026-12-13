//! Let the OS move the existing surface without scheduling an egui layout
//! and OpenGL swap for every window position and raw mouse delta.

#[cfg(windows)]
use crate::dpi as platform;
#[cfg(target_os = "macos")]
use crate::mac_drag as platform;
use eframe::{EframeWinitApplication, UserEvent};
use winit::application::ApplicationHandler;
use winit::event::{DeviceEvent, DeviceId, StartCause, WindowEvent};
use winit::event_loop::{ActiveEventLoop, EventLoop};
#[cfg(target_os = "macos")]
use winit::platform::macos::{ActivationPolicy, EventLoopBuilderExtMacOS};
use winit::platform::run_on_demand::EventLoopExtRunOnDemand;
use winit::window::WindowId;

pub(super) fn run_native(
    name: &str,
    mut options: eframe::NativeOptions,
    creator: eframe::AppCreator<'_>,
) -> eframe::Result {
    let mut builder = EventLoop::with_user_event();
    if let Some(configure) = options.event_loop_builder.take() {
        configure(&mut builder);
    }
    // The menu bar icon stands in for the Dock and Cmd+Tab entries.
    #[cfg(target_os = "macos")]
    builder.with_activation_policy(ActivationPolicy::Accessory);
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
        if platform::skip_window_event(id, &event) {
            return;
        }
        // eframe 0.36 handles normal closes by dropping the window. During
        // redraw only a paint error asks winit to exit immediately.
        let drawing = matches!(event, WindowEvent::RedrawRequested) && !el.exiting();
        self.app.window_event(el, id, event);
        self.redraw_failed |= drawing && el.exiting();
    }

    fn device_event(&mut self, el: &ActiveEventLoop, id: DeviceId, event: DeviceEvent) {
        if !platform::skip_device_event(&event) {
            self.app.device_event(el, id, event);
        }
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
