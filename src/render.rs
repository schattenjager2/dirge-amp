//! wgpu renderer.
//!
//! Frame structure:
//!   1. Goniometer accumulation texture (persistent, HDR): decay previous
//!      contents, then additively deposit this frame's beam segments.
//!   2. Canvas (fixed resolution, HDR): composite the panels.
//!   3. Present: filter the canvas down to the window, sRGB-encode, dither.
//!
//! Shaders are loaded from `shaders/` at runtime and hot-reloaded on save.

use std::path::PathBuf;
use std::sync::Arc;
use std::time::SystemTime;

use winit::window::Window;

pub const GONIO_SIZE: u32 = 2048;
/// Fraction of the goniometer texture from center to the full-scale diamond tip.
pub const GONIO_SCALE: f32 = 0.47;
pub const MAX_SEGMENTS: usize = 1 << 16;
pub const SPEC_COLS: usize = 1600;
pub const WAVE_MAX_POINTS: usize = 8192;

const HDR: wgpu::TextureFormat = wgpu::TextureFormat::Rgba16Float;
const BG: wgpu::Color = wgpu::Color { r: 0.0035, g: 0.0042, b: 0.0055, a: 1.0 };

#[repr(C)]
#[derive(Clone, Copy)]
pub struct Segment {
    pub a: [f32; 2],
    pub b: [f32; 2],
    pub e: f32,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum LayoutMode {
    Both,
    Gonio,
    Right,
}

/// What the right-hand panel shows.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum RightPanel {
    Spectrum,
    Scope,
}

impl LayoutMode {
    pub fn next(self) -> Self {
        match self {
            Self::Both => Self::Gonio,
            Self::Gonio => Self::Right,
            Self::Right => Self::Both,
        }
    }
}

pub struct FrameParams<'a> {
    /// New beam segments, in goniometer texture pixels.
    pub segments: &'a [Segment],
    /// Multiply factor for the accumulation texture; None leaves it untouched
    /// (paused: the image freezes instead of fading).
    pub decay: Option<f32>,
    pub clear_gonio: bool,
    pub sigma: f32,
    pub exposure: f32,
    pub zoom: f32,
    pub corr: f32,
    /// Per column: (current dB, peak dB).
    pub spectrum: &'a [[f32; 2]],
    pub db_range: (f32, f32),
    pub f_range: (f32, f32),
    pub grid: bool,
    pub layout: LayoutMode,
    pub right: RightPanel,
    /// Dual-trace scope points: (L, R) evenly spaced across the timebase.
    pub wave: &'a [[f32; 2]],
    pub wave_gain: f32,
}

fn bytes<T: Copy>(v: &[T]) -> &[u8] {
    // Safety: only used with #[repr(C)] plain-old-data f32 structs/arrays.
    unsafe { std::slice::from_raw_parts(v.as_ptr() as *const u8, std::mem::size_of_val(v)) }
}

struct Watched {
    path: PathBuf,
    mtime: Option<SystemTime>,
}

#[derive(Default)]
struct Pipelines {
    beam: Option<wgpu::RenderPipeline>,
    decay: Option<wgpu::RenderPipeline>,
    gonio: Option<wgpu::RenderPipeline>,
    spectrum: Option<wgpu::RenderPipeline>,
    present: Option<wgpu::RenderPipeline>,
    wave: Option<wgpu::RenderPipeline>,
    overlay: Option<wgpu::RenderPipeline>,
}

