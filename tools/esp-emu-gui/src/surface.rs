//! Guest surface: wgpu window surface + guest texture with
//! dirty-band uploads.
//!
//! Replaces the `pixels` crate (0.17), whose `render_with`
//! unconditionally `write_texture`s the whole guest frame
//! (4 MiB at 1280x800) on every present — chrome-only passes
//! included. Here the CPU frame is diffed row by row against
//! the previous frame (`update_frame`), only changed row
//! bands are copied and uploaded, and a present with no new
//! guest frame uploads nothing. Scaling semantics match what
//! the GUI shipped with pixels: PixelPerfect = largest integer
//! scale that fits (at least 1, centred, letterbox, nearest),
//! Fill = aspect-preserving fit (linear) — the same math
//! `input::guest_rect` inverts for pointer mapping, reused
//! here so render and input can never drift.

use std::fmt;
use std::sync::Arc;

pub use wgpu;

use crate::input::guest_rect;
use crate::settings::Scaling;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ScalingMode {
    PixelPerfect,
    Fill,
}

impl ScalingMode {
    fn scaling(self) -> Scaling {
        match self {
            ScalingMode::PixelPerfect => Scaling::Nearest,
            ScalingMode::Fill => Scaling::Linear,
        }
    }
}

#[derive(Debug)]
pub enum Error {
    Adapter(String),
    Device(String),
    Surface(String),
    UserDefined(Box<dyn std::error::Error + Send + Sync>),
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Error::Adapter(e) => write!(f, "no wgpu adapter: {e}"),
            Error::Device(e) => write!(f, "wgpu device: {e}"),
            Error::Surface(e) => write!(f, "wgpu surface: {e}"),
            Error::UserDefined(e) => write!(f, "{e}"),
        }
    }
}
impl std::error::Error for Error {}

pub struct SurfaceTexture {
    width: u32,
    height: u32,
    window: Arc<winit::window::Window>,
}

impl SurfaceTexture {
    pub fn new(width: u32, height: u32, window: Arc<winit::window::Window>) -> Self {
        Self {
            width,
            height,
            window,
        }
    }
}

/// Merge changed rows into upload bands. Gaps of at most
/// `MERGE_GAP` unchanged rows are absorbed: one larger
/// `write_texture` beats several small ones.
const MERGE_GAP: u32 = 4;

/// Changed row bands between two RGBA frames of `width` px.
/// Pure, unit-tested. Frames of differing length (geometry
/// change) report one full band over the new height.
pub fn dirty_bands(old: &[u8], new: &[u8], width: u32, height: u32) -> Vec<(u32, u32)> {
    let row = width as usize * 4;
    if row == 0 || height == 0 {
        return Vec::new();
    }
    if old.len() != new.len() || new.len() < row * height as usize {
        return vec![(0, height)];
    }
    let mut bands: Vec<(u32, u32)> = Vec::new();
    for y in 0..height {
        let s = y as usize * row;
        if old[s..s + row] == new[s..s + row] {
            continue;
        }
        match bands.last_mut() {
            Some((_, end)) if y <= *end + MERGE_GAP => *end = y + 1,
            _ => bands.push((y, y + 1)),
        }
    }
    bands
}

const SHADER: &str = r#"
struct Rect { ndc: vec4<f32>, uv: vec4<f32> }
@group(0) @binding(0) var<uniform> rect: Rect;
@group(0) @binding(1) var tex: texture_2d<f32>;
@group(0) @binding(2) var samp: sampler;
struct VsOut { @builtin(position) pos: vec4<f32>, @location(0) uv: vec2<f32> }
@vertex fn vs(@builtin(vertex_index) i: u32) -> VsOut {
    var corners = array<vec2<f32>, 4>(
        vec2<f32>(0.0, 1.0), vec2<f32>(1.0, 1.0),
        vec2<f32>(0.0, 0.0), vec2<f32>(1.0, 0.0));
    let c = corners[i];
    var out: VsOut;
    out.pos = vec4<f32>(mix(rect.ndc.x, rect.ndc.z, c.x),
                        mix(rect.ndc.y, rect.ndc.w, c.y), 0.0, 1.0);
    out.uv = vec2<f32>(mix(rect.uv.x, rect.uv.z, c.x),
                       mix(rect.uv.w, rect.uv.y, c.y));
    return out;
}
@fragment fn fs(in: VsOut) -> @location(0) vec4<f32> {
    return textureSample(tex, samp, in.uv);
}
"#;

