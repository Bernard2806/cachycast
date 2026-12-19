//! Composición de la escena en GPU con Vulkan (`wgpu`) para Linux.
//!
//! Replica la arquitectura del compositor Metal de macOS:
//! - Cada capa (color sólido, BGRA, NV12, máscara de persona, forma redondeada,
//!   borde, sombra y fundido vertical) se compone en la GPU mediante shaders WGSL.
//! - Salida de programa: NV12 rango vídeo BT.709 a resolución de lienzo → codificador.
//! - Preview: BGRA8 a resolución exacta en pantalla → `gpui::RenderImage` (`paint_image`).
//! - Textos, cuentas atrás, chat y alertas se rasterizan con `cosmic-text` + `tiny-skia`
//!   y las imágenes (PNG/JPEG/WebP/SVG) se cargan en segundo plano con `image` + `resvg`.

use super::sys::{BufferPool, ColorMatrix, PIXEL_FORMAT_BGRA, PIXEL_FORMAT_NV12_VIDEO, PixelBuffer};
use crate::config::{
    ChatBackground, ChatFeed, ChatHighlight, ChatMessage, ChatOverlayStyle, Countdown, CountdownFont, CountdownStyle,
    CountdownWeight, Mask, Scene, Source, SourceKind, TwitchAlert, TwitchAlertStyle, contain,
};
use bytemuck::{Pod, Zeroable};
use cosmic_text::{Attrs, Buffer as TextBuffer, Color as TextColor, Family, FontSystem, Metrics, Shaping, SwashCache, Weight, Wrap};
use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::Relaxed};
use std::time::{Duration, Instant};
use tiny_skia::{FillRule, Paint, PathBuilder, Pixmap, Rect, Transform};

pub(crate) static MEASURE_METAL: AtomicBool = AtomicBool::new(false);
pub(crate) static METAL_NS: AtomicU64 = AtomicU64::new(0);
pub(crate) static SCALED_PREVIEWS: AtomicU64 = AtomicU64::new(0);

const FULL_REGION: [f32; 4] = [0.0, 0.0, 1.0, 1.0];
const HIDDEN_IMAGES_BYTES: u64 = 256 * 1024 * 1024;
const CHAT_ENTRANCE: Duration = Duration::from_millis(280);
const CHAT_EXIT: Duration = Duration::from_millis(220);
const ALERT_ENTRANCE: Duration = Duration::from_millis(700);
const ALERT_EXIT: Duration = Duration::from_millis(300);

// ---------- WGSL Shaders ----------

const LAYER_SHADER: &str = r#"
struct Uniforms {
    rect: vec4<f32>,    // clip space x0, y0, x1, y1
    color: vec4<f32>,   // r, g, b, a (solid color)
    decode: vec4<f32>,  // y_offset, y_scale, c_scale, opacity
    region: vec4<f32>,  // u0, v0, u1, v1
    modes: vec4<i32>,   // x: src (0=color, 1=BGRA, 2=NV12), y: src_color (bit0=BT.709), z: reserved, w: reserved
    shape: vec4<f32>,   // shape w, h, radius, border_width (in dst px)
    quad: vec4<f32>,    // quad w, h, shadow_blur, shadow_opacity
    border: vec4<f32>,  // border rgb + unused
    fx: vec4<i32>,      // x: shape(1)/fade(2), y: has_person_mask, z: is_shadow, w: has_crop
};

@group(0) @binding(0) var<uniform> u: Uniforms;
@group(0) @binding(1) var tex0: texture_2d<f32>;
@group(0) @binding(2) var tex1: texture_2d<f32>;
@group(0) @binding(3) var tex2: texture_2d<f32>;
@group(0) @binding(4) var smp: sampler;

struct VertexOut {
    @builtin(position) pos: vec4<f32>,
    @location(0) uv: vec2<f32>,
    @location(1) local: vec2<f32>,
};

@vertex
fn vs_main(@builtin(vertex_index) vid: u32) -> VertexOut {
    var unit = array<vec2<f32>, 6>(
        vec2<f32>(0.0, 0.0), vec2<f32>(1.0, 0.0), vec2<f32>(0.0, 1.0),
        vec2<f32>(1.0, 0.0), vec2<f32>(1.0, 1.0), vec2<f32>(0.0, 1.0),
    );
    let p = unit[vid];
    var out: VertexOut;
    out.pos = vec4<f32>(mix(u.rect.x, u.rect.z, p.x), mix(u.rect.y, u.rect.w, p.y), 0.0, 1.0);
    out.uv = mix(u.region.xy, u.region.zw, p);
    out.local = p;
    return out;
}

fn clamp_uv(uv: vec2<f32>, dims: vec2<f32>) -> vec2<f32> {
    if (u.fx.w == 0) {
        return uv;
    }
    let half = vec2<f32>(0.5) / max(dims, vec2<f32>(1.0));
    let mid = (u.region.xy + u.region.zw) * 0.5;
    let lo = min(u.region.xy + half, mid);
    let hi = max(u.region.zw - half, mid);
    return clamp(uv, lo, hi);
}

fn sample_lanczos(t: texture_2d<f32>, uv: vec2<f32>) -> vec4<f32> {
    let dims = vec2<f32>(textureDimensions(t));
    let dst_step = (u.region.zw - u.region.xy) / max(u.quad.xy, vec2<f32>(1.0));
    let scale = dst_step * dims;
    if (max(scale.x, scale.y) <= 1.25) {
        return textureSample(t, smp, clamp_uv(uv, dims));
    }
    let off = array<f32, 4>(-1.25, -0.4167, 0.4167, 1.25);
    let w = array<f32, 4>(-0.0704, 0.5704, 0.5704, -0.0704);
    var sum = vec4<f32>(0.0);
    for (var j: i32 = 0; j < 4; j = j + 1) {
        var row = vec4<f32>(0.0);
        for (var i: i32 = 0; i < 4; i = i + 1) {
            let p = clamp_uv(uv + vec2<f32>(off[i] * dst_step.x, off[j] * dst_step.y), dims);
            row = row + textureSample(t, smp, p) * w[i];
        }
        sum = sum + row * w[j];
    }
    return clamp(sum, vec4<f32>(0.0), vec4<f32>(1.0));
}

fn sd_rounded_box(p: vec2<f32>, half_size: vec2<f32>, radius: f32) -> f32 {
    let r = min(radius, min(half_size.x, half_size.y));
    let q = abs(p) - half_size + vec2<f32>(r);
    return length(max(q, vec2<f32>(0.0))) + min(max(q.x, q.y), 0.0) - r;
}

@fragment
fn fs_main(in: VertexOut) -> @location(0) vec4<f32> {
    let opacity = u.decode.w;

    // Shadow layer
    if (u.fx.z != 0) {
        let blur = max(u.quad.z, 1.0);
        let p = (in.local - vec2<f32>(0.5)) * u.quad.xy;
        let d = sd_rounded_box(p, u.shape.xy * 0.5, u.shape.z);
        let a = (1.0 - smoothstep(-blur * 0.35, blur * 1.15, d)) * u.quad.w * opacity;
        return vec4<f32>(0.0, 0.0, 0.0, a);
    }

    var rgba = vec4<f32>(0.0, 0.0, 0.0, 1.0);
    if (u.modes.x == 0) {
        rgba = vec4<f32>(u.color.rgb, 1.0);
    } else if (u.modes.x == 1) {
        let s = sample_lanczos(tex0, in.uv);
        // Unpremultiply if needed? Buffers are stored straight or premultiplied BGRA.
        // Here our rasterized buffers are straight RGBA/BGRA (or premul with standard over).
        rgba = s;
    } else {
        let y_raw = sample_lanczos(tex0, in.uv).r;
        let uv_raw = sample_lanczos(tex1, in.uv).rg;
        let yv = (y_raw - u.decode.x) * u.decode.y;
        let cb = (uv_raw.x - 0.5) * u.decode.z;
        let cr = (uv_raw.y - 0.5) * u.decode.z;
        var rgb: vec3<f32>;
        if ((u.modes.y & 1) != 0) {
            // BT.709
            rgb = vec3<f32>(
                yv + 1.5748 * cr,
                yv - 0.1873 * cb - 0.4681 * cr,
                yv + 1.8556 * cb,
            );
        } else {
            // BT.601
            rgb = vec3<f32>(
                yv + 1.402 * cr,
                yv - 0.344136 * cb - 0.714136 * cr,
                yv + 1.772 * cb,
            );
        }
        rgba = vec4<f32>(clamp(rgb, vec3<f32>(0.0), vec3<f32>(1.0)), 1.0);
    }

    var alpha = rgba.a * opacity;

    if (u.fx.y != 0) {
        let mask_val = textureSample(tex2, smp, in.uv).r;
        alpha = alpha * mask_val;
    }

    if (u.fx.x == 1) {
        let p = (in.local - vec2<f32>(0.5)) * u.quad.xy;
        let d = sd_rounded_box(p, u.shape.xy * 0.5, u.shape.z);
        let shape_a = 1.0 - smoothstep(-0.75, 0.75, d);
        alpha = alpha * shape_a;
        let bw = u.shape.w;
        if (bw > 0.0) {
            let border_t = smoothstep(-bw - 0.75, -bw + 0.75, d);
            rgba = vec4<f32>(mix(rgba.rgb, u.border.rgb, border_t), rgba.a);
        }
    } else if (u.fx.x == 2) {
        let fade_a = smoothstep(u.shape.x, u.shape.y, in.local.y);
        alpha = alpha * fade_a;
    }

    return vec4<f32>(rgba.rgb, alpha);
}
"#;

const CONVERT_SHADER: &str = r#"
@group(0) @binding(0) var src_tex: texture_2d<f32>;
@group(0) @binding(1) var smp: sampler;

struct VertexOut {
    @builtin(position) pos: vec4<f32>,
    @location(0) uv: vec2<f32>,
};

@vertex
fn vs_full(@builtin(vertex_index) vid: u32) -> VertexOut {
    var pos = array<vec2<f32>, 3>(
        vec2<f32>(-1.0, -1.0),
        vec2<f32>(3.0, -1.0),
        vec2<f32>(-1.0, 3.0),
    );
    var out: VertexOut;
    out.pos = vec4<f32>(pos[vid], 0.0, 1.0);
    out.uv = vec2<f32>((pos[vid].x + 1.0) * 0.5, (1.0 - pos[vid].y) * 0.5);
    return out;
}

@fragment
fn fs_blit(in: VertexOut) -> @location(0) vec4<f32> {
    return textureSample(src_tex, smp, in.uv);
}

@fragment
fn fs_y_709_video(in: VertexOut) -> @location(0) vec4<f32> {
    let rgb = textureSample(src_tex, smp, in.uv).rgb;
    let y = 0.2126 * rgb.r + 0.7152 * rgb.g + 0.0722 * rgb.b;
    let yv = 16.0 / 255.0 + y * (219.0 / 255.0);
    return vec4<f32>(yv, 0.0, 0.0, 1.0);
}

@fragment
fn fs_cbcr_709_video(in: VertexOut) -> @location(0) vec4<f32> {
    let rgb = textureSample(src_tex, smp, in.uv).rgb;
    let y = 0.2126 * rgb.r + 0.7152 * rgb.g + 0.0722 * rgb.b;
    let cb = (rgb.b - y) / 1.8556;
    let cr = (rgb.r - y) / 1.5748;
    let cbv = 128.0 / 255.0 + cb * (224.0 / 255.0);
    let crv = 128.0 / 255.0 + cr * (224.0 / 255.0);
    return vec4<f32>(cbv, crv, 0.0, 1.0);
}
"#;

