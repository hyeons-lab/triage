use std::sync::{Arc, Condvar, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use jni::JNIEnv;
use jni::objects::{GlobalRef, JClass, JObject, JString, JValue};
use jni::sys::{JNI_FALSE, JNI_TRUE, jboolean, jfloat, jint, jlong, jobject, jstring};

use triage_engine3d::picking::PickSnapshot;

use crate::android_surface::{AndroidSurfaceRenderer, NativeWindowHandle};
use crate::camera::OrbitCamera;
use crate::office_scene::OfficeSceneGraph;
use crate::scene::{OfficeSceneInput, OfficeWorld};

struct ControlState {
    paused: bool,
    shutdown: bool,
    desired_width: u32,
    desired_height: u32,
    pending_window: Option<(NativeWindowHandle, u32, u32)>,
    detach_requested: bool,
    surface_attached: bool,
    pending_input: Option<OfficeSceneInput>,
    pending_hover_id: Option<Option<String>>,
    last_hover_id: Option<String>,
    pending_focus_id: Option<String>,
    orbit_dx: f32,
    orbit_dy: f32,
    zoom_delta: f32,
    reset_camera: bool,
    dirty: bool,
}

impl Default for ControlState {
    fn default() -> Self {
        Self {
            paused: false,
            shutdown: false,
            desired_width: 800,
            desired_height: 520,
            pending_window: None,
            detach_requested: false,
            surface_attached: false,
            pending_input: None,
            pending_hover_id: None,
            last_hover_id: None,
            pending_focus_id: None,
            orbit_dx: 0.0,
            orbit_dy: 0.0,
            zoom_delta: 0.0,
            reset_camera: false,
            dirty: false,
        }
    }
}

struct SharedState {
    control: Mutex<ControlState>,
    wake: Condvar,
    detach_done: Condvar,
    snapshot_camera: Mutex<OrbitCamera>,
    snapshot_pickables: Mutex<Vec<PickSnapshot>>,
    latest_labels: Mutex<(u32, u32, String)>,
}

struct ThreadExitGuard<'a>(&'a Arc<SharedState>);

impl Drop for ThreadExitGuard<'_> {
    fn drop(&mut self) {
        let mut ctrl = self.0.control.lock().unwrap_or_else(|p| p.into_inner());
        ctrl.shutdown = true;
        ctrl.surface_attached = false;
        ctrl.detach_requested = false;
        self.0.wake.notify_all();
        self.0.detach_done.notify_all();
    }
}

pub(crate) struct AndroidOfficeRuntime {
    shared: Arc<SharedState>,
    thread: Option<JoinHandle<()>>,
}