pub struct Renderer {
    surface: wgpu::Surface<'static>,
    device: wgpu::Device,
    queue: wgpu::Queue,
    config: wgpu::SurfaceConfiguration,
    manual_srgb: bool,
    canvas_size: (u32, u32),
    canvas_view: wgpu::TextureView,
    gonio_view: wgpu::TextureView,
    instance_buf: wgpu::Buffer,
    beam_ubuf: wgpu::Buffer,
    gonio_ubuf: wgpu::Buffer,
    spec_ubuf: wgpu::Buffer,
    spec_sbuf: wgpu::Buffer,
    wave_ubuf: wgpu::Buffer,
    wave_sbuf: wgpu::Buffer,
    present_ubuf: wgpu::Buffer,
    overlay_ubuf: wgpu::Buffer,
    /// Help overlay bind group and image size, when shown.
    overlay: Option<(wgpu::BindGroup, u32, u32)>,
    tex_bgl: wgpu::BindGroupLayout,
    sampler: wgpu::Sampler,
    beam_bg: wgpu::BindGroup,
    gonio_bg: wgpu::BindGroup,
    spec_bg: wgpu::BindGroup,
    wave_bg: wgpu::BindGroup,
    present_bg: wgpu::BindGroup,
    beam_layout: wgpu::PipelineLayout,
    empty_layout: wgpu::PipelineLayout,
    gonio_layout: wgpu::PipelineLayout,
    spec_layout: wgpu::PipelineLayout,
    present_layout: wgpu::PipelineLayout,
    pipes: Pipelines,
    shaders: Vec<Watched>, // beam, gonio, spectrum, present, wave, overlay
    frame_no: u32,
}

fn shader_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("shaders")
}

