//! The Liquid Glass material system.
//!
//! Three pieces, all real:
//!
//! * [`GlassPipeline`] — a wgpu pass that frosts the page behind a panel. It
//!   samples the compositor's page texture with a 13-tap Gaussian and writes the
//!   tinted, blurred result into the swapchain *before* egui draws the chrome.
//! * [`GlassSurface`] — the egui widget that draws the translucent tint, the 1px
//!   specular rim, the soft inner edge glow and the top sheen on top of that
//!   frosted backdrop.
//! * [`blur_rgba`] — the same multi-tap blur on the CPU, used for headless
//!   captures and unit tests.
//!
//! The palettes are [`OBSIDIAN`], [`MIDNIGHT`] and [`ADAPTIVE_LIGHT`]; a panel can
//! be tinted by the page's dominant colour via [`GlassMaterial::with_ambient`],
//! which is what the engine's `EngineEvent::AmbientColor` feeds.

use egui::{Color32, CornerRadius, Pos2, Rect, Stroke, StrokeKind, Vec2};

// ---------------------------------------------------------------------------
// Palettes
// ---------------------------------------------------------------------------

/// A complete colour set for the chrome.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Palette {
    pub name: &'static str,
    /// Window backdrop behind every panel.
    pub bg: Color32,
    /// Glass panel fill, already translucent.
    pub surface: Color32,
    /// Raised glass (command palette, popovers).
    pub surface_high: Color32,
    pub text: Color32,
    pub text_dim: Color32,
    pub accent: Color32,
    /// 1px specular rim.
    pub rim: Color32,
    /// Soft inner edge glow.
    pub glow: Color32,
    pub danger: Color32,
    pub ok: Color32,
    /// True when the palette is light (affects rim/glow polarity).
    pub light: bool,
}

/// Near-black with a cool cast. The default.
pub const OBSIDIAN: Palette = Palette {
    name: "Obsidian",
    bg: Color32::from_rgb(0x0B, 0x0C, 0x10),
    surface: Color32::from_rgba_premultiplied(0x1A, 0x1D, 0x26, 0xB4),
    surface_high: Color32::from_rgba_premultiplied(0x22, 0x26, 0x33, 0xE6),
    text: Color32::from_rgb(0xEC, 0xEF, 0xF7),
    text_dim: Color32::from_rgb(0x8B, 0x93, 0xA8),
    accent: Color32::from_rgb(0x8A, 0xB4, 0xF8),
    rim: Color32::from_rgba_premultiplied(0xFF, 0xFF, 0xFF, 0x3C),
    glow: Color32::from_rgba_premultiplied(0x8A, 0xB4, 0xF8, 0x1E),
    danger: Color32::from_rgb(0xF8, 0x7A, 0x7A),
    ok: Color32::from_rgb(0x7A, 0xE0, 0xC0),
    light: false,
};

/// Deep blue-violet, for the "Midnight" theme.
pub const MIDNIGHT: Palette = Palette {
    name: "Midnight",
    bg: Color32::from_rgb(0x08, 0x0A, 0x18),
    surface: Color32::from_rgba_premultiplied(0x16, 0x1B, 0x33, 0xB4),
    surface_high: Color32::from_rgba_premultiplied(0x1E, 0x25, 0x44, 0xE6),
    text: Color32::from_rgb(0xE8, 0xEC, 0xFF),
    text_dim: Color32::from_rgb(0x82, 0x8C, 0xB0),
    accent: Color32::from_rgb(0xA9, 0x9B, 0xFF),
    rim: Color32::from_rgba_premultiplied(0xC9, 0xD4, 0xFF, 0x40),
    glow: Color32::from_rgba_premultiplied(0xA9, 0x9B, 0xFF, 0x22),
    danger: Color32::from_rgb(0xFF, 0x8A, 0x9B),
    ok: Color32::from_rgb(0x8A, 0xE8, 0xC8),
    light: false,
};