impl AndroidOfficeRuntime {
    fn start(
        width: u32,
        height: u32,
        jvm: jni::JavaVM,
        callback: GlobalRef,
    ) -> Result<Self, String> {
        let shared = Arc::new(SharedState {
            control: Mutex::new(ControlState {
                desired_width: width.max(64),
                desired_height: height.max(64),
                dirty: true,
                ..Default::default()
            }),
            wake: Condvar::new(),
            detach_done: Condvar::new(),
            snapshot_camera: Mutex::new(OrbitCamera::default()),
            snapshot_pickables: Mutex::new(Vec::new()),
            latest_labels: Mutex::new((width.max(64), height.max(64), "[]".to_string())),
        });

        let thread_shared = Arc::clone(&shared);
        let thread = thread::Builder::new()
            .name("triage-office-wgpu-android".to_string())
            .spawn(move || {
                let _exit_guard = ThreadExitGuard(&thread_shared);
                let mut env = match jvm.attach_current_thread_permanently() {
                    Ok(env) => env,
                    Err(_) => return,
                };

                let mut renderer: Option<AndroidSurfaceRenderer> = None;
                let mut world = OfficeWorld::default();
                let mut scene = OfficeSceneGraph::new();
                let mut camera = OrbitCamera::default();
                {
                    let mut snap_picks = thread_shared
                        .snapshot_pickables
                        .lock()
                        .unwrap_or_else(|p| p.into_inner());
                    *snap_picks = scene.engine.snapshot_pickables();
                }
                let mut last_tick = Instant::now();
                let mut last_pushed_labels = String::new();

                loop {
                    let (
                        shutdown,
                        detach,
                        new_window,
                        paused,
                        target_w,
                        target_h,
                        pending_input,
                        pending_hover,
                        pending_focus,
                        odx,
                        ody,
                        zdelta,
                        reset_cam,
                    ) = {
                        let mut ctrl = thread_shared
                            .control
                            .lock()
                            .unwrap_or_else(|p| p.into_inner());
                        while !ctrl.shutdown
                            && !ctrl.detach_requested
                            && ctrl.pending_window.is_none()
                            && (ctrl.paused || !ctrl.surface_attached)
                        {
                            ctrl = thread_shared
                                .wake
                                .wait(ctrl)
                                .unwrap_or_else(|p| p.into_inner());
                        }
                        let shutdown = ctrl.shutdown;
                        let detach = std::mem::take(&mut ctrl.detach_requested);
                        let new_window = ctrl.pending_window.take();
                        let pending_input = ctrl.pending_input.take();
                        let pending_hover = ctrl.pending_hover_id.take();
                        let pending_focus = ctrl.pending_focus_id.take();
                        let odx = std::mem::take(&mut ctrl.orbit_dx);
                        let ody = std::mem::take(&mut ctrl.orbit_dy);
                        let zdelta = std::mem::take(&mut ctrl.zoom_delta);
                        let reset_cam = std::mem::take(&mut ctrl.reset_camera);
                        ctrl.dirty = false;
                        (
                            shutdown,
                            detach,
                            new_window,
                            ctrl.paused,
                            ctrl.desired_width,
                            ctrl.desired_height,
                            pending_input,
                            pending_hover,
                            pending_focus,
                            odx,
                            ody,
                            zdelta,
                            reset_cam,
                        )
                    };

                    if detach || shutdown || new_window.is_some() {
                        renderer = None;
                        let mut ctrl = thread_shared
                            .control
                            .lock()
                            .unwrap_or_else(|p| p.into_inner());
                        ctrl.surface_attached = false;
                        thread_shared.detach_done.notify_all();
                    }

                    if shutdown {
                        break;
                    }

                    if let Some((window, win_w, win_h)) = new_window {
                        let init_w = if win_w > 0 { win_w } else { target_w };
                        let init_h = if win_h > 0 { win_h } else { target_h };
                        match AndroidSurfaceRenderer::new(window, init_w, init_h) {
                            Ok(new_renderer) => {
                                renderer = Some(new_renderer);
                                last_pushed_labels.clear();
                                let mut ctrl = thread_shared
                                    .control
                                    .lock()
                                    .unwrap_or_else(|p| p.into_inner());
                                ctrl.surface_attached = true;
                            }
                            Err(err) => {
                                eprintln!(
                                    "triage-office-wgpu: AndroidSurfaceRenderer::new failed: {err:#}"
                                );
                            }
                        }
                    }

                    if let Some(input) = pending_input {
                        world.apply_input(input);
                    }
                    if reset_cam {
                        camera.reset();
                    }
                    if let Some(hover_opt) = pending_hover {
                        scene.set_hovered_id(hover_opt.as_deref());
                    }
                    if let Some(focus_id) = pending_focus {
                        if focus_id.is_empty() {
                            camera.clear_focus();
                        } else if let Some((target, dist)) =
                            scene.focus_target_for_id(&world, &focus_id)
                        {
                            camera.set_focus(target, dist);
                        }
                    }
                    if odx.abs() > 0.0 || ody.abs() > 0.0 {
                        camera.orbit(odx, ody);
                    }
                    if zdelta.abs() > 0.0 {
                        camera.zoom(zdelta);
                    }

                    if !paused {
                        if let Some(active) = renderer.as_mut() {
                            active.resize(target_w, target_h);
                            let now = Instant::now();
                            let dt = now.saturating_duration_since(last_tick).as_secs_f32();
                            last_tick = now;
                            camera.step(dt);
                            world.step(dt);
                            scene.sync(&world, dt);

                            if let Ok(true) = active.render_frame(&scene, &camera) {
                                let (fw, fh) = active.dimensions();
                                let labels = camera.project_labels(&world, fw as f32, fh as f32);
                                let labels_json = serde_json::to_string(&labels)
                                    .unwrap_or_else(|_| "[]".to_string());
                                let picks = scene.engine.snapshot_pickables();

                                {
                                    let mut latest = thread_shared
                                        .latest_labels
                                        .lock()
                                        .unwrap_or_else(|p| p.into_inner());
                                    *latest = (fw, fh, labels_json.clone());
                                }
                                {
                                    let mut snap_cam = thread_shared
                                        .snapshot_camera
                                        .lock()
                                        .unwrap_or_else(|p| p.into_inner());
                                    *snap_cam = camera.clone();
                                }
                                {
                                    let mut snap_picks = thread_shared
                                        .snapshot_pickables
                                        .lock()
                                        .unwrap_or_else(|p| p.into_inner());
                                    *snap_picks = picks;
                                }

                                let labels_arg = if labels_json != last_pushed_labels {
                                    Some(labels_json.as_str())
                                } else {
                                    None
                                };
                                if notify_frame_presented(
                                    &mut env,
                                    callback.as_obj(),
                                    fw,
                                    fh,
                                    labels_arg,
                                ) && labels_arg.is_some()
                                {
                                    last_pushed_labels = labels_json;
                                }
                            }
                        }
                    } else {
                        last_tick = Instant::now();
                    }

                    let ctrl = thread_shared
                        .control
                        .lock()
                        .unwrap_or_else(|p| p.into_inner());
                    if !ctrl.dirty
                        && !ctrl.shutdown
                        && !ctrl.detach_requested
                        && ctrl.pending_window.is_none()
                    {
                        let _ = thread_shared
                            .wake
                            .wait_timeout(ctrl, Duration::from_millis(16));
                    }
                }
            })
            .map_err(|e| format!("failed to spawn android wgpu thread: {e}"))?;

        Ok(Self {
            shared,
            thread: Some(thread),
        })
    }

