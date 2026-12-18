#![forbid(unsafe_code)]

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use triage_engine3d::picking::PickSnapshot;

use crate::camera::OrbitCamera;
use crate::office_scene::OfficeSceneGraph;
use crate::renderer::OffscreenWgpuRenderer;
use crate::scene::{OfficeSceneInput, OfficeWorld};

#[derive(Debug, Default, Clone)]
pub struct CompletedFrame {
    pub bgra: Vec<u8>,
    pub width: u32,
    pub height: u32,
    pub labels_json: String,
    pub seq: u64,
}

#[derive(Debug, Default)]
struct ControlState {
    paused: bool,
    shutdown: bool,
    desired_width: u32,
    desired_height: u32,
    pending_input: Option<OfficeSceneInput>,
    pending_hover_id: Option<Option<String>>,
    pending_focus_id: Option<String>,
    orbit_dx: f32,
    orbit_dy: f32,
    zoom_delta: f32,
    reset_camera: bool,
    dirty: bool,
}

struct SharedState {
    control: Mutex<ControlState>,
    wake: Condvar,
    latest_frame: Mutex<CompletedFrame>,
    snapshot_camera: Mutex<OrbitCamera>,
    snapshot_pickables: Mutex<Vec<PickSnapshot>>,
    last_hover_id: Mutex<Option<String>>,
    available: AtomicBool,
}

pub struct OfficeRuntime {
    shared: Arc<SharedState>,
    thread: Option<JoinHandle<()>>,
}