#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable)]
struct Uniforms {
    rect: [f32; 4],
    color: [f32; 4],
    decode: [f32; 4],
    region: [f32; 4],
    modes: [i32; 4],
    shape: [f32; 4],
    quad: [f32; 4],
    border: [f32; 4],
    fx: [i32; 4],
}

// ---------- Public Types (API-compatible with macOS compositor.rs) ----------

pub struct SourceFrame {
    pub stamp: u64,
    pub frame: PixelBuffer,
    pub person: Option<PixelBuffer>,
}

#[derive(Clone, Copy)]
struct Shape {
    w: f32,
    h: f32,
    radius: f32,
    border: f32,
    border_rgb: u32,
}

#[derive(Clone, Default)]
struct LayerFx {
    person: Option<PixelBuffer>,
    shape: Option<Shape>,
    shadow: Option<(f32, f32)>,
    fade: Option<(f32, f32)>,
}

#[derive(Clone)]
enum LayerContent {
    Color(u32),
    Frame(PixelBuffer),
}

#[derive(Clone)]
pub struct Layer {
    content: LayerContent,
    x: f32,
    y: f32,
    w: f32,
    h: f32,
    opacity: f32,
    region: [f32; 4],
    fx: LayerFx,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Target {
    Program,
    Preview(u32, u32),
}

/// Capas que sólo van a Twitch, para ponerlas encima del frame común.
pub struct TwitchLayers {
    pub layers: Vec<Layer>,
    pub preview_only: bool,
}

/// Recursos GPU compartidos entre el lienzo principal y el vertical.
/// Mantiene el nombre `MetalResources` para compartir `core.rs` sin cambios.
#[derive(Clone)]
pub struct MetalResources {
    device: Arc<wgpu::Device>,
    queue: Arc<wgpu::Queue>,
    adapter_name: String,
    layer_bgl: Arc<wgpu::BindGroupLayout>,
    layer_pipeline: Arc<wgpu::RenderPipeline>,
    conv_bgl: Arc<wgpu::BindGroupLayout>,
    blit_pipeline: Arc<wgpu::RenderPipeline>,
    y_pipeline: Arc<wgpu::RenderPipeline>,
    cbcr_pipeline: Arc<wgpu::RenderPipeline>,
    sampler: Arc<wgpu::Sampler>,
    dummy_tex: Arc<wgpu::TextureView>,
}

impl MetalResources {
    pub fn prepare() -> Option<Self> {
        // Probar Vulkan solo primero: inicializar GL a la vez carga EGL aunque se elija
        // Vulkan y provoca panics en `khronos-egl` al destruir el contexto en NVIDIA.
        let (backend_name, adapter, device, queue) = [wgpu::Backends::VULKAN, wgpu::Backends::GL]
            .into_iter()
            .find_map(|backends| {
                let backend_name = if backends == wgpu::Backends::VULKAN { "Vulkan" } else { "GL" };
                let instance = wgpu::Instance::new(wgpu::InstanceDescriptor {
                    backends,
                    ..wgpu::InstanceDescriptor::new_without_display_handle()
                });
                let adapter = match pollster::block_on(instance.request_adapter(&wgpu::RequestAdapterOptions {
                    power_preference: wgpu::PowerPreference::HighPerformance,
                    ..Default::default()
                })) {
                    Ok(adapter) => adapter,
                    Err(e) => {
                        log::warn!("Compositor {backend_name}: no se encontró adaptador GPU ({e})");
                        return None;
                    }
                };
                let name = adapter.get_info().name;
                match pollster::block_on(adapter.request_device(&wgpu::DeviceDescriptor {
                    label: Some("midulive-compositor"),
                    required_features: wgpu::Features::empty(),
                    required_limits: wgpu::Limits::downlevel_defaults().using_resolution(adapter.limits()),
                    ..Default::default()
                })) {
                    Ok((device, queue)) => Some((backend_name, adapter, device, queue)),
                    Err(e) => {
                        log::error!("Compositor {backend_name}: no se pudo abrir el dispositivo '{name}' ({e})");
                        None
                    }
                }
            })?;
        let adapter_name = adapter.get_info().name;
        device.on_uncaptured_error(Arc::new(move |err| {
            log::error!("Compositor {backend_name} (error no capturado): {err}");
        }));

        let layer_module = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("layer-shader"),
            source: wgpu::ShaderSource::Wgsl(LAYER_SHADER.into()),
        });
        let conv_module = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("convert-shader"),
            source: wgpu::ShaderSource::Wgsl(CONVERT_SHADER.into()),
        });

        let layer_bgl = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("layer-bgl"),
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
                tex_entry(1),
                tex_entry(2),
                tex_entry(3),
                wgpu::BindGroupLayoutEntry {
                    binding: 4,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Filtering),
                    count: None,
                },
            ],
        });

        let layer_pl_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("layer-pl-layout"),
            bind_group_layouts: &[Some(&layer_bgl)],
            immediate_size: 0,
        });

        let layer_pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("layer-pipeline"),
            layout: Some(&layer_pl_layout),
            vertex: wgpu::VertexState {
                module: &layer_module,
                entry_point: Some("vs_main"),
                compilation_options: Default::default(),
                buffers: &[],
            },
            fragment: Some(wgpu::FragmentState {
                module: &layer_module,
                entry_point: Some("fs_main"),
                compilation_options: Default::default(),
                targets: &[Some(wgpu::ColorTargetState {
                    format: wgpu::TextureFormat::Bgra8Unorm,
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

        let conv_bgl = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("conv-bgl"),
            entries: &[
                tex_entry(0),
                wgpu::BindGroupLayoutEntry {
                    binding: 1,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Filtering),
                    count: None,
                },
            ],
        });
        let conv_pl_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("conv-pl-layout"),
            bind_group_layouts: &[Some(&conv_bgl)],
            immediate_size: 0,
        });

        let make_conv = |label, entry, format| {
            device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
                label: Some(label),
                layout: Some(&conv_pl_layout),
                vertex: wgpu::VertexState {
                    module: &conv_module,
                    entry_point: Some("vs_full"),
                    compilation_options: Default::default(),
                    buffers: &[],
                },
                fragment: Some(wgpu::FragmentState {
                    module: &conv_module,
                    entry_point: Some(entry),
                    compilation_options: Default::default(),
                    targets: &[Some(wgpu::ColorTargetState {
                        format,
                        blend: None,
                        write_mask: wgpu::ColorWrites::ALL,
                    })],
                }),
                primitive: wgpu::PrimitiveState::default(),
                depth_stencil: None,
                multisample: wgpu::MultisampleState::default(),
                multiview_mask: None,
                cache: None,
            })
        };

        let blit_pipeline = make_conv("blit-pipeline", "fs_blit", wgpu::TextureFormat::Bgra8Unorm);
        let y_pipeline = make_conv("y-pipeline", "fs_y_709_video", wgpu::TextureFormat::R8Unorm);
        let cbcr_pipeline = make_conv("cbcr-pipeline", "fs_cbcr_709_video", wgpu::TextureFormat::Rg8Unorm);

        let sampler = device.create_sampler(&wgpu::SamplerDescriptor {
            label: Some("linear-clamp"),
            address_mode_u: wgpu::AddressMode::ClampToEdge,
            address_mode_v: wgpu::AddressMode::ClampToEdge,
            address_mode_w: wgpu::AddressMode::ClampToEdge,
            mag_filter: wgpu::FilterMode::Linear,
            min_filter: wgpu::FilterMode::Linear,
            ..Default::default()
        });

        let dummy = device.create_texture(&wgpu::TextureDescriptor {
            label: Some("dummy-1x1"),
            size: wgpu::Extent3d { width: 1, height: 1, depth_or_array_layers: 1 },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: wgpu::TextureFormat::Bgra8Unorm,
            usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
            view_formats: &[],
        });
        queue.write_texture(
            dummy.as_image_copy(),
            &[0, 0, 0, 255],
            wgpu::TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(4), rows_per_image: Some(1) },
            wgpu::Extent3d { width: 1, height: 1, depth_or_array_layers: 1 },
        );
        let dummy_tex = dummy.create_view(&Default::default());

        log::info!("Compositor {backend_name} inicializado: {adapter_name}");
        Some(Self {
            device: Arc::new(device),
            queue: Arc::new(queue),
            adapter_name,
            layer_bgl: Arc::new(layer_bgl),
            layer_pipeline: Arc::new(layer_pipeline),
            conv_bgl: Arc::new(conv_bgl),
            blit_pipeline: Arc::new(blit_pipeline),
            y_pipeline: Arc::new(y_pipeline),
            cbcr_pipeline: Arc::new(cbcr_pipeline),
            sampler: Arc::new(sampler),
            dummy_tex: Arc::new(dummy_tex),
        })
    }
}

fn tex_entry(binding: u32) -> wgpu::BindGroupLayoutEntry {
    wgpu::BindGroupLayoutEntry {
        binding,
        visibility: wgpu::ShaderStages::FRAGMENT,
        ty: wgpu::BindingType::Texture {
            sample_type: wgpu::TextureSampleType::Float { filterable: true },
            view_dimension: wgpu::TextureViewDimension::D2,
            multisampled: false,
        },
        count: None,
    }
}

/// Resultado de un envío GPU listo para recolectar en `complete_render`.
pub struct PendingRender {
    buffer: PixelBuffer,
    preview: Option<PixelBuffer>,
}

// ---------- Image & Overlay Cache ----------

struct Raster {
    buffer: PixelBuffer,
}

#[derive(PartialEq)]
enum ImageDetail {
    Static,
    Countdown { seconds: u64, finished: bool },
    Chat(Arc<ChatHighlight>, f32),
    TwitchAlert(Arc<TwitchAlert>, f32),
}

struct CachedImage {
    kind: SourceKind,
    detail: ImageDetail,
    raster: Option<Rc<Raster>>,
    hidden_since: Option<Instant>,
    loading: Option<std::sync::mpsc::Receiver<Option<PixelBuffer>>>,
}

#[derive(Default)]
struct SharedImages {
    entries: HashMap<u64, Vec<CachedImage>>,
    loaded_seq: u64,
    ready: Arc<AtomicBool>,
    last_trim: Option<Instant>,
}

type ImageCache = Rc<RefCell<SharedImages>>;

#[derive(Clone, Copy)]
struct ChatPose {
    drop: f32,
    opacity: f32,
}

impl ChatPose {
    const RESTED: Self = Self { drop: 0.0, opacity: 1.0 };

    fn entrance(elapsed: Duration) -> Self {
        let t = (elapsed.as_secs_f32() / CHAT_ENTRANCE.as_secs_f32()).clamp(0.0, 1.0);
        let e = super::core::ease(t);
        Self { drop: 1.0 - e, opacity: e }
    }

    fn leaving(self, elapsed: Duration) -> Option<Self> {
        let t = elapsed.as_secs_f32() / CHAT_EXIT.as_secs_f32();
        (t < 1.0).then(|| Self {
            drop: self.drop + (1.0 - self.drop) * t * t,
            opacity: self.opacity * (1.0 - super::core::ease(t)),
        })
    }

    fn alert_entrance(elapsed: Duration) -> Self {
        const STIFFNESS: f32 = 8.0;
        let t = elapsed.as_secs_f32() / ALERT_ENTRANCE.as_secs_f32();
        if t >= 1.0 {
            return Self::RESTED;
        }
        let spring = |t: f32| (1.0 + STIFFNESS * t) * (-STIFFNESS * t).exp();
        Self { drop: (spring(t) - spring(1.0)) / (1.0 - spring(1.0)), opacity: super::core::ease(t * 3.0) }
    }

