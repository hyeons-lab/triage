use std::ffi::c_void;
use std::ptr::NonNull;

use raw_window_handle::{
    AndroidDisplayHandle, AndroidNdkWindowHandle, RawDisplayHandle, RawWindowHandle,
};

use triage_engine3d::renderer::{EnginePassTargets, EngineRenderer};

use crate::camera::OrbitCamera;
use crate::office_scene::OfficeSceneGraph;
use crate::renderer::{clamp_dimensions, select_surface_format};

#[link(name = "android")]
unsafe extern "C" {
    fn ANativeWindow_fromSurface(env: *mut c_void, surface: jni::sys::jobject) -> *mut c_void;
    fn ANativeWindow_release(window: *mut c_void);
}

pub(crate) struct NativeWindowHandle(NonNull<c_void>);

// SAFETY: ANativeWindow maintains atomic internal refcounts and is transferred
// to the render thread for exclusive ownership by AndroidSurfaceRenderer.
unsafe impl Send for NativeWindowHandle {}

impl NativeWindowHandle {
    pub(crate) unsafe fn from_jni_surface(
        env: &mut jni::JNIEnv<'_>,
        surface: jni::sys::jobject,
    ) -> Option<Self> {
        if surface.is_null() {
            return None;
        }
        let ptr = unsafe { ANativeWindow_fromSurface(env.get_raw().cast::<c_void>(), surface) };
        NonNull::new(ptr).map(Self)
    }

    fn as_non_null(&self) -> NonNull<c_void> {
        self.0
    }
}

impl Drop for NativeWindowHandle {
    fn drop(&mut self) {
        unsafe {
            ANativeWindow_release(self.0.as_ptr());
        }
    }
}

struct OwnedAndroidSurface {
    surface: Option<wgpu::Surface<'static>>,
    _window: NativeWindowHandle,
}

impl Drop for OwnedAndroidSurface {
    fn drop(&mut self) {
        // Always destroy wgpu::Surface before calling ANativeWindow_release.
        let _ = self.surface.take();
    }
}

struct SurfaceAttachments {
    _msaa_texture: Option<wgpu::Texture>,
    msaa_view: Option<wgpu::TextureView>,
    _depth_texture: wgpu::Texture,
    depth_view: wgpu::TextureView,
}

pub(crate) struct AndroidSurfaceRenderer {
    device: wgpu::Device,
    queue: wgpu::Queue,
    owned_surface: OwnedAndroidSurface,
    config: wgpu::SurfaceConfiguration,
    sample_count: u32,
    engine_renderer: EngineRenderer,
    attachments: SurfaceAttachments,
}

impl AndroidSurfaceRenderer {
    pub(crate) fn new(window: NativeWindowHandle, width: u32, height: u32) -> Result<Self, String> {
        let (safe_w, safe_h) = clamp_dimensions(width, height);
        let instance = wgpu::Instance::default();
        let display_handle = RawDisplayHandle::Android(AndroidDisplayHandle::new());
        let window_handle =
            RawWindowHandle::AndroidNdk(AndroidNdkWindowHandle::new(window.as_non_null()));

        let surface = unsafe {
            instance.create_surface_unsafe(wgpu::SurfaceTargetUnsafe::RawHandle {
                raw_display_handle: Some(display_handle),
                raw_window_handle: window_handle,
            })
        }
        .map_err(|e| format!("failed to create android wgpu surface: {e}"))?;

        let owned_surface = OwnedAndroidSurface {
            surface: Some(surface),
            _window: window,
        };

        let surface_ref = owned_surface
            .surface
            .as_ref()
            .ok_or_else(|| "missing android surface".to_string())?;

        let adapter = pollster::block_on(instance.request_adapter(&wgpu::RequestAdapterOptions {
            power_preference: wgpu::PowerPreference::HighPerformance,
            compatible_surface: Some(surface_ref),
            force_fallback_adapter: false,
            apply_limit_buckets: false,
        }))
        .map_err(|e| format!("failed to acquire android wgpu adapter: {e}"))?;

        let (device, queue) = pollster::block_on(adapter.request_device(&wgpu::DeviceDescriptor {
            label: Some("triage_office_android_device"),
            required_features: wgpu::Features::empty(),
            required_limits: wgpu::Limits::downlevel_defaults(),
            default_queue: wgpu::QueueDescriptor::default(),
            memory_hints: wgpu::MemoryHints::Performance,
            trace: wgpu::Trace::Off,
            experimental_features: wgpu::ExperimentalFeatures::disabled(),
        }))
        .map_err(|e| format!("failed to create android wgpu device: {e}"))?;

        let caps = surface_ref.get_capabilities(&adapter);
        let format = select_surface_format(&caps.formats)
            .ok_or_else(|| "android surface reported no supported texture formats".to_string())?;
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
        let sample_count = if features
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
            width: safe_w,
            height: safe_h,
            present_mode,
            alpha_mode,
            desired_maximum_frame_latency: 2,
            view_formats: vec![],
        };
        surface_ref.configure(&device, &config);