    fn attach_surface(&self, window: NativeWindowHandle, width: u32, height: u32) {
        let mut ctrl = self
            .shared
            .control
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        if width > 0 && height > 0 {
            ctrl.desired_width = width;
            ctrl.desired_height = height;
        }
        ctrl.pending_window = Some((window, width, height));
        ctrl.dirty = true;
        self.shared.wake.notify_all();
    }

    fn detach_surface(&self) {
        let mut ctrl = self
            .shared
            .control
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        ctrl.pending_window = None;
        ctrl.detach_requested = true;
        ctrl.dirty = true;
        self.shared.wake.notify_all();

        while (ctrl.surface_attached || ctrl.detach_requested) && !ctrl.shutdown {
            ctrl = self
                .shared
                .detach_done
                .wait(ctrl)
                .unwrap_or_else(|p| p.into_inner());
        }
    }

    fn set_paused(&self, paused: bool) {
        let mut ctrl = self
            .shared
            .control
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        ctrl.paused = paused;
        ctrl.dirty = true;
        self.shared.wake.notify_all();
    }

    fn resize(&self, width: u32, height: u32) {
        if width == 0 || height == 0 {
            return;
        }
        let mut ctrl = self
            .shared
            .control
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        ctrl.desired_width = width;
        ctrl.desired_height = height;
        ctrl.dirty = true;
        self.shared.wake.notify_all();
    }

    fn update_state(&self, input: OfficeSceneInput) {
        let mut ctrl = self
            .shared
            .control
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        ctrl.pending_input = Some(input);
        ctrl.dirty = true;
        self.shared.wake.notify_all();
    }