    fn alert_leaving(self, elapsed: Duration) -> Option<Self> {
        let t = elapsed.as_secs_f32() / ALERT_EXIT.as_secs_f32();
        (t < 1.0).then(|| Self {
            drop: self.drop + (1.0 - self.drop) * t * t,
            opacity: self.opacity * (1.0 - super::core::ease(t)),
        })
    }
}

struct DepartingChat {
    chat: Arc<ChatHighlight>,
    since: Instant,
    from: ChatPose,
}

#[derive(Default)]
struct ShownAlert {
    current: Option<Arc<TwitchAlert>>,
    since: Option<Instant>,
    leaving: Option<(Arc<TwitchAlert>, Instant, ChatPose)>,
    settling: bool,
}

impl ShownAlert {
    fn entrance(&self, clock: Instant) -> ChatPose {
        self.since.map_or(ChatPose::RESTED, |since| ChatPose::alert_entrance(clock.saturating_duration_since(since)))
    }

    fn shown(&self, clock: Instant) -> Option<(Arc<TwitchAlert>, ChatPose)> {
        if let Some((alert, since, from)) = &self.leaving
            && let Some(pose) = from.alert_leaving(clock.saturating_duration_since(*since))
        {
            return Some((alert.clone(), pose));
        }
        self.current.as_ref().map(|alert| (alert.clone(), self.entrance(clock)))
    }

    fn animating(&self, clock: Instant) -> bool {
        match &self.current {
            Some(_) => self.since.is_some_and(|since| clock < since + ALERT_ENTRANCE),
            None => self.leaving.as_ref().is_some_and(|(_, since, _)| clock < *since + ALERT_EXIT),
        }
    }

    fn set(&mut self, alert: Option<Arc<TwitchAlert>>, clock: Instant) {
        if self.current == alert {
            return;
        }
        let same = matches!((&self.current, &alert), (Some(old), Some(new)) if old.key == new.key);
        if !same {
            let pose = self.entrance(clock);
            if let Some(old) = self.current.take().filter(|_| pose.opacity > 0.0) {
                self.leaving = Some((old, clock, pose));
            }
            let free = self.leaving.as_ref().map_or(clock, |(_, since, _)| clock.max(*since + ALERT_EXIT));
            self.since = alert.is_some().then_some(free);
            self.settling = true;
        }
        self.current = alert;
    }
}

struct FeedCache {
    style: ChatFeed,
    width: u32,
    height: u32,
    last_count: usize,
    last_key: u64,
    live: bool,
    buffer: Option<PixelBuffer>,
}

// ---------- GPU Target Cache ----------

struct RenderTargets {
    w: u32,
    h: u32,
    bgra: wgpu::Texture,
    bgra_view: wgpu::TextureView,
    y_tex: wgpu::Texture,
    y_view: wgpu::TextureView,
    cbcr_tex: wgpu::Texture,
    cbcr_view: wgpu::TextureView,
    y_readback: wgpu::Buffer,
    y_bpr: u32,
    cbcr_readback: wgpu::Buffer,
    cbcr_bpr: u32,
    bgra_readback: wgpu::Buffer,
    bgra_bpr: u32,
}

impl RenderTargets {
    fn new(device: &wgpu::Device, w: u32, h: u32) -> Self {
        let make_tex = |label, tw: u32, th: u32, format| {
            let tex = device.create_texture(&wgpu::TextureDescriptor {
                label: Some(label),
                size: wgpu::Extent3d { width: tw.max(1), height: th.max(1), depth_or_array_layers: 1 },
                mip_level_count: 1,
                sample_count: 1,
                dimension: wgpu::TextureDimension::D2,
                format,
                usage: wgpu::TextureUsages::RENDER_ATTACHMENT
                    | wgpu::TextureUsages::TEXTURE_BINDING
                    | wgpu::TextureUsages::COPY_SRC,
                view_formats: &[],
            });
            let view = tex.create_view(&Default::default());
            (tex, view)
        };
        let (bgra, bgra_view) = make_tex("canvas-bgra", w, h, wgpu::TextureFormat::Bgra8Unorm);
        let (y_tex, y_view) = make_tex("canvas-y", w, h, wgpu::TextureFormat::R8Unorm);
        let uw = w.div_ceil(2);
        let uh = h.div_ceil(2);
        let (cbcr_tex, cbcr_view) = make_tex("canvas-cbcr", uw, uh, wgpu::TextureFormat::Rg8Unorm);

        let y_bpr = align256(w);
        let cbcr_bpr = align256(uw * 2);
        let bgra_bpr = align256(w * 4);

        let make_rb = |label, size| {
            device.create_buffer(&wgpu::BufferDescriptor {
                label: Some(label),
                size,
                usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
                mapped_at_creation: false,
            })
        };

        Self {
            w,
            h,
            bgra,
            bgra_view,
            y_tex,
            y_view,
            cbcr_tex,
            cbcr_view,
            y_readback: make_rb("y-rb", u64::from(y_bpr) * u64::from(h.max(1))),
            y_bpr,
            cbcr_readback: make_rb("cbcr-rb", u64::from(cbcr_bpr) * u64::from(uh.max(1))),
            cbcr_bpr,
            bgra_readback: make_rb("bgra-rb", u64::from(bgra_bpr) * u64::from(h.max(1))),
            bgra_bpr,
        }
    }
}

struct PreviewTarget {
    w: u32,
    h: u32,
    tex: wgpu::Texture,
    view: wgpu::TextureView,
    readback: wgpu::Buffer,
    bpr: u32,
}

impl PreviewTarget {
    fn new(device: &wgpu::Device, w: u32, h: u32) -> Self {
        let tex = device.create_texture(&wgpu::TextureDescriptor {
            label: Some("preview-bgra"),
            size: wgpu::Extent3d { width: w.max(1), height: h.max(1), depth_or_array_layers: 1 },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: wgpu::TextureFormat::Bgra8Unorm,
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC,
            view_formats: &[],
        });
        let view = tex.create_view(&Default::default());
        let bpr = align256(w * 4);
        let readback = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("preview-rb"),
            size: u64::from(bpr) * u64::from(h.max(1)),
            usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
            mapped_at_creation: false,
        });
        Self { w, h, tex, view, readback, bpr }
    }
}

fn align256(bytes: u32) -> u32 {
    let a = wgpu::COPY_BYTES_PER_ROW_ALIGNMENT;
    bytes.div_ceil(a) * a
}

// ---------- Compositor ----------

pub struct Compositor {
    gpu: MetalResources,
    canvas: (u32, u32),
    targets: Option<RenderTargets>,
    preview_target: Option<PreviewTarget>,
    out_pool: Option<BufferPool>,
    preview_pool: Option<BufferPool>,
    cache: ImageCache,
    seen_loaded_seq: u64,
    spare_layers: Vec<Layer>,
    pub native_sizes: HashMap<u64, (f32, f32)>,
    sizes_changed: bool,
    chat: Option<Arc<ChatHighlight>>,
    chat_since: Option<Instant>,
    chat_leaving: Vec<DepartingChat>,
    clock: Instant,
    chat_settling: bool,
    pub chat_rect: Option<(f32, f32, f32, f32)>,
    feeds: HashMap<u64, FeedCache>,
    feed_messages: Arc<Vec<ChatMessage>>,
    feed_live: bool,
    alert: ShownAlert,
    twitch_layers: Vec<Layer>,
    twitch_preview_only: bool,
}

impl Compositor {
    pub fn new(gpu: MetalResources) -> Self {
        Self {
            gpu,
            canvas: (1920, 1080),
            targets: None,
            preview_target: None,
            out_pool: None,
            preview_pool: None,
            cache: Rc::new(RefCell::new(SharedImages::default())),
            seen_loaded_seq: 0,
            spare_layers: Vec::new(),
            native_sizes: HashMap::new(),
            sizes_changed: false,
            chat: None,
            chat_since: None,
            chat_leaving: Vec::new(),
            clock: Instant::now(),
            chat_settling: false,
            chat_rect: None,
            feeds: HashMap::new(),
            feed_messages: Arc::new(Vec::new()),
            feed_live: false,
            alert: ShownAlert::default(),
            twitch_layers: Vec::new(),
            twitch_preview_only: false,
        }
    }

    pub fn renderer(&self) -> super::gpu::Renderer {
        super::gpu::Renderer::Vulkan { name: self.gpu.adapter_name.clone() }
    }

    pub fn set_canvas(&mut self, width: u32, height: u32) {
        let size = (width.max(2), height.max(2));
        if self.canvas != size {
            self.canvas = size;
            self.targets = None;
            self.out_pool = None;
        }
    }

    pub fn release_unused_pools(&mut self, program: bool, preview: bool) {
        if !program {
            self.out_pool = None;
        }
        if !preview {
            self.preview_pool = None;
            self.preview_target = None;
        }
    }

    pub fn finish_transition(&self) {}

    pub fn share_images(&mut self, other: &Compositor) {
        self.cache = other.cache.clone();
    }

    pub fn trim_hidden(&self, now: Instant) {
        let mut cache = self.cache.borrow_mut();
        if cache.last_trim.is_some_and(|t| now.saturating_duration_since(t) < Duration::from_secs(5)) {
            return;
        }
        cache.last_trim = Some(now);
        cache.entries.retain(|_, entries| {
            entries.retain(|e| e.hidden_since.is_none_or(|t| now.saturating_duration_since(t).as_secs() < 180));
            !entries.is_empty()
        });
        let mut hidden: Vec<(Instant, u64, u64)> = cache
            .entries
            .iter()
            .flat_map(|(id, entries)| {
                entries.iter().filter_map(move |e| {
                    let r = e.raster.as_ref()?;
                    Some((e.hidden_since?, *id, r.buffer.width() as u64 * r.buffer.height() as u64 * 4))
                })
            })
            .collect();
        let mut bytes: u64 = hidden.iter().map(|(.., s)| *s).sum();
        hidden.sort_by_key(|(since, ..)| *since);
        for (_, id, size) in hidden {
            if bytes <= HIDDEN_IMAGES_BYTES {
                break;
            }
            if let Some(entries) = cache.entries.get_mut(&id) {
                entries.retain(|e| e.hidden_since.is_none());
                if entries.is_empty() {
                    cache.entries.remove(&id);
                }
            }
            bytes = bytes.saturating_sub(size);
        }
    }

    pub fn clear_images(&self) {
        self.cache.borrow_mut().entries.clear();
    }

    pub fn retain_sources(&mut self, keep: &HashMap<u64, bool>, chat: Option<Arc<ChatHighlight>>) {
        let now = self.clock;
        if self.chat != chat {
            let same = matches!((&self.chat, &chat), (Some(old), Some(new)) if old.key == new.key);
            if !same {
                if let Some(old) = self.chat.take() {
                    let from = self
                        .chat_since
                        .map_or(ChatPose::RESTED, |s| ChatPose::entrance(now.saturating_duration_since(s)));
                    self.chat_leaving.push(DepartingChat { chat: old, since: now, from });
                }
                self.chat_since = chat.is_some().then_some(now);
                self.chat_settling = true;
            }
            self.chat = chat;
        }
        let mut cache = self.cache.borrow_mut();
        cache.entries.retain(|id, entries| {
            match keep.get(id) {
                Some(&visible) => {
                    for e in entries.iter_mut() {
                        e.hidden_since = if visible { None } else { e.hidden_since.or(Some(now)) };
                    }
                    true
                }
                None => false,
            }
        });
        self.feeds.retain(|id, _| keep.contains_key(id));
        self.native_sizes.retain(|id, _| keep.contains_key(id));
    }

    pub fn take_sizes_changed(&mut self) -> bool {
        std::mem::take(&mut self.sizes_changed)
    }