/// Adaptive light palette: warm paper with a cool rim.
pub const ADAPTIVE_LIGHT: Palette = Palette {
    name: "Adaptive Light",
    bg: Color32::from_rgb(0xF4, 0xF5, 0xF8),
    surface: Color32::from_rgba_premultiplied(0xFF, 0xFF, 0xFF, 0xC8),
    surface_high: Color32::from_rgba_premultiplied(0xFF, 0xFF, 0xFF, 0xF2),
    text: Color32::from_rgb(0x14, 0x17, 0x1F),
    text_dim: Color32::from_rgb(0x5E, 0x66, 0x78),
    accent: Color32::from_rgb(0x2F, 0x6F, 0xE0),
    rim: Color32::from_rgba_premultiplied(0xFF, 0xFF, 0xFF, 0xE0),
    glow: Color32::from_rgba_premultiplied(0x2F, 0x6F, 0xE0, 0x14),
    danger: Color32::from_rgb(0xC0, 0x2A, 0x3A),
    ok: Color32::from_rgb(0x1F, 0x8A, 0x62),
    light: true,
};

/// Every palette, for the theme picker.
pub const PALETTES: [Palette; 3] = [OBSIDIAN, MIDNIGHT, ADAPTIVE_LIGHT];

/// Pick the palette that matches the OS theme.
#[must_use]
pub fn palette_for_dark(dark: bool) -> Palette {
    if dark {
        OBSIDIAN
    } else {
        ADAPTIVE_LIGHT
    }
}

// ---------------------------------------------------------------------------
// Material
// ---------------------------------------------------------------------------

/// The parameters of one glass panel.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct GlassMaterial {
    /// Blur radius in physical pixels.
    pub blur_radius: f32,
    /// Panel fill, linear-ish RGBA in 0..1.
    pub tint: [f32; 4],
    /// Rim colour and strength.
    pub rim: [f32; 4],
    /// Inner glow colour and strength.
    pub glow: [f32; 4],
    pub corner_radius: f32,
    /// Content padding in points.
    pub padding: f32,
}

impl GlassMaterial {
    /// The standard panel for a palette.
    #[must_use]
    pub fn from_palette(palette: &Palette) -> Self {
        Self {
            blur_radius: 24.0,
            tint: color_to_linear(palette.surface),
            rim: color_to_linear(palette.rim),
            glow: color_to_linear(palette.glow),
            corner_radius: 18.0,
            padding: 14.0,
        }
    }

    /// A denser panel, for the command palette and popovers.
    #[must_use]
    pub fn raised(palette: &Palette) -> Self {
        let mut material = Self::from_palette(palette);
        material.tint = color_to_linear(palette.surface_high);
        material.blur_radius = 32.0;
        material.corner_radius = 22.0;
        material
    }

    /// Tint the panel with the page's dominant colour.
    ///
    /// The ambient colour is desaturated and pulled toward the palette so text
    /// contrast survives; the alpha of the original tint is preserved.
    #[must_use]
    pub fn with_ambient(mut self, ambient: [u8; 4]) -> Self {
        let [r, g, b, _] = ambient;
        let lum = 0.2126 * f32::from(r) + 0.7152 * f32::from(g) + 0.0722 * f32::from(b);
        // Desaturate 60% toward the luminance, then blend 35% into the tint.
        let mix = |c: u8| -> f32 {
            let c = f32::from(c) / 255.0;
            let grey = lum / 255.0;
            let desaturated = c * 0.4 + grey * 0.6;
            desaturated.clamp(0.0, 1.0)
        };
        let ambient_linear = [mix(r), mix(g), mix(b)];
        let alpha = self.tint[3];
        for (slot, amb) in self.tint.iter_mut().zip(ambient_linear) {
            *slot = (*slot * 0.65 + amb * 0.35).clamp(0.0, 1.0);
        }
        self.tint[3] = alpha;
        self
    }

    /// Scale the blur with the DPI so the frost looks the same at any scale.
    #[must_use]
    pub fn scaled(mut self, pixels_per_point: f32) -> Self {
        self.blur_radius = (self.blur_radius * pixels_per_point).clamp(0.0, 96.0);
        self
    }
}

