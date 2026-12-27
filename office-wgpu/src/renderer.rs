#![forbid(unsafe_code)]

#[cfg(not(target_arch = "wasm32"))]
use triage_engine3d::renderer::{EnginePassTargets, EngineRenderer, select_msaa_sample_count};

#[cfg(not(target_arch = "wasm32"))]
use crate::camera::OrbitCamera;
#[cfg(not(target_arch = "wasm32"))]
use crate::office_scene::OfficeSceneGraph;

pub const MAX_OFFSCREEN_EDGE: u32 = 1600;

#[cfg(not(target_arch = "wasm32"))]
struct RenderTargets {
    width: u32,
    height: u32,
    padded_bytes_per_row: u32,
    _msaa_texture: Option<wgpu::Texture>,
    msaa_view: Option<wgpu::TextureView>,
    resolve_texture: wgpu::Texture,
    resolve_view: wgpu::TextureView,
    _depth_texture: wgpu::Texture,
    depth_view: wgpu::TextureView,
    staging_buffer: wgpu::Buffer,
}

#[cfg(not(target_arch = "wasm32"))]
pub struct OffscreenWgpuRenderer {
    device: wgpu::Device,
    queue: wgpu::Queue,
    sample_count: u32,
    engine_renderer: EngineRenderer,
    targets: RenderTargets,
}

#[cfg(not(target_arch = "wasm32"))]
impl OffscreenWgpuRenderer {
    pub fn new(width: u32, height: u32) -> Result<Self, String> {
        let (safe_w, safe_h) = clamp_dimensions(width, height);
        let instance = wgpu::Instance::default();
        let adapter = pollster::block_on(instance.request_adapter(&wgpu::RequestAdapterOptions {
            power_preference: wgpu::PowerPreference::HighPerformance,
            compatible_surface: None,
            force_fallback_adapter: false,
            apply_limit_buckets: false,
        }))
        .map_err(|e| format!("failed to acquire wgpu adapter: {e}"))?;

        let (device, queue) = pollster::block_on(adapter.request_device(&wgpu::DeviceDescriptor {
            label: Some("triage_office_wgpu_device"),
            required_features: wgpu::Features::empty(),
            required_limits: wgpu::Limits::downlevel_defaults(),
            default_queue: wgpu::QueueDescriptor::default(),
            memory_hints: wgpu::MemoryHints::Performance,
            trace: wgpu::Trace::Off,
            experimental_features: wgpu::ExperimentalFeatures::disabled(),
        }))
        .map_err(|e| format!("failed to create wgpu device: {e}"))?;

        let format = wgpu::TextureFormat::Bgra8UnormSrgb;
        let sample_count = select_msaa_sample_count(&adapter, format);
        let engine_renderer = EngineRenderer::new(&adapter, &device, &queue, format, sample_count);
        let targets = create_targets(&device, safe_w, safe_h, sample_count);

        Ok(Self {
            device,
            queue,
            sample_count,
            engine_renderer,
            targets,
        })
    }

    pub fn dimensions(&self) -> (u32, u32) {
        (self.targets.width, self.targets.height)
    }

    pub fn resize(&mut self, width: u32, height: u32) {
        if width == 0 || height == 0 {
            return;
        }
        let (safe_w, safe_h) = clamp_dimensions(width, height);
        if safe_w == self.targets.width && safe_h == self.targets.height {
            return;
        }
        self.targets = create_targets(&self.device, safe_w, safe_h, self.sample_count);
    }