    pub fn set_clock(&mut self, tick: Instant) {
        self.clock = tick;
        self.chat_leaving.retain(|d| d.from.leaving(tick.saturating_duration_since(d.since)).is_some());
    }

    pub fn set_twitch_alert(&mut self, alert: Option<Arc<TwitchAlert>>) {
        self.alert.set(alert, self.clock);
    }

    pub fn take_twitch_layers(&mut self) -> Option<TwitchLayers> {
        let layers = std::mem::take(&mut self.twitch_layers);
        let preview_only = std::mem::take(&mut self.twitch_preview_only);
        (!layers.is_empty()).then_some(TwitchLayers { layers, preview_only })
    }

    pub fn recycle_alert_layers(&mut self, mut layers: Vec<Layer>) {
        layers.clear();
        self.twitch_layers = layers;
    }

    pub fn append_live_alert(&mut self, layers: &mut Vec<Layer>) {
        if !self.twitch_preview_only {
            layers.append(&mut self.twitch_layers);
        }
    }

    pub fn needs_alert_variant(&self, twitch_only: bool) -> bool {
        self.alert.shown(self.clock).is_some_and(|(alert, _)| !twitch_only || alert.test)
    }

    pub fn poll_images(&self) {
        let mut cache = self.cache.borrow_mut();
        if !cache.ready.swap(false, Relaxed) {
            return;
        }
        let mut any = false;
        for entries in cache.entries.values_mut() {
            for e in entries.iter_mut() {
                if let Some(rx) = &e.loading
                    && let Ok(buf) = rx.try_recv()
                {
                    e.raster = buf.map(|buffer| Rc::new(Raster { buffer }));
                    e.loading = None;
                    any = true;
                }
            }
        }
        if any {
            cache.loaded_seq = cache.loaded_seq.wrapping_add(1);
        }
    }

    pub fn has_fresh_images(&mut self) -> bool {
        let seq = self.cache.borrow().loaded_seq;
        if seq != self.seen_loaded_seq {
            self.seen_loaded_seq = seq;
            true
        } else {
            false
        }
    }

    pub fn animating(&self) -> bool {
        let chat_in = self.chat.is_some()
            && self.chat_since.is_some_and(|s| self.clock < s + CHAT_ENTRANCE);
        let chat_out = !self.chat_leaving.is_empty();
        chat_in || chat_out || self.alert.animating(self.clock)
    }

    pub fn needs_chat_settle(&self) -> bool {
        self.chat_settling || self.alert.settling
    }

    pub fn update_feeds(&mut self, messages: &Arc<Vec<ChatMessage>>, live: bool) -> bool {
        let changed = !Arc::ptr_eq(&self.feed_messages, messages) || self.feed_live != live;
        if changed {
            self.feed_messages = messages.clone();
            self.feed_live = live;
        }
        changed
    }

    pub fn recycle_layers(&mut self, mut layers: Vec<Layer>) {
        layers.clear();
        self.spare_layers = layers;
    }

    pub fn full_layer(&self, frame: PixelBuffer, opacity: f32) -> Layer {
        Layer {
            content: LayerContent::Frame(frame),
            x: 0.0,
            y: 0.0,
            w: self.canvas.0 as f32,
            h: self.canvas.1 as f32,
            opacity,
            region: FULL_REGION,
            fx: LayerFx::default(),
        }
    }

    /// Capa que cubre todo el lienzo manteniendo relación de aspecto (centrada, estilo cover)
    /// para vídeos Stinger en lienzos horizontales y verticales.
    pub fn cover_layer(&self, frame: PixelBuffer, opacity: f32) -> Layer {
        let (cw, ch) = (self.canvas.0.max(1) as f32, self.canvas.1.max(1) as f32);
        let (fw, fh) = (frame.width().max(1) as f32, frame.height().max(1) as f32);
        let scale = (cw / fw).max(ch / fh);
        let (w, h) = (fw * scale, fh * scale);
        Layer {
            content: LayerContent::Frame(frame),
            x: (cw - w) * 0.5,
            y: (ch - h) * 0.5,
            w,
            h,
            opacity,
            region: FULL_REGION,
            fx: LayerFx::default(),
        }
    }

    fn note_size(&mut self, id: u64, size: (f32, f32)) {
        if self.native_sizes.get(&id).copied() != Some(size) {
            self.native_sizes.insert(id, size);
            self.sizes_changed = true;
        }
    }

    pub fn compose(&mut self, scene: &Scene, frame_for: impl FnMut(usize) -> Option<SourceFrame>) -> Vec<Layer> {
        self.compose_at(scene, crate::config::now_ms(), frame_for)
    }

    pub fn compose_at(
        &mut self,
        scene: &Scene,
        now_ms: u64,
        mut frame_for: impl FnMut(usize) -> Option<SourceFrame>,
    ) -> Vec<Layer> {
        let mut layers = std::mem::take(&mut self.spare_layers);
        layers.clear();
        self.twitch_layers.clear();
        self.twitch_preview_only = false;
        self.chat_rect = None;
        self.chat_settling = false;
        self.alert.settling = false;

        for (idx, source) in scene.sources.iter().enumerate() {
            if !source.visible || source.opacity <= 0.001 || source.w <= 0.5 || source.h <= 0.5 {
                continue;
            }
            match &source.kind {
                SourceKind::Color { rgb } => {
                    push_styled_layer(
                        &mut layers,
                        LayerContent::Color(*rgb),
                        (source.x, source.y, source.w, source.h),
                        source.opacity,
                        FULL_REGION,
                        source,
                        None,
                    );
                }
                SourceKind::Display { .. }
                | SourceKind::Window { .. }
                | SourceKind::Camera { .. }
                | SourceKind::Video { .. }
                | SourceKind::Browser(_) => {
                    let Some(sf) = frame_for(idx) else { continue };
                    let native = (sf.frame.width() as f32, sf.frame.height() as f32);
                    if native.0 < 1.0 || native.1 < 1.0 {
                        continue;
                    }
                    self.note_size(source.id, native);
                    let visible = source.crop.visible(native);
                    let region = source.crop.uv(native);
                    let (rect, _) = contain((source.x, source.y, source.w, source.h), visible);
                    push_styled_layer(
                        &mut layers,
                        LayerContent::Frame(sf.frame),
                        rect,
                        source.opacity,
                        region,
                        source,
                        sf.person,
                    );
                }
                SourceKind::Image { path } => {
                    let Some(raster) = self.file_image(source, path) else { continue };
                    let native = (raster.buffer.width() as f32, raster.buffer.height() as f32);
                    if native.0 < 1.0 || native.1 < 1.0 {
                        continue;
                    }
                    self.note_size(source.id, native);
                    let visible = source.crop.visible(native);
                    let region = source.crop.uv(native);
                    let (rect, _) = contain((source.x, source.y, source.w, source.h), visible);
                    push_styled_layer(
                        &mut layers,
                        LayerContent::Frame(raster.buffer.clone()),
                        rect,
                        source.opacity,
                        region,
                        source,
                        None,
                    );
                }
                SourceKind::Text { text, size, rgb } => {
                    let text = text.clone();
                    let size = *size;
                    let rgb = *rgb;
                    let Some(raster) = self.cached(source, ImageDetail::Static, || rasterize_text(&text, size, rgb))
                    else {
                        continue;
                    };
                    let native = (raster.buffer.width() as f32, raster.buffer.height() as f32);
                    self.note_size(source.id, native);
                    let (rect, _) = contain((source.x, source.y, source.w, source.h), native);
                    layers.push(Layer {
                        content: LayerContent::Frame(raster.buffer.clone()),
                        x: rect.0,
                        y: rect.1,
                        w: rect.2,
                        h: rect.3,
                        opacity: source.opacity,
                        region: FULL_REGION,
                        fx: LayerFx::default(),
                    });
                }
                SourceKind::Countdown(cd) => {
                    let seconds = cd.remaining_secs(now_ms);
                    let finished = cd.is_finished(now_ms);
                    let text = cd.display_text(now_ms);
                    let style = cd.style.clone();
                    let Some(raster) = self.cached(source, ImageDetail::Countdown { seconds, finished }, || {
                        rasterize_countdown(&text, &style)
                    }) else {
                        continue;
                    };
                    let native = (raster.buffer.width() as f32, raster.buffer.height() as f32);
                    self.note_size(source.id, native);
                    let (rect, _) = contain((source.x, source.y, source.w, source.h), native);
                    layers.push(Layer {
                        content: LayerContent::Frame(raster.buffer.clone()),
                        x: rect.0,
                        y: rect.1,
                        w: rect.2,
                        h: rect.3,
                        opacity: source.opacity,
                        region: FULL_REGION,
                        fx: LayerFx::default(),
                    });
                }
                SourceKind::Chat(style) => {
                    self.compose_chat(source, style, &mut layers);
                }
                SourceKind::ChatFeed(style) => {
                    self.compose_chat_feed(source, style, &mut layers);
                }
                SourceKind::TwitchAlerts(style) => {
                    self.compose_twitch_alerts(source, style);
                }
            }
        }
        layers
    }

    fn file_image(&mut self, source: &Source, path: &str) -> Option<Rc<Raster>> {
        if path.is_empty() {
            return None;
        }
        let mut cache = self.cache.borrow_mut();
        let ready = cache.ready.clone();
        let entries = cache.entries.entry(source.id).or_default();
        if let Some(entry) = entries.iter_mut().find(|e| e.kind == source.kind && e.detail == ImageDetail::Static) {
            entry.hidden_since = None;
            return entry.raster.clone();
        }
        let (tx, rx) = std::sync::mpsc::channel();
        let path_owned = path.to_string();
        platform::process::spawn_detached("midulive-img", move || {
            let loaded = load_image_buffer(&path_owned);
            let _ = tx.send(loaded);
            ready.store(true, Relaxed);
        });
        entries.push(CachedImage {
            kind: source.kind.clone(),
            detail: ImageDetail::Static,
            raster: None,
            hidden_since: None,
            loading: Some(rx),
        });
        None
    }

    fn cached(
        &mut self,
        source: &Source,
        detail: ImageDetail,
        build: impl FnOnce() -> Option<PixelBuffer>,
    ) -> Option<Rc<Raster>> {
        {
            let mut cache = self.cache.borrow_mut();
            let entries = cache.entries.entry(source.id).or_default();
            if let Some(entry) = entries.iter_mut().find(|e| e.kind == source.kind && e.detail == detail) {
                entry.hidden_since = None;
                return entry.raster.clone();
            }
        }
        let raster = build().map(|buffer| Rc::new(Raster { buffer }));
        let mut cache = self.cache.borrow_mut();
        let entries = cache.entries.entry(source.id).or_default();
        entries.retain(|e| e.detail != detail);
        entries.push(CachedImage {
            kind: source.kind.clone(),
            detail,
            raster: raster.clone(),
            hidden_since: None,
            loading: None,
        });
        raster
    }

    fn compose_chat(&mut self, source: &Source, style: &ChatOverlayStyle, layers: &mut Vec<Layer>) {
        let wrap = source.w.max(180.0);
        let vertical = self.canvas.1 > self.canvas.0;
        let leaving: Vec<(Arc<ChatHighlight>, ChatPose)> = self
            .chat_leaving
            .iter()
            .filter_map(|d| {
                let pose = d.from.leaving(self.clock.saturating_duration_since(d.since))?;
                Some((d.chat.clone(), pose))
            })
            .collect();
        for (chat, pose) in leaving {
            if let Some(raster) = self.cached(source, ImageDetail::Chat(chat.clone(), wrap), || {
                rasterize_chat_card(&chat, style, wrap)
            }) {
                self.push_chat_card(source, &raster.buffer, pose, vertical, false, layers);
            }
        }
        if let Some(chat) = self.chat.clone() {
            let pose = self
                .chat_since
                .map_or(ChatPose::RESTED, |s| ChatPose::entrance(self.clock.saturating_duration_since(s)));
            if let Some(raster) = self.cached(source, ImageDetail::Chat(chat.clone(), wrap), || {
                rasterize_chat_card(&chat, style, wrap)
            }) {
                self.push_chat_card(source, &raster.buffer, pose, vertical, true, layers);
            }
        }
    }