pub struct Pixels {
    device: wgpu::Device,
    queue: wgpu::Queue,
    surface: wgpu::Surface<'static>,
    config: wgpu::SurfaceConfiguration,
    texture: wgpu::Texture,
    view: wgpu::TextureView,
    pipeline: wgpu::RenderPipeline,
    uniform: wgpu::Buffer,
    sampler_nearest: wgpu::Sampler,
    sampler_linear: wgpu::Sampler,
    bind_nearest: wgpu::BindGroup,
    bind_linear: wgpu::BindGroup,
    frame: Vec<u8>,
    width: u32,
    height: u32,
    mode: ScalingMode,
    /// Bands waiting for upload at next present.
    pending: Vec<(u32, u32)>,
    upload_bytes: u64,
    upload_bands: u64,
    presents: u64,
}

impl Pixels {
    pub fn new(width: u32, height: u32, st: SurfaceTexture) -> Result<Self, Error> {
        let instance = wgpu::Instance::default();
        let surface = instance
            .create_surface(st.window.clone())
            .map_err(|e| Error::Surface(e.to_string()))?;
        let adapter = pollster::block_on(instance.request_adapter(&wgpu::RequestAdapterOptions {
            power_preference: wgpu::PowerPreference::HighPerformance,
            compatible_surface: Some(&surface),
            force_fallback_adapter: false,
        }))
        .map_err(|e| Error::Adapter(e.to_string()))?;
        let (device, queue) =
            pollster::block_on(adapter.request_device(&wgpu::DeviceDescriptor::default()))
                .map_err(|e| Error::Device(e.to_string()))?;
        let caps = surface.get_capabilities(&adapter);
        let format = caps
            .formats
            .iter()
            .copied()
            .find(|f| f.is_srgb())
            .unwrap_or(caps.formats[0]);
        let config = wgpu::SurfaceConfiguration {
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT,
            format,
            width: st.width.max(1),
            height: st.height.max(1),
            present_mode: wgpu::PresentMode::AutoVsync,
            desired_maximum_frame_latency: 2,
            alpha_mode: caps.alpha_modes[0],
            view_formats: vec![],
        };
        surface.configure(&device, &config);

        let shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("guest"),
            source: wgpu::ShaderSource::Wgsl(SHADER.into()),
        });
        let layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("guest"),
            entries: &[
                wgpu::BindGroupLayoutEntry {
                    binding: 0,
                    visibility: wgpu::ShaderStages::VERTEX,
                    ty: wgpu::BindingType::Buffer {
                        ty: wgpu::BufferBindingType::Uniform,
                        has_dynamic_offset: false,
                        min_binding_size: None,
                    },
                    count: None,
                },
                wgpu::BindGroupLayoutEntry {
                    binding: 1,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Texture {
                        sample_type: wgpu::TextureSampleType::Float { filterable: true },
                        view_dimension: wgpu::TextureViewDimension::D2,
                        multisampled: false,
                    },
                    count: None,
                },
                wgpu::BindGroupLayoutEntry {
                    binding: 2,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Filtering),
                    count: None,
                },
            ],
        });
        let pipeline_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("guest"),
            bind_group_layouts: &[Some(&layout)],
            immediate_size: 0,
        });
        let pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("guest"),
            layout: Some(&pipeline_layout),
            vertex: wgpu::VertexState {
                module: &shader,
                entry_point: Some("vs"),
                buffers: &[],
                compilation_options: Default::default(),
            },
            fragment: Some(wgpu::FragmentState {
                module: &shader,
                entry_point: Some("fs"),
                targets: &[Some(wgpu::ColorTargetState {
                    format,
                    blend: Some(wgpu::BlendState::ALPHA_BLENDING),
                    write_mask: wgpu::ColorWrites::ALL,
                })],
                compilation_options: Default::default(),
            }),
            primitive: wgpu::PrimitiveState {
                topology: wgpu::PrimitiveTopology::TriangleStrip,
                ..Default::default()
            },
            depth_stencil: None,
            multisample: Default::default(),
            multiview_mask: None,
            cache: None,
        });
        let uniform = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("guest-rect"),
            size: 32,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let mk_sampler = |filter| {
            device.create_sampler(&wgpu::SamplerDescriptor {
                mag_filter: filter,
                min_filter: filter,
                ..Default::default()
            })
        };
        let sampler_nearest = mk_sampler(wgpu::FilterMode::Nearest);
        let sampler_linear = mk_sampler(wgpu::FilterMode::Linear);
        let (texture, view) = Self::make_texture(&device, width, height);
        let mk_bind = |sampler: &wgpu::Sampler| {
            device.create_bind_group(&wgpu::BindGroupDescriptor {
                label: Some("guest"),
                layout: &layout,
                entries: &[
                    wgpu::BindGroupEntry {
                        binding: 0,
                        resource: uniform.as_entire_binding(),
                    },
                    wgpu::BindGroupEntry {
                        binding: 1,
                        resource: wgpu::BindingResource::TextureView(&view),
                    },
                    wgpu::BindGroupEntry {
                        binding: 2,
                        resource: wgpu::BindingResource::Sampler(sampler),
                    },
                ],
            })
        };
        let bind_nearest = mk_bind(&sampler_nearest);
        let bind_linear = mk_bind(&sampler_linear);
        Ok(Self {
            device,
            queue,
            surface,
            config,
            texture,
            view,
            pipeline,
            uniform,
            sampler_nearest,
            sampler_linear,
            bind_nearest,
            bind_linear,
            frame: vec![0u8; width as usize * height as usize * 4],
            width,
            height,
            mode: ScalingMode::PixelPerfect,
            pending: vec![(0, height)],
            upload_bytes: 0,
            upload_bands: 0,
            presents: 0,
        })
    }

    fn make_texture(device: &wgpu::Device, w: u32, h: u32) -> (wgpu::Texture, wgpu::TextureView) {
        let texture = device.create_texture(&wgpu::TextureDescriptor {
            label: Some("guest"),
            size: wgpu::Extent3d {
                width: w.max(1),
                height: h.max(1),
                depth_or_array_layers: 1,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: wgpu::TextureFormat::Rgba8UnormSrgb,
            usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
            view_formats: &[],
        });
        let view = texture.create_view(&Default::default());
        (texture, view)
    }

    pub fn device(&self) -> &wgpu::Device {
        &self.device
    }
    pub fn queue(&self) -> &wgpu::Queue {
        &self.queue
    }
    pub fn surface_texture_format(&self) -> wgpu::TextureFormat {
        self.config.format
    }
    pub fn upload_bytes(&self) -> u64 {
        self.upload_bytes
    }
    pub fn upload_bands(&self) -> u64 {
        self.upload_bands
    }
    pub fn frame(&self) -> &[u8] {
        &self.frame
    }
    pub fn set_scaling_mode(&mut self, mode: ScalingMode) {
        self.mode = mode;
    }

    pub fn resize_surface(&mut self, width: u32, height: u32) -> Result<(), Error> {
        if width == 0 || height == 0 {
            return Ok(());
        }
        self.config.width = width;
        self.config.height = height;
        self.surface.configure(&self.device, &self.config);
        Ok(())
    }

    pub fn resize_buffer(&mut self, width: u32, height: u32) -> Result<(), Error> {
        if width == 0 || height == 0 {
            return Err(Error::Surface("zero guest geometry".into()));
        }
        let (texture, view) = Self::make_texture(&self.device, width, height);
        self.texture = texture;
        self.view = view;
        // Rebuild bind groups against the new view. Layout is
        // recovered from the pipeline.
        let layout = self.pipeline.get_bind_group_layout(0);
        let mk = |sampler: &wgpu::Sampler| {
            self.device.create_bind_group(&wgpu::BindGroupDescriptor {
                label: Some("guest"),
                layout: &layout,
                entries: &[
                    wgpu::BindGroupEntry {
                        binding: 0,
                        resource: self.uniform.as_entire_binding(),
                    },
                    wgpu::BindGroupEntry {
                        binding: 1,
                        resource: wgpu::BindingResource::TextureView(&self.view),
                    },
                    wgpu::BindGroupEntry {
                        binding: 2,
                        resource: wgpu::BindingResource::Sampler(sampler),
                    },
                ],
            })
        };
        self.bind_nearest = mk(&self.sampler_nearest);
        self.bind_linear = mk(&self.sampler_linear);
        self.width = width;
        self.height = height;
        self.frame = vec![0u8; width as usize * height as usize * 4];
        self.pending = vec![(0, height)];
        Ok(())
    }

    /// Adopt a new guest frame: diff rows, copy only changed
    /// bands into the CPU frame, queue those bands for upload
    /// at the next present. Returns uploaded-band bytes queued.
    pub fn update_frame(&mut self, rgba: &[u8]) -> u64 {
        if rgba.len() != self.frame.len() {
            return 0;
        }
        let bands = dirty_bands(&self.frame, rgba, self.width, self.height);
        let row = self.width as usize * 4;
        let mut bytes = 0u64;
        for &(y0, y1) in &bands {
            let s = y0 as usize * row;
            let e = y1 as usize * row;
            self.frame[s..e].copy_from_slice(&rgba[s..e]);
            bytes += (e - s) as u64;
        }
        // Merge with any not-yet-uploaded bands (a frame that
        // arrived before the previous present).
        self.pending.extend(bands);
        self.pending.sort_unstable();
        let mut merged: Vec<(u32, u32)> = Vec::with_capacity(self.pending.len());
        for b in self.pending.drain(..) {
            match merged.last_mut() {
                Some((_, end)) if b.0 <= *end + MERGE_GAP => *end = (*end).max(b.1),
                _ => merged.push(b),
            }
        }
        self.pending = merged;
        bytes
    }

    fn upload_pending(&mut self) {
        let row = self.width * 4;
        for (y0, y1) in std::mem::take(&mut self.pending) {
            let s = y0 as usize * row as usize;
            let e = y1 as usize * row as usize;
            self.queue.write_texture(
                wgpu::TexelCopyTextureInfo {
                    texture: &self.texture,
                    mip_level: 0,
                    origin: wgpu::Origin3d { x: 0, y: y0, z: 0 },
                    aspect: wgpu::TextureAspect::All,
                },
                &self.frame[s..e],
                wgpu::TexelCopyBufferLayout {
                    offset: 0,
                    bytes_per_row: Some(row),
                    rows_per_image: Some(y1 - y0),
                },
                wgpu::Extent3d {
                    width: self.width,
                    height: y1 - y0,
                    depth_or_array_layers: 1,
                },
            );
            self.upload_bytes += (e - s) as u64;
            self.upload_bands += 1;
        }
    }

    fn write_rect(&self) {
        let (sw, sh) = (self.config.width as f64, self.config.height as f64);
        let (ox, oy, gw, gh, scale) =
            guest_rect(sw, sh, self.width, self.height, self.mode.scaling());
        // NDC rect (y flipped) + uv rect (crop when the scaled
        // guest is wider/taller than the window, Nearest 1:1).
        let ndc = [
            (2.0 * ox / sw - 1.0) as f32,
            (1.0 - 2.0 * (oy + gh) / sh) as f32,
            (2.0 * (ox + gw) / sw - 1.0) as f32,
            (1.0 - 2.0 * oy / sh) as f32,
        ];
        let uv = [
            0.0f32,
            0.0,
            (gw / (self.width as f64 * scale)) as f32,
            (gh / (self.height as f64 * scale)) as f32,
        ];
        let mut buf = [0u8; 32];
        for (i, v) in ndc.iter().chain(uv.iter()).enumerate() {
            buf[i * 4..i * 4 + 4].copy_from_slice(&v.to_le_bytes());
        }
        self.queue.write_buffer(&self.uniform, 0, &buf);
    }

    pub fn render(&mut self) -> Result<(), Error> {
        self.render_with(|_, _| Ok(()))
    }

    /// Present: upload dirty bands only, draw guest, then let
    /// the caller draw chrome over it in the same pass target.
    /// The closure receives (encoder, surface view, guest
    /// already drawn flag is implicit — guest pass runs first
    /// inside render_with, matching the old pixels order where
    /// the closure drew scaling_renderer then egui; here the
    /// guest draw is done for the closure).
    pub fn render_with<F>(&mut self, f: F) -> Result<(), Error>
    where
        F: FnOnce(
            &mut wgpu::CommandEncoder,
            &wgpu::TextureView,
        ) -> Result<(), Box<dyn std::error::Error + Send + Sync>>,
    {
        let frame = loop {
            match self.surface.get_current_texture() {
                wgpu::CurrentSurfaceTexture::Success(t)
                | wgpu::CurrentSurfaceTexture::Suboptimal(t) => break t,
                wgpu::CurrentSurfaceTexture::Outdated | wgpu::CurrentSurfaceTexture::Lost => {
                    self.surface.configure(&self.device, &self.config);
                }
                wgpu::CurrentSurfaceTexture::Occluded | wgpu::CurrentSurfaceTexture::Timeout => {
                    return Ok(())
                }
                wgpu::CurrentSurfaceTexture::Validation => {
                    return Err(Error::Surface("surface validation".into()))
                }
            }
        };
        self.upload_pending();
        self.write_rect();
        let view = frame.texture.create_view(&Default::default());
        let mut encoder = self
            .device
            .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                label: Some("guest"),
            });
        {
            let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("guest"),
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view: &view,
                    depth_slice: None,
                    resolve_target: None,
                    ops: wgpu::Operations {
                        load: wgpu::LoadOp::Clear(wgpu::Color::BLACK),
                        store: wgpu::StoreOp::Store,
                    },
                })],
                depth_stencil_attachment: None,
                ..Default::default()
            });
            pass.set_pipeline(&self.pipeline);
            pass.set_bind_group(
                0,
                match self.mode {
                    ScalingMode::PixelPerfect => &self.bind_nearest,
                    ScalingMode::Fill => &self.bind_linear,
                },
                &[],
            );
            pass.draw(0..4, 0..1);
        }
        f(&mut encoder, &view).map_err(Error::UserDefined)?;
        self.queue.submit(Some(encoder.finish()));
        frame.present();
        self.presents += 1;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::dirty_bands;

    fn frame(w: u32, h: u32, changed: &[u32]) -> Vec<u8> {
        let mut v = vec![0u8; (w * h * 4) as usize];
        for &y in changed {
            v[(y * w * 4) as usize] = 1;
        }
        v
    }

    #[test]
    fn identical_frames_no_bands() {
        let f = frame(4, 10, &[]);
        assert!(dirty_bands(&f, &f, 4, 10).is_empty());
    }

    #[test]
    fn single_row_band() {
        let a = frame(4, 10, &[]);
        let b = frame(4, 10, &[3]);
        assert_eq!(dirty_bands(&a, &b, 4, 10), vec![(3, 4)]);
    }

    #[test]
    fn near_rows_merge_far_rows_split() {
        let a = frame(4, 100, &[]);
        let b = frame(4, 100, &[10, 14, 50]);
        // 10..15 merged (gap 3 <= MERGE_GAP), 50 alone.
        assert_eq!(dirty_bands(&a, &b, 4, 100), vec![(10, 15), (50, 51)]);
    }

    #[test]
    fn full_change_one_band() {
        let a = frame(4, 8, &[]);
        let b = vec![9u8; 4 * 8 * 4];
        assert_eq!(dirty_bands(&a, &b, 4, 8), vec![(0, 8)]);
    }

    #[test]
    fn geometry_change_full_band() {
        assert_eq!(dirty_bands(&[0u8; 16], &[0u8; 64], 4, 4), vec![(0, 4)]);
    }

    /// Microbench (ignored): row-diff + band copy cost at
    /// 1280x800 for animated (10% rows) and full-change
    /// frames vs the old whole-frame copy. Run:
    /// cargo test --release bench_dirty -- --ignored --nocapture
    #[test]
    #[ignore]
    fn bench_dirty() {
        let (w, h) = (1280u32, 800u32);
        let row = (w * 4) as usize;
        let old = vec![7u8; row * h as usize];
        for (name, changed) in [("10pct", 80u32), ("100pct", 800)] {
            let mut new = old.clone();
            for y in 0..changed {
                new[y as usize * row] = 9;
            }
            let n = 200;
            let t = std::time::Instant::now();
            let mut bands = Vec::new();
            for _ in 0..n {
                bands = super::dirty_bands(&old, &new, w, h);
            }
            let diff = t.elapsed().as_secs_f64() / n as f64 * 1e3;
            let mut dst = old.clone();
            let t = std::time::Instant::now();
            for _ in 0..n {
                for &(y0, y1) in &bands {
                    dst[y0 as usize * row..y1 as usize * row]
                        .copy_from_slice(&new[y0 as usize * row..y1 as usize * row]);
                }
            }
            let copy = t.elapsed().as_secs_f64() / n as f64 * 1e3;
            let t = std::time::Instant::now();
            for _ in 0..n {
                dst.copy_from_slice(&new);
            }
            let whole = t.elapsed().as_secs_f64() / n as f64 * 1e3;
            std::hint::black_box(&dst);
            println!(
                "bench {name}: bands={bands:?} diff={diff:.3}ms bandcopy={copy:.3}ms wholecopy={whole:.3}ms upload={}KiB vs 4096KiB",
                bands.iter().map(|(a, b)| (b - a) as usize * row / 1024).sum::<usize>()
            );
        }
    }
}