/// Convert a `Color32` (sRGB, premultiplied) to linear-ish RGBA in 0..1.
#[must_use]
pub fn color_to_linear(color: Color32) -> [f32; 4] {
    let [r, g, b, a] = color.to_array();
    [
        f32::from(r) / 255.0,
        f32::from(g) / 255.0,
        f32::from(b) / 255.0,
        f32::from(a) / 255.0,
    ]
}

// ---------------------------------------------------------------------------
// CPU blur (headless + tests)
// ---------------------------------------------------------------------------

/// A 13-tap Gaussian, separable, on an RGBA8 buffer.
///
/// `radius` is in pixels; 0 returns the input unchanged. Alpha is blurred too so
/// the frost works over transparent regions.
#[must_use]
pub fn blur_rgba(src: &[u8], width: u32, height: u32, radius: u32) -> Vec<u8> {
    let (w, h) = (width as usize, height as usize);
    if w == 0 || h == 0 || src.len() < w * h * 4 {
        return Vec::new();
    }
    if radius == 0 {
        return src[..w * h * 4].to_vec();
    }

    // 13 taps: centre + 6 either side, sigma = radius / 2.
    const OFFSETS: [i32; 13] = [-6, -5, -4, -3, -2, -1, 0, 1, 2, 3, 4, 5, 6];
    let sigma = (radius as f32 / 2.0).max(0.5);
    let mut weights = [0.0f32; 13];
    let mut total = 0.0;
    for (slot, offset) in weights.iter_mut().zip(OFFSETS) {
        let x = offset as f32 * (radius as f32 / 6.0);
        let value = (-(x * x) / (2.0 * sigma * sigma)).exp();
        *slot = value;
        total += value;
    }
    for weight in &mut weights {
        *weight /= total;
    }

    let mut horizontal = vec![0u8; w * h * 4];
    for y in 0..h {
        for x in 0..w {
            let mut acc = [0.0f32; 4];
            for (tap, offset) in OFFSETS.iter().enumerate() {
                let sx = (x as i32 + offset).clamp(0, w as i32 - 1) as usize;
                let index = (y * w + sx) * 4;
                for channel in 0..4 {
                    acc[channel] += f32::from(src[index + channel]) * weights[tap];
                }
            }
            let out = (y * w + x) * 4;
            for channel in 0..4 {
                horizontal[out + channel] = acc[channel].round().clamp(0.0, 255.0) as u8;
            }
        }
    }

    let mut vertical = vec![0u8; w * h * 4];
    for y in 0..h {
        for x in 0..w {
            let mut acc = [0.0f32; 4];
            for (tap, offset) in OFFSETS.iter().enumerate() {
                let sy = (y as i32 + offset).clamp(0, h as i32 - 1) as usize;
                let index = (sy * w + x) * 4;
                for channel in 0..4 {
                    acc[channel] += f32::from(horizontal[index + channel]) * weights[tap];
                }
            }
            let out = (y * w + x) * 4;
            for channel in 0..4 {
                vertical[out + channel] = acc[channel].round().clamp(0.0, 255.0) as u8;
            }
        }
    }
    vertical
}

// ---------------------------------------------------------------------------
// GPU frost pass
// ---------------------------------------------------------------------------

/// One panel to frost, in physical pixels.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct GlassPanel {
    pub x: f32,
    pub y: f32,
    pub width: f32,
    pub height: f32,
    pub corner_radius: f32,
    pub blur_radius: f32,
    pub tint: [f32; 4],
    pub rim: [f32; 4],
    pub glow: [f32; 4],
}

impl GlassPanel {
    #[must_use]
    pub fn new(rect: Rect, pixels_per_point: f32, material: &GlassMaterial) -> Self {
        Self {
            x: rect.min.x * pixels_per_point,
            y: rect.min.y * pixels_per_point,
            width: rect.width() * pixels_per_point,
            height: rect.height() * pixels_per_point,
            corner_radius: material.corner_radius * pixels_per_point,
            blur_radius: material.blur_radius,
            tint: material.tint,
            rim: material.rim,
            glow: material.glow,
        }
    }
}

