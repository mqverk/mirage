//! wgpu compositor: owns the window surface and blits Servo's frames into it.
//!
//! Servo paints each tab into an offscreen software context; [`ServoHost::paint`]
//! reads those pixels back into a [`Frame`]. This module uploads each frame as a
//! texture and draws it into a rectangle of the window surface. Because the
//! surface belongs to wgpu, the egui chrome (`mirage-ui`) can render into the
//! same swapchain afterwards, which is what makes the Liquid Glass panels able
//! to sample the page behind them.
//!
//! [`ServoHost::paint`]: crate::servo_engine::ServoHost::paint

use std::collections::HashMap;
use std::sync::Arc;

use wgpu::util::DeviceExt as _;
use winit::window::Window;

use mirage_core::TabId;

use crate::servo_engine::Frame;

/// Anything that can stop the compositor from producing a frame.
#[derive(Debug)]
pub enum CompositorError {
    /// No adapter matched the requested surface.
    NoAdapter(String),
    /// The device could not be created.
    NoDevice(String),
    /// The surface could not be created for the window.
    NoSurface(String),
    /// The surface has no supported configuration.
    NoConfig,
    /// The swapchain is gone; the caller should recreate the compositor.
    SurfaceLost,
    /// The surface timed out or is occluded; skip this frame.
    SkipFrame,
}

impl std::fmt::Display for CompositorError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::NoAdapter(e) => write!(f, "no suitable GPU adapter: {e}"),
            Self::NoDevice(e) => write!(f, "could not create a GPU device: {e}"),
            Self::NoSurface(e) => write!(f, "could not create a window surface: {e}"),
            Self::NoConfig => write!(f, "the window surface has no supported configuration"),
            Self::SurfaceLost => write!(f, "the window surface was lost"),
            Self::SkipFrame => write!(f, "frame skipped (surface not ready)"),
        }
    }
}

impl std::error::Error for CompositorError {}

/// Where a tab's page should be drawn, in physical pixels, top-left origin.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PageQuad {
    pub tab: TabId,
    pub x: f32,
    pub y: f32,
    pub width: f32,
    pub height: f32,
    /// 0.0 = invisible, 1.0 = opaque.
    pub opacity: f32,
}

impl PageQuad {
    #[must_use]
    pub fn new(tab: TabId, x: f32, y: f32, width: f32, height: f32) -> Self {
        Self {
            tab,
            x,
            y,
            width,
            height,
            opacity: 1.0,
        }
    }
}

/// A GPU texture holding one tab's most recent frame.
struct PageTexture {
    texture: wgpu::Texture,
    view: wgpu::TextureView,
    bind_group: wgpu::BindGroup,
    width: u32,
    height: u32,
    seq: u64,
}

/// Uniform block matching the WGSL `Quad` struct.
#[repr(C)]
#[derive(Clone, Copy, bytemuck::Pod, bytemuck::Zeroable)]
struct QuadUniform {
    /// x, y, w, h in normalised device coordinates.
    rect: [f32; 4],
    /// u, v, du, dv.
    uv: [f32; 4],
    /// rgb = tint, a = opacity.
    tint: [f32; 4],
}

const QUAD_WGSL: &str = r#"
struct Quad {
    rect: vec4<f32>,
    uv: vec4<f32>,
    tint: vec4<f32>,
};

@group(0) @binding(0) var<uniform> quad: Quad;
@group(0) @binding(1) var page: texture_2d<f32>;
@group(0) @binding(2) var page_sampler: sampler;

struct VsOut {
    @builtin(position) position: vec4<f32>,
    @location(0) uv: vec2<f32>,
};

@vertex
fn vs_main(@builtin(vertex_index) index: u32) -> VsOut {
    var corners = array<vec2<f32>, 6>(
        vec2<f32>(0.0, 0.0),
        vec2<f32>(1.0, 0.0),
        vec2<f32>(0.0, 1.0),
        vec2<f32>(0.0, 1.0),
        vec2<f32>(1.0, 0.0),
        vec2<f32>(1.0, 1.0),
    );
    let corner = corners[index];
    var out: VsOut;
    out.position = vec4<f32>(
        quad.rect.x + corner.x * quad.rect.z,
        quad.rect.y + corner.y * quad.rect.w,
        0.0,
        1.0,
    );
    out.uv = quad.uv.xy + corner * quad.uv.zw;
    return out;
}