    fn push_chat_card(
        &mut self,
        source: &Source,
        buffer: &PixelBuffer,
        pose: ChatPose,
        vertical: bool,
        record_rect: bool,
        layers: &mut Vec<Layer>,
    ) {
        let (iw, ih) = (buffer.width() as f32, buffer.height() as f32);
        if iw < 1.0 || ih < 1.0 {
            return;
        }
        self.note_size(source.id, (iw, ih));
        let fit = (source.w / iw).min(source.h / ih).min(1.0);
        let (w, h) = (iw * fit, ih * fit);
        let x = if vertical { source.x + (source.w - w) / 2.0 } else { source.x };
        let base_y = if vertical { source.y + (source.h - h) / 2.0 } else { source.y + source.h - h };
        let y = base_y + pose.drop * (h * 0.35).clamp(12.0, 48.0);
        if record_rect {
            self.chat_rect = Some((x, base_y, w, h));
        }
        layers.push(Layer {
            content: LayerContent::Frame(buffer.clone()),
            x,
            y,
            w,
            h,
            opacity: source.opacity * pose.opacity,
            region: FULL_REGION,
            fx: LayerFx::default(),
        });
    }

    fn compose_chat_feed(&mut self, source: &Source, style: &ChatFeed, layers: &mut Vec<Layer>) {
        let w = (source.w.round() as u32).clamp(64, 4096);
        let h = (source.h.round() as u32).clamp(64, 4096);
        let last_key = self.feed_messages.last().map_or(0, |m| m.content.key);
        let count = self.feed_messages.len();
        let needs_rebuild = match self.feeds.get(&source.id) {
            Some(c) => {
                c.style != *style
                    || c.width != w
                    || c.height != h
                    || c.last_count != count
                    || c.last_key != last_key
                    || c.live != self.feed_live
            }
            None => true,
        };
        if needs_rebuild {
            let buf = rasterize_chat_feed(style, w, h, &self.feed_messages, self.feed_live);
            self.feeds.insert(
                source.id,
                FeedCache {
                    style: style.clone(),
                    width: w,
                    height: h,
                    last_count: count,
                    last_key,
                    live: self.feed_live,
                    buffer: buf,
                },
            );
        }
        if let Some(buf) = self.feeds.get(&source.id).and_then(|c| c.buffer.clone()) {
            layers.push(Layer {
                content: LayerContent::Frame(buf),
                x: source.x,
                y: source.y,
                w: source.w,
                h: source.h,
                opacity: source.opacity,
                region: FULL_REGION,
                fx: LayerFx { fade: Some((0.0, 0.08)), ..LayerFx::default() },
            });
        }
    }

    fn compose_twitch_alerts(&mut self, source: &Source, style: &TwitchAlertStyle) {
        let shown = self.alert.shown(self.clock).filter(|(alert, _)| alert.test || style.shows(alert.event));
        let Some((alert, pose)) = shown else {
            return;
        };
        let wrap = source.w.max(160.0);
        let Some(raster) = self.cached(source, ImageDetail::TwitchAlert(alert.clone(), wrap), || {
            rasterize_twitch_alert(&alert, style, wrap)
        }) else {
            return;
        };
        let (iw, ih) = (raster.buffer.width() as f32, raster.buffer.height() as f32);
        if iw < 1.0 || ih < 1.0 {
            return;
        }
        self.note_size(source.id, (iw, ih));
        let fit = (source.w / iw).min(source.h / ih).min(1.0);
        let (w, h) = (iw * fit, ih * fit);
        let x = source.x + (source.w - w) / 2.0;
        let y = source.y + (source.h - h) / 2.0 + pose.drop * (h * 0.4).clamp(16.0, 64.0);
        self.twitch_preview_only |= alert.test;
        self.twitch_layers.push(Layer {
            content: LayerContent::Frame(raster.buffer.clone()),
            x,
            y,
            w,
            h,
            opacity: source.opacity * pose.opacity,
            region: FULL_REGION,
            fx: LayerFx::default(),
        });
    }

    // ---------- GPU Rendering ----------

    pub fn render(&mut self, layers: &[Layer], target: Target) -> Option<PixelBuffer> {
        let pending = self.submit_frame(layers, target, None)?;
        self.complete_render(pending).map(|(frame, _)| frame)
    }

    pub fn render_frame(
        &mut self,
        layers: &[Layer],
        target: Target,
        preview_size: Option<(u32, u32)>,
    ) -> Option<(PixelBuffer, Option<PixelBuffer>)> {
        let pending = self.submit_frame(layers, target, preview_size)?;
        self.complete_render(pending)
    }

    pub fn submit_frame(
        &mut self,
        layers: &[Layer],
        target: Target,
        preview_size: Option<(u32, u32)>,
    ) -> Option<PendingRender> {
        self.execute_render(layers, None, 1.0, target, preview_size)
    }

    pub fn render_transition(
        &mut self,
        first: &[Layer],
        second: Option<&[Layer]>,
        opacity: f32,
        target: Target,
    ) -> Option<PixelBuffer> {
        let pending = self.submit_transition(first, second, opacity, target, None)?;
        self.complete_render(pending).map(|(frame, _)| frame)
    }

    pub fn submit_transition(
        &mut self,
        first: &[Layer],
        second: Option<&[Layer]>,
        opacity: f32,
        target: Target,
        preview_size: Option<(u32, u32)>,
    ) -> Option<PendingRender> {
        self.execute_render(first, second, opacity, target, preview_size)
    }

    pub fn complete_render(&mut self, pending: PendingRender) -> Option<(PixelBuffer, Option<PixelBuffer>)> {
        Some((pending.buffer, pending.preview))
    }

    pub fn render_preview_from_output(&mut self, output: &PixelBuffer, pw: u32, ph: u32) -> Option<PixelBuffer> {
        let layer = self.full_layer(output.clone(), 1.0);
        self.render(&[layer], Target::Preview(pw, ph))
    }

    fn ensure_targets(&mut self, w: u32, h: u32) {
        if self.targets.as_ref().is_none_or(|t| t.w != w || t.h != h) {
            self.targets = Some(RenderTargets::new(&self.gpu.device, w, h));
        }
    }

    fn ensure_preview_target(&mut self, pw: u32, ph: u32) {
        if self.preview_target.as_ref().is_none_or(|t| t.w != pw || t.h != ph) {
            self.preview_target = Some(PreviewTarget::new(&self.gpu.device, pw, ph));
        }
    }

