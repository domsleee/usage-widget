use super::*;
use windows_sys::Win32::UI::WindowsAndMessaging::{
    DispatchMessageW, MSG, PM_REMOVE, PeekMessageW, SendMessageW, WM_WINDOWPOSCHANGED,
};
use winit::application::ApplicationHandler;
use winit::dpi::{PhysicalPosition, PhysicalSize};
use winit::event::{DeviceEvent, ElementState, WindowEvent};
use winit::event_loop::{ActiveEventLoop, EventLoop};
use winit::platform::windows::EventLoopBuilderExtWindows;
use winit::window::{Window, WindowId};

thread_local! {
    static PLACEMENTS: Cell<usize> = const { Cell::new(0) };
}

unsafe extern "system" fn observe(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
    _id: usize,
    _data: usize,
) -> LRESULT {
    if msg == WM_NCLBUTTONDOWN {
        // Return the drag origin to the test without taking control of the physical mouse.
        return lparam;
    }
    if msg == WM_WINDOWPOSCHANGED {
        PLACEMENTS.set(PLACEMENTS.get() + 1);
    }
    unsafe { DefSubclassProc(hwnd, msg, wparam, lparam) }
}

struct DragTest;

impl ApplicationHandler for DragTest {
    fn resumed(&mut self, event_loop: &ActiveEventLoop) {
        let window = event_loop
            .create_window(
                Window::default_attributes()
                    .with_visible(false)
                    .with_decorations(false)
                    .with_resizable(false)
                    .with_inner_size(PhysicalSize::new(250, 100)),
            )
            .unwrap();
        let handle = crate::hwnd(&window).unwrap();
        let hwnd = handle as HWND;
        unsafe { assert_ne!(SetWindowSubclass(hwnd, Some(observe), 0, 0), 0) };
        install(handle);

        let moved = WindowEvent::Moved((240, 0).into());
        let motion = DeviceEvent::MouseMotion { delta: (2.0, 0.0) };
        assert!(!skip_window_event(window.id(), &moved));
        assert!(!skip_device_event(&motion));

        window.drag_window().unwrap();
        let mut msg = MSG::default();
        unsafe {
            assert_ne!(
                PeekMessageW(
                    &mut msg,
                    hwnd,
                    WM_NCLBUTTONDOWN,
                    WM_NCLBUTTONDOWN,
                    PM_REMOVE
                ),
                0
            );
            let origin = DispatchMessageW(&msg);
            assert_eq!(
                (origin as i16, (origin >> 16) as i16),
                (msg.pt.x as i16, msg.pt.y as i16)
            );
            SendMessageW(hwnd, WM_ENTERSIZEMOVE, 0, 0);
        }
        assert!(moving(handle));
        assert!(skip_window_event(window.id(), &moved));
        assert!(!skip_window_event(WindowId::dummy(), &moved));
        assert!(skip_device_event(&motion));
        assert!(!skip_device_event(&DeviceEvent::Button {
            button: 0,
            state: ElementState::Released,
        }));
        for event in [
            WindowEvent::RedrawRequested,
            WindowEvent::Resized((300, 150).into()),
            WindowEvent::Focused(false),
        ] {
            assert!(!skip_window_event(window.id(), &event));
        }

        for monitor in event_loop
            .available_monitors()
            .chain(event_loop.primary_monitor())
        {
            let corner = monitor.position();
            let size = monitor.size();
            let center = PhysicalPosition::new(
                corner.x + size.width as i32 / 2,
                corner.y + size.height as i32 / 2,
            );
            window.set_outer_position(center);
            assert_eq!(window.current_monitor(), Some(monitor));
        }

        // Exercise both scale directions even on machines with a single display scale.
        let origin = window.outer_position().unwrap();
        for dpi in [96, 192, 144, 96] {
            let scale = f64::from(dpi) / 96.0;
            if window.scale_factor() == scale {
                continue;
            }
            let suggested = RECT {
                left: origin.x - dpi / 2,
                top: origin.y - dpi / 4,
                right: origin.x + dpi,
                bottom: origin.y + dpi / 2,
            };
            PLACEMENTS.set(0);
            unsafe {
                SendMessageW(
                    hwnd,
                    WM_DPICHANGED,
                    (dpi as usize) * 0x10001,
                    &suggested as *const RECT as LPARAM,
                )
            };
            assert_eq!(window.scale_factor(), scale);
            assert_eq!(
                window.outer_position().unwrap(),
                PhysicalPosition::new(suggested.left, suggested.top)
            );
            assert_eq!(
                window.outer_size(),
                PhysicalSize::new(
                    (suggested.right - suggested.left) as u32,
                    (suggested.bottom - suggested.top) as u32
                )
            );
            assert_eq!(PLACEMENTS.get(), 1);
        }
        unsafe { SendMessageW(hwnd, WM_EXITSIZEMOVE, 0, 0) };
        assert!(!moving(handle));
        assert!(!skip_window_event(window.id(), &moved));
        assert!(!skip_device_event(&motion));
        event_loop.exit();
    }

    fn window_event(&mut self, _: &ActiveEventLoop, _: WindowId, _: WindowEvent) {}
}

#[test]
fn cross_monitor_drag_and_dpi_changes() {
    EventLoop::builder()
        .with_any_thread(true)
        .build()
        .unwrap()
        .run_app(&mut DragTest)
        .unwrap();
}