        let engine_renderer = EngineRenderer::new(&adapter, &device, &queue, format, sample_count);
        let attachments = create_attachments(&device, format, sample_count, safe_w, safe_h);

        Ok(Self {
            device,
            queue,
            owned_surface,
            config,
            sample_count,
            engine_renderer,
            attachments,
        })
    }

    pub(crate) fn dimensions(&self) -> (u32, u32) {
        (self.config.width, self.config.height)
    }

    pub(crate) fn resize(&mut self, width: u32, height: u32) {
        if width == 0 || height == 0 {
            return;
        }
        let (safe_w, safe_h) = clamp_dimensions(width, height);
        if safe_w == self.config.width && safe_h == self.config.height {
            return;
        }
        self.config.width = safe_w;
        self.config.height = safe_h;
        if let Some(surface) = self.owned_surface.surface.as_ref() {
            surface.configure(&self.device, &self.config);
        }
        self.attachments = create_attachments(
            &self.device,
            self.config.format,
            self.sample_count,
            safe_w,
            safe_h,
        );
    }

    pub(crate) fn render_frame(
        &mut self,
        scene: &OfficeSceneGraph,
        camera: &OrbitCamera,
    ) -> Result<bool, String> {
        let Some(surface) = self.owned_surface.surface.as_ref() else {
            return Ok(false);
        };

        let (frame, suboptimal) = match surface.get_current_texture() {
            wgpu::CurrentSurfaceTexture::Success(tex) => (tex, false),
            wgpu::CurrentSurfaceTexture::Suboptimal(tex) => (tex, true),
            wgpu::CurrentSurfaceTexture::Outdated | wgpu::CurrentSurfaceTexture::Lost => {
                surface.configure(&self.device, &self.config);
                return Ok(false);
            }
            wgpu::CurrentSurfaceTexture::Timeout
            | wgpu::CurrentSurfaceTexture::Occluded
            | wgpu::CurrentSurfaceTexture::Validation => {
                return Ok(false);
            }
        };

        let frame_view = frame
            .texture
            .create_view(&wgpu::TextureViewDescriptor::default());

        let mut encoder = self
            .device
            .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                label: Some("office_android_encoder"),
            });

        let (color_view, resolve_view) = match self.attachments.msaa_view.as_ref() {
            Some(msaa) => (msaa, Some(&frame_view)),
            None => (&frame_view, None),
        };

        self.engine_renderer.encode_passes(
            &self.device,
            &self.queue,
            &mut encoder,
            &scene.engine,
            camera,
            &EnginePassTargets {
                width: self.config.width,
                height: self.config.height,
                color_view,
                resolve_view,
                depth_view: &self.attachments.depth_view,
            },
        );

        self.queue.submit(std::iter::once(encoder.finish()));
        self.queue.present(frame);

        if suboptimal {
            surface.configure(&self.device, &self.config);
        }
        Ok(true)
    }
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
            label: Some("office_android_msaa_color"),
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
        label: Some("office_android_depth"),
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