impl Renderer {
    pub fn new(window: Arc<Window>, canvas_size: (u32, u32)) -> Result<Self, String> {
        let instance = wgpu::Instance::new(&wgpu::InstanceDescriptor::default());
        let surface = instance.create_surface(window.clone()).map_err(|e| e.to_string())?;
        let adapter = pollster::block_on(instance.request_adapter(&wgpu::RequestAdapterOptions {
            power_preference: wgpu::PowerPreference::HighPerformance,
            compatible_surface: Some(&surface),
            force_fallback_adapter: false,
        }))
        .ok_or("no suitable GPU adapter")?;
        let info = adapter.get_info();
        eprintln!("gpu: {} ({:?})", info.name, info.backend);
        let (device, queue) = pollster::block_on(adapter.request_device(
            &wgpu::DeviceDescriptor {
                label: Some("dirge"),
                required_features: wgpu::Features::empty(),
                required_limits: wgpu::Limits::default().using_resolution(adapter.limits()),
                memory_hints: wgpu::MemoryHints::Performance,
            },
            None,
        ))
        .map_err(|e| e.to_string())?;
        device.on_uncaptured_error(Box::new(|e| eprintln!("gpu error: {e}")));

        // Prefer a non-sRGB surface so the present shader can encode and then
        // dither in display space (smooth glow gradients, no banding).
        let caps = surface.get_capabilities(&adapter);
        let base = caps.formats[0];
        let linear = base.remove_srgb_suffix();
        let (format, manual_srgb) = if caps.formats.contains(&linear) {
            (linear, true)
        } else {
            (base, false)
        };
        let size = window.inner_size();
        let config = wgpu::SurfaceConfiguration {
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT,
            format,
            width: size.width.max(1),
            height: size.height.max(1),
            present_mode: wgpu::PresentMode::Fifo,
            desired_maximum_frame_latency: 2,
            alpha_mode: caps.alpha_modes[0],
            view_formats: vec![],
        };
        surface.configure(&device, &config);

        let tex = |label, w, h| {
            device
                .create_texture(&wgpu::TextureDescriptor {
                    label: Some(label),
                    size: wgpu::Extent3d { width: w, height: h, depth_or_array_layers: 1 },
                    mip_level_count: 1,
                    sample_count: 1,
                    dimension: wgpu::TextureDimension::D2,
                    format: HDR,
                    usage: wgpu::TextureUsages::RENDER_ATTACHMENT
                        | wgpu::TextureUsages::TEXTURE_BINDING,
                    view_formats: &[],
                })
                .create_view(&Default::default())
        };
        let canvas_view = tex("canvas", canvas_size.0, canvas_size.1);
        let gonio_view = tex("gonio", GONIO_SIZE, GONIO_SIZE);
        let sampler = device.create_sampler(&wgpu::SamplerDescriptor {
            mag_filter: wgpu::FilterMode::Linear,
            min_filter: wgpu::FilterMode::Linear,
            ..Default::default()
        });

        let buf = |label, size, usage| {
            device.create_buffer(&wgpu::BufferDescriptor {
                label: Some(label),
                size,
                usage: usage | wgpu::BufferUsages::COPY_DST,
                mapped_at_creation: false,
            })
        };
        let uni = wgpu::BufferUsages::UNIFORM;
        let instance_buf = buf(
            "segments",
            (MAX_SEGMENTS * std::mem::size_of::<Segment>()) as u64,
            wgpu::BufferUsages::VERTEX,
        );
        let beam_ubuf = buf("beam u", 16, uni);
        let gonio_ubuf = buf("gonio u", 64, uni);
        let spec_ubuf = buf("spec u", 48, uni);
        let spec_sbuf = buf("spec data", (SPEC_COLS * 8) as u64, wgpu::BufferUsages::STORAGE);
        let wave_ubuf = buf("wave u", 48, uni);
        let wave_sbuf = buf("wave data", (WAVE_MAX_POINTS * 8) as u64, wgpu::BufferUsages::STORAGE);
        let present_ubuf = buf("present u", 32, uni);
        let overlay_ubuf = buf("overlay u", 32, uni);

        use wgpu::ShaderStages as S;
        let uniform_entry = |binding, vis| wgpu::BindGroupLayoutEntry {
            binding,
            visibility: vis,
            ty: wgpu::BindingType::Buffer {
                ty: wgpu::BufferBindingType::Uniform,
                has_dynamic_offset: false,
                min_binding_size: None,
            },
            count: None,
        };
        let tex_entry = |binding| wgpu::BindGroupLayoutEntry {
            binding,
            visibility: S::FRAGMENT,
            ty: wgpu::BindingType::Texture {
                sample_type: wgpu::TextureSampleType::Float { filterable: true },
                view_dimension: wgpu::TextureViewDimension::D2,
                multisampled: false,
            },
            count: None,
        };
        let samp_entry = |binding| wgpu::BindGroupLayoutEntry {
            binding,
            visibility: S::FRAGMENT,
            ty: wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Filtering),
            count: None,
        };
        let bgl = |label, entries: &[wgpu::BindGroupLayoutEntry]| {
            device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor { label: Some(label), entries })
        };
        let beam_bgl = bgl("beam", &[uniform_entry(0, S::VERTEX_FRAGMENT)]);
        let tex_bgl = bgl("textured", &[uniform_entry(0, S::FRAGMENT), tex_entry(1), samp_entry(2)]);
        let spec_bgl = bgl(
            "spectrum",
            &[
                uniform_entry(0, S::FRAGMENT),
                wgpu::BindGroupLayoutEntry {
                    binding: 1,
                    visibility: S::FRAGMENT,
                    ty: wgpu::BindingType::Buffer {
                        ty: wgpu::BufferBindingType::Storage { read_only: true },
                        has_dynamic_offset: false,
                        min_binding_size: None,
                    },
                    count: None,
                },
            ],
        );

        let bg = |layout: &wgpu::BindGroupLayout, entries: &[wgpu::BindGroupEntry]| {
            device.create_bind_group(&wgpu::BindGroupDescriptor { label: None, layout, entries })
        };
        fn e_buf(binding: u32, b: &wgpu::Buffer) -> wgpu::BindGroupEntry<'_> {
            wgpu::BindGroupEntry { binding, resource: b.as_entire_binding() }
        }
        fn e_tex(binding: u32, v: &wgpu::TextureView) -> wgpu::BindGroupEntry<'_> {
            wgpu::BindGroupEntry { binding, resource: wgpu::BindingResource::TextureView(v) }
        }
        let e_samp = |binding| wgpu::BindGroupEntry { binding, resource: wgpu::BindingResource::Sampler(&sampler) };
        let beam_bg = bg(&beam_bgl, &[e_buf(0, &beam_ubuf)]);
        let gonio_bg = bg(&tex_bgl, &[e_buf(0, &gonio_ubuf), e_tex(1, &gonio_view), e_samp(2)]);
        let spec_bg = bg(&spec_bgl, &[e_buf(0, &spec_ubuf), e_buf(1, &spec_sbuf)]);
        let wave_bg = bg(&spec_bgl, &[e_buf(0, &wave_ubuf), e_buf(1, &wave_sbuf)]);
        let present_bg = bg(&tex_bgl, &[e_buf(0, &present_ubuf), e_tex(1, &canvas_view), e_samp(2)]);

        let pl = |layouts: &[&wgpu::BindGroupLayout]| {
            device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
                label: None,
                bind_group_layouts: layouts,
                push_constant_ranges: &[],
            })
        };
        let beam_layout = pl(&[&beam_bgl]);
        let empty_layout = pl(&[]);
        let gonio_layout = pl(&[&tex_bgl]);
        let spec_layout = pl(&[&spec_bgl]);
        let present_layout = pl(&[&tex_bgl]);

        let shaders = ["beam", "gonio", "spectrum", "present", "wave", "overlay"]
            .iter()
            .map(|n| Watched { path: shader_dir().join(format!("{n}.wgsl")), mtime: None })
            .collect();

        let mut r = Self {
            surface,
            device,
            queue,
            config,
            manual_srgb,
            canvas_size,
            canvas_view,
            gonio_view,
            instance_buf,
            beam_ubuf,
            gonio_ubuf,
            spec_ubuf,
            spec_sbuf,
            wave_ubuf,
            wave_sbuf,
            present_ubuf,
            overlay_ubuf,
            overlay: None,
            tex_bgl,
            sampler,
            beam_bg,
            gonio_bg,
            spec_bg,
            wave_bg,
            present_bg,
            beam_layout,
            empty_layout,
            gonio_layout,
            spec_layout,
            present_layout,
            pipes: Pipelines::default(),
            shaders,
            frame_no: 0,
        };
        r.check_reload();
        Ok(r)
    }

    pub fn resize(&mut self, w: u32, h: u32) {
        if w > 0 && h > 0 {
            self.config.width = w;
            self.config.height = h;
            self.surface.configure(&self.device, &self.config);
        }
    }

    /// Rebuild any pipeline whose shader file changed on disk. A shader with an
    /// error is reported and the previous working version is kept.
    pub fn check_reload(&mut self) {
        for i in 0..self.shaders.len() {
            let m = std::fs::metadata(&self.shaders[i].path).and_then(|m| m.modified()).ok();
            if m.is_some() && m != self.shaders[i].mtime {
                let first = self.shaders[i].mtime.is_none();
                self.shaders[i].mtime = m;
                if self.build(i) && !first {
                    eprintln!("reloaded {}", self.shaders[i].path.display());
                }
            }
        }
    }

    fn build(&mut self, which: usize) -> bool {
        let path = &self.shaders[which].path;
        let src = match std::fs::read_to_string(path) {
            Ok(s) => s,
            Err(e) => {
                eprintln!("{}: {e}", path.display());
                return false;
            }
        };
        let d = &self.device;
        d.push_error_scope(wgpu::ErrorFilter::Validation);
        let module = d.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: path.file_name().and_then(|n| n.to_str()),
            source: wgpu::ShaderSource::Wgsl(src.into()),
        });
        let additive = wgpu::BlendState {
            color: wgpu::BlendComponent {
                src_factor: wgpu::BlendFactor::One,
                dst_factor: wgpu::BlendFactor::One,
                operation: wgpu::BlendOperation::Add,
            },
            alpha: wgpu::BlendComponent::REPLACE,
        };
        let scale = wgpu::BlendComponent {
            src_factor: wgpu::BlendFactor::Zero,
            dst_factor: wgpu::BlendFactor::Constant,
            operation: wgpu::BlendOperation::Add,
        };
        let decay = wgpu::BlendState { color: scale, alpha: scale };
        let over = wgpu::BlendState::PREMULTIPLIED_ALPHA_BLENDING;
        let seg_attrs = wgpu::vertex_attr_array![0 => Float32x2, 1 => Float32x2, 2 => Float32];
        let seg_layout = wgpu::VertexBufferLayout {
            array_stride: std::mem::size_of::<Segment>() as u64,
            step_mode: wgpu::VertexStepMode::Instance,
            attributes: &seg_attrs,
        };

        let mk = |layout: &wgpu::PipelineLayout,
                  vs: &str,
                  fs: &str,
                  format: wgpu::TextureFormat,
                  blend: Option<wgpu::BlendState>,
                  buffers: &[wgpu::VertexBufferLayout]| {
            d.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
                label: Some(fs),
                layout: Some(layout),
                vertex: wgpu::VertexState {
                    module: &module,
                    entry_point: Some(vs),
                    compilation_options: Default::default(),
                    buffers,
                },
                primitive: wgpu::PrimitiveState::default(),
                depth_stencil: None,
                multisample: wgpu::MultisampleState::default(),
                fragment: Some(wgpu::FragmentState {
                    module: &module,
                    entry_point: Some(fs),
                    compilation_options: Default::default(),
                    targets: &[Some(wgpu::ColorTargetState {
                        format,
                        blend,
                        write_mask: wgpu::ColorWrites::ALL,
                    })],
                }),
                multiview: None,
                cache: None,
            })
        };

        let surface_fmt = self.config.format;
        let built: Vec<wgpu::RenderPipeline> = match which {
            0 => vec![
                mk(&self.beam_layout, "vs_beam", "fs_beam", HDR, Some(additive), &[seg_layout]),
                mk(&self.empty_layout, "vs_full", "fs_decay", HDR, Some(decay), &[]),
            ],
            1 => vec![mk(&self.gonio_layout, "vs_full", "fs", HDR, Some(over), &[])],
            2 => vec![mk(&self.spec_layout, "vs_full", "fs", HDR, Some(over), &[])],
            3 => vec![mk(&self.present_layout, "vs_full", "fs", surface_fmt, None, &[])],
            4 => vec![mk(&self.spec_layout, "vs_full", "fs", HDR, Some(over), &[])],
            _ => vec![mk(
                &self.present_layout,
                "vs_full",
                "fs",
                surface_fmt,
                Some(wgpu::BlendState::ALPHA_BLENDING),
                &[],
            )],
        };
        if let Some(err) = pollster::block_on(d.pop_error_scope()) {
            eprintln!("shader error in {}:\n{err}", path.display());
            return false;
        }
        let mut it = built.into_iter();
        match which {
            0 => {
                self.pipes.beam = it.next();
                self.pipes.decay = it.next();
            }
            1 => self.pipes.gonio = it.next(),
            2 => self.pipes.spectrum = it.next(),
            3 => self.pipes.present = it.next(),
            4 => self.pipes.wave = it.next(),
            _ => self.pipes.overlay = it.next(),
        }
        true
    }

    /// Show (Some) or hide (None) the help overlay.
    pub fn set_overlay(&mut self, img: Option<&crate::text::TextImage>) {
        self.overlay = img.map(|img| {
            let size = wgpu::Extent3d { width: img.width, height: img.height, depth_or_array_layers: 1 };
            let tex = self.device.create_texture(&wgpu::TextureDescriptor {
                label: Some("overlay"),
                size,
                mip_level_count: 1,
                sample_count: 1,
                dimension: wgpu::TextureDimension::D2,
                format: wgpu::TextureFormat::Rg8Unorm,
                usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
                view_formats: &[],
            });
            self.queue.write_texture(
                tex.as_image_copy(),
                &img.pixels,
                wgpu::TexelCopyBufferLayout {
                    offset: 0,
                    bytes_per_row: Some(img.width * 2),
                    rows_per_image: None,
                },
                size,
            );
            let view = tex.create_view(&Default::default());
            let bg = self.device.create_bind_group(&wgpu::BindGroupDescriptor {
                label: Some("overlay"),
                layout: &self.tex_bgl,
                entries: &[
                    wgpu::BindGroupEntry { binding: 0, resource: self.overlay_ubuf.as_entire_binding() },
                    wgpu::BindGroupEntry { binding: 1, resource: wgpu::BindingResource::TextureView(&view) },
                    wgpu::BindGroupEntry { binding: 2, resource: wgpu::BindingResource::Sampler(&self.sampler) },
                ],
            });
            (bg, img.width, img.height)
        });
    }

    /// Panel rectangles in canvas pixels: (scope square, correlation bar, spectrum).
    fn layout(&self, mode: LayoutMode) -> (Option<[f32; 4]>, [f32; 4], Option<[f32; 4]>) {
        let (cw, ch) = (self.canvas_size.0 as f32, self.canvas_size.1 as f32);
        let m = 0.06 * ch;
        let gap = 0.02 * ch;
        let bar_h = 0.025 * ch;
        match mode {
            LayoutMode::Both => {
                let s = 0.66 * ch;
                let total = s + gap + bar_h;
                let y = (ch - total) / 2.0;
                let sx = m + s + m;
                (
                    Some([m, y, s, s]),
                    [m, y + s + gap, s, bar_h],
                    Some([sx, y, cw - sx - m, total]),
                )
            }
            LayoutMode::Gonio => {
                let s = 0.78 * ch;
                let total = s + gap + bar_h;
                let (x, y) = ((cw - s) / 2.0, (ch - total) / 2.0);
                (Some([x, y, s, s]), [x, y + s + gap, s, bar_h], None)
            }
            LayoutMode::Right => {
                (None, [0.0; 4], Some([m, 0.15 * ch, cw - 2.0 * m, 0.7 * ch]))
            }
        }
    }

    pub fn render(&mut self, p: &FrameParams) {
        let frame = match self.surface.get_current_texture() {
            Ok(f) => f,
            Err(wgpu::SurfaceError::Outdated | wgpu::SurfaceError::Lost) => {
                self.surface.configure(&self.device, &self.config);
                return;
            }
            Err(e) => {
                eprintln!("surface: {e}");
                return;
            }
        };
        let target = frame.texture.create_view(&Default::default());
        let (gonio_rect, bar_rect, spec_rect) = self.layout(p.layout);
        let line_px = self.canvas_size.1 as f32 / 1080.0;
        let q = &self.queue;

        q.write_buffer(&self.beam_ubuf, 0, bytes(&[GONIO_SIZE as f32, p.sigma, 1.0, 0.0]));
        let g = gonio_rect.unwrap_or([0.0; 4]);
        q.write_buffer(
            &self.gonio_ubuf,
            0,
            bytes(&[
                g,
                bar_rect,
                [p.corr, p.zoom, GONIO_SCALE, p.grid as u32 as f32],
                [p.exposure, line_px, 0.0, 0.0],
            ]),
        );
        let s = spec_rect.unwrap_or([0.0; 4]);
        q.write_buffer(
            &self.spec_ubuf,
            0,
            bytes(&[
                s,
                [SPEC_COLS as f32, p.db_range.0, p.db_range.1, p.grid as u32 as f32],
                [p.f_range.0, p.f_range.1, line_px, 0.0],
            ]),
        );
        let n = p.spectrum.len().min(SPEC_COLS);
        q.write_buffer(&self.spec_sbuf, 0, bytes(&p.spectrum[..n]));
        let wn = p.wave.len().min(WAVE_MAX_POINTS);
        q.write_buffer(
            &self.wave_ubuf,
            0,
            bytes(&[s, [wn as f32, p.wave_gain, p.grid as u32 as f32, line_px], [0.0; 4]]),
        );
        if wn > 0 {
            q.write_buffer(&self.wave_sbuf, 0, bytes(&p.wave[..wn]));
        }

        // Letterbox the canvas into the window, preserving aspect.
        let (ww, wh) = (self.config.width as f32, self.config.height as f32);
        let aspect = self.canvas_size.0 as f32 / self.canvas_size.1 as f32;
        let (vw, vh) = if ww / wh > aspect { (wh * aspect, wh) } else { (ww, ww / aspect) };
        let (vx, vy) = (((ww - vw) / 2.0).floor(), ((wh - vh) / 2.0).floor());
        self.frame_no = self.frame_no.wrapping_add(1);
        q.write_buffer(
            &self.present_ubuf,
            0,
            bytes(&[
                [vx, vy, vw, vh],
                [
                    (self.frame_no % 4096) as f32,
                    self.manual_srgb as u32 as f32,
                    self.canvas_size.0 as f32,
                    self.canvas_size.1 as f32,
                ],
            ]),
        );

        if let Some((_, w, h)) = &self.overlay {
            let m = 20.0;
            q.write_buffer(
                &self.overlay_ubuf,
                0,
                bytes(&[[m, m, *w as f32, *h as f32], [self.manual_srgb as u32 as f32, 0.0, 0.0, 0.0]]),
            );
        }

        let segs = &p.segments[p.segments.len().saturating_sub(MAX_SEGMENTS)..];
        if !segs.is_empty() {
            q.write_buffer(&self.instance_buf, 0, bytes(segs));
        }

        let mut enc = self.device.create_command_encoder(&Default::default());
        let pass = |enc: &mut wgpu::CommandEncoder, view, clear: Option<wgpu::Color>| {
            enc.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: None,
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view,
                    resolve_target: None,
                    ops: wgpu::Operations {
                        load: clear.map_or(wgpu::LoadOp::Load, wgpu::LoadOp::Clear),
                        store: wgpu::StoreOp::Store,
                    },
                })],
                depth_stencil_attachment: None,
                timestamp_writes: None,
                occlusion_query_set: None,
            })
            .forget_lifetime()
        };

        // 1. Beam accumulation.
        if p.clear_gonio || p.decay.is_some() {
            let clear = p.clear_gonio.then_some(wgpu::Color::TRANSPARENT);
            let mut rp = pass(&mut enc, &self.gonio_view, clear);
            if let (Some(k), Some(decay)) = (p.decay, &self.pipes.decay) {
                rp.set_pipeline(decay);
                rp.set_blend_constant(wgpu::Color { r: k as f64, g: k as f64, b: k as f64, a: k as f64 });
                rp.draw(0..3, 0..1);
            }
            if let (Some(beam), false) = (&self.pipes.beam, segs.is_empty()) {
                rp.set_pipeline(beam);
                rp.set_bind_group(0, &self.beam_bg, &[]);
                rp.set_vertex_buffer(0, self.instance_buf.slice(..));
                rp.draw(0..6, 0..segs.len() as u32);
            }
        }

        // 2. Canvas.
        {
            let mut rp = pass(&mut enc, &self.canvas_view, Some(BG));
            if let (Some(pipe), true) = (&self.pipes.gonio, gonio_rect.is_some()) {
                rp.set_pipeline(pipe);
                rp.set_bind_group(0, &self.gonio_bg, &[]);
                rp.draw(0..3, 0..1);
            }
            let (right_pipe, right_bg) = match p.right {
                RightPanel::Spectrum => (&self.pipes.spectrum, &self.spec_bg),
                RightPanel::Scope => (&self.pipes.wave, &self.wave_bg),
            };
            if let (Some(pipe), true) = (right_pipe, spec_rect.is_some()) {
                rp.set_pipeline(pipe);
                rp.set_bind_group(0, right_bg, &[]);
                rp.draw(0..3, 0..1);
            }
        }

        // 3. Present.
        {
            let mut rp = pass(&mut enc, &target, Some(wgpu::Color::BLACK));
            if let Some(pipe) = &self.pipes.present {
                rp.set_viewport(vx, vy, vw, vh, 0.0, 1.0);
                rp.set_pipeline(pipe);
                rp.set_bind_group(0, &self.present_bg, &[]);
                rp.draw(0..3, 0..1);
            }
            if let (Some(pipe), Some((bg, _, _))) = (&self.pipes.overlay, &self.overlay) {
                rp.set_viewport(0.0, 0.0, ww, wh, 0.0, 1.0);
                rp.set_pipeline(pipe);
                rp.set_bind_group(0, bg, &[]);
                rp.draw(0..3, 0..1);
            }
        }

        self.queue.submit([enc.finish()]);
        frame.present();
    }
}