@fragment
fn fs_main(in: VsOut) -> @location(0) vec4<f32> {
    let sampled = textureSample(page, page_sampler, in.uv);
    return vec4<f32>(sampled.rgb * quad.tint.rgb, sampled.a * quad.tint.a);
}
"#;

/// Owns the wgpu instance, surface, device and the page-texture cache.
pub struct Compositor {
    surface: wgpu::Surface<'static>,
    adapter: wgpu::Adapter,
    device: wgpu::Device,
    queue: wgpu::Queue,
    config: wgpu::SurfaceConfiguration,
    pipeline: wgpu::RenderPipeline,
    bind_group_layout: wgpu::BindGroupLayout,
    sampler: wgpu::Sampler,
    uniform_buffer: wgpu::Buffer,
    pages: HashMap<TabId, PageTexture>,
    scale_factor: f32,
    /// Set when the surface must be reconfigured before the next frame.
    needs_configure: bool,
}

impl Compositor {
    /// Create a compositor for a window.
    pub fn new(window: Arc<Window>) -> Result<Self, CompositorError> {
        let size = window.inner_size();
        let width = size.width.max(1);
        let height = size.height.max(1);

        let instance = wgpu::Instance::default();
        let surface = instance
            .create_surface(window.clone())
            .map_err(|e| CompositorError::NoSurface(e.to_string()))?;

        let adapter = futures::executor::block_on(instance.request_adapter(
            &wgpu::RequestAdapterOptions {
                power_preference: wgpu::PowerPreference::HighPerformance,
                compatible_surface: Some(&surface),
                force_fallback_adapter: false,
                apply_limit_buckets: false,
            },
        ))
        .map_err(|e| CompositorError::NoAdapter(e.to_string()))?;

        let (device, queue) = futures::executor::block_on(adapter.request_device(
            &wgpu::DeviceDescriptor {
                label: Some("mirage-compositor"),
                required_features: wgpu::Features::empty(),
                required_limits: wgpu::Limits::downlevel_defaults()
                    .using_resolution(adapter.limits()),
                ..Default::default()
            },
        ))
        .map_err(|e| CompositorError::NoDevice(e.to_string()))?;

        let caps = surface.get_capabilities(&adapter);
        let format = caps
            .formats
            .iter()
            .copied()
            .find(|f| {
                matches!(
                    f,
                    wgpu::TextureFormat::Bgra8UnormSrgb | wgpu::TextureFormat::Rgba8UnormSrgb
                )
            })
            .unwrap_or_else(|| caps.formats[0]);

        let config = wgpu::SurfaceConfiguration {
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT,
            format,
            color_space: wgpu::SurfaceColorSpace::Auto,
            width,
            height,
            present_mode: wgpu::PresentMode::AutoVsync,
            desired_maximum_frame_latency: 2,
            alpha_mode: caps.alpha_modes[0],
            view_formats: vec![],
        };
        surface.configure(&device, &config);

        let shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("mirage-page-quad"),
            source: wgpu::ShaderSource::Wgsl(QUAD_WGSL.into()),
        });

        let bind_group_layout =
            device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
                label: Some("mirage-page-quad-layout"),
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

        let pipeline_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("mirage-page-quad-pipeline-layout"),
            bind_group_layouts: &[Some(&bind_group_layout)],
            immediate_size: 0,
        });

        let pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("mirage-page-quad-pipeline"),
            layout: Some(&pipeline_layout),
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
                    blend: Some(wgpu::BlendState::ALPHA_BLENDING),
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
            label: Some("mirage-page-sampler"),
            mag_filter: wgpu::FilterMode::Linear,
            min_filter: wgpu::FilterMode::Linear,
            mipmap_filter: wgpu::MipmapFilterMode::Nearest,
            address_mode_u: wgpu::AddressMode::ClampToEdge,
            address_mode_v: wgpu::AddressMode::ClampToEdge,
            ..Default::default()
        });

        let uniform_buffer = device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
            label: Some("mirage-page-quad-uniform"),
            contents: bytemuck::bytes_of(&QuadUniform {
                rect: [0.0; 4],
                uv: [0.0, 0.0, 1.0, 1.0],
                tint: [1.0, 1.0, 1.0, 1.0],
            }),
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
        });

        Ok(Self {
            surface,
            adapter,
            device,
            queue,
            config,
            pipeline,
            bind_group_layout,
            sampler,
            uniform_buffer,
            pages: HashMap::new(),
            scale_factor: window.scale_factor() as f32,
            needs_configure: false,
        })
    }

    #[must_use]
    pub fn device(&self) -> &wgpu::Device {
        &self.device
    }

    #[must_use]
    pub fn queue(&self) -> &wgpu::Queue {
        &self.queue
    }

    #[must_use]
    pub fn adapter(&self) -> &wgpu::Adapter {
        &self.adapter
    }

    #[must_use]
    pub fn format(&self) -> wgpu::TextureFormat {
        self.config.format
    }

    #[must_use]
    pub fn config(&self) -> &wgpu::SurfaceConfiguration {
        &self.config
    }

    #[must_use]
    pub fn size(&self) -> (u32, u32) {
        (self.config.width, self.config.height)
    }

    #[must_use]
    pub fn scale_factor(&self) -> f32 {
        self.scale_factor
    }

    /// Update the DPI scale. Does not resize the surface.
    pub fn set_scale_factor(&mut self, scale: f32) {
        self.scale_factor = scale.max(0.1);
    }

    /// Resize the swapchain. Zero-sized requests are ignored (minimised window).
    pub fn resize(&mut self, width: u32, height: u32) {
        if width == 0 || height == 0 {
            return;
        }
        if self.config.width == width && self.config.height == height {
            return;
        }
        self.config.width = width;
        self.config.height = height;
        self.surface.configure(&self.device, &self.config);
        self.needs_configure = false;
    }

    /// Upload a frame, replacing any previous frame for that tab.
    pub fn upload_frame(&mut self, tab: TabId, frame: &Frame) {
        if frame.width == 0 || frame.height == 0 {
            return;
        }
        let expected = (frame.width as usize) * (frame.height as usize) * 4;
        if frame.rgba.len() < expected {
            return;
        }

        let reusable = self
            .pages
            .get(&tab)
            .is_some_and(|p| p.width == frame.width && p.height == frame.height);

        if reusable {
            let page = self.pages.get(&tab).expect("checked above");
            self.queue.write_texture(
                wgpu::TexelCopyTextureInfo {
                    texture: &page.texture,
                    mip_level: 0,
                    origin: wgpu::Origin3d::ZERO,
                    aspect: wgpu::TextureAspect::All,
                },
                &frame.rgba,
                wgpu::TexelCopyBufferLayout {
                    offset: 0,
                    bytes_per_row: Some(frame.width * 4),
                    rows_per_image: Some(frame.height),
                },
                wgpu::Extent3d {
                    width: frame.width,
                    height: frame.height,
                    depth_or_array_layers: 1,
                },
            );
            if let Some(page) = self.pages.get_mut(&tab) {
                page.seq = frame.seq;
            }
            return;
        }

        let texture = self.device.create_texture(&wgpu::TextureDescriptor {
            label: Some("mirage-page-texture"),
            size: wgpu::Extent3d {
                width: frame.width,
                height: frame.height,
                depth_or_array_layers: 1,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: wgpu::TextureFormat::Rgba8UnormSrgb,
            usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
            view_formats: &[],
        });
        self.queue.write_texture(
            wgpu::TexelCopyTextureInfo {
                texture: &texture,
                mip_level: 0,
                origin: wgpu::Origin3d::ZERO,
                aspect: wgpu::TextureAspect::All,
            },
            &frame.rgba,
            wgpu::TexelCopyBufferLayout {
                offset: 0,
                bytes_per_row: Some(frame.width * 4),
                rows_per_image: Some(frame.height),
            },
            wgpu::Extent3d {
                width: frame.width,
                height: frame.height,
                depth_or_array_layers: 1,
            },
        );

        let view = texture.create_view(&wgpu::TextureViewDescriptor::default());
        let bind_group = self.device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("mirage-page-bind-group"),
            layout: &self.bind_group_layout,
            entries: &[
                wgpu::BindGroupEntry {
                    binding: 0,
                    resource: self.uniform_buffer.as_entire_binding(),
                },
                wgpu::BindGroupEntry {
                    binding: 1,
                    resource: wgpu::BindingResource::TextureView(&view),
                },
                wgpu::BindGroupEntry {
                    binding: 2,
                    resource: wgpu::BindingResource::Sampler(&self.sampler),
                },
            ],
        });

        self.pages.insert(
            tab,
            PageTexture {
                texture,
                view,
                bind_group,
                width: frame.width,
                height: frame.height,
                seq: frame.seq,
            },
        );
    }

    /// Drop a tab's texture (tab closed).
    pub fn forget_tab(&mut self, tab: TabId) {
        self.pages.remove(&tab);
    }

    /// True when a texture exists for the tab.
    #[must_use]
    pub fn has_texture(&self, tab: TabId) -> bool {
        self.pages.contains_key(&tab)
    }

    /// The frame sequence number currently on the GPU for a tab.
    #[must_use]
    pub fn texture_seq(&self, tab: TabId) -> Option<u64> {
        self.pages.get(&tab).map(|p| p.seq)
    }

    /// Acquire the next swapchain image.
    ///
    /// Returns `Err(CompositorError::SkipFrame)` when the surface is occluded or
    /// timed out, and `Err(CompositorError::SurfaceLost)` when it must be
    /// recreated. All seven [`wgpu::CurrentSurfaceTexture`] states are handled.
    pub fn acquire(&mut self) -> Result<wgpu::SurfaceTexture, CompositorError> {
        if self.needs_configure {
            self.surface.configure(&self.device, &self.config);
            self.needs_configure = false;
        }
        match self.surface.get_current_texture() {
            wgpu::CurrentSurfaceTexture::Success(tex) => Ok(tex),
            wgpu::CurrentSurfaceTexture::Suboptimal(tex) => {
                self.needs_configure = true;
                Ok(tex)
            }
            wgpu::CurrentSurfaceTexture::Timeout | wgpu::CurrentSurfaceTexture::Occluded => {
                Err(CompositorError::SkipFrame)
            }
            wgpu::CurrentSurfaceTexture::Outdated => {
                self.needs_configure = true;
                Err(CompositorError::SkipFrame)
            }
            wgpu::CurrentSurfaceTexture::Lost => {
                self.needs_configure = true;
                Err(CompositorError::SurfaceLost)
            }
            wgpu::CurrentSurfaceTexture::Validation => Err(CompositorError::SurfaceLost),
        }
    }

    /// Present a previously acquired image.
    pub fn present(&self, texture: wgpu::SurfaceTexture) {
        self.queue.present(texture);
    }

    /// Draw every quad into `view`, clearing to `clear`.
    ///
    /// The caller owns the render pass so it can append egui output afterwards.
    pub fn draw_pages(
        &mut self,
        encoder: &mut wgpu::CommandEncoder,
        view: &wgpu::TextureView,
        clear: wgpu::Color,
        quads: &[PageQuad],
    ) {
        let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
            label: Some("mirage-pages"),
            color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                view,
                depth_slice: None,
                resolve_target: None,
                ops: wgpu::Operations {
                    load: wgpu::LoadOp::Clear(clear),
                    store: wgpu::StoreOp::Store,
                },
            })],
            depth_stencil_attachment: None,
            timestamp_writes: None,
            occlusion_query_set: None,
            multiview_mask: None,
        });

        pass.set_pipeline(&self.pipeline);
        let (sw, sh) = (self.config.width as f32, self.config.height as f32);

        for quad in quads {
            let Some(page) = self.pages.get(&quad.tab) else {
                continue;
            };
            if quad.width <= 0.0 || quad.height <= 0.0 {
                continue;
            }
            let uniform = QuadUniform {
                rect: [
                    quad.x / sw * 2.0 - 1.0,
                    1.0 - quad.y / sh * 2.0,
                    quad.width / sw * 2.0,
                    -(quad.height / sh * 2.0),
                ],
                uv: [0.0, 0.0, 1.0, 1.0],
                tint: [1.0, 1.0, 1.0, quad.opacity.clamp(0.0, 1.0)],
            };
            self.queue
                .write_buffer(&self.uniform_buffer, 0, bytemuck::bytes_of(&uniform));
            pass.set_bind_group(0, &page.bind_group, &[]);
            pass.draw(0..6, 0..1);
        }
    }

    /// Create an offscreen colour target matching the swapchain format.
    ///
    /// The shell renders the pages into this texture, blits it to the surface,
    /// then frosts panels by sampling it — a pass cannot sample the surface it
    /// is writing to.
    #[must_use]
    pub fn create_offscreen(&self, width: u32, height: u32) -> (wgpu::Texture, wgpu::TextureView) {
        let texture = self.device.create_texture(&wgpu::TextureDescriptor {
            label: Some("mirage-backdrop"),
            size: wgpu::Extent3d {
                width: width.max(1),
                height: height.max(1),
                depth_or_array_layers: 1,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: self.config.format,
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT
                | wgpu::TextureUsages::TEXTURE_BINDING
                | wgpu::TextureUsages::COPY_SRC,
            view_formats: &[],
        });
        let view = texture.create_view(&wgpu::TextureViewDescriptor::default());
        (texture, view)
    }

    /// Copy `source` over the whole of `target`.
    pub fn blit(
        &self,
        encoder: &mut wgpu::CommandEncoder,
        target: &wgpu::TextureView,
        source: &wgpu::TextureView,
    ) {
        let bind_group = self.device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("mirage-blit-bind-group"),
            layout: &self.bind_group_layout,
            entries: &[
                wgpu::BindGroupEntry {
                    binding: 0,
                    resource: self.uniform_buffer.as_entire_binding(),
                },
                wgpu::BindGroupEntry {
                    binding: 1,
                    resource: wgpu::BindingResource::TextureView(source),
                },
                wgpu::BindGroupEntry {
                    binding: 2,
                    resource: wgpu::BindingResource::Sampler(&self.sampler),
                },
            ],
        });
        let uniform = QuadUniform {
            rect: [-1.0, 1.0, 2.0, -2.0],
            uv: [0.0, 0.0, 1.0, 1.0],
            tint: [1.0, 1.0, 1.0, 1.0],
        };
        self.queue
            .write_buffer(&self.uniform_buffer, 0, bytemuck::bytes_of(&uniform));

        let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
            label: Some("mirage-blit"),
            color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                view: target,
                depth_slice: None,
                resolve_target: None,
                ops: wgpu::Operations {
                    load: wgpu::LoadOp::Clear(wgpu::Color::BLACK),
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
        pass.draw(0..6, 0..1);
    }

    /// Convenience: acquire, clear, draw the given quads, present.
    pub fn render(&mut self, clear: wgpu::Color, quads: &[PageQuad]) -> Result<(), CompositorError> {
        let frame = self.acquire()?;
        let view = frame
            .texture
            .create_view(&wgpu::TextureViewDescriptor::default());
        let mut encoder = self
            .device
            .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                label: Some("mirage-compositor-encoder"),
            });
        self.draw_pages(&mut encoder, &view, clear, quads);
        self.queue.submit(Some(encoder.finish()));
        self.present(frame);
        Ok(())
    }
}

impl std::fmt::Debug for Compositor {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Compositor")
            .field("format", &self.config.format)
            .field("size", &(self.config.width, self.config.height))
            .field("scale_factor", &self.scale_factor)
            .field("pages", &self.pages.len())
            .finish()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn page_quad_defaults_to_opaque() {
        let quad = PageQuad::new(TabId::new(1), 0.0, 0.0, 100.0, 50.0);
        assert_eq!(quad.opacity, 1.0);
        assert_eq!(quad.width, 100.0);
    }

    #[test]
    fn quad_uniform_is_16_byte_aligned() {
        // WGSL uniform structs require 16-byte alignment; three vec4s = 48 bytes.
        assert_eq!(std::mem::size_of::<QuadUniform>(), 48);
        assert_eq!(std::mem::size_of::<QuadUniform>() % 16, 0);
    }

    #[test]
    fn compositor_error_messages_are_specific() {
        let err = CompositorError::NoAdapter("no vulkan".into());
        assert_eq!(err.to_string(), "no suitable GPU adapter: no vulkan");
        assert_eq!(
            CompositorError::SkipFrame.to_string(),
            "frame skipped (surface not ready)"
        );
    }
}