    fn execute_render(
        &mut self,
        first: &[Layer],
        second: Option<&[Layer]>,
        opacity: f32,
        target: Target,
        preview_size: Option<(u32, u32)>,
    ) -> Option<PendingRender> {
        let started = MEASURE_METAL.load(Relaxed).then(Instant::now);
        let (dst_w, dst_h, is_program) = match target {
            Target::Program => (self.canvas.0.max(2), self.canvas.1.max(2), true),
            Target::Preview(pw, ph) => (pw.max(2), ph.max(2), false),
        };
        self.ensure_targets(dst_w, dst_h);

        let scaled_preview = if is_program {
            preview_size.filter(|&(pw, ph)| pw >= 2 && ph >= 2)
        } else {
            None
        };
        if let Some((pw, ph)) = scaled_preview {
            self.ensure_preview_target(pw, ph);
            SCALED_PREVIEWS.fetch_add(1, Relaxed);
        }

        // Prepara bind groups para todas las capas antes de abrir el render pass.
        let canvas_w = self.canvas.0.max(1) as f32;
        let canvas_h = self.canvas.1.max(1) as f32;
        let sx = dst_w as f32 / canvas_w;
        let sy = dst_h as f32 / canvas_h;

        let mut draw_groups: Vec<wgpu::BindGroup> = Vec::with_capacity(first.len() + second.map_or(0, |s| s.len()));
        let first_alpha = if second.is_some() { 1.0 } else { opacity.clamp(0.0, 1.0) };
        for layer in first {
            draw_groups.push(self.build_layer_bind_group(layer, first_alpha, canvas_w, canvas_h, sx, sy));
        }
        if let Some(sec) = second {
            let sec_alpha = opacity.clamp(0.0, 1.0);
            for layer in sec {
                draw_groups.push(self.build_layer_bind_group(layer, sec_alpha, canvas_w, canvas_h, sx, sy));
            }
        }

        let targets = self.targets.as_ref()?;
        let mut encoder = self.gpu.device.create_command_encoder(&wgpu::CommandEncoderDescriptor {
            label: Some("midulive-frame"),
        });

        // 1) Componer todas las capas sobre BGRA8
        {
            let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("compose-bgra"),
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view: &targets.bgra_view,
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
            pass.set_pipeline(&self.gpu.layer_pipeline);
            for bg in &draw_groups {
                pass.set_bind_group(0, bg, &[]);
                pass.draw(0..6, 0..1);
            }
        }

        let conv_bg = self.gpu.device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("conv-bg"),
            layout: &self.gpu.conv_bgl,
            entries: &[
                wgpu::BindGroupEntry { binding: 0, resource: wgpu::BindingResource::TextureView(&targets.bgra_view) },
                wgpu::BindGroupEntry { binding: 1, resource: wgpu::BindingResource::Sampler(&self.gpu.sampler) },
            ],
        });

        if is_program {
            // 2a) Convertir BGRA8 -> NV12 BT.709 rango vídeo (Y + CbCr)
            {
                let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                    label: Some("nv12-y"),
                    color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                        view: &targets.y_view,
                        depth_slice: None,
                        resolve_target: None,
                        ops: wgpu::Operations { load: wgpu::LoadOp::Clear(wgpu::Color::BLACK), store: wgpu::StoreOp::Store },
                    })],
                    depth_stencil_attachment: None,
                    timestamp_writes: None,
                    occlusion_query_set: None,
                    multiview_mask: None,
                });
                pass.set_pipeline(&self.gpu.y_pipeline);
                pass.set_bind_group(0, &conv_bg, &[]);
                pass.draw(0..3, 0..1);
            }
            {
                let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                    label: Some("nv12-cbcr"),
                    color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                        view: &targets.cbcr_view,
                        depth_slice: None,
                        resolve_target: None,
                        ops: wgpu::Operations { load: wgpu::LoadOp::Clear(wgpu::Color::BLACK), store: wgpu::StoreOp::Store },
                    })],
                    depth_stencil_attachment: None,
                    timestamp_writes: None,
                    occlusion_query_set: None,
                    multiview_mask: None,
                });
                pass.set_pipeline(&self.gpu.cbcr_pipeline);
                pass.set_bind_group(0, &conv_bg, &[]);
                pass.draw(0..3, 0..1);
            }
            encoder.copy_texture_to_buffer(
                targets.y_tex.as_image_copy(),
                wgpu::TexelCopyBufferInfo {
                    buffer: &targets.y_readback,
                    layout: wgpu::TexelCopyBufferLayout {
                        offset: 0,
                        bytes_per_row: Some(targets.y_bpr),
                        rows_per_image: Some(dst_h),
                    },
                },
                wgpu::Extent3d { width: dst_w, height: dst_h, depth_or_array_layers: 1 },
            );
            let uw = dst_w.div_ceil(2);
            let uh = dst_h.div_ceil(2);
            encoder.copy_texture_to_buffer(
                targets.cbcr_tex.as_image_copy(),
                wgpu::TexelCopyBufferInfo {
                    buffer: &targets.cbcr_readback,
                    layout: wgpu::TexelCopyBufferLayout {
                        offset: 0,
                        bytes_per_row: Some(targets.cbcr_bpr),
                        rows_per_image: Some(uh),
                    },
                },
                wgpu::Extent3d { width: uw, height: uh, depth_or_array_layers: 1 },
            );

            // 2b) Preview escalado en el mismo command buffer si se pidió
            if let Some((pw, ph)) = scaled_preview
                && let Some(pt) = self.preview_target.as_ref()
            {
                {
                    let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                        label: Some("preview-blit"),
                        color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                            view: &pt.view,
                            depth_slice: None,
                            resolve_target: None,
                            ops: wgpu::Operations { load: wgpu::LoadOp::Clear(wgpu::Color::BLACK), store: wgpu::StoreOp::Store },
                        })],
                        depth_stencil_attachment: None,
                        timestamp_writes: None,
                        occlusion_query_set: None,
                        multiview_mask: None,
                    });
                    pass.set_pipeline(&self.gpu.blit_pipeline);
                    pass.set_bind_group(0, &conv_bg, &[]);
                    pass.draw(0..3, 0..1);
                }
                encoder.copy_texture_to_buffer(
                    pt.tex.as_image_copy(),
                    wgpu::TexelCopyBufferInfo {
                        buffer: &pt.readback,
                        layout: wgpu::TexelCopyBufferLayout {
                            offset: 0,
                            bytes_per_row: Some(pt.bpr),
                            rows_per_image: Some(ph),
                        },
                    },
                    wgpu::Extent3d { width: pw, height: ph, depth_or_array_layers: 1 },
                );
            }
        } else {
            // Preview directo en BGRA8
            encoder.copy_texture_to_buffer(
                targets.bgra.as_image_copy(),
                wgpu::TexelCopyBufferInfo {
                    buffer: &targets.bgra_readback,
                    layout: wgpu::TexelCopyBufferLayout {
                        offset: 0,
                        bytes_per_row: Some(targets.bgra_bpr),
                        rows_per_image: Some(dst_h),
                    },
                },
                wgpu::Extent3d { width: dst_w, height: dst_h, depth_or_array_layers: 1 },
            );
        }

        self.gpu.queue.submit(Some(encoder.finish()));

        // Leer los buffers devueltos al host.
        let main_buf = if is_program {
            if self.out_pool.as_ref().is_none_or(|p| p.width != dst_w || p.height != dst_h) {
                self.out_pool = BufferPool::new(dst_w, dst_h, PIXEL_FORMAT_NV12_VIDEO, ColorMatrix::Bt709);
            }
            let mut dst = self.out_pool.as_ref()?.next_mut()?;
            let targets = self.targets.as_ref()?;
            let y_slice = targets.y_readback.slice(..);
            let uv_slice = targets.cbcr_readback.slice(..);
            y_slice.map_async(wgpu::MapMode::Read, |_| {});
            uv_slice.map_async(wgpu::MapMode::Read, |_| {});
            let _ = self.gpu.device.poll(wgpu::PollType::wait_indefinitely());
            {
                let y_view = match y_slice.get_mapped_range() {
                    Ok(v) => v,
                    Err(e) => {
                        log::error!("Compositor Vulkan: error mapeando plano Y ({e})");
                        targets.y_readback.unmap();
                        targets.cbcr_readback.unmap();
                        return None;
                    }
                };
                let uv_view = match uv_slice.get_mapped_range() {
                    Ok(v) => v,
                    Err(e) => {
                        log::error!("Compositor Vulkan: error mapeando plano CbCr ({e})");
                        drop(y_view);
                        targets.y_readback.unmap();
                        targets.cbcr_readback.unmap();
                        return None;
                    }
                };
                let mut lock = dst.lock()?;
                if let Some(p0) = lock.plane_mut(0) {
                    copy_rows(&y_view, targets.y_bpr as usize, p0.data, p0.stride, dst_w as usize, dst_h as usize);
                }
                if let Some(p1) = lock.plane_mut(1) {
                    let uw = dst_w.div_ceil(2) as usize;
                    let uh = dst_h.div_ceil(2) as usize;
                    copy_rows(&uv_view, targets.cbcr_bpr as usize, p1.data, p1.stride, uw * 2, uh);
                }
            }
            targets.y_readback.unmap();
            targets.cbcr_readback.unmap();
            dst.into_shared()
        } else {
            if self.preview_pool.as_ref().is_none_or(|p| p.width != dst_w || p.height != dst_h) {
                self.preview_pool = BufferPool::new(dst_w, dst_h, PIXEL_FORMAT_BGRA, ColorMatrix::Bt709);
            }
            let mut dst = self.preview_pool.as_ref()?.next_mut()?;
            let targets = self.targets.as_ref()?;
            let slice = targets.bgra_readback.slice(..);
            slice.map_async(wgpu::MapMode::Read, |_| {});
            let _ = self.gpu.device.poll(wgpu::PollType::wait_indefinitely());
            {
                let view = match slice.get_mapped_range() {
                    Ok(v) => v,
                    Err(e) => {
                        log::error!("Compositor Vulkan: error mapeando preview BGRA ({e})");
                        targets.bgra_readback.unmap();
                        return None;
                    }
                };
                let mut lock = dst.lock()?;
                if let Some(p0) = lock.plane_mut(0) {
                    copy_rows(&view, targets.bgra_bpr as usize, p0.data, p0.stride, dst_w as usize * 4, dst_h as usize);
                }
            }
            targets.bgra_readback.unmap();
            dst.into_shared()
        };

        let preview_buf = if let Some((pw, ph)) = scaled_preview
            && let Some(pt) = self.preview_target.as_ref()
        {
            if self.preview_pool.as_ref().is_none_or(|p| p.width != pw || p.height != ph) {
                self.preview_pool = BufferPool::new(pw, ph, PIXEL_FORMAT_BGRA, ColorMatrix::Bt709);
            }
            let mut dst = self.preview_pool.as_ref()?.next_mut()?;
            let slice = pt.readback.slice(..);
            slice.map_async(wgpu::MapMode::Read, |_| {});
            let _ = self.gpu.device.poll(wgpu::PollType::wait_indefinitely());
            {
                let view = match slice.get_mapped_range() {
                    Ok(v) => v,
                    Err(e) => {
                        log::error!("Compositor Vulkan: error mapeando preview escalado ({e})");
                        pt.readback.unmap();
                        return None;
                    }
                };
                let mut lock = dst.lock()?;
                if let Some(p0) = lock.plane_mut(0) {
                    copy_rows(&view, pt.bpr as usize, p0.data, p0.stride, pw as usize * 4, ph as usize);
                }
            }
            pt.readback.unmap();
            Some(dst.into_shared())
        } else {
            None
        };

        if let Some(t) = started {
            METAL_NS.fetch_add(t.elapsed().as_nanos() as u64, Relaxed);
        }

        Some(PendingRender { buffer: main_buf, preview: preview_buf })
    }

    fn build_layer_bind_group(
        &self,
        layer: &Layer,
        extra_alpha: f32,
        canvas_w: f32,
        canvas_h: f32,
        sx: f32,
        sy: f32,
    ) -> wgpu::BindGroup {
        let x0 = (layer.x / canvas_w) * 2.0 - 1.0;
        let x1 = ((layer.x + layer.w) / canvas_w) * 2.0 - 1.0;
        let y0 = 1.0 - (layer.y / canvas_h) * 2.0;
        let y1 = 1.0 - ((layer.y + layer.h) / canvas_h) * 2.0;

        let mut tex0_view: Option<wgpu::TextureView> = None;
        let mut tex1_view: Option<wgpu::TextureView> = None;
        let mut tex2_view: Option<wgpu::TextureView> = None;

        let (src_mode, color_bits, decode, color) = match &layer.content {
            LayerContent::Color(rgb) => (
                0i32,
                0i32,
                [0.0, 1.0, 1.0, (layer.opacity * extra_alpha).clamp(0.0, 1.0)],
                rgb_to_vec4(*rgb),
            ),
            LayerContent::Frame(buf) => {
                if buf.is_planar() {
                    tex0_view = upload_plane(&self.gpu.device, &self.gpu.queue, buf, 0, wgpu::TextureFormat::R8Unorm, 1);
                    tex1_view = upload_plane(&self.gpu.device, &self.gpu.queue, buf, 1, wgpu::TextureFormat::Rg8Unorm, 2);
                    let video_range = buf.pixel_format() == PIXEL_FORMAT_NV12_VIDEO;
                    let (y_off, y_scale, c_scale) = if video_range {
                        (16.0 / 255.0, 255.0 / 219.0, 255.0 / 224.0)
                    } else {
                        (0.0, 1.0, 1.0)
                    };
                    let bt709 = i32::from(!buf.is_bt601());
                    (2, bt709, [y_off, y_scale, c_scale, (layer.opacity * extra_alpha).clamp(0.0, 1.0)], [0.0; 4])
                } else {
                    tex0_view =
                        upload_plane(&self.gpu.device, &self.gpu.queue, buf, 0, wgpu::TextureFormat::Bgra8Unorm, 4);
                    (1, 0, [0.0, 1.0, 1.0, (layer.opacity * extra_alpha).clamp(0.0, 1.0)], [0.0; 4])
                }
            }
        };

        let has_person = if let Some(mask) = &layer.fx.person {
            tex2_view = upload_plane(&self.gpu.device, &self.gpu.queue, mask, 0, wgpu::TextureFormat::R8Unorm, 1);
            i32::from(tex2_view.is_some())
        } else {
            0
        };

        let (fx_mode, shape_vec, border_vec) = if let Some(s) = layer.fx.shape {
            (
                1i32,
                [s.w * sx, s.h * sy, s.radius * sx.min(sy), s.border * sx.min(sy)],
                rgb_to_vec4(s.border_rgb),
            )
        } else if let Some((a, b)) = layer.fx.fade {
            (2i32, [a, b, 0.0, 0.0], [0.0; 4])
        } else {
            (0i32, [0.0; 4], [0.0; 4])
        };

        let (is_shadow, shadow_blur, shadow_op) = match layer.fx.shadow {
            Some((blur, op)) => (1i32, blur * sx.min(sy), op),
            None => (0i32, 0.0, 0.0),
        };
        let has_crop = i32::from(layer.region != FULL_REGION);

        let uniforms = Uniforms {
            rect: [x0, y0, x1, y1],
            color,
            decode,
            region: layer.region,
            modes: [src_mode, color_bits, 0, 0],
            shape: shape_vec,
            quad: [layer.w * sx, layer.h * sy, shadow_blur, shadow_op],
            border: border_vec,
            fx: [fx_mode, has_person, is_shadow, has_crop],
        };

        let ubuf = self.gpu.device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("layer-uniforms"),
            size: std::mem::size_of::<Uniforms>() as u64,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        self.gpu.queue.write_buffer(&ubuf, 0, bytemuck::bytes_of(&uniforms));

        let v0 = tex0_view.as_ref().unwrap_or(&self.gpu.dummy_tex);
        let v1 = tex1_view.as_ref().unwrap_or(&self.gpu.dummy_tex);
        let v2 = tex2_view.as_ref().unwrap_or(&self.gpu.dummy_tex);

        self.gpu.device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("layer-bg"),
            layout: &self.gpu.layer_bgl,
            entries: &[
                wgpu::BindGroupEntry { binding: 0, resource: ubuf.as_entire_binding() },
                wgpu::BindGroupEntry { binding: 1, resource: wgpu::BindingResource::TextureView(v0) },
                wgpu::BindGroupEntry { binding: 2, resource: wgpu::BindingResource::TextureView(v1) },
                wgpu::BindGroupEntry { binding: 3, resource: wgpu::BindingResource::TextureView(v2) },
                wgpu::BindGroupEntry { binding: 4, resource: wgpu::BindingResource::Sampler(&self.gpu.sampler) },
            ],
        })
    }
}

