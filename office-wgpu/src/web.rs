#![forbid(unsafe_code)]

use triage_engine3d::picking::PickSnapshot;
use triage_engine3d::renderer::{EnginePassTargets, EngineRenderer};
use wasm_bindgen::prelude::*;
use web_sys::HtmlCanvasElement;

use crate::camera::OrbitCamera;
use crate::office_scene::OfficeSceneGraph;
use crate::renderer::{clamp_dimensions, select_surface_format};
use crate::scene::{OfficeSceneInput, OfficeWorld};

struct SurfaceAttachments {
    _msaa_texture: Option<wgpu::Texture>,
    msaa_view: Option<wgpu::TextureView>,
    _depth_texture: wgpu::Texture,
    depth_view: wgpu::TextureView,
}

struct BackendState {
    backend_name: &'static str,
    device: wgpu::Device,
    queue: wgpu::Queue,
    surface: wgpu::Surface<'static>,
    config: wgpu::SurfaceConfiguration,
    sample_count: u32,
    engine_renderer: EngineRenderer,
    attachments: SurfaceAttachments,
}

#[wasm_bindgen]
pub struct WebOfficeRenderer {
    canvas: HtmlCanvasElement,
    backend: Option<BackendState>,
    world: OfficeWorld,
    scene: OfficeSceneGraph,
    camera: OrbitCamera,
    pickables: Vec<PickSnapshot>,
    latest_labels_json: String,
    width: u32,
    height: u32,
    backend_label: &'static str,
}

#[wasm_bindgen]
impl WebOfficeRenderer {
    #[wasm_bindgen]
    pub async fn create(
        canvas: HtmlCanvasElement,
        width: u32,
        height: u32,
    ) -> Result<WebOfficeRenderer, JsValue> {
        let (safe_w, safe_h) = clamp_dimensions(width, height);
        canvas.set_width(safe_w);
        canvas.set_height(safe_h);

        let webgpu_err =
            match init_backend(&canvas, wgpu::Backends::BROWSER_WEBGPU, safe_w, safe_h).await {
                Ok(state) => return Ok(Self::from_backend(canvas, state, safe_w, safe_h)),
                Err(err) => err,
            };

        let webgl_err = match init_backend(&canvas, wgpu::Backends::GL, safe_w, safe_h).await {
            Ok(state) => return Ok(Self::from_backend(canvas, state, safe_w, safe_h)),
            Err(err) => err,
        };

        Err(JsValue::from_str(&format!(
            "failed to initialize 3D office web renderer (webgpu: {webgpu_err}; webgl2: {webgl_err})"
        )))
    }

    pub fn backend_name(&self) -> String {
        self.backend_label.to_string()
    }

    pub fn width(&self) -> u32 {
        self.width
    }

    pub fn height(&self) -> u32 {
        self.height
    }

    pub fn resize(&mut self, width: u32, height: u32) {
        if width == 0 || height == 0 {
            return;
        }
        let (safe_w, safe_h) = clamp_dimensions(width, height);
        if self.canvas.width() != safe_w {
            self.canvas.set_width(safe_w);
        }
        if self.canvas.height() != safe_h {
            self.canvas.set_height(safe_h);
        }
        if safe_w == self.width && safe_h == self.height {
            return;
        }
        self.width = safe_w;
        self.height = safe_h;
        if let Some(backend) = self.backend.as_mut() {
            backend.config.width = safe_w;
            backend.config.height = safe_h;
            backend.surface.configure(&backend.device, &backend.config);
            backend.attachments = create_attachments(
                &backend.device,
                backend.config.format,
                backend.sample_count,
                safe_w,
                safe_h,
            );
        }
    }

    pub fn update_state(&mut self, json: &str) -> bool {
        match serde_json::from_str::<OfficeSceneInput>(json) {
            Ok(input) => {
                self.world.apply_input(input);
                true
            }
            Err(_) => false,
        }
    }

    pub fn orbit(&mut self, dx: f32, dy: f32) {
        if dx.is_finite() && dy.is_finite() {
            self.camera.orbit(dx, dy);
        }
    }

    pub fn zoom(&mut self, delta: f32) {
        if delta.is_finite() {
            self.camera.zoom(delta);
        }
    }

    pub fn reset_camera(&mut self) {
        self.camera.reset();
    }