    fn orbit(&self, dx: f32, dy: f32) {
        if !dx.is_finite() || !dy.is_finite() {
            return;
        }
        let mut ctrl = self
            .shared
            .control
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        ctrl.orbit_dx += dx;
        ctrl.orbit_dy += dy;
        ctrl.dirty = true;
        self.shared.wake.notify_all();
    }

    fn zoom(&self, delta: f32) {
        if !delta.is_finite() {
            return;
        }
        let mut ctrl = self
            .shared
            .control
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        ctrl.zoom_delta += delta;
        ctrl.dirty = true;
        self.shared.wake.notify_all();
    }

    fn reset_camera(&self) {
        let mut ctrl = self
            .shared
            .control
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        ctrl.orbit_dx = 0.0;
        ctrl.orbit_dy = 0.0;
        ctrl.zoom_delta = 0.0;
        ctrl.reset_camera = true;
        ctrl.dirty = true;
        self.shared.wake.notify_all();
    }

    fn hit_test(&self, x: f32, y: f32, vw: f32, vh: f32) -> Option<String> {
        if !x.is_finite() || !y.is_finite() || !vw.is_finite() || !vh.is_finite() {
            return None;
        }
        let cam = self
            .shared
            .snapshot_camera
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .clone();
        let picks = self
            .shared
            .snapshot_pickables
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        cam.hit_test_pickables(x, y, vw, vh, &picks)
    }

    fn set_hover(&self, x: f32, y: f32, vw: f32, vh: f32) -> Option<String> {
        let hit = self.hit_test(x, y, vw, vh);
        let mut ctrl = self
            .shared
            .control
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        if ctrl.last_hover_id != hit {
            ctrl.last_hover_id = hit.clone();
            ctrl.pending_hover_id = Some(hit.clone());
            ctrl.dirty = true;
            self.shared.wake.notify_all();
        }
        hit
    }

    fn clear_hover(&self) {
        let mut ctrl = self
            .shared
            .control
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        if ctrl.last_hover_id.take().is_some() {
            ctrl.pending_hover_id = Some(None);
            ctrl.dirty = true;
            self.shared.wake.notify_all();
        }
    }

    fn focus_target(&self, id: &str) {
        let mut ctrl = self
            .shared
            .control
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        ctrl.pending_focus_id = Some(id.to_string());
        ctrl.dirty = true;
        self.shared.wake.notify_all();
    }

    fn latest_labels(&self) -> (u32, u32, String) {
        self.shared
            .latest_labels
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .clone()
    }
}

impl Drop for AndroidOfficeRuntime {
    fn drop(&mut self) {
        {
            let mut ctrl = self
                .shared
                .control
                .lock()
                .unwrap_or_else(|p| p.into_inner());
            ctrl.pending_window = None;
            ctrl.shutdown = true;
            self.shared.wake.notify_all();
            self.shared.detach_done.notify_all();
        }
        if let Some(handle) = self.thread.take() {
            let _ = handle.join();
        }
    }
}

fn notify_frame_presented(
    env: &mut JNIEnv<'_>,
    callback: &JObject<'_>,
    width: u32,
    height: u32,
    labels_json: Option<&str>,
) -> bool {
    let result = env.with_local_frame(16, |env| -> jni::errors::Result<bool> {
        let null_or_str = match labels_json {
            Some(text) => JObject::from(env.new_string(text)?),
            None => JObject::null(),
        };
        env.call_method(
            callback,
            "onFramePresented",
            "(IILjava/lang/String;)V",
            &[
                JValue::Int(width as i32),
                JValue::Int(height as i32),
                JValue::Object(&null_or_str),
            ],
        )?;
        Ok(!env.exception_check().unwrap_or(false))
    });
    match result {
        Ok(true) => true,
        _ => {
            let _ = env.exception_clear();
            false
        }
    }
}

unsafe fn runtime_from_handle<'a>(handle: jlong) -> Option<&'a AndroidOfficeRuntime> {
    if handle == 0 {
        return None;
    }
    let ptr = handle as usize as *const AndroidOfficeRuntime;
    unsafe { ptr.as_ref() }
}