    pub fn render_frame(
        &mut self,
        scene: &OfficeSceneGraph,
        camera: &OrbitCamera,
        out_bgra: &mut Vec<u8>,
    ) -> Result<(), String> {
        let mut encoder = self
            .device
            .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                label: Some("office_encoder"),
            });

        self.engine_renderer.encode_passes(
            &self.device,
            &self.queue,
            &mut encoder,
            &scene.engine,
            camera,
            &EnginePassTargets {
                width: self.targets.width,
                height: self.targets.height,
                color_view: self
                    .targets
                    .msaa_view
                    .as_ref()
                    .unwrap_or(&self.targets.resolve_view),
                resolve_view: self
                    .targets
                    .msaa_view
                    .as_ref()
                    .map(|_| &self.targets.resolve_view),
                depth_view: &self.targets.depth_view,
            },
        );

        encoder.copy_texture_to_buffer(
            wgpu::TexelCopyTextureInfo {
                texture: &self.targets.resolve_texture,
                mip_level: 0,
                origin: wgpu::Origin3d::ZERO,
                aspect: wgpu::TextureAspect::All,
            },
            wgpu::TexelCopyBufferInfo {
                buffer: &self.targets.staging_buffer,
                layout: wgpu::TexelCopyBufferLayout {
                    offset: 0,
                    bytes_per_row: Some(self.targets.padded_bytes_per_row),
                    rows_per_image: Some(self.targets.height),
                },
            },
            wgpu::Extent3d {
                width: self.targets.width,
                height: self.targets.height,
                depth_or_array_layers: 1,
            },
        );

        self.queue.submit(std::iter::once(encoder.finish()));

        let slice = self.targets.staging_buffer.slice(..);
        let (tx, rx) = std::sync::mpsc::channel();
        slice.map_async(wgpu::MapMode::Read, move |res| {
            let _ = tx.send(res);
        });
        let _ = self.device.poll(wgpu::PollType::Wait {
            submission_index: None,
            timeout: None,
        });
        rx.recv()
            .map_err(|e| format!("staging map recv error: {e}"))?
            .map_err(|e| format!("staging map error: {e}"))?;

        let unpadded = (self.targets.width * 4) as usize;
        let padded = self.targets.padded_bytes_per_row as usize;
        let height = self.targets.height as usize;
        out_bgra.resize(unpadded * height, 0);
        {
            let view = slice
                .get_mapped_range()
                .map_err(|e| format!("mapped range error: {e}"))?;
            for row in 0..height {
                let src_start = row * padded;
                let dst_start = row * unpadded;
                out_bgra[dst_start..dst_start + unpadded]
                    .copy_from_slice(&view[src_start..src_start + unpadded]);
            }
        }
        self.targets.staging_buffer.unmap();
        Ok(())
    }
}

pub(crate) fn clamp_dimensions(width: u32, height: u32) -> (u32, u32) {
    triage_engine3d::renderer::clamp_dimensions(width, height)
}

#[allow(dead_code)]
pub(crate) fn select_surface_format(
    formats: &[wgpu::TextureFormat],
) -> Option<wgpu::TextureFormat> {
    formats
        .iter()
        .copied()
        .find(|f| f.has_srgb_suffix())
        .or_else(|| formats.first().copied())
}