impl OfficeRuntime {
    pub fn start<F>(width: u32, height: u32, on_frame_ready: F) -> Result<Self, String>
    where
        F: Fn() + Send + Sync + 'static,
    {
        let shared = Arc::new(SharedState {
            control: Mutex::new(ControlState {
                paused: false,
                shutdown: false,
                desired_width: width.max(64),
                desired_height: height.max(64),
                dirty: true,
                ..Default::default()
            }),
            wake: Condvar::new(),
            latest_frame: Mutex::new(CompletedFrame::default()),
            snapshot_camera: Mutex::new(OrbitCamera::default()),
            snapshot_pickables: Mutex::new(Vec::new()),
            last_hover_id: Mutex::new(None),
            available: AtomicBool::new(false),
        });

        let (init_tx, init_rx) = std::sync::mpsc::channel::<Result<(), String>>();
        let thread_shared = Arc::clone(&shared);
        let thread = thread::Builder::new()
            .name("triage-office-wgpu".to_string())
            .spawn(move || {
                let mut renderer = match OffscreenWgpuRenderer::new(width, height) {
                    Ok(r) => {
                        thread_shared.available.store(true, Ordering::Release);
                        let _ = init_tx.send(Ok(()));
                        r
                    }
                    Err(e) => {
                        let _ = init_tx.send(Err(e));
                        return;
                    }
                };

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
                let mut frame_seq: u64 = 0;
                let mut scratch_bgra = Vec::new();
                let mut last_tick = Instant::now();

                loop {
                    let (
                        paused,
                        shutdown,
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
                        while ctrl.paused && !ctrl.shutdown {
                            ctrl = thread_shared
                                .wake
                                .wait(ctrl)
                                .unwrap_or_else(|p| p.into_inner());
                        }
                        if ctrl.shutdown {
                            break;
                        }
                        let pending = ctrl.pending_input.take();
                        let pending_hover = ctrl.pending_hover_id.take();
                        let pending_focus = ctrl.pending_focus_id.take();
                        let odx = std::mem::take(&mut ctrl.orbit_dx);
                        let ody = std::mem::take(&mut ctrl.orbit_dy);
                        let zdelta = std::mem::take(&mut ctrl.zoom_delta);
                        let reset_cam = std::mem::take(&mut ctrl.reset_camera);
                        ctrl.dirty = false;
                        (
                            ctrl.paused,
                            ctrl.shutdown,
                            ctrl.desired_width,
                            ctrl.desired_height,
                            pending,
                            pending_hover,
                            pending_focus,
                            odx,
                            ody,
                            zdelta,
                            reset_cam,
                        )
                    };

                    if shutdown {
                        break;
                    }
                    if paused {
                        continue;
                    }

                    renderer.resize(target_w, target_h);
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

                    let now = Instant::now();
                    let dt = now.saturating_duration_since(last_tick).as_secs_f32();
                    last_tick = now;
                    camera.step(dt);
                    world.step(dt);
                    scene.sync(&world, dt);

                    if renderer
                        .render_frame(&scene, &camera, &mut scratch_bgra)
                        .is_ok()
                    {
                        let (fw, fh) = renderer.dimensions();
                        let labels = camera.project_labels(&world, fw as f32, fh as f32);
                        let labels_json =
                            serde_json::to_string(&labels).unwrap_or_else(|_| "[]".to_string());
                        let picks = scene.engine.snapshot_pickables();
                        frame_seq = frame_seq.saturating_add(1);

                        {
                            let mut latest = thread_shared
                                .latest_frame
                                .lock()
                                .unwrap_or_else(|p| p.into_inner());
                            latest.bgra.resize(scratch_bgra.len(), 0);
                            latest.bgra.copy_from_slice(&scratch_bgra);
                            latest.width = fw;
                            latest.height = fh;
                            latest.labels_json = labels_json;
                            latest.seq = frame_seq;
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

                        on_frame_ready();
                    }

                    // Target ~60fps when animations are active, waking early on new input.
                    let ctrl = thread_shared
                        .control
                        .lock()
                        .unwrap_or_else(|p| p.into_inner());
                    if !ctrl.dirty && !ctrl.shutdown {
                        let _ = thread_shared
                            .wake
                            .wait_timeout(ctrl, Duration::from_millis(16));
                    }
                }
            })
            .map_err(|e| format!("failed to spawn wgpu thread: {e}"))?;

        match init_rx.recv() {
            Ok(Ok(())) => Ok(Self {
                shared,
                thread: Some(thread),
            }),
            Ok(Err(e)) => {
                let _ = thread.join();
                Err(e)
            }
            Err(e) => {
                let _ = thread.join();
                Err(format!("wgpu thread init failed: {e}"))
            }
        }
    }

    pub fn set_paused(&self, paused: bool) {
        let mut ctrl = self
            .shared
            .control
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        ctrl.paused = paused;
        self.shared.wake.notify_all();
    }

    pub fn resize(&self, width: u32, height: u32) {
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

    pub fn update_state(&self, input: OfficeSceneInput) {
        let mut ctrl = self
            .shared
            .control
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        ctrl.pending_input = Some(input);
        ctrl.dirty = true;
        self.shared.wake.notify_all();
    }

    pub fn orbit(&self, dx: f32, dy: f32) {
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

    pub fn zoom(&self, delta: f32) {
        let mut ctrl = self
            .shared
            .control
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        ctrl.zoom_delta += delta;
        ctrl.dirty = true;
        self.shared.wake.notify_all();
    }

    pub fn reset_camera(&self) {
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

    pub fn hit_test(
        &self,
        tap_x: f32,
        tap_y: f32,
        viewport_w: f32,
        viewport_h: f32,
    ) -> Option<String> {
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
        cam.hit_test_pickables(tap_x, tap_y, viewport_w, viewport_h, &picks)
    }

    pub fn set_hover(
        &self,
        hover_x: f32,
        hover_y: f32,
        viewport_w: f32,
        viewport_h: f32,
    ) -> Option<String> {
        let hit = self.hit_test(hover_x, hover_y, viewport_w, viewport_h);
        let changed = {
            let mut last = self
                .shared
                .last_hover_id
                .lock()
                .unwrap_or_else(|p| p.into_inner());
            if *last != hit {
                *last = hit.clone();
                true
            } else {
                false
            }
        };
        if changed {
            let mut ctrl = self
                .shared
                .control
                .lock()
                .unwrap_or_else(|p| p.into_inner());
            ctrl.pending_hover_id = Some(hit.clone());
            ctrl.dirty = true;
            self.shared.wake.notify_all();
        }
        hit
    }

    pub fn clear_hover(&self) {
        let changed = {
            let mut last = self
                .shared
                .last_hover_id
                .lock()
                .unwrap_or_else(|p| p.into_inner());
            last.take().is_some()
        };
        if changed {
            let mut ctrl = self
                .shared
                .control
                .lock()
                .unwrap_or_else(|p| p.into_inner());
            ctrl.pending_hover_id = Some(None);
            ctrl.dirty = true;
            self.shared.wake.notify_all();
        }
    }

    pub fn focus_target(&self, id: &str) {
        let mut ctrl = self
            .shared
            .control
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        ctrl.pending_focus_id = Some(id.to_string());
        ctrl.dirty = true;
        self.shared.wake.notify_all();
    }

    pub fn latest_frame_dimensions(&self) -> (u32, u32) {
        let latest = self
            .shared
            .latest_frame
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        (latest.width, latest.height)
    }

    pub fn copy_latest_labels(&self) -> String {
        let latest = self
            .shared
            .latest_frame
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        latest.labels_json.clone()
    }

    pub fn copy_latest_frame_into(
        &self,
        dst: &mut [u8],
        dst_stride: usize,
        width: u32,
        height: u32,
    ) -> u64 {
        let latest = self
            .shared
            .latest_frame
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        if latest.seq == 0 || latest.width != width || latest.height != height {
            return 0;
        }
        let unpadded = (width * 4) as usize;
        if dst_stride < unpadded || dst.len() < dst_stride * height as usize {
            return 0;
        }
        for row in 0..height as usize {
            let src_start = row * unpadded;
            let dst_start = row * dst_stride;
            dst[dst_start..dst_start + unpadded]
                .copy_from_slice(&latest.bgra[src_start..src_start + unpadded]);
        }
        latest.seq
    }
}

impl Drop for OfficeRuntime {
    fn drop(&mut self) {
        {
            let mut ctrl = self
                .shared
                .control
                .lock()
                .unwrap_or_else(|p| p.into_inner());
            ctrl.shutdown = true;
            self.shared.wake.notify_all();
        }
        if let Some(handle) = self.thread.take() {
            let _ = handle.join();
        }
    }
}
