//! Coordinate the native Windows move loop with winit's per-monitor DPI handling.

#[cfg(test)]
mod tests;

use std::cell::Cell;
use std::ptr::null_mut;
use windows_sys::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows_sys::Win32::Graphics::Gdi::{
    GetMonitorInfoW, MONITOR_DEFAULTTONEAREST, MONITORINFO, MonitorFromRect,
};
use windows_sys::Win32::UI::Shell::{DefSubclassProc, RemoveWindowSubclass, SetWindowSubclass};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    GetCursorPos, GetMessagePos, HTCAPTION, IsZoomed, SWP_NOMOVE, SWP_NOSIZE, WINDOWPOS,
    WM_DPICHANGED, WM_ENTERSIZEMOVE, WM_EXITSIZEMOVE, WM_NCDESTROY, WM_NCLBUTTONDOWN,
    WM_WINDOWPOSCHANGING,
};
use winit::event::{DeviceEvent, WindowEvent};
use winit::window::WindowId;

thread_local! {
    static MOVING: Cell<HWND> = const { Cell::new(null_mut()) };
    // Set only while winit processes WM_DPICHANGED and calls SetWindowPos on this HWND.
    static DPI_CHANGE: Cell<Option<(HWND, RECT)>> = const { Cell::new(None) };
}

/// Attach to the widget HWND on its UI thread.
pub(super) fn install(hwnd: isize) {
    unsafe { SetWindowSubclass(hwnd as HWND, Some(watch), 0, 0) };
}

pub(super) fn moving(hwnd: isize) -> bool {
    MOVING.get() == hwnd as HWND
}

// winit uses the HWND as its Windows WindowId. Keep cursor, resize, DPI and
// redraw events flowing while Windows moves the existing surface.
pub(super) fn skip_window_event(id: WindowId, event: &WindowEvent) -> bool {
    matches!(event, WindowEvent::Moved(_)) && moving(u64::from(id) as isize)
}

// Raw motion has no window ID and independently requests a frame in eframe.
pub(super) fn skip_device_event(event: &DeviceEvent) -> bool {
    matches!(event, DeviceEvent::MouseMotion { .. }) && !MOVING.get().is_null()
}

unsafe extern "system" fn watch(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
    id: usize,
    _data: usize,
) -> LRESULT {
    unsafe {
        match msg {
            WM_NCLBUTTONDOWN if wparam == HTCAPTION as usize => {
                // winit 0.30.13 posts a POINTS pointer here. Win32 expects the signed
                // screen coordinates packed into LPARAM. The queue already has that value.
                return DefSubclassProc(hwnd, msg, wparam, GetMessagePos() as LPARAM);
            }
            WM_ENTERSIZEMOVE => MOVING.set(hwnd),
            WM_EXITSIZEMOVE if MOVING.get() == hwnd => MOVING.set(null_mut()),
            WM_DPICHANGED if lparam != 0 && IsZoomed(hwnd) == 0 => {
                let suggested = *(lparam as *const RECT);
                let previous = DPI_CHANGE.replace(Some((hwnd, suggested)));
                let result = DefSubclassProc(hwnd, msg, wparam, lparam);
                DPI_CHANGE.set(previous);
                return result;
            }
            WM_WINDOWPOSCHANGING => {
                if let Some((window, suggested)) = DPI_CHANGE.get()
                    && window == hwnd
                {
                    let pos = &mut *(lparam as *mut WINDOWPOS);
                    if pos.flags & (SWP_NOMOVE | SWP_NOSIZE) == 0 {
                        fit_dpi_resize(pos, suggested, MOVING.get() == hwnd);
                    }
                }
            }
            WM_NCDESTROY => {
                if MOVING.get() == hwnd {
                    MOVING.set(null_mut());
                }
                RemoveWindowSubclass(hwnd, Some(watch), id);
            }
            _ => {}
        }
        DefSubclassProc(hwnd, msg, wparam, lparam)
    }
}

pub(super) fn work_area(rect: &RECT) -> Option<RECT> {
    let mut info = MONITORINFO {
        cbSize: size_of::<MONITORINFO>() as u32,
        ..Default::default()
    };
    let monitor = unsafe { MonitorFromRect(rect, MONITOR_DEFAULTTONEAREST) };
    (unsafe { GetMonitorInfoW(monitor, &mut info) } != 0).then_some(info.rcWork)
}

fn fit_dpi_resize(pos: &mut WINDOWPOS, suggested: RECT, moving: bool) {
    if moving {
        // Windows has already anchored this rectangle to the grab point on both axes.
        // Apply it to winit's pending move so there is only one placement at the seam.
        pos.x = suggested.left;
        pos.y = suggested.top;
        pos.cx = suggested.right - suggested.left;
        pos.cy = suggested.bottom - suggested.top;
    }
    let Some(work) = work_area(&suggested) else {
        return;
    };
    let width = pos.cx.min(work.right - work.left);
    let height = pos.cy.min(work.bottom - work.top);
    if !moving {
        pos.x = pos.x.clamp(work.left, work.right - width);
        pos.y = pos.y.clamp(work.top, work.bottom - height);
    } else if (width, height) != (pos.cx, pos.cy) {
        // On a small destination screen, shrink around the same grab point.
        let mut cursor = POINT::default();
        if unsafe { GetCursorPos(&mut cursor) } != 0 {
            let origin = |cursor: i32, start: i32, size: i32, fit: i32| {
                let offset = i64::from(cursor) - i64::from(start);
                cursor - (offset * i64::from(fit) / i64::from(size.max(1))) as i32
            };
            pos.x = origin(cursor.x, pos.x, pos.cx, width);
            pos.y = origin(cursor.y, pos.y, pos.cy, height);
        }
    }
    pos.cx = width;
    pos.cy = height;
}