const GLASS_WGSL: &str = r#"
struct Panel {
    rect: vec4<f32>,     // x, y, w, h in NDC
    tint: vec4<f32>,     // rgb, opacity
    rim: vec4<f32>,      // rgb, strength
    glow: vec4<f32>,     // rgb, strength
    params: vec4<f32>,   // radius_px, blur_px, screen_w, screen_h
};

@group(0) @binding(0) var<uniform> panel: Panel;
@group(0) @binding(1) var backdrop: texture_2d<f32>;
@group(0) @binding(2) var backdrop_sampler: sampler;

struct VsOut {
    @builtin(position) position: vec4<f32>,
    @location(0) uv: vec2<f32>,
    @location(1) local: vec2<f32>,   // pixels from panel top-left
};

@vertex
fn vs_main(@builtin(vertex_index) index: u32) -> VsOut {
    var corners = array<vec2<f32>, 6>(
        vec2<f32>(0.0, 0.0), vec2<f32>(1.0, 0.0), vec2<f32>(0.0, 1.0),
        vec2<f32>(0.0, 1.0), vec2<f32>(1.0, 0.0), vec2<f32>(1.0, 1.0),
    );
    let corner = corners[index];
    var out: VsOut;
    out.position = vec4<f32>(
        panel.rect.x + corner.x * panel.rect.z,
        panel.rect.y + corner.y * panel.rect.w,
        0.0, 1.0,
    );
    // Screen UV, so the frost samples the page exactly where it sits.
    out.uv = vec2<f32>(
        (out.position.x * 0.5 + 0.5),
        (0.5 - out.position.y * 0.5),
    );
    out.local = corner * vec2<f32>(abs(panel.rect.z) * panel.params.z * 0.5,
                                   abs(panel.rect.w) * panel.params.w * 0.5);
    return out;
}

// Signed distance to a rounded box, in pixels.
fn rounded_box_sdf(p: vec2<f32>, half: vec2<f32>, radius: f32) -> f32 {
    let q = abs(p) - half + vec2<f32>(radius);
    return length(max(q, vec2<f32>(0.0))) + min(max(q.x, q.y), 0.0) - radius;
}

@fragment
fn fs_main(in: VsOut) -> @location(0) vec4<f32> {
    let texel = 1.0 / vec2<f32>(panel.params.z, panel.params.w);
    let step_uv = texel * panel.params.y;

    // 13-tap Gaussian over the backdrop.
    var acc = vec4<f32>(0.0);
    var weight_sum = 0.0;
    for (var i = -6; i <= 6; i = i + 1) {
        let fi = f32(i);
        let w = exp(-(fi * fi) / 18.0);
        acc += textureSample(backdrop, backdrop_sampler, in.uv + vec2<f32>(fi * step_uv.x, 0.0)) * w;
        acc += textureSample(backdrop, backdrop_sampler, in.uv + vec2<f32>(0.0, fi * step_uv.y)) * w;
        weight_sum += 2.0 * w;
    }
    let frosted = acc / weight_sum;

    // Rounded-rect mask, rim and inner glow.
    let half = vec2<f32>(abs(panel.rect.z) * panel.params.z * 0.5,
                         abs(panel.rect.w) * panel.params.w * 0.5);
    let p = in.local - half;
    let d = rounded_box_sdf(p, half, panel.params.x);
    let mask = clamp(0.5 - d, 0.0, 1.0);
    let rim = exp(-abs(d) / 1.2) * panel.rim.a;
    let glow = exp(-max(-d, 0.0) / 12.0) * panel.glow.a;

    var color = mix(frosted.rgb, panel.tint.rgb, panel.tint.a);
    color = color + panel.rim.rgb * rim + panel.glow.rgb * glow;
    let alpha = max(frosted.a, panel.tint.a) * mask;
    return vec4<f32>(color * alpha, alpha);
}
"#;

#[repr(C)]
#[derive(Clone, Copy, bytemuck::Pod, bytemuck::Zeroable)]
struct PanelUniform {
    rect: [f32; 4],
    tint: [f32; 4],
    rim: [f32; 4],
    glow: [f32; 4],
    params: [f32; 4],
}