fn upload_plane(
    device: &wgpu::Device,
    queue: &wgpu::Queue,
    buf: &PixelBuffer,
    plane_idx: usize,
    format: wgpu::TextureFormat,
    bpp: usize,
) -> Option<wgpu::TextureView> {
    let lock = buf.lock_read()?;
    let plane = lock.plane(plane_idx)?;
    if plane.width == 0 || plane.height == 0 {
        return None;
    }
    let tex = device.create_texture(&wgpu::TextureDescriptor {
        label: Some("src-plane"),
        size: wgpu::Extent3d { width: plane.width as u32, height: plane.height as u32, depth_or_array_layers: 1 },
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format,
        usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
        view_formats: &[],
    });
    let row_bytes = plane.width * bpp;
    let total_needed = plane.stride.saturating_mul(plane.height);
    if plane.data.len() >= total_needed && plane.stride >= row_bytes {
        queue.write_texture(
            tex.as_image_copy(),
            &plane.data[..total_needed],
            wgpu::TexelCopyBufferLayout {
                offset: 0,
                bytes_per_row: Some(plane.stride as u32),
                rows_per_image: Some(plane.height as u32),
            },
            wgpu::Extent3d { width: plane.width as u32, height: plane.height as u32, depth_or_array_layers: 1 },
        );
    }
    Some(tex.create_view(&Default::default()))
}

fn copy_rows(src: &[u8], src_stride: usize, dst: &mut [u8], dst_stride: usize, row_bytes: usize, rows: usize) {
    let copy_len = row_bytes.min(src_stride).min(dst_stride);
    for y in 0..rows {
        let s0 = y * src_stride;
        let d0 = y * dst_stride;
        if s0 + copy_len <= src.len() && d0 + copy_len <= dst.len() {
            dst[d0..d0 + copy_len].copy_from_slice(&src[s0..s0 + copy_len]);
        }
    }
}

fn rgb_to_vec4(rgb: u32) -> [f32; 4] {
    [((rgb >> 16) & 255) as f32 / 255.0, ((rgb >> 8) & 255) as f32 / 255.0, (rgb & 255) as f32 / 255.0, 1.0]
}

fn push_styled_layer(
    layers: &mut Vec<Layer>,
    content: LayerContent,
    rect: (f32, f32, f32, f32),
    opacity: f32,
    region: [f32; 4],
    source: &Source,
    person: Option<PixelBuffer>,
) {
    let (x, y, w, h) = rect;
    let fx = &source.effects;
    let radius = match fx.mask {
        Mask::None => 0.0,
        Mask::Rounded => fx.radius.clamp(0.0, w.min(h) * 0.5),
        Mask::Circle => w.min(h) * 0.5,
    };
    let shape = (fx.mask != Mask::None || fx.border_width > 0.0).then_some(Shape {
        w,
        h,
        radius,
        border: fx.border_width.max(0.0),
        border_rgb: fx.border_rgb,
    });
    if fx.shadow {
        let blur = (w.min(h) * 0.06).clamp(8.0, 40.0);
        layers.push(Layer {
            content: LayerContent::Color(0),
            x: x - blur * 1.5,
            y: y - blur * 1.5 + blur * 0.4,
            w: w + blur * 3.0,
            h: h + blur * 3.0,
            opacity,
            region: FULL_REGION,
            fx: LayerFx {
                shape: Some(Shape { w, h, radius, border: 0.0, border_rgb: 0 }),
                shadow: Some((blur, 0.45)),
                ..LayerFx::default()
            },
        });
    }
    layers.push(Layer {
        content,
        x,
        y,
        w,
        h,
        opacity,
        region,
        fx: LayerFx { person, shape, ..LayerFx::default() },
    });
}

// ---------- Image Loading & Public Sizing Helpers ----------

fn load_image_buffer(path: &str) -> Option<PixelBuffer> {
    if path.to_ascii_lowercase().ends_with(".svg") {
        return load_svg_buffer(path);
    }
    let img = image::open(path).ok()?.to_rgba8();
    let (w, h) = img.dimensions();
    rgba_to_bgra_buffer(w as usize, h as usize, img.as_raw())
}

fn load_svg_buffer(path: &str) -> Option<PixelBuffer> {
    let data = std::fs::read(path).ok()?;
    let opt = resvg::usvg::Options::default();
    let tree = resvg::usvg::Tree::from_data(&data, &opt).ok()?;
    let size = tree.size().to_int_size();
    let mut pixmap = Pixmap::new(size.width(), size.height())?;
    resvg::render(&tree, Transform::identity(), &mut pixmap.as_mut());
    premul_rgba_to_bgra_buffer(size.width() as usize, size.height() as usize, pixmap.data())
}

/// En Linux el preview escalado se entrega ya en BGRA8 para `gpui::RenderImage`
/// sin conversión YUV→RGB en CPU; sólo se reutiliza directo si ya es BGRA del tamaño adecuado.
pub fn direct_preview(_output: &PixelBuffer, _pw: u32, _ph: u32) -> bool {
    false
}

pub fn image_size(path: &str) -> Option<(f32, f32)> {
    if path.to_ascii_lowercase().ends_with(".svg") {
        let data = std::fs::read(path).ok()?;
        let tree = resvg::usvg::Tree::from_data(&data, &resvg::usvg::Options::default()).ok()?;
        let s = tree.size();
        return Some((s.width(), s.height()));
    }
    let (w, h) = image::image_dimensions(path).ok()?;
    (w > 0 && h > 0).then_some((w as f32, h as f32))
}

pub fn chat_size(chat: &ChatHighlight, style: &ChatOverlayStyle, max_width: f32) -> Option<(f32, f32)> {
    let buf = rasterize_chat_card(chat, style, max_width)?;
    Some((buf.width() as f32, buf.height() as f32))
}

pub fn countdown_size(countdown: &Countdown) -> Option<(f32, f32)> {
    let mut max_w = 0.0f32;
    let mut max_h = 0.0f32;
    for text in countdown.layout_texts() {
        if let Some(buf) = rasterize_countdown(&text, &countdown.style) {
            max_w = max_w.max(buf.width() as f32);
            max_h = max_h.max(buf.height() as f32);
        }
    }
    (max_w > 0.0 && max_h > 0.0).then_some((max_w, max_h))
}

// ---------- Text & Overlay Rasterization (`cosmic-text` + `tiny-skia`) ----------

thread_local! {
    static TEXT_ENGINE: RefCell<(FontSystem, SwashCache)> = RefCell::new((FontSystem::new(), SwashCache::new()));
}

fn family_for(font: CountdownFont) -> Family<'static> {
    match font {
        CountdownFont::System => Family::SansSerif,
        CountdownFont::Rounded => Family::SansSerif,
        CountdownFont::Serif => Family::Serif,
        CountdownFont::Mono => Family::Monospace,
    }
}

fn weight_for(weight: CountdownWeight) -> Weight {
    match weight {
        CountdownWeight::Regular => Weight::NORMAL,
        CountdownWeight::Semibold => Weight::SEMIBOLD,
        CountdownWeight::Bold => Weight::BOLD,
        CountdownWeight::Black => Weight::BLACK,
    }
}

fn color_rgb(rgb: u32, alpha: u8) -> TextColor {
    TextColor::rgba(((rgb >> 16) & 255) as u8, ((rgb >> 8) & 255) as u8, (rgb & 255) as u8, alpha)
}

fn measure_and_draw_text(
    text: &str,
    font_size: f32,
    line_height: f32,
    max_width: Option<f32>,
    family: Family<'static>,
    weight: Weight,
    color: TextColor,
) -> Option<(u32, u32, Vec<u8>)> {
    if text.is_empty() {
        return None;
    }
    TEXT_ENGINE.with(|cell| {
        let (fs, swash) = &mut *cell.borrow_mut();
        let metrics = Metrics::new(font_size.max(8.0), line_height.max(font_size * 1.15));
        let mut buffer = TextBuffer::new(fs, metrics);
        buffer.set_wrap(if max_width.is_some() { Wrap::WordOrGlyph } else { Wrap::None });
        buffer.set_size(max_width, None);
        let attrs = Attrs::new().family(family).weight(weight).color(color);
        buffer.set_text(text, &attrs, Shaping::Advanced, None);
        buffer.shape_until_scroll(fs, false);

        let mut w = 0.0f32;
        let mut lines = 0usize;
        for run in buffer.layout_runs() {
            w = w.max(run.line_w);
            lines += 1;
        }
        let bw = (w.ceil() as u32).saturating_add(4).clamp(2, 4096);
        let bh = ((lines.max(1) as f32 * metrics.line_height).ceil() as u32).saturating_add(4).clamp(2, 4096);

        let mut rgba = vec![0u8; (bw * bh * 4) as usize];
        buffer.draw(fs, swash, color, |x, y, gw, gh, c| {
            let ca = c.a();
            if ca == 0 {
                return;
            }
            for dy in 0..gh as i32 {
                let py = y + dy + 2;
                if py < 0 || py >= bh as i32 {
                    continue;
                }
                for dx in 0..gw as i32 {
                    let px = x + dx + 2;
                    if px < 0 || px >= bw as i32 {
                        continue;
                    }
                    let idx = ((py as u32 * bw + px as u32) * 4) as usize;
                    blend_pixel(&mut rgba[idx..idx + 4], [c.r(), c.g(), c.b(), ca]);
                }
            }
        });
        Some((bw, bh, rgba))
    })
}

fn blend_pixel(dst: &mut [u8], src: [u8; 4]) {
    let sa = f32::from(src[3]) / 255.0;
    let da = f32::from(dst[3]) / 255.0;
    let out_a = sa + da * (1.0 - sa);
    if out_a <= 0.0 {
        return;
    }
    for i in 0..3 {
        let sc = f32::from(src[i]) / 255.0;
        let dc = f32::from(dst[i]) / 255.0;
        let c = (sc * sa + dc * da * (1.0 - sa)) / out_a;
        dst[i] = (c.clamp(0.0, 1.0) * 255.0 + 0.5) as u8;
    }
    dst[3] = (out_a.clamp(0.0, 1.0) * 255.0 + 0.5) as u8;
}

fn fill_rounded_rect(pixmap: &mut Pixmap, x: f32, y: f32, w: f32, h: f32, r: f32, rgb: u32, opacity: f32) {
    let r = r.clamp(0.0, w.min(h) * 0.5);
    let mut pb = PathBuilder::new();
    if r <= 0.5 {
        if let Some(rect) = Rect::from_xywh(x, y, w, h) {
            pb.push_rect(rect);
        }
    } else {
        let k = r * 0.5522848;
        pb.move_to(x + r, y);
        pb.line_to(x + w - r, y);
        pb.cubic_to(x + w - r + k, y, x + w, y + r - k, x + w, y + r);
        pb.line_to(x + w, y + h - r);
        pb.cubic_to(x + w, y + h - r + k, x + w - r + k, y + h, x + w - r, y + h);
        pb.line_to(x + r, y + h);
        pb.cubic_to(x + r - k, y + h, x, y + h - r + k, x, y + h - r);
        pb.line_to(x, y + r);
        pb.cubic_to(x, y + r - k, x + r - k, y, x + r, y);
        pb.close();
    }
    let Some(path) = pb.finish() else { return };
    let mut paint = Paint::default();
    paint.anti_alias = true;
    paint.set_color_rgba8(
        ((rgb >> 16) & 255) as u8,
        ((rgb >> 8) & 255) as u8,
        (rgb & 255) as u8,
        (opacity.clamp(0.0, 1.0) * 255.0).round() as u8,
    );
    pixmap.fill_path(&path, &paint, FillRule::Winding, Transform::identity(), None);
}