    pub fn focus_target(&mut self, target_id: &str) {
        if target_id.is_empty() {
            self.camera.clear_focus();
        } else if let Some((target, dist)) = self.scene.focus_target_for_id(&self.world, target_id)
        {
            self.camera.set_focus(target, dist);
        }
    }

    pub fn hit_test(&self, x: f32, y: f32, viewport_w: f32, viewport_h: f32) -> Option<String> {
        if !x.is_finite() || !y.is_finite() || !viewport_w.is_finite() || !viewport_h.is_finite() {
            return None;
        }
        self.camera
            .hit_test_pickables(x, y, viewport_w, viewport_h, &self.pickables)
    }

    pub fn set_hover(
        &mut self,
        x: f32,
        y: f32,
        viewport_w: f32,
        viewport_h: f32,
    ) -> Option<String> {
        let hit = self.hit_test(x, y, viewport_w, viewport_h);
        self.scene.set_hovered_id(hit.as_deref());
        hit
    }

    pub fn clear_hover(&mut self) {
        self.scene.set_hovered_id(None);
    }

    pub fn step_and_render(&mut self, dt_secs: f32) -> Result<String, JsValue> {
        let Some(backend) = self.backend.as_mut() else {
            return Ok(self.latest_labels_json.clone());
        };

        let dt = if dt_secs.is_finite() {
            dt_secs.clamp(0.0, 0.1)
        } else {
            0.0
        };
        self.camera.step(dt);
        self.world.step(dt);
        self.scene.sync(&self.world, dt);
        self.pickables = self.scene.engine.snapshot_pickables();

        let frame = match backend.surface.get_current_texture() {
            wgpu::CurrentSurfaceTexture::Success(tex)
            | wgpu::CurrentSurfaceTexture::Suboptimal(tex) => tex,
            wgpu::CurrentSurfaceTexture::Outdated | wgpu::CurrentSurfaceTexture::Lost => {
                backend.surface.configure(&backend.device, &backend.config);
                return Ok(self.latest_labels_json.clone());
            }
            wgpu::CurrentSurfaceTexture::Timeout
            | wgpu::CurrentSurfaceTexture::Occluded
            | wgpu::CurrentSurfaceTexture::Validation => {
                return Ok(self.latest_labels_json.clone());
            }
        };

        let frame_view = frame
            .texture
            .create_view(&wgpu::TextureViewDescriptor::default());

        let mut encoder = backend
            .device
            .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                label: Some("office_web_encoder"),
            });

        let (color_view, resolve_view) = match backend.attachments.msaa_view.as_ref() {
            Some(msaa) => (msaa, Some(&frame_view)),
            None => (&frame_view, None),
        };

        backend.engine_renderer.encode_passes(
            &backend.device,
            &backend.queue,
            &mut encoder,
            &self.scene.engine,
            &self.camera,
            &EnginePassTargets {
                width: backend.config.width,
                height: backend.config.height,
                color_view,
                resolve_view,
                depth_view: &backend.attachments.depth_view,
            },
        );

        backend.queue.submit(std::iter::once(encoder.finish()));
        backend.queue.present(frame);

        let labels = self.camera.project_labels(
            &self.world,
            backend.config.width as f32,
            backend.config.height as f32,
        );
        self.latest_labels_json =
            serde_json::to_string(&labels).unwrap_or_else(|_| "[]".to_string());
        Ok(self.latest_labels_json.clone())
    }

    pub fn latest_labels(&self) -> String {
        self.latest_labels_json.clone()
    }

    pub fn dispose(&mut self) {
        self.backend = None;
    }
}

impl WebOfficeRenderer {
    fn from_backend(
        canvas: HtmlCanvasElement,
        backend: BackendState,
        width: u32,
        height: u32,
    ) -> Self {
        let scene = OfficeSceneGraph::new();
        let pickables = scene.engine.snapshot_pickables();
        let backend_label = backend.backend_name;
        Self {
            canvas,
            backend: Some(backend),
            world: OfficeWorld::default(),
            scene,
            camera: OrbitCamera::default(),
            pickables,
            latest_labels_json: "[]".to_string(),
            width,
            height,
            backend_label,
        }
    }
}