#[cfg(not(target_arch = "wasm32"))]
fn create_targets(
    device: &wgpu::Device,
    width: u32,
    height: u32,
    sample_count: u32,
) -> RenderTargets {
    let extent = wgpu::Extent3d {
        width,
        height,
        depth_or_array_layers: 1,
    };

    let (msaa_texture, msaa_view) = if sample_count > 1 {
        let tex = device.create_texture(&wgpu::TextureDescriptor {
            label: Some("office_msaa_color"),
            size: extent,
            mip_level_count: 1,
            sample_count,
            dimension: wgpu::TextureDimension::D2,
            format: wgpu::TextureFormat::Bgra8UnormSrgb,
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT,
            view_formats: &[],
            texture_binding_view_dimension: None,
        });
        let view = tex.create_view(&wgpu::TextureViewDescriptor::default());
        (Some(tex), Some(view))
    } else {
        (None, None)
    };

    let resolve_texture = device.create_texture(&wgpu::TextureDescriptor {
        label: Some("office_resolve_color"),
        size: extent,
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format: wgpu::TextureFormat::Bgra8UnormSrgb,
        usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC,
        view_formats: &[],
        texture_binding_view_dimension: None,
    });
    let resolve_view = resolve_texture.create_view(&wgpu::TextureViewDescriptor::default());

    let depth_texture = device.create_texture(&wgpu::TextureDescriptor {
        label: Some("office_depth"),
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

    let align = wgpu::COPY_BYTES_PER_ROW_ALIGNMENT;
    let unpadded = width * 4;
    let padded_bytes_per_row = unpadded.div_ceil(align) * align;

    let staging_buffer = device.create_buffer(&wgpu::BufferDescriptor {
        label: Some("office_staging"),
        size: (padded_bytes_per_row * height) as u64,
        usage: wgpu::BufferUsages::MAP_READ | wgpu::BufferUsages::COPY_DST,
        mapped_at_creation: false,
    });

    RenderTargets {
        width,
        height,
        padded_bytes_per_row,
        _msaa_texture: msaa_texture,
        msaa_view,
        resolve_texture,
        resolve_view,
        _depth_texture: depth_texture,
        depth_view,
        staging_buffer,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::scene::{DeskInput, OfficeSceneInput, OfficeWorld, SkyPhase, ToolKind, WorkerMood};

    #[test]
    fn renders_offscreen_bgra_frame_with_256_aligned_odd_width() {
        let mut renderer = match OffscreenWgpuRenderer::new(333, 222) {
            Ok(r) => r,
            Err(err) => {
                if matches!(
                    std::env::var("TRIAGE_REQUIRE_GPU").as_deref(),
                    Ok("1" | "true")
                ) {
                    panic!("TRIAGE_REQUIRE_GPU set but adapter acquisition failed: {err}");
                }
                eprintln!("skipping GPU test without adapter: {err}");
                return;
            }
        };
        let mut world = OfficeWorld::default();
        world.apply_input(OfficeSceneInput {
            sky_phase: SkyPhase::Day,
            waiting_approvals: 1,
            desks: vec![DeskInput {
                session_id: "s1".to_string(),
                label: "triage".to_string(),
                agent_kind: Some("claude".to_string()),
                mood: WorkerMood::WaitingApproval,
                tool_kind: ToolKind::Execute,
                bubble_text: Some("cargo test".to_string()),
                status_line: None,
                context_fill: 0.65,
                monitor_count: 2,
                active_subagents: vec!["sub".to_string()],
                desk_x: 0.5,
                desk_y: 0.5,
                worker_x: 0.25,
                worker_y: 0.65,
                is_selected: true,
            }],
            ..Default::default()
        });
        let mut scene = OfficeSceneGraph::new();
        scene.sync(&world, 0.016);
        let cam = OrbitCamera::default();
        let mut pixels = Vec::new();
        renderer.render_frame(&scene, &cam, &mut pixels).unwrap();
        assert_eq!(pixels.len(), 333 * 222 * 4);
        assert!(pixels.as_chunks::<4>().0.iter().all(|px| px[3] == 255));
        let unique_colors: std::collections::HashSet<[u8; 3]> = pixels
            .as_chunks::<4>()
            .0
            .iter()
            .map(|px| [px[0], px[1], px[2]])
            .collect();
        assert!(
            unique_colors.len() > 8,
            "expected varied shaded colors, saw {} unique colors",
            unique_colors.len()
        );
        assert!(pixels.iter().any(|&b| b > 40));
    }

    #[test]
    fn select_surface_format_prefers_srgb_and_falls_back() {
        assert_eq!(
            select_surface_format(&[
                wgpu::TextureFormat::Rgba8Unorm,
                wgpu::TextureFormat::Rgba8UnormSrgb,
                wgpu::TextureFormat::Bgra8UnormSrgb,
            ]),
            Some(wgpu::TextureFormat::Rgba8UnormSrgb)
        );
        assert_eq!(
            select_surface_format(&[wgpu::TextureFormat::Rgba8Unorm]),
            Some(wgpu::TextureFormat::Rgba8Unorm)
        );
        assert_eq!(select_surface_format(&[]), None);
    }

    #[test]
    fn clamp_dimensions_caps_max_edge_and_enforces_floor() {
        assert_eq!(clamp_dimensions(10, 20), (64, 64));
        let (w, h) = clamp_dimensions(3200, 1600);
        assert_eq!(w, 1600);
        assert_eq!(h, 800);
    }
}