/// The wgpu frost pass.
#[derive(Debug)]
pub struct GlassPipeline {
    pipeline: wgpu::RenderPipeline,
    bind_group_layout: wgpu::BindGroupLayout,
    sampler: wgpu::Sampler,
    uniform: wgpu::Buffer,
}

impl GlassPipeline {
    /// Build the pipeline for a swapchain format.
    #[must_use]
    pub fn new(device: &wgpu::Device, format: wgpu::TextureFormat) -> Self {
        let shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("mirage-glass"),
            source: wgpu::ShaderSource::Wgsl(GLASS_WGSL.into()),
        });

        let bind_group_layout =
            device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
                label: Some("mirage-glass-layout"),
                entries: &[
                    wgpu::BindGroupLayoutEntry {
                        binding: 0,
                        visibility: wgpu::ShaderStages::VERTEX_FRAGMENT,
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

        let layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("mirage-glass-pipeline-layout"),
            bind_group_layouts: &[Some(&bind_group_layout)],
            immediate_size: 0,
        });

        let pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("mirage-glass-pipeline"),
            layout: Some(&layout),
            vertex: wgpu::VertexState {
                module: &shader,
                entry_point: Some("vs_main"),
                compilation_options: wgpu::PipelineCompilationOptions::default(),
                buffers: &[],
            },
            fragment: Some(wgpu::FragmentState {
                module: &shader,
                entry_point: Some("fs_main"),
                compilation_options: wgpu::PipelineCompilationOptions::default(),
                targets: &[Some(wgpu::ColorTargetState {
                    format,
                    blend: Some(wgpu::BlendState::PREMULTIPLIED_ALPHA_BLENDING),
                    write_mask: wgpu::ColorWrites::ALL,
                })],
            }),
            primitive: wgpu::PrimitiveState::default(),
            depth_stencil: None,
            multisample: wgpu::MultisampleState::default(),
            multiview_mask: None,
            cache: None,
        });

        let sampler = device.create_sampler(&wgpu::SamplerDescriptor {
            label: Some("mirage-glass-sampler"),
            mag_filter: wgpu::FilterMode::Linear,
            min_filter: wgpu::FilterMode::Linear,
            address_mode_u: wgpu::AddressMode::ClampToEdge,
            address_mode_v: wgpu::AddressMode::ClampToEdge,
            ..Default::default()
        });

        let uniform = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("mirage-glass-uniform"),
            size: std::mem::size_of::<PanelUniform>() as u64,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });

        Self {
            pipeline,
            bind_group_layout,
            sampler,
            uniform,
        }
    }

    /// Frost every panel into `target`, sampling `backdrop`.
    ///
    /// The pass loads (does not clear) the target so the page underneath shows
    /// through outside the panels.
    pub fn draw(
        &self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        encoder: &mut wgpu::CommandEncoder,
        target: &wgpu::TextureView,
        backdrop: &wgpu::TextureView,
        panels: &[GlassPanel],
        screen_size: (u32, u32),
    ) {
        if panels.is_empty() {
            return;
        }
        let bind_group = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("mirage-glass-bind-group"),
            layout: &self.bind_group_layout,
            entries: &[
                wgpu::BindGroupEntry {
                    binding: 0,
                    resource: self.uniform.as_entire_binding(),
                },
                wgpu::BindGroupEntry {
                    binding: 1,
                    resource: wgpu::BindingResource::TextureView(backdrop),
                },
                wgpu::BindGroupEntry {
                    binding: 2,
                    resource: wgpu::BindingResource::Sampler(&self.sampler),
                },
            ],
        });

        let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
            label: Some("mirage-glass"),
            color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                view: target,
                depth_slice: None,
                resolve_target: None,
                ops: wgpu::Operations {
                    load: wgpu::LoadOp::Load,
                    store: wgpu::StoreOp::Store,
                },
            })],
            depth_stencil_attachment: None,
            timestamp_writes: None,
            occlusion_query_set: None,
            multiview_mask: None,
        });
        pass.set_pipeline(&self.pipeline);
        pass.set_bind_group(0, &bind_group, &[]);

        let (sw, sh) = (screen_size.0 as f32, screen_size.1 as f32);
        for panel in panels {
            if panel.width <= 0.0 || panel.height <= 0.0 {
                continue;
            }
            let uniform = PanelUniform {
                rect: [
                    panel.x / sw * 2.0 - 1.0,
                    1.0 - panel.y / sh * 2.0,
                    panel.width / sw * 2.0,
                    -(panel.height / sh * 2.0),
                ],
                tint: panel.tint,
                rim: panel.rim,
                glow: panel.glow,
                params: [
                    panel.corner_radius,
                    panel.blur_radius,
                    sw,
                    sh,
                ],
            };
            queue.write_buffer(&self.uniform, 0, bytemuck::bytes_of(&uniform));
            pass.draw(0..6, 0..1);
        }
    }
}