async fn init_backend(
    canvas: &HtmlCanvasElement,
    backends: wgpu::Backends,
    width: u32,
    height: u32,
) -> Result<BackendState, String> {
    let instance = wgpu::Instance::new(wgpu::InstanceDescriptor {
        backends,
        ..wgpu::InstanceDescriptor::new_without_display_handle()
    });
    let surface = instance
        .create_surface(wgpu::SurfaceTarget::Canvas(canvas.clone()))
        .map_err(|e| format!("surface creation failed: {e}"))?;

    let adapter = instance
        .request_adapter(&wgpu::RequestAdapterOptions {
            power_preference: wgpu::PowerPreference::HighPerformance,
            compatible_surface: Some(&surface),
            force_fallback_adapter: false,
            apply_limit_buckets: false,
        })
        .await
        .map_err(|e| format!("adapter request failed: {e}"))?;

    let backend_info = adapter.get_info().backend;
    let is_gl = backend_info == wgpu::Backend::Gl;
    let backend_name = if is_gl { "webgl2" } else { "webgpu" };

    let (device, queue) = adapter
        .request_device(&wgpu::DeviceDescriptor {
            label: Some("triage_office_web_device"),
            required_features: wgpu::Features::empty(),
            required_limits: wgpu::Limits::downlevel_webgl2_defaults()
                .using_resolution(adapter.limits()),
            default_queue: wgpu::QueueDescriptor::default(),
            memory_hints: wgpu::MemoryHints::Performance,
            trace: wgpu::Trace::Off,
            experimental_features: wgpu::ExperimentalFeatures::disabled(),
        })
        .await
        .map_err(|e| format!("device request failed: {e}"))?;

    let caps = surface.get_capabilities(&adapter);
    let format = select_surface_format(&caps.formats)
        .ok_or_else(|| "surface reported no supported texture formats".to_string())?;
    let present_mode = if caps.present_modes.contains(&wgpu::PresentMode::Fifo) {
        wgpu::PresentMode::Fifo
    } else {
        caps.present_modes
            .first()
            .copied()
            .unwrap_or(wgpu::PresentMode::Fifo)
    };
    let alpha_mode = caps
        .alpha_modes
        .first()
        .copied()
        .unwrap_or(wgpu::CompositeAlphaMode::Auto);

    let features = adapter.get_texture_format_features(format);
    let sample_count = if !is_gl
        && features
            .flags
            .contains(wgpu::TextureFormatFeatureFlags::MULTISAMPLE_X4)
    {
        4
    } else {
        1
    };

    let config = wgpu::SurfaceConfiguration {
        usage: wgpu::TextureUsages::RENDER_ATTACHMENT,
        format,
        color_space: wgpu::SurfaceColorSpace::Auto,
        width,
        height,
        present_mode,
        alpha_mode,
        desired_maximum_frame_latency: 2,
        view_formats: vec![],
    };
    surface.configure(&device, &config);

    let engine_renderer = EngineRenderer::new(&adapter, &device, &queue, format, sample_count);
    let attachments = create_attachments(&device, format, sample_count, width, height);

    Ok(BackendState {
        backend_name,
        device,
        queue,
        surface,
        config,
        sample_count,
        engine_renderer,
        attachments,
    })
}

fn create_attachments(
    device: &wgpu::Device,
    format: wgpu::TextureFormat,
    sample_count: u32,
    width: u32,
    height: u32,
) -> SurfaceAttachments {
    let extent = wgpu::Extent3d {
        width,
        height,
        depth_or_array_layers: 1,
    };

    let (msaa_texture, msaa_view) = if sample_count > 1 {
        let tex = device.create_texture(&wgpu::TextureDescriptor {
            label: Some("office_web_msaa_color"),
            size: extent,
            mip_level_count: 1,
            sample_count,
            dimension: wgpu::TextureDimension::D2,
            format,
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT,
            view_formats: &[],
            texture_binding_view_dimension: None,
        });
        let view = tex.create_view(&wgpu::TextureViewDescriptor::default());
        (Some(tex), Some(view))
    } else {
        (None, None)
    };

    let depth_texture = device.create_texture(&wgpu::TextureDescriptor {
        label: Some("office_web_depth"),
        size: extent,
        mip_level_count: 1,
        sample_count,
        dimension: wgpu::TextureDimension::D2,
        format: wgpu::TextureFormat::Depth32Float,
        usage: wgpu::TextureUsages::RENDER_ATTACHMENT,
        view_formats: &[],
        texture_binding_view_dimension: None,
    });
    let depth_view = depth_texture.create_view(&wgpu::TextureViewDescriptor::default());

    SurfaceAttachments {
        _msaa_texture: msaa_texture,
        msaa_view,
        _depth_texture: depth_texture,
        depth_view,
    }
}