fn blit_rgba_onto(dst: &mut [u8], dst_w: usize, dst_h: usize, ox: usize, oy: usize, src: &[u8], src_w: usize, src_h: usize) {
    for y in 0..src_h {
        let py = oy + y;
        if py >= dst_h {
            break;
        }
        for x in 0..src_w {
            let px = ox + x;
            if px >= dst_w {
                break;
            }
            let si = (y * src_w + x) * 4;
            let di = (py * dst_w + px) * 4;
            blend_pixel(&mut dst[di..di + 4], [src[si], src[si + 1], src[si + 2], src[si + 3]]);
        }
    }
}

fn rasterize_text(text: &str, size: f32, rgb: u32) -> Option<PixelBuffer> {
    let s = size.clamp(8.0, 400.0);
    let (w, h, rgba) = measure_and_draw_text(
        text,
        s,
        s * 1.22,
        None,
        Family::SansSerif,
        Weight::BOLD,
        color_rgb(rgb, 255),
    )?;
    rgba_to_bgra_buffer(w as usize, h as usize, &rgba)
}

fn rasterize_countdown(text: &str, style: &CountdownStyle) -> Option<PixelBuffer> {
    let s = style.size.clamp(8.0, 400.0);
    let (tw, th, text_rgba) = measure_and_draw_text(
        text,
        s,
        s * 1.15,
        None,
        family_for(style.font),
        weight_for(style.weight),
        color_rgb(style.rgb, 255),
    )?;
    let pad = if style.background { style.bg_padding.clamp(0.0, 200.0).round() as u32 } else { 4 };
    let pad_x = (pad as f32 * 1.35).round() as u32;
    let w = (tw + pad_x * 2).clamp(2, 4096);
    let h = (th + pad * 2).clamp(2, 4096);
    let mut pixmap = Pixmap::new(w, h)?;
    if style.background && style.bg_opacity > 0.001 {
        fill_rounded_rect(&mut pixmap, 0.0, 0.0, w as f32, h as f32, style.bg_radius, style.bg_rgb, style.bg_opacity);
    }
    let mut rgba = unpremul_rgba(pixmap.data());
    blit_rgba_onto(&mut rgba, w as usize, h as usize, pad_x as usize, pad as usize, &text_rgba, tw as usize, th as usize);
    rgba_to_bgra_buffer(w as usize, h as usize, &rgba)
}

fn rasterize_chat_card(chat: &ChatHighlight, style: &ChatOverlayStyle, max_width: f32) -> Option<PixelBuffer> {
    let size = style.size.clamp(12.0, 200.0);
    let pad = (size * 0.65).round() as u32;
    let max_text_w = (max_width - (pad * 2) as f32).max(120.0);
    let name_color = if chat.background.is_some() { color_rgb(chat.color, 255) } else { color_rgb(chat.color, 255) };
    let body_color = if chat.background.is_some() { color_rgb(chat.color, 255) } else { TextColor::rgb(255, 255, 255) };

    let name_img = measure_and_draw_text(
        &chat.name,
        size * 0.78,
        size * 0.96,
        Some(max_text_w),
        Family::SansSerif,
        Weight::BOLD,
        name_color,
    );
    let body_img = measure_and_draw_text(
        &chat.text,
        size,
        size * 1.24,
        Some(max_text_w),
        Family::SansSerif,
        Weight::NORMAL,
        body_color,
    );
    let (nw, nh) = name_img.as_ref().map_or((0, 0), |(w, h, _)| (*w, *h));
    let (bw, bh) = body_img.as_ref().map_or((0, 0), |(w, h, _)| (*w, *h));
    let gap = if nh > 0 && bh > 0 { (size * 0.25).round() as u32 } else { 0 };
    let w = (nw.max(bw) + pad * 2).clamp(64, 4096);
    let h = (nh + gap + bh + pad * 2).clamp(48, 4096);

    let mut pixmap = Pixmap::new(w, h)?;
    let bg_rgb = chat.background.unwrap_or(0x14151B);
    fill_rounded_rect(&mut pixmap, 0.0, 0.0, w as f32, h as f32, size * 0.5, bg_rgb, 0.92);
    let mut rgba = unpremul_rgba(pixmap.data());
    if let Some((w0, h0, data)) = name_img {
        blit_rgba_onto(&mut rgba, w as usize, h as usize, pad as usize, pad as usize, &data, w0 as usize, h0 as usize);
    }
    if let Some((w0, h0, data)) = body_img {
        blit_rgba_onto(
            &mut rgba,
            w as usize,
            h as usize,
            pad as usize,
            (pad + nh + gap) as usize,
            &data,
            w0 as usize,
            h0 as usize,
        );
    }
    rgba_to_bgra_buffer(w as usize, h as usize, &rgba)
}

fn rasterize_twitch_alert(alert: &TwitchAlert, style: &TwitchAlertStyle, max_width: f32) -> Option<PixelBuffer> {
    let size = style.size.clamp(12.0, 200.0);
    let pad = (size * 0.65).round() as u32;
    let max_text_w = (max_width - (pad * 2) as f32).max(120.0);
    let fam = family_for(style.font);
    let fg = color_rgb(style.rgb, 255);

    let header = format!("{} · {}", alert.name, alert.title);
    let h_img = measure_and_draw_text(&header, size * 0.85, size * 1.05, Some(max_text_w), fam, Weight::BOLD, fg);
    let b_img = (!alert.text.is_empty() && style.message)
        .then(|| measure_and_draw_text(&alert.text, size * 0.75, size * 0.95, Some(max_text_w), fam, Weight::NORMAL, fg))
        .flatten();

    let (hw, hh) = h_img.as_ref().map_or((0, 0), |(w, h, _)| (*w, *h));
    let (bw, bh) = b_img.as_ref().map_or((0, 0), |(w, h, _)| (*w, *h));
    let gap = if hh > 0 && bh > 0 { (size * 0.2).round() as u32 } else { 0 };
    let w = (hw.max(bw) + pad * 2).clamp(80, 4096);
    let h = (hh + gap + bh + pad * 2).clamp(48, 4096);

    let mut pixmap = Pixmap::new(w, h)?;
    fill_rounded_rect(&mut pixmap, 0.0, 0.0, w as f32, h as f32, size * 0.5, style.bg_rgb, style.bg_opacity);
    let mut rgba = unpremul_rgba(pixmap.data());
    if let Some((w0, h0, data)) = h_img {
        blit_rgba_onto(&mut rgba, w as usize, h as usize, pad as usize, pad as usize, &data, w0 as usize, h0 as usize);
    }
    if let Some((w0, h0, data)) = b_img {
        blit_rgba_onto(
            &mut rgba,
            w as usize,
            h as usize,
            pad as usize,
            (pad + hh + gap) as usize,
            &data,
            w0 as usize,
            h0 as usize,
        );
    }
    rgba_to_bgra_buffer(w as usize, h as usize, &rgba)
}

fn rasterize_chat_feed(style: &ChatFeed, w: u32, h: u32, messages: &[ChatMessage], live: bool) -> Option<PixelBuffer> {
    let mut pixmap = Pixmap::new(w, h)?;
    if style.background == ChatBackground::Panel && style.bg_opacity > 0.001 {
        fill_rounded_rect(&mut pixmap, 0.0, 0.0, w as f32, h as f32, style.bg_radius, style.bg_rgb, style.bg_opacity);
    }
    let mut rgba = unpremul_rgba(pixmap.data());
    let pad = (style.size * 0.45).round() as u32;
    let gap = style.gap.max(2.0).round() as u32;
    let max_text_w = (w.saturating_sub(pad * 2) as f32).max(64.0);
    let fam = family_for(style.font);

    let filtered: Vec<&ChatMessage> = messages.iter().filter(|m| style.platforms.includes(m.platform)).collect();
    if filtered.is_empty() && live {
        return rgba_to_bgra_buffer(w as usize, h as usize, &rgba);
    }

    let mut y_bottom = h.saturating_sub(pad);
    for msg in filtered.iter().rev() {
        let line = format!("{}: {}", msg.content.name, msg.content.text);
        let Some((tw, th, text_rgba)) = measure_and_draw_text(
            &line,
            style.size.clamp(10.0, 120.0),
            style.size.clamp(10.0, 120.0) * 1.25,
            Some(max_text_w),
            fam,
            Weight::NORMAL,
            color_rgb(style.rgb, 255),
        ) else {
            continue;
        };
        let box_pad = if style.background == ChatBackground::Bubbles { (style.size * 0.35).round() as u32 } else { 2 };
        let item_h = th + box_pad * 2;
        if y_bottom < item_h {
            break;
        }
        let item_y = y_bottom - item_h;
        if style.background == ChatBackground::Bubbles && style.bg_opacity > 0.001 {
            let bw_px = (tw + box_pad * 2).min(w);
            let mut bpix = Pixmap::new(bw_px, item_h)?;
            fill_rounded_rect(
                &mut bpix,
                0.0,
                0.0,
                bw_px as f32,
                item_h as f32,
                style.bg_radius,
                style.bg_rgb,
                style.bg_opacity,
            );
            let brgba = unpremul_rgba(bpix.data());
            blit_rgba_onto(
                &mut rgba,
                w as usize,
                h as usize,
                pad as usize,
                item_y as usize,
                &brgba,
                bpix.width() as usize,
                bpix.height() as usize,
            );
        }
        blit_rgba_onto(
            &mut rgba,
            w as usize,
            h as usize,
            (pad + box_pad) as usize,
            (item_y + box_pad) as usize,
            &text_rgba,
            tw as usize,
            th as usize,
        );
        y_bottom = item_y.saturating_sub(gap);
    }

    rgba_to_bgra_buffer(w as usize, h as usize, &rgba)
}

fn unpremul_rgba(premul: &[u8]) -> Vec<u8> {
    let mut out = vec![0u8; premul.len()];
    for (s, d) in premul.chunks_exact(4).zip(out.chunks_exact_mut(4)) {
        let a = s[3];
        if a == 0 {
            continue;
        }
        if a == 255 {
            d.copy_from_slice(s);
        } else {
            let inv = 255.0 / f32::from(a);
            d[0] = (f32::from(s[0]) * inv).min(255.0) as u8;
            d[1] = (f32::from(s[1]) * inv).min(255.0) as u8;
            d[2] = (f32::from(s[2]) * inv).min(255.0) as u8;
            d[3] = a;
        }
    }
    out
}

fn premul_rgba_to_bgra_buffer(w: usize, h: usize, premul: &[u8]) -> Option<PixelBuffer> {
    let rgba = unpremul_rgba(premul);
    rgba_to_bgra_buffer(w, h, &rgba)
}

fn rgba_to_bgra_buffer(w: usize, h: usize, rgba: &[u8]) -> Option<PixelBuffer> {
    let mut bgra = vec![0u8; w.checked_mul(h)?.checked_mul(4)?];
    for (s, d) in rgba.chunks_exact(4).zip(bgra.chunks_exact_mut(4)) {
        d[0] = s[2];
        d[1] = s[1];
        d[2] = s[0];
        d[3] = s[3];
    }
    PixelBuffer::from_bgra(w, h, bgra)
}
