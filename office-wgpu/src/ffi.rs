#![allow(clippy::missing_safety_doc)]

use std::ffi::c_void;
use std::slice;

use crate::runtime::OfficeRuntime;
use crate::scene::OfficeSceneInput;

pub type FrameReadyCallback = extern "C" fn(*mut c_void);

#[derive(Clone, Copy)]
struct CallbackBox {
    cb: FrameReadyCallback,
    user_data: usize,
}

pub struct OfficeHandle {
    runtime: OfficeRuntime,
}

#[unsafe(no_mangle)]
pub extern "C" fn triage_office_create(
    width: u32,
    height: u32,
    frame_ready_cb: Option<FrameReadyCallback>,
    user_data: *mut c_void,
) -> *mut OfficeHandle {
    let cb_box = frame_ready_cb.map(|cb| CallbackBox {
        cb,
        user_data: user_data as usize,
    });
    let runtime = match OfficeRuntime::start(width, height, move || {
        if let Some(info) = cb_box {
            (info.cb)(info.user_data as *mut c_void);
        }
    }) {
        Ok(r) => r,
        Err(_) => return std::ptr::null_mut(),
    };

    Box::into_raw(Box::new(OfficeHandle { runtime }))
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn triage_office_destroy(handle: *mut OfficeHandle) {
    if !handle.is_null() {
        // SAFETY: `handle` was allocated via `Box::into_raw` in `triage_office_create`.
        unsafe {
            drop(Box::from_raw(handle));
        }
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn triage_office_set_paused(handle: *mut OfficeHandle, paused: bool) {
    if let Some(h) = unsafe { handle.as_ref() } {
        h.runtime.set_paused(paused);
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn triage_office_resize(handle: *mut OfficeHandle, width: u32, height: u32) {
    if let Some(h) = unsafe { handle.as_ref() } {
        h.runtime.resize(width, height);
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn triage_office_update_state(
    handle: *mut OfficeHandle,
    json_ptr: *const u8,
    json_len: usize,
) -> bool {
    let Some(h) = (unsafe { handle.as_ref() }) else {
        return false;
    };
    if json_ptr.is_null() || json_len == 0 {
        return false;
    }
    let bytes = unsafe { slice::from_raw_parts(json_ptr, json_len) };
    let Ok(input) = serde_json::from_slice::<OfficeSceneInput>(bytes) else {
        return false;
    };
    h.runtime.update_state(input);
    true
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn triage_office_orbit(handle: *mut OfficeHandle, dx: f32, dy: f32) {
    if let Some(h) = unsafe { handle.as_ref() } {
        h.runtime.orbit(dx, dy);
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn triage_office_zoom(handle: *mut OfficeHandle, delta: f32) {
    if let Some(h) = unsafe { handle.as_ref() } {
        h.runtime.zoom(delta);
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn triage_office_reset_camera(handle: *mut OfficeHandle) {
    if let Some(h) = unsafe { handle.as_ref() } {
        h.runtime.reset_camera();
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn triage_office_hit_test(
    handle: *mut OfficeHandle,
    x: f32,
    y: f32,
    viewport_w: f32,
    viewport_h: f32,
    out_buf: *mut u8,
    out_cap: usize,
) -> usize {
    let Some(h) = (unsafe { handle.as_ref() }) else {
        return 0;
    };
    let Some(session_id) = h.runtime.hit_test(x, y, viewport_w, viewport_h) else {
        return 0;
    };
    unsafe { copy_utf8_out(&session_id, out_buf, out_cap) }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn triage_office_set_hover(
    handle: *mut OfficeHandle,
    x: f32,
    y: f32,
    viewport_w: f32,
    viewport_h: f32,
    out_buf: *mut u8,
    out_cap: usize,
) -> usize {
    let Some(h) = (unsafe { handle.as_ref() }) else {
        return 0;
    };
    let Some(hit_id) = h.runtime.set_hover(x, y, viewport_w, viewport_h) else {
        return 0;
    };
    unsafe { copy_utf8_out(&hit_id, out_buf, out_cap) }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn triage_office_clear_hover(handle: *mut OfficeHandle) {
    if let Some(h) = unsafe { handle.as_ref() } {
        h.runtime.clear_hover();
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn triage_office_focus_target(
    handle: *mut OfficeHandle,
    id_ptr: *const u8,
    id_len: usize,
) -> bool {
    let Some(h) = (unsafe { handle.as_ref() }) else {
        return false;
    };
    if id_ptr.is_null() {
        h.runtime.focus_target("");
        return true;
    }
    let bytes = unsafe { slice::from_raw_parts(id_ptr, id_len) };
    let Ok(id) = std::str::from_utf8(bytes) else {
        return false;
    };
    h.runtime.focus_target(id);
    true
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn triage_office_latest_frame_size(
    handle: *mut OfficeHandle,
    out_w: *mut u32,
    out_h: *mut u32,
) -> bool {
    let Some(h) = (unsafe { handle.as_ref() }) else {
        return false;
    };
    let (w, h_px) = h.runtime.latest_frame_dimensions();
    if w == 0 || h_px == 0 {
        return false;
    }
    if !out_w.is_null() {
        unsafe { *out_w = w };
    }
    if !out_h.is_null() {
        unsafe { *out_h = h_px };
    }
    true
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn triage_office_copy_latest_frame(
    handle: *mut OfficeHandle,
    out_bgra: *mut u8,
    out_stride: usize,
    out_w: u32,
    out_h: u32,
) -> u64 {
    let Some(h) = (unsafe { handle.as_ref() }) else {
        return 0;
    };
    if out_bgra.is_null() || out_w == 0 || out_h == 0 || out_stride == 0 {
        return 0;
    }
    let Some(total) = out_stride.checked_mul(out_h as usize) else {
        return 0;
    };
    let dst = unsafe { slice::from_raw_parts_mut(out_bgra, total) };
    h.runtime
        .copy_latest_frame_into(dst, out_stride, out_w, out_h)
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn triage_office_copy_latest_labels(
    handle: *mut OfficeHandle,
    out_buf: *mut u8,
    out_cap: usize,
) -> usize {
    let Some(h) = (unsafe { handle.as_ref() }) else {
        return 0;
    };
    let json = h.runtime.copy_latest_labels();
    unsafe { copy_utf8_out(&json, out_buf, out_cap) }
}

unsafe fn copy_utf8_out(text: &str, out_buf: *mut u8, out_cap: usize) -> usize {
    if out_buf.is_null() || out_cap == 0 || text.is_empty() {
        return 0;
    }
    let count = text.floor_char_boundary(out_cap);
    if count == 0 {
        return 0;
    }
    let dst = unsafe { slice::from_raw_parts_mut(out_buf, count) };
    dst.copy_from_slice(&text.as_bytes()[..count]);
    count
}