#[unsafe(no_mangle)]
pub extern "system" fn Java_com_hyeonslab_triage_1client_Office3DNative_nativeCreate(
    env: JNIEnv<'_>,
    _class: JClass<'_>,
    width: jint,
    height: jint,
    callback: JObject<'_>,
) -> jlong {
    let Ok(jvm) = env.get_java_vm() else {
        return 0;
    };
    let Ok(callback_ref) = env.new_global_ref(callback) else {
        return 0;
    };
    let w = u32::try_from(width).unwrap_or(800).max(64);
    let h = u32::try_from(height).unwrap_or(520).max(64);
    let Ok(runtime) = AndroidOfficeRuntime::start(w, h, jvm, callback_ref) else {
        return 0;
    };
    Box::into_raw(Box::new(runtime)) as usize as jlong
}

#[unsafe(no_mangle)]
pub unsafe extern "system" fn Java_com_hyeonslab_triage_1client_Office3DNative_nativeDestroy(
    _env: JNIEnv<'_>,
    _class: JClass<'_>,
    handle: jlong,
) {
    if handle != 0 {
        let ptr = handle as usize as *mut AndroidOfficeRuntime;
        unsafe {
            drop(Box::from_raw(ptr));
        }
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "system" fn Java_com_hyeonslab_triage_1client_Office3DNative_nativeAttachSurface(
    mut env: JNIEnv<'_>,
    _class: JClass<'_>,
    handle: jlong,
    surface: jobject,
    width: jint,
    height: jint,
) -> jboolean {
    let Some(runtime) = (unsafe { runtime_from_handle(handle) }) else {
        return JNI_FALSE;
    };
    let Some(window) = (unsafe { NativeWindowHandle::from_jni_surface(&mut env, surface) }) else {
        return JNI_FALSE;
    };
    let w = u32::try_from(width).unwrap_or(0);
    let h = u32::try_from(height).unwrap_or(0);
    runtime.attach_surface(window, w, h);
    JNI_TRUE
}

#[unsafe(no_mangle)]
pub unsafe extern "system" fn Java_com_hyeonslab_triage_1client_Office3DNative_nativeDetachSurface(
    _env: JNIEnv<'_>,
    _class: JClass<'_>,
    handle: jlong,
) {
    if let Some(runtime) = unsafe { runtime_from_handle(handle) } {
        runtime.detach_surface();
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "system" fn Java_com_hyeonslab_triage_1client_Office3DNative_nativeSetPaused(
    _env: JNIEnv<'_>,
    _class: JClass<'_>,
    handle: jlong,
    paused: jboolean,
) {
    if let Some(runtime) = unsafe { runtime_from_handle(handle) } {
        runtime.set_paused(paused != JNI_FALSE);
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "system" fn Java_com_hyeonslab_triage_1client_Office3DNative_nativeResize(
    _env: JNIEnv<'_>,
    _class: JClass<'_>,
    handle: jlong,
    width: jint,
    height: jint,
) {
    if let Some(runtime) = unsafe { runtime_from_handle(handle) } {
        let w = u32::try_from(width).unwrap_or(0);
        let h = u32::try_from(height).unwrap_or(0);
        runtime.resize(w, h);
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "system" fn Java_com_hyeonslab_triage_1client_Office3DNative_nativeUpdateState(
    mut env: JNIEnv<'_>,
    _class: JClass<'_>,
    handle: jlong,
    json: JString<'_>,
) -> jboolean {
    let Some(runtime) = (unsafe { runtime_from_handle(handle) }) else {
        return JNI_FALSE;
    };
    let Ok(java_str) = env.get_string(&json) else {
        return JNI_FALSE;
    };
    let Ok(input) = serde_json::from_str::<OfficeSceneInput>(&java_str.to_string_lossy()) else {
        return JNI_FALSE;
    };
    runtime.update_state(input);
    JNI_TRUE
}

#[unsafe(no_mangle)]
pub unsafe extern "system" fn Java_com_hyeonslab_triage_1client_Office3DNative_nativeOrbit(
    _env: JNIEnv<'_>,
    _class: JClass<'_>,
    handle: jlong,
    dx: jfloat,
    dy: jfloat,
) {
    if let Some(runtime) = unsafe { runtime_from_handle(handle) } {
        runtime.orbit(dx, dy);
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "system" fn Java_com_hyeonslab_triage_1client_Office3DNative_nativeZoom(
    _env: JNIEnv<'_>,
    _class: JClass<'_>,
    handle: jlong,
    delta: jfloat,
) {
    if let Some(runtime) = unsafe { runtime_from_handle(handle) } {
        runtime.zoom(delta);
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "system" fn Java_com_hyeonslab_triage_1client_Office3DNative_nativeResetCamera(
    _env: JNIEnv<'_>,
    _class: JClass<'_>,
    handle: jlong,
) {
    if let Some(runtime) = unsafe { runtime_from_handle(handle) } {
        runtime.reset_camera();
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "system" fn Java_com_hyeonslab_triage_1client_Office3DNative_nativeHitTest(
    env: JNIEnv<'_>,
    _class: JClass<'_>,
    handle: jlong,
    x: jfloat,
    y: jfloat,
    viewport_w: jfloat,
    viewport_h: jfloat,
) -> jstring {
    let Some(runtime) = (unsafe { runtime_from_handle(handle) }) else {
        return std::ptr::null_mut();
    };
    let Some(hit) = runtime.hit_test(x, y, viewport_w, viewport_h) else {
        return std::ptr::null_mut();
    };
    env.new_string(hit)
        .map(JString::into_raw)
        .unwrap_or(std::ptr::null_mut())
}

#[unsafe(no_mangle)]
pub unsafe extern "system" fn Java_com_hyeonslab_triage_1client_Office3DNative_nativeSetHover(
    env: JNIEnv<'_>,
    _class: JClass<'_>,
    handle: jlong,
    x: jfloat,
    y: jfloat,
    viewport_w: jfloat,
    viewport_h: jfloat,
) -> jstring {
    let Some(runtime) = (unsafe { runtime_from_handle(handle) }) else {
        return std::ptr::null_mut();
    };
    let Some(hit) = runtime.set_hover(x, y, viewport_w, viewport_h) else {
        return std::ptr::null_mut();
    };
    env.new_string(hit)
        .map(JString::into_raw)
        .unwrap_or(std::ptr::null_mut())
}

#[unsafe(no_mangle)]
pub unsafe extern "system" fn Java_com_hyeonslab_triage_1client_Office3DNative_nativeClearHover(
    _env: JNIEnv<'_>,
    _class: JClass<'_>,
    handle: jlong,
) {
    if let Some(runtime) = unsafe { runtime_from_handle(handle) } {
        runtime.clear_hover();
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "system" fn Java_com_hyeonslab_triage_1client_Office3DNative_nativeFocusTarget(
    mut env: JNIEnv<'_>,
    _class: JClass<'_>,
    handle: jlong,
    id: JString<'_>,
) {
    let Some(runtime) = (unsafe { runtime_from_handle(handle) }) else {
        return;
    };
    if id.is_null() {
        runtime.focus_target("");
        return;
    }
    if let Ok(java_str) = env.get_string(&id) {
        runtime.focus_target(&java_str.to_string_lossy());
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "system" fn Java_com_hyeonslab_triage_1client_Office3DNative_nativeLatestLabelsJson(
    env: JNIEnv<'_>,
    _class: JClass<'_>,
    handle: jlong,
) -> jstring {
    let Some(runtime) = (unsafe { runtime_from_handle(handle) }) else {
        return std::ptr::null_mut();
    };
    let (w, h, json) = runtime.latest_labels();
    let payload = serde_json::json!({
        "width": w,
        "height": h,
        "labels": json,
    })
    .to_string();
    env.new_string(payload)
        .map(JString::into_raw)
        .unwrap_or(std::ptr::null_mut())
}