// ---------------------------------------------------------------------------
// egui widget
// ---------------------------------------------------------------------------

/// A translucent glass panel drawn with egui.
///
/// The frost itself comes from [`GlassPipeline`]; this widget draws the tint,
/// the 1px specular rim, the inner edge glow and the top sheen, then lays out
/// content inside it.
#[derive(Debug, Clone, Copy)]
pub struct GlassSurface {
    material: GlassMaterial,
    /// Extra fill on top of the material tint (hover states).
    highlight: f32,
}

impl GlassSurface {
    #[must_use]
    pub fn new(material: GlassMaterial) -> Self {
        Self {
            material,
            highlight: 0.0,
        }
    }

    /// Brighten the panel, e.g. while hovered.
    #[must_use]
    pub fn highlighted(mut self, amount: f32) -> Self {
        self.highlight = amount.clamp(0.0, 1.0);
        self
    }

    #[must_use]
    pub fn material(&self) -> &GlassMaterial {
        &self.material
    }

    /// Draw the panel and its content. Returns the content's response.
    pub fn show<R>(
        self,
        ui: &mut egui::Ui,
        add_contents: impl FnOnce(&mut egui::Ui) -> R,
    ) -> egui::InnerResponse<R> {
        let background = ui.painter().add(egui::Shape::Noop);
        let margin = egui::Margin::same(self.material.padding as i8);
        let inner = egui::Frame::new()
            .inner_margin(margin)
            .show(ui, add_contents);

        let rect = inner.response.rect;
        let shapes = self.shapes(rect);
        ui.painter().set(background, egui::Shape::Vec(shapes));
        inner
    }

    /// The shapes that make up the panel, for callers that paint manually.
    #[must_use]
    pub fn shapes(&self, rect: Rect) -> Vec<egui::Shape> {
        let mut shapes = Vec::with_capacity(8);
        let radius = CornerRadius::same(self.material.corner_radius.clamp(0.0, 255.0) as u8);

        // 1. Translucent fill.
        let mut tint = color_from_linear(self.material.tint);
        if self.highlight > 0.0 {
            tint = lighten(tint, self.highlight * 0.12);
        }
        shapes.push(egui::Shape::rect_filled(rect, radius, tint));

        // 2. Soft inner edge glow: three inset strokes fading inward.
        let glow = color_from_linear(self.material.glow);
        for (index, inset) in [1.5f32, 3.0, 5.0].into_iter().enumerate() {
            let alpha = (0.55 - index as f32 * 0.15).max(0.0);
            let color = Color32::from_rgba_unmultiplied(
                glow.r(),
                glow.g(),
                glow.b(),
                (f32::from(glow.a()) * alpha) as u8,
            );
            shapes.push(egui::Shape::rect_stroke(
                rect.shrink(inset),
                CornerRadius::same(
                    (self.material.corner_radius - inset).clamp(0.0, 255.0) as u8,
                ),
                Stroke::new(1.0, color),
                StrokeKind::Inside,
            ));
        }

        // 3. Top sheen: a vertical gradient over the upper third.
        let sheen_height = (rect.height() * 0.34).min(64.0);
        if sheen_height > 1.0 {
            let top = rect.shrink2(Vec2::new(1.0, 1.0));
            let bottom = Rect::from_min_max(
                Pos2::new(top.min.x, top.min.y + sheen_height),
                top.max,
            );
            let mut mesh = egui::Mesh::default();
            let strong = Color32::from_rgba_unmultiplied(255, 255, 255, 26);
            let clear = Color32::from_rgba_unmultiplied(255, 255, 255, 0);
            mesh.colored_vertex(bottom.left_top(), strong);
            mesh.colored_vertex(bottom.right_top(), strong);
            mesh.colored_vertex(bottom.right_bottom(), clear);
            mesh.colored_vertex(bottom.left_bottom(), clear);
            mesh.add_triangle(0, 1, 2);
            mesh.add_triangle(0, 2, 3);
            shapes.push(egui::Shape::mesh(mesh));
        }

        // 4. 1px specular rim.
        let rim = color_from_linear(self.material.rim);
        shapes.push(egui::Shape::rect_stroke(
            rect,
            radius,
            Stroke::new(1.0, rim),
            StrokeKind::Inside,
        ));

        shapes
    }
}

/// Convert linear-ish RGBA back to a `Color32`.
#[must_use]
pub fn color_from_linear(rgba: [f32; 4]) -> Color32 {
    let channel = |v: f32| (v.clamp(0.0, 1.0) * 255.0).round() as u8;
    Color32::from_rgba_unmultiplied(
        channel(rgba[0]),
        channel(rgba[1]),
        channel(rgba[2]),
        channel(rgba[3]),
    )
}

fn lighten(color: Color32, amount: f32) -> Color32 {
    let [r, g, b, a] = color.to_array();
    let lift = |v: u8| (f32::from(v) + (255.0 - f32::from(v)) * amount).round() as u8;
    Color32::from_rgba_unmultiplied(lift(r), lift(g), lift(b), a)
}

/// Install the palette into an egui context's style.
pub fn apply_palette(ctx: &egui::Context, palette: &Palette) {
    let mut style = (*ctx.global_style()).clone();
    style.visuals.dark_mode = !palette.light;
    style.visuals.panel_fill = Color32::TRANSPARENT;
    style.visuals.window_fill = palette.surface_high;
    style.visuals.extreme_bg_color = palette.bg;
    style.visuals.override_text_color = Some(palette.text);
    style.visuals.widgets.noninteractive.bg_stroke = Stroke::new(1.0, palette.rim);
    style.visuals.selection.bg_fill = palette.accent.gamma_multiply(0.35);
    style.visuals.selection.stroke = Stroke::new(1.0, palette.accent);
    style.spacing.item_spacing = Vec2::new(8.0, 8.0);
    style.spacing.button_padding = Vec2::new(10.0, 6.0);
    ctx.set_global_style(style);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn palettes_are_distinct_and_named() {
        let names: Vec<&str> = PALETTES.iter().map(|p| p.name).collect();
        assert_eq!(names, vec!["Obsidian", "Midnight", "Adaptive Light"]);
        assert!(!OBSIDIAN.light);
        assert!(ADAPTIVE_LIGHT.light);
    }

    #[test]
    fn dark_palettes_have_light_text() {
        for palette in [OBSIDIAN, MIDNIGHT] {
            let text = palette.text.r() as u32 + palette.text.g() as u32 + palette.text.b() as u32;
            let bg = palette.bg.r() as u32 + palette.bg.g() as u32 + palette.bg.b() as u32;
            assert!(text > bg * 4, "{} text must be much lighter than bg", palette.name);
        }
    }

    #[test]
    fn light_palette_has_dark_text() {
        let text = ADAPTIVE_LIGHT.text.r() as u32;
        let bg = ADAPTIVE_LIGHT.bg.r() as u32;
        assert!(text < bg);
    }

    #[test]
    fn glass_surface_is_translucent() {
        let material = GlassMaterial::from_palette(&OBSIDIAN);
        assert!(material.tint[3] < 1.0, "panel must let the page through");
        assert!(material.tint[3] > 0.3, "panel must still be readable");
    }

    #[test]
    fn ambient_tint_preserves_alpha_and_moves_toward_page() {
        let material = GlassMaterial::from_palette(&OBSIDIAN);
        let tinted = material.with_ambient([220, 40, 40, 255]);
        assert_eq!(tinted.tint[3], material.tint[3]);
        assert!(
            tinted.tint[0] > material.tint[0],
            "red ambient should raise the red channel"
        );
        assert!(tinted.tint.iter().all(|c| (0.0..=1.0).contains(c)));
    }

    #[test]
    fn blur_of_uniform_image_is_unchanged() {
        let (w, h) = (8u32, 8u32);
        let src = vec![120u8; (w * h * 4) as usize];
        let out = blur_rgba(&src, w, h, 4);
        assert_eq!(out.len(), src.len());
        // Interior pixels must stay at the input value.
        let index = ((4 * w + 4) * 4) as usize;
        assert!((i32::from(out[index]) - 120).abs() <= 1);
    }

    #[test]
    fn blur_spreads_an_impulse() {
        let (w, h) = (9u32, 9u32);
        let mut src = vec![0u8; (w * h * 4) as usize];
        let centre = ((4 * w + 4) * 4) as usize;
        src[centre] = 255;
        src[centre + 3] = 255;
        let out = blur_rgba(&src, w, h, 3);
        let centre_after = out[centre];
        let neighbour = out[((4 * w + 5) * 4) as usize];
        assert!(centre_after < 255, "impulse must be attenuated");
        assert!(neighbour > 0, "energy must spread to neighbours");
        // 8-bit quantisation can tie the centre with its neighbour, so the
        // property is "never dimmer", not "strictly brighter".
        assert!(centre_after >= neighbour, "centre stays brightest");
    }

    #[test]
    fn blur_radius_zero_is_identity() {
        let src: Vec<u8> = (0..64).collect();
        assert_eq!(blur_rgba(&src, 4, 4, 0), src);
    }

    #[test]
    fn blur_rejects_short_buffers() {
        assert!(blur_rgba(&[0, 0, 0], 4, 4, 2).is_empty());
    }

    #[test]
    fn material_scales_with_dpi() {
        let material = GlassMaterial::from_palette(&OBSIDIAN);
        let scaled = material.scaled(2.0);
        assert_eq!(scaled.blur_radius, material.blur_radius * 2.0);
        assert_eq!(scaled.corner_radius, material.corner_radius);
    }

    #[test]
    fn panel_rect_converts_to_physical_pixels() {
        let material = GlassMaterial::from_palette(&OBSIDIAN);
        let rect = Rect::from_min_size(Pos2::new(10.0, 20.0), Vec2::new(100.0, 50.0));
        let panel = GlassPanel::new(rect, 2.0, &material);
        assert_eq!(panel.x, 20.0);
        assert_eq!(panel.y, 40.0);
        assert_eq!(panel.width, 200.0);
        assert_eq!(panel.height, 100.0);
    }

    #[test]
    fn color_roundtrip_is_lossless() {
        let color = Color32::from_rgba_unmultiplied(0x8A, 0xB4, 0xF8, 0xFF);
        let linear = color_to_linear(color);
        let back = color_from_linear(linear);
        assert_eq!(back, color);
    }

    #[test]
    fn shapes_include_fill_glow_sheen_and_rim() {
        let material = GlassMaterial::from_palette(&OBSIDIAN);
        let surface = GlassSurface::new(material);
        let shapes = surface.shapes(Rect::from_min_size(
            Pos2::ZERO,
            Vec2::new(200.0, 120.0),
        ));
        // fill + 3 glow strokes + sheen mesh + rim
        assert_eq!(shapes.len(), 6);
    }

    #[test]
    fn highlight_brightens_the_fill() {
        let material = GlassMaterial::from_palette(&OBSIDIAN);
        let plain = GlassSurface::new(material).shapes(Rect::from_min_size(
            Pos2::ZERO,
            Vec2::new(50.0, 50.0),
        ));
        let hovered = GlassSurface::new(material)
            .highlighted(1.0)
            .shapes(Rect::from_min_size(Pos2::ZERO, Vec2::new(50.0, 50.0)));
        let fill = |shapes: &[egui::Shape]| match &shapes[0] {
            egui::Shape::Rect(rect) => rect.fill,
            _ => panic!("first shape must be the fill"),
        };
        assert!(fill(&hovered).r() >= fill(&plain).r());
    }
}
