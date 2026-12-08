use std::future::Future;
use std::pin::pin;
use std::sync::{Arc, Mutex};
use std::task::{Context, Poll, Waker};

use iced::mouse;
use iced::wgpu;
use iced::widget::shader::{Action, Pipeline, Primitive, Program, Viewport};
use iced::{window, Event, Rectangle, Size};

use super::{
    last_cursor_pos, local_mouse_uv, CompiledShader, ShaderClock, ShaderCompositeUniforms,
    ShaderUniforms, BACKDROP_ALPHA_DEFAULT, GLSL_COMPAT_VERTEX_WGSL, SRGB_EXCESS_GAMMA,
    SRGB_LOW_ALPHA_FLOOR, SRGB_SMOOTHSTEP_HI, SRGB_SMOOTHSTEP_LO,
};

pub const DEFAULT_BACKDROP_WGSL: &str = r#"
struct Uniforms {
    u_resolution: vec2<f32>,
    u_mouse: vec2<f32>,
    u_time: f32,
    u_scale: f32,
    u_drawer_progress: f32,
    u_event_pulse: f32,
    u_bg_main: vec4<f32>,
    u_bg_pill: vec4<f32>,
    u_fg_main: vec4<f32>,
    u_accent: vec4<f32>,
    u_accent2: vec4<f32>,
    u_selection: vec4<f32>,
};

@group(0) @binding(0)
var<uniform> u: Uniforms;

struct VertexOut {
    @builtin(position) pos: vec4<f32>,
    @location(0) uv: vec2<f32>,
};

@vertex
fn vs_main(@builtin(vertex_index) idx: u32) -> VertexOut {
    let x = f32(i32(idx & 1u) * 4 - 1);
    let y = f32(i32(idx & 2u) * 2 - 1);
    var out: VertexOut;
    out.pos = vec4<f32>(x, y, 0.0, 1.0);
    out.uv = vec2<f32>((x + 1.0) * 0.5, (1.0 - y) * 0.5);
    return out;
}

@fragment
fn fs_main(in: VertexOut) -> @location(0) vec4<f32> {
    let uv = in.uv;
    let res = max(u.u_resolution, vec2<f32>(1.0, 1.0));
    let aspect = res.x / res.y;
    let p = vec2<f32>((uv.x - 0.5) * aspect, uv.y - 0.5);

    let t = u.u_time * 0.55;
    let wave1 = sin(p.x * 3.1 + t + cos(p.y * 2.4 - t * 0.7));
    let wave2 = cos(p.y * 3.7 - t * 0.8 + sin(p.x * 2.2 + t * 0.5));
    let aurora = clamp(0.5 + 0.35 * wave1 * wave2, 0.0, 1.0);

    // Subtle pointer-reactive glow & geometric HUD grid
    let m = vec2<f32>((u.u_mouse.x - 0.5) * aspect, (1.0 - u.u_mouse.y) - 0.5);
    let mouse_glow = exp(-dot(p - m, p - m) * 5.0) * 0.10;

    let step_px = 36.0 * max(u.u_scale, 1.0);
    let px = uv * res;
    let grid_x = abs(fract(px.x / step_px) - 0.5);
    let grid_y = abs(fract(px.y / step_px) - 0.5);
    let grid = 1.0 - smoothstep(0.0, 0.04, min(grid_x, grid_y));

    let radial = exp(-dot(p, p) * 2.2);
    let click_dist = length(p - m);
    let click_ripple = sin(click_dist * 24.0 - u.u_time * 10.0) * 0.5 + 0.5;
    let pulse_glow = u.u_event_pulse * exp(-click_dist * 3.4) * (0.24 + 0.16 * click_ripple);

    let base_col = mix(u.u_bg_main.rgb, u.u_bg_pill.rgb, 0.35);
    let tint = mix(u.u_accent.rgb, u.u_accent2.rgb, aurora);
    let color = mix(
        base_col,
        tint,
        clamp(0.14 + 0.14 * aurora * radial + pulse_glow + mouse_glow, 0.0, 0.58),
    ) + u.u_accent.rgb * (grid * 0.035);

    let alpha = clamp(0.24 + radial * 0.10 + pulse_glow * 0.38 + mouse_glow * 0.42, 0.20, 0.44)
        * u.u_drawer_progress;
    return vec4<f32>(color * alpha, alpha);
}
"#;

#[derive(Clone, Debug)]
pub struct BackdropShader {
    pub slot: usize,
    pub radii: [f32; 4],
    pub alpha_scale: f32,
    pub drawer_progress: f32,
    pub window_size: Size,
    pub bg_main: [f32; 4],
    pub bg_pill: [f32; 4],
    pub fg_main: [f32; 4],
    pub accent: [f32; 4],
    pub accent2: [f32; 4],
    pub selection: [f32; 4],
    pub clock: Arc<Mutex<ShaderClock>>,
    pub custom_shader: Option<CompiledShader>,
    pub shader_revision: u64,
    pub last_error: Arc<Mutex<Option<String>>>,
}

impl Default for BackdropShader {
    fn default() -> Self {
        Self {
            slot: 0,
            radii: [0.0; 4],
            alpha_scale: BACKDROP_ALPHA_DEFAULT,
            drawer_progress: 1.0,
            window_size: Size::new(1920.0, 1080.0),
            bg_main: [0.11, 0.09, 0.12, 0.86],
            bg_pill: [0.16, 0.12, 0.18, 0.86],
            fg_main: [0.99, 0.89, 1.0, 1.0],
            accent: [0.91, 0.46, 0.79, 1.0],
            accent2: [1.0, 0.76, 1.0, 1.0],
            selection: [0.75, 0.25, 0.63, 1.0],
            clock: Arc::new(Mutex::new(ShaderClock::new(60))),
            custom_shader: None,
            shader_revision: 0,
            last_error: Arc::new(Mutex::new(None)),
        }
    }
}

impl BackdropShader {
    #[allow(dead_code)]
    pub fn with_slot(&self, slot: usize) -> Self {
        let mut cloned = self.clone();
        cloned.slot = slot;
        cloned
    }

    pub fn with_slot_and_radii(&self, slot: usize, radii: [f32; 4], alpha_scale: f32) -> Self {
        let mut cloned = self.clone();
        cloned.slot = slot;
        cloned.radii = radii;
        cloned.alpha_scale = alpha_scale;
        cloned
    }

    pub fn with_drawer_progress(&self, progress: f32) -> Self {
        let mut cloned = self.clone();
        cloned.drawer_progress = progress;
        cloned
    }
}

impl<Message> Program<Message> for BackdropShader {
    type State = Option<iced::Point>;
    type Primitive = BackdropPrimitive;

    fn update(
        &self,
        state: &mut Self::State,
        event: &Event,
        _bounds: Rectangle,
        cursor: mouse::Cursor,
    ) -> Option<Action<Message>> {
        if let Some(p) = cursor.position() {
            *state = Some(p);
        }
        if let Event::Window(window::Event::RedrawRequested(now)) = event {
            if let Ok(mut clk) = self.clock.lock() {
                let next = clk.tick(*now);
                return Some(Action::request_redraw_at(next));
            }
        }
        None
    }

    fn draw(
        &self,
        state: &Self::State,
        cursor: mouse::Cursor,
        bounds: Rectangle,
    ) -> Self::Primitive {
        let (time, pulse) = self
            .clock
            .lock()
            .map(|c| c.snapshot())
            .unwrap_or((0.0, 0.0));
        let mouse = local_mouse_uv(cursor.position().or(*state).or_else(last_cursor_pos), bounds);

        BackdropPrimitive {
            slot: self.slot,
            radii: self.radii,
            alpha_scale: self.alpha_scale,
            uniforms: ShaderUniforms {
                u_resolution: [bounds.width.max(1.0), bounds.height.max(1.0)],
                u_mouse: mouse,
                u_time: time,
                u_scale: 1.0,
                u_drawer_progress: self.drawer_progress,
                u_event_pulse: pulse,
                u_bg_main: self.bg_main,
                u_bg_pill: self.bg_pill,
                u_fg_main: self.fg_main,
                u_accent: self.accent,
                u_accent2: self.accent2,
                u_selection: self.selection,
            },
            custom_shader: self.custom_shader.clone(),
            shader_revision: self.shader_revision,
            last_error: self.last_error.clone(),
        }
    }
}

#[derive(Debug)]
pub struct BackdropPrimitive {
    slot: usize,
    radii: [f32; 4],
    alpha_scale: f32,
    uniforms: ShaderUniforms,
    custom_shader: Option<CompiledShader>,
    shader_revision: u64,
    last_error: Arc<Mutex<Option<String>>>,
}

pub struct BackdropPipeline {
    format: wgpu::TextureFormat,
    bind_group_layout: wgpu::BindGroupLayout,
    slots: Vec<(wgpu::Buffer, wgpu::Buffer, wgpu::BindGroup)>,
    pipeline: wgpu::RenderPipeline,
    loaded_revision: u64,
}

impl BackdropPipeline {
    pub(crate) fn create_uniform_slot(
        device: &wgpu::Device,
        bind_group_layout: &wgpu::BindGroupLayout,
        label_prefix: &str,
    ) -> (wgpu::Buffer, wgpu::Buffer, wgpu::BindGroup) {
        let uniform_buffer = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some(label_prefix),
            size: std::mem::size_of::<ShaderUniforms>() as u64,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });

        let composite_buffer = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("lily-shader-composite"),
            size: std::mem::size_of::<ShaderCompositeUniforms>() as u64,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });

        let bind_group = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some(label_prefix),
            layout: bind_group_layout,
            entries: &[
                wgpu::BindGroupEntry {
                    binding: 0,
                    resource: uniform_buffer.as_entire_binding(),
                },
                wgpu::BindGroupEntry {
                    binding: 1,
                    resource: composite_buffer.as_entire_binding(),
                },
            ],
        });

        (uniform_buffer, composite_buffer, bind_group)
    }

    pub(crate) fn try_build_pipeline(
        device: &wgpu::Device,
        format: wgpu::TextureFormat,
        bind_group_layout: &wgpu::BindGroupLayout,
        wgsl: &str,
        label: &str,
    ) -> Result<wgpu::RenderPipeline, String> {
        Self::build_pipeline_modules(device, format, bind_group_layout, wgsl, "vs_main", None, "fs_main", label)
    }

    pub(crate) fn try_build_compiled_pipeline(
        device: &wgpu::Device,
        format: wgpu::TextureFormat,
        bind_group_layout: &wgpu::BindGroupLayout,
        source: &CompiledShader,
        label: &str,
    ) -> Result<wgpu::RenderPipeline, String> {
        match source {
            CompiledShader::Wgsl(wgsl) => Self::build_pipeline_modules(
                device,
                format,
                bind_group_layout,
                wgsl,
                "vs_main",
                None,
                "fs_main",
                label,
            ),
            CompiledShader::GlslTranslatedWgsl(frag_wgsl) => Self::build_pipeline_modules(
                device,
                format,
                bind_group_layout,
                GLSL_COMPAT_VERTEX_WGSL,
                "vs_main",
                Some(frag_wgsl.as_ref()),
                "main",
                label,
            ),
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn build_pipeline_modules(
        device: &wgpu::Device,
        format: wgpu::TextureFormat,
        bind_group_layout: &wgpu::BindGroupLayout,
        vertex_wgsl: &str,
        vertex_entry: &str,
        fragment_wgsl: Option<&str>,
        fragment_entry: &str,
        label: &str,
    ) -> Result<wgpu::RenderPipeline, String> {
        device.push_error_scope(wgpu::ErrorFilter::Validation);

        let srgb_target = format.is_srgb();
        let _ = srgb_target;
        let rewritten_combined;
        let effective_vertex = if fragment_wgsl.is_none() {
            rewritten_combined = wrap_wgsl_composite(vertex_wgsl, fragment_entry);
            rewritten_combined.as_deref().unwrap_or(vertex_wgsl)
        } else {
            vertex_wgsl
        };
        let rewritten_frag;
        let effective_fragment = match fragment_wgsl {
            Some(frag) => {
                rewritten_frag = wrap_wgsl_composite(frag, fragment_entry);
                Some(rewritten_frag.as_deref().unwrap_or(frag))
            }
            None => None,
        };

        let vertex_module = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some(label),
            source: wgpu::ShaderSource::Wgsl(effective_vertex.into()),
        });

        let separate_fragment_module = effective_fragment.map(|frag| {
            device.create_shader_module(wgpu::ShaderModuleDescriptor {
                label: Some(label),
                source: wgpu::ShaderSource::Wgsl(frag.into()),
            })
        });
        let fragment_module = separate_fragment_module.as_ref().unwrap_or(&vertex_module);

        let pipeline_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("lily-shader-layout"),
            bind_group_layouts: &[bind_group_layout],
            push_constant_ranges: &[],
        });

        let pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some(label),
            layout: Some(&pipeline_layout),
            vertex: wgpu::VertexState {
                module: &vertex_module,
                entry_point: Some(vertex_entry),
                compilation_options: wgpu::PipelineCompilationOptions::default(),
                buffers: &[],
            },
            primitive: wgpu::PrimitiveState::default(),
            depth_stencil: None,
            multisample: wgpu::MultisampleState::default(),
            fragment: Some(wgpu::FragmentState {
                module: fragment_module,
                entry_point: Some(fragment_entry),
                compilation_options: wgpu::PipelineCompilationOptions::default(),
                targets: &[Some(wgpu::ColorTargetState {
                    format,
                    blend: Some(wgpu::BlendState::PREMULTIPLIED_ALPHA_BLENDING),
                    write_mask: wgpu::ColorWrites::ALL,
                })],
            }),
            multiview: None,
            cache: None,
        });

        let _ = device.poll(wgpu::PollType::Poll);
        let mut fut = pin!(device.pop_error_scope());
        let mut cx = Context::from_waker(Waker::noop());
        if let Poll::Ready(Some(err)) = fut.as_mut().poll(&mut cx) {
            return Err(err.to_string());
        }

        Ok(pipeline)
    }
}

impl Pipeline for BackdropPipeline {
    fn new(device: &wgpu::Device, _queue: &wgpu::Queue, format: wgpu::TextureFormat) -> Self {
        let bind_group_layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("lily-backdrop-bgl"),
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
                    ty: wgpu::BindingType::Buffer {
                        ty: wgpu::BufferBindingType::Uniform,
                        has_dynamic_offset: false,
                        min_binding_size: None,
                    },
                    count: None,
                },
            ],
        });

        let slots = vec![Self::create_uniform_slot(
            device,
            &bind_group_layout,
            "lily-backdrop-slot",
        )];

        let pipeline = Self::try_build_pipeline(
            device,
            format,
            &bind_group_layout,
            DEFAULT_BACKDROP_WGSL,
            "lily-backdrop-default",
        )
        .expect("default backdrop WGSL must compile");

        Self {
            format,
            bind_group_layout,
            slots,
            pipeline,
            loaded_revision: 0,
        }
    }
}

impl Primitive for BackdropPrimitive {
    type Pipeline = BackdropPipeline;

    fn prepare(
        &self,
        pipeline: &mut Self::Pipeline,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        bounds: &Rectangle,
        viewport: &Viewport,
    ) {
        if pipeline.loaded_revision != self.shader_revision {
            pipeline.loaded_revision = self.shader_revision;
            let build_res = match &self.custom_shader {
                Some(compiled) => BackdropPipeline::try_build_compiled_pipeline(
                    device,
                    pipeline.format,
                    &pipeline.bind_group_layout,
                    compiled,
                    "lily-backdrop-custom",
                ),
                None => BackdropPipeline::try_build_pipeline(
                    device,
                    pipeline.format,
                    &pipeline.bind_group_layout,
                    DEFAULT_BACKDROP_WGSL,
                    "lily-backdrop-default",
                ),
            };
            match build_res {
                Ok(new_pipe) => {
                    pipeline.pipeline = new_pipe;
                    if let Ok(mut err_slot) = self.last_error.lock() {
                        *err_slot = None;
                    }
                }
                Err(err) => {
                    if let Ok(mut err_slot) = self.last_error.lock() {
                        *err_slot = Some(err);
                    }
                    if let Ok(fallback) = BackdropPipeline::try_build_pipeline(
                        device,
                        pipeline.format,
                        &pipeline.bind_group_layout,
                        DEFAULT_BACKDROP_WGSL,
                        "lily-backdrop-fallback",
                    ) {
                        pipeline.pipeline = fallback;
                    }
                }
            }
        }

        let scale = viewport.scale_factor();
        let mut uniforms = self.uniforms;
        uniforms.u_scale = scale;
        uniforms.u_resolution = [
            (bounds.width * scale).max(1.0),
            (bounds.height * scale).max(1.0),
        ];

        while pipeline.slots.len() <= self.slot {
            pipeline.slots.push(BackdropPipeline::create_uniform_slot(
                device,
                &pipeline.bind_group_layout,
                "lily-backdrop-slot",
            ));
        }

        queue.write_buffer(
            &pipeline.slots[self.slot].0,
            0,
            bytemuck::bytes_of(&uniforms),
        );
        let comp = ShaderCompositeUniforms {
            bounds_origin: [bounds.x * scale, bounds.y * scale],
            bounds_size: [
                (bounds.width * scale).max(1.0),
                (bounds.height * scale).max(1.0),
            ],
            radii: [
                self.radii[0] * scale,
                self.radii[1] * scale,
                self.radii[2] * scale,
                self.radii[3] * scale,
            ],
            alpha_scale: self.alpha_scale,
            is_srgb: if pipeline.format.is_srgb() { 1.0 } else { 0.0 },
            _pad: [0.0; 2],
        };
        queue.write_buffer(
            &pipeline.slots[self.slot].1,
            0,
            bytemuck::bytes_of(&comp),
        );
    }

    fn draw(&self, pipeline: &Self::Pipeline, render_pass: &mut wgpu::RenderPass<'_>) -> bool {
        let (_, _, bind_group) = pipeline.slots.get(self.slot).unwrap_or(&pipeline.slots[0]);
        render_pass.set_pipeline(&pipeline.pipeline);
        render_pass.set_bind_group(0, bind_group, &[]);
        render_pass.draw(0..3, 0..1);
        true
    }
}

fn skip_wgsl_ws_and_comments(src: &str, mut idx: usize) -> usize {
    let bytes = src.as_bytes();
    while idx < bytes.len() {
        let b = bytes[idx];
        if b.is_ascii_whitespace() {
            idx += 1;
            continue;
        }
        if idx + 1 < bytes.len() && b == b'/' && bytes[idx + 1] == b'/' {
            idx += 2;
            while idx < bytes.len() && bytes[idx] != b'\n' {
                idx += 1;
            }
            continue;
        }
        if idx + 1 < bytes.len() && b == b'/' && bytes[idx + 1] == b'*' {
            idx += 2;
            let mut depth = 1usize;
            while idx + 1 < bytes.len() && depth > 0 {
                if bytes[idx] == b'/' && bytes[idx + 1] == b'*' {
                    depth += 1;
                    idx += 2;
                } else if bytes[idx] == b'*' && bytes[idx + 1] == b'/' {
                    depth -= 1;
                    idx += 2;
                } else {
                    idx += 1;
                }
            }
            if depth > 0 {
                idx = bytes.len();
            }
            continue;
        }
        break;
    }
    idx
}

fn is_ident_byte(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_'
}

fn find_matching_paren(src: &str, open_idx: usize) -> Option<usize> {
    let bytes = src.as_bytes();
    if bytes.get(open_idx) != Some(&b'(') {
        return None;
    }
    let mut depth = 0usize;
    let mut i = open_idx;
    while i < bytes.len() {
        match bytes[i] {
            b'/' if i + 1 < bytes.len() && bytes[i + 1] == b'/' => {
                i += 2;
                while i < bytes.len() && bytes[i] != b'\n' {
                    i += 1;
                }
                continue;
            }
            b'/' if i + 1 < bytes.len() && bytes[i + 1] == b'*' => {
                i += 2;
                let mut cdepth = 1usize;
                while i + 1 < bytes.len() && cdepth > 0 {
                    if bytes[i] == b'/' && bytes[i + 1] == b'*' {
                        cdepth += 1;
                        i += 2;
                    } else if bytes[i] == b'*' && bytes[i + 1] == b'/' {
                        cdepth -= 1;
                        i += 2;
                    } else {
                        i += 1;
                    }
                }
                continue;
            }
            b'(' => depth += 1,
            b')' => {
                depth -= 1;
                if depth == 0 {
                    return Some(i);
                }
            }
            _ => {}
        }
        i += 1;
    }
    None
}

fn find_wgsl_fragment_fn(wgsl: &str, entry_point: &str) -> Option<(usize, usize, usize, usize, usize)> {
    let bytes = wgsl.as_bytes();
    let mut i = 0usize;
    while i < bytes.len() {
        i = skip_wgsl_ws_and_comments(wgsl, i);
        if i >= bytes.len() {
            break;
        }
        if wgsl[i..].starts_with("@fragment")
            && bytes.get(i + "@fragment".len()).is_none_or(|&b| !is_ident_byte(b))
        {
            let frag_attr_start = i;
            let mut cur = i + "@fragment".len();
            // Skip any additional attributes (e.g. @early_depth_test) before `fn`
            loop {
                cur = skip_wgsl_ws_and_comments(wgsl, cur);
                if cur < bytes.len() && bytes[cur] == b'@' {
                    cur += 1;
                    while cur < bytes.len() && is_ident_byte(bytes[cur]) {
                        cur += 1;
                    }
                    cur = skip_wgsl_ws_and_comments(wgsl, cur);
                    if cur < bytes.len() && bytes[cur] == b'(' {
                        cur = find_matching_paren(wgsl, cur)? + 1;
                    }
                    continue;
                }
                break;
            }
            if wgsl[cur..].starts_with("fn")
                && bytes.get(cur + 2).is_some_and(|&b| !is_ident_byte(b))
            {
                cur = skip_wgsl_ws_and_comments(wgsl, cur + 2);
                if wgsl[cur..].starts_with(entry_point)
                    && bytes
                        .get(cur + entry_point.len())
                        .is_none_or(|&b| !is_ident_byte(b))
                {
                    cur = skip_wgsl_ws_and_comments(wgsl, cur + entry_point.len());
                    if bytes.get(cur) == Some(&b'(') {
                        let params_open = cur;
                        let params_close = find_matching_paren(wgsl, params_open)?;
                        let after_params = skip_wgsl_ws_and_comments(wgsl, params_close + 1);
                        if wgsl[after_params..].starts_with("->") {
                            let ret_start = skip_wgsl_ws_and_comments(wgsl, after_params + 2);
                            let mut brace = ret_start;
                            while brace < bytes.len() {
                                brace = skip_wgsl_ws_and_comments(wgsl, brace);
                                if brace < bytes.len() && bytes[brace] == b'{' {
                                    return Some((
                                        frag_attr_start,
                                        params_open,
                                        params_close,
                                        ret_start,
                                        brace,
                                    ));
                                }
                                brace += 1;
                            }
                        }
                    }
                }
            }
        }
        if is_ident_byte(bytes[i]) {
            while i < bytes.len() && is_ident_byte(bytes[i]) {
                i += 1;
            }
        } else {
            i += 1;
        }
    }
    None
}

fn split_wgsl_params(params_raw: &str) -> Vec<&str> {
    let mut out = Vec::new();
    let bytes = params_raw.as_bytes();
    let mut paren_depth = 0usize;
    let mut angle_depth = 0usize;
    let mut start = 0usize;
    let mut i = 0usize;
    while i < bytes.len() {
        match bytes[i] {
            b'(' => paren_depth += 1,
            b')' => paren_depth = paren_depth.saturating_sub(1),
            b'<' => angle_depth += 1,
            b'>' => angle_depth = angle_depth.saturating_sub(1),
            b',' if paren_depth == 0 && angle_depth == 0 => {
                let seg = params_raw[start..i].trim();
                if !seg.is_empty() {
                    out.push(seg);
                }
                start = i + 1;
            }
            _ => {}
        }
        i += 1;
    }
    let tail = params_raw[start..].trim();
    if !tail.is_empty() {
        out.push(tail);
    }
    out
}

fn strip_leading_wgsl_attrs(param: &str) -> &str {
    let bytes = param.as_bytes();
    let mut i = 0usize;
    loop {
        i = skip_wgsl_ws_and_comments(param, i);
        if i < bytes.len() && bytes[i] == b'@' {
            i += 1;
            while i < bytes.len() && is_ident_byte(bytes[i]) {
                i += 1;
            }
            i = skip_wgsl_ws_and_comments(param, i);
            if i < bytes.len() && bytes[i] == b'(' {
                if let Some(close) = find_matching_paren(param, i) {
                    i = close + 1;
                } else {
                    break;
                }
            }
            continue;
        }
        break;
    }
    param[i..].trim()
}

fn find_matching_brace(src: &str, open_idx: usize) -> Option<usize> {
    let bytes = src.as_bytes();
    if bytes.get(open_idx) != Some(&b'{') {
        return None;
    }
    let mut depth = 0usize;
    let mut i = open_idx;
    while i < bytes.len() {
        match bytes[i] {
            b'/' if i + 1 < bytes.len() && bytes[i + 1] == b'/' => {
                i += 2;
                while i < bytes.len() && bytes[i] != b'\n' {
                    i += 1;
                }
                continue;
            }
            b'/' if i + 1 < bytes.len() && bytes[i + 1] == b'*' => {
                i += 2;
                let mut cdepth = 1usize;
                while i + 1 < bytes.len() && cdepth > 0 {
                    if bytes[i] == b'/' && bytes[i + 1] == b'*' {
                        cdepth += 1;
                        i += 2;
                    } else if bytes[i] == b'*' && bytes[i + 1] == b'/' {
                        cdepth -= 1;
                        i += 2;
                    } else {
                        i += 1;
                    }
                }
                continue;
            }
            b'{' => depth += 1,
            b'}' => {
                depth -= 1;
                if depth == 0 {
                    return Some(i);
                }
            }
            _ => {}
        }
        i += 1;
    }
    None
}

fn has_location_zero_attr(attr_prefix: &str) -> bool {
    let bytes = attr_prefix.as_bytes();
    let mut i = 0usize;
    while i < bytes.len() {
        i = skip_wgsl_ws_and_comments(attr_prefix, i);
        if i >= bytes.len() {
            break;
        }
        if bytes[i] == b'@' {
            i += 1;
            let ident_start = i;
            while i < bytes.len() && is_ident_byte(bytes[i]) {
                i += 1;
            }
            let ident = &attr_prefix[ident_start..i];
            i = skip_wgsl_ws_and_comments(attr_prefix, i);
            if i < bytes.len() && bytes[i] == b'(' {
                if let Some(close) = find_matching_paren(attr_prefix, i) {
                    if ident == "location" {
                        let inner = attr_prefix[i + 1..close].trim();
                        if inner == "0" || inner == "0u" {
                            return true;
                        }
                    }
                    i = close + 1;
                    continue;
                }
            }
        } else {
            i += 1;
        }
    }
    false
}

fn find_struct_location0_vec4_field<'a>(wgsl: &'a str, struct_name: &str) -> Option<&'a str> {
    let bytes = wgsl.as_bytes();
    let mut i = 0usize;
    while i < bytes.len() {
        i = skip_wgsl_ws_and_comments(wgsl, i);
        if i >= bytes.len() {
            break;
        }
        if wgsl[i..].starts_with("struct")
            && bytes.get(i + "struct".len()).is_some_and(|&b| !is_ident_byte(b))
        {
            let mut cur = skip_wgsl_ws_and_comments(wgsl, i + "struct".len());
            if wgsl[cur..].starts_with(struct_name)
                && bytes
                    .get(cur + struct_name.len())
                    .is_none_or(|&b| !is_ident_byte(b))
            {
                cur = skip_wgsl_ws_and_comments(wgsl, cur + struct_name.len());
                if bytes.get(cur) == Some(&b'{') {
                    let body_close = find_matching_brace(wgsl, cur)?;
                    let body = &wgsl[cur + 1..body_close];
                    for entry in split_wgsl_params(body) {
                        let clean = strip_leading_wgsl_attrs(entry);
                        let prefix_len = clean.as_ptr() as usize - entry.as_ptr() as usize;
                        let attr_prefix = &entry[..prefix_len];
                        if !has_location_zero_attr(attr_prefix) {
                            continue;
                        }
                        if let Some((field_name, field_type)) = clean.split_once(':') {
                            let compact_ty: String = field_type
                                .chars()
                                .filter(|c| !c.is_whitespace())
                                .collect();
                            if compact_ty == "vec4<f32>" {
                                return Some(field_name.trim());
                            }
                        }
                    }
                    return None;
                }
            }
        }
        if is_ident_byte(bytes[i]) {
            while i < bytes.len() && is_ident_byte(bytes[i]) {
                i += 1;
            }
        } else {
            i += 1;
        }
    }
    None
}

fn has_builtin_position_attr(attr_prefix: &str) -> bool {
    let bytes = attr_prefix.as_bytes();
    let mut i = 0usize;
    while i < bytes.len() {
        i = skip_wgsl_ws_and_comments(attr_prefix, i);
        if i >= bytes.len() {
            break;
        }
        if bytes[i] == b'@' {
            i += 1;
            let ident_start = i;
            while i < bytes.len() && is_ident_byte(bytes[i]) {
                i += 1;
            }
            let ident = &attr_prefix[ident_start..i];
            i = skip_wgsl_ws_and_comments(attr_prefix, i);
            if i < bytes.len() && bytes[i] == b'(' {
                if let Some(close) = find_matching_paren(attr_prefix, i) {
                    if ident == "builtin" && attr_prefix[i + 1..close].trim() == "position" {
                        return true;
                    }
                    i = close + 1;
                    continue;
                }
            }
        } else {
            i += 1;
        }
    }
    false
}

fn find_struct_builtin_position_field<'a>(wgsl: &'a str, struct_name: &str) -> Option<&'a str> {
    let bytes = wgsl.as_bytes();
    let mut i = 0usize;
    while i < bytes.len() {
        i = skip_wgsl_ws_and_comments(wgsl, i);
        if i >= bytes.len() {
            break;
        }
        if wgsl[i..].starts_with("struct")
            && bytes.get(i + "struct".len()).is_some_and(|&b| !is_ident_byte(b))
        {
            let mut cur = skip_wgsl_ws_and_comments(wgsl, i + "struct".len());
            if wgsl[cur..].starts_with(struct_name)
                && bytes
                    .get(cur + struct_name.len())
                    .is_none_or(|&b| !is_ident_byte(b))
            {
                cur = skip_wgsl_ws_and_comments(wgsl, cur + struct_name.len());
                if bytes.get(cur) == Some(&b'{') {
                    let body_close = find_matching_brace(wgsl, cur)?;
                    let body = &wgsl[cur + 1..body_close];
                    for entry in split_wgsl_params(body) {
                        let clean = strip_leading_wgsl_attrs(entry);
                        let prefix_len = clean.as_ptr() as usize - entry.as_ptr() as usize;
                        let attr_prefix = &entry[..prefix_len];
                        if !has_builtin_position_attr(attr_prefix) {
                            continue;
                        }
                        if let Some((field_name, _)) = clean.split_once(':') {
                            return Some(field_name.trim());
                        }
                    }
                    return None;
                }
            }
        }
        if is_ident_byte(bytes[i]) {
            while i < bytes.len() && is_ident_byte(bytes[i]) {
                i += 1;
            }
        } else {
            i += 1;
        }
    }
    None
}

/// Wraps a WGSL `@fragment fn <entry_point>(...) -> ...` shader so that:
/// 1. Every fragment is masked to the island's per-corner rounded rectangle (`radii`),
/// 2. Alpha/intensity is attenuated by `lily_comp.alpha_scale`, and
/// 3. On sRGB surface targets (`is_srgb > 0.5`), premultiplied sRGB outputs blend with
///    GTK4 GL-sRGB brightness parity over dark charcoal glass without washing out dark themes.
pub(crate) fn wrap_wgsl_composite(wgsl: &str, entry_point: &str) -> Option<String> {
    let (frag_start, params_open, params_close, ret_start, body_open) =
        find_wgsl_fragment_fn(wgsl, entry_point)?;

    let params_raw = &wgsl[params_open + 1..params_close];
    let ret_raw = wgsl[ret_start..body_open].trim();
    let (helper_ret, struct_field) = if ret_raw.contains("vec4<f32>") {
        ("vec4<f32>", None)
    } else {
        let struct_name = strip_leading_wgsl_attrs(ret_raw).trim();
        if struct_name.is_empty() || !struct_name.bytes().all(is_ident_byte) {
            return None;
        }
        let field_name = find_struct_location0_vec4_field(wgsl, struct_name)?;
        (struct_name, Some(field_name))
    };

    let mut helper_params = Vec::new();
    let mut call_args = Vec::new();
    let mut frag_pos_expr: Option<String> = None;
    for param in split_wgsl_params(params_raw) {
        let clean = strip_leading_wgsl_attrs(param);
        let prefix_len = clean.as_ptr() as usize - param.as_ptr() as usize;
        let attr_prefix = &param[..prefix_len];
        let (name_raw, ty_raw) = clean.split_once(':')?;
        let name = name_raw.trim();
        let ty = ty_raw.trim();
        if name.is_empty() {
            return None;
        }
        if frag_pos_expr.is_none() {
            if has_builtin_position_attr(attr_prefix) {
                frag_pos_expr = Some(format!("{}.xy", name));
            } else if ty.bytes().all(is_ident_byte) {
                if let Some(field) = find_struct_builtin_position_field(wgsl, ty) {
                    frag_pos_expr = Some(format!("{}.{}.xy", name, field));
                }
            }
        }
        helper_params.push(clean);
        call_args.push(name);
    }

    let (outer_params, pos_arg) = match frag_pos_expr {
        Some(expr) => (params_raw.to_string(), expr),
        None => {
            let trimmed = params_raw.trim();
            let combined = if trimmed.is_empty() {
                "@builtin(position) lily_frag_pos: vec4<f32>".to_string()
            } else {
                format!("{}, @builtin(position) lily_frag_pos: vec4<f32>", trimmed)
            };
            (combined, "lily_frag_pos.xy".to_string())
        }
    };

    let mut out = String::with_capacity(wgsl.len() + 2048);
    out.push_str(&wgsl[..frag_start]);
    out.push_str("fn lily_srgb_orig_frag(");
    out.push_str(&helper_params.join(", "));
    out.push_str(") -> ");
    out.push_str(helper_ret);
    out.push(' ');
    out.push_str(&wgsl[body_open..]);
    if !out.ends_with('\n') {
        out.push('\n');
    }
    out.push_str(
        r#"
struct LilyCompUniforms {
    bounds_origin: vec2<f32>,
    bounds_size: vec2<f32>,
    radii: vec4<f32>,
    alpha_scale: f32,
    is_srgb: f32,
    _pad0: f32,
    _pad1: f32,
};

@group(0) @binding(1)
var<uniform> lily_comp: LilyCompUniforms;

fn lily_srgb_ch_to_linear(x: f32) -> f32 {
    let v = max(x, 0.0);
    if (v <= 0.04045) {
        return v / 12.92;
    }
    return pow((v + 0.055) / 1.055, 2.4);
}

fn lily_corner_mask(frag_xy: vec2<f32>) -> f32 {
    let b = max(lily_comp.bounds_size, vec2<f32>(1.0, 1.0));
    let local = frag_xy - lily_comp.bounds_origin;
    let half_b = b * 0.5;
    let p = local - half_b;
    let r_top = select(lily_comp.radii.x, lily_comp.radii.y, p.x > 0.0);
    let r_bot = select(lily_comp.radii.w, lily_comp.radii.z, p.x > 0.0);
    let r = min(select(r_top, r_bot, p.y > 0.0), min(half_b.x, half_b.y));
    if (r <= 0.5) {
        return 1.0;
    }
    let q = abs(p) - (half_b - vec2<f32>(r, r));
    let sdf = length(max(q, vec2<f32>(0.0, 0.0))) + min(max(q.x, q.y), 0.0) - r;
    return 1.0 - smoothstep(-0.75, 0.75, sdf);
}

fn lily_composite_out(c: vec4<f32>, frag_xy: vec2<f32>) -> vec4<f32> {
    let mask = lily_corner_mask(frag_xy);
    let atten = clamp(lily_comp.alpha_scale, 0.0, 1.5) * mask;
    let a = clamp(c.a, 0.0, 1.0) * atten;
    let rgb = max(c.rgb, vec3<f32>(0.0)) * atten;
    if (lily_comp.is_srgb <= 0.5) {
        return vec4<f32>(rgb, a);
    }
    let base_premul = min(rgb, vec3<f32>(a));
    let excess = max(rgb - vec3<f32>(a), vec3<f32>(0.0));
    let direct_lin = vec3<f32>(
        lily_srgb_ch_to_linear(base_premul.r),
        lily_srgb_ch_to_linear(base_premul.g),
        lily_srgb_ch_to_linear(base_premul.b),
    );
    var unpremul_lin = vec3<f32>(0.0);
    if (a > 0.0001) {
        let unpremul = base_premul / a;
        unpremul_lin = vec3<f32>(
            lily_srgb_ch_to_linear(unpremul.r),
            lily_srgb_ch_to_linear(unpremul.g),
            lily_srgb_ch_to_linear(unpremul.b),
        ) * a;
    }
    let srgb_w = mix("#,
    );
    out.push_str(&format!(
        "{:.2}, 1.0, smoothstep({:.2}, {:.2}, a));
    let lin = mix(direct_lin, unpremul_lin, srgb_w)
        + vec3<f32>(
            pow(max(excess.r, 0.0), {:.2}),
            pow(max(excess.g, 0.0), {:.2}),
            pow(max(excess.b, 0.0), {:.2}),
        );
    return vec4<f32>(lin, a);
}}

@fragment
fn ",
        SRGB_LOW_ALPHA_FLOOR,
        SRGB_SMOOTHSTEP_LO,
        SRGB_SMOOTHSTEP_HI,
        SRGB_EXCESS_GAMMA,
        SRGB_EXCESS_GAMMA,
        SRGB_EXCESS_GAMMA,
    ));
    out.push_str(entry_point);
    out.push('(');
    out.push_str(&outer_params);
    out.push_str(") -> ");
    out.push_str(ret_raw);
    if let Some(field) = struct_field {
        out.push_str(" {\n    var lily_srgb_out = lily_srgb_orig_frag(");
        out.push_str(&call_args.join(", "));
        out.push_str(");\n    lily_srgb_out.");
        out.push_str(field);
        out.push_str(" = lily_composite_out(lily_srgb_out.");
        out.push_str(field);
        out.push_str(", ");
        out.push_str(&pos_arg);
        out.push_str(");\n    return lily_srgb_out;\n}\n");
    } else {
        out.push_str(" {\n    return lily_composite_out(lily_srgb_orig_frag(");
        out.push_str(&call_args.join(", "));
        out.push_str("), ");
        out.push_str(&pos_arg);
        out.push_str(");\n}\n");
    }
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::shader::glsl::translate_glsl_fragment_to_wgsl;
    use crate::shader::overlay::DEFAULT_OVERLAY_NOOP_WGSL;

    fn assert_valid_wgsl(src: &str) {
        let parsed = naga::front::wgsl::parse_str(src).unwrap_or_else(|e| {
            panic!(
                "wrapped WGSL failed parse: {}\n{}",
                e.emit_to_string(src),
                src
            )
        });
        let mut validator = naga::valid::Validator::new(
            naga::valid::ValidationFlags::all(),
            naga::valid::Capabilities::empty(),
        );
        validator
            .validate(&parsed)
            .unwrap_or_else(|e| panic!("wrapped WGSL failed validation: {:?}", e));
    }

    #[test]
    fn wraps_default_backdrop_and_overlay_wgsl() {
        let bd = wrap_wgsl_composite(DEFAULT_BACKDROP_WGSL, "fs_main")
            .expect("default backdrop WGSL must wrap");
        assert!(bd.contains("fn lily_srgb_orig_frag(in: VertexOut) -> vec4<f32>"));
        assert!(bd.contains("@fragment\nfn fs_main(in: VertexOut) -> @location(0) vec4<f32>"));
        assert!(bd.contains("lily_composite_out(lily_srgb_orig_frag(in), in.pos.xy)"));
        assert_valid_wgsl(&bd);

        let ov = wrap_wgsl_composite(DEFAULT_OVERLAY_NOOP_WGSL, "fs_main")
            .expect("default overlay WGSL must wrap");
        assert!(ov.contains("fn lily_srgb_orig_frag(_in: VertexOut) -> vec4<f32>"));
        assert!(ov.contains("lily_composite_out(lily_srgb_orig_frag(_in), _in.pos.xy)"));
        assert_valid_wgsl(&ov);
    }

    #[test]
    fn wraps_inline_attribute_wgsl_params_and_ignores_comments() {
        let src = r#"
// @fragment fn fs_main(fake: vec4<f32>) -> @location(0) vec4<f32> { return fake; }
/* another @fragment fn fs_main() */
@fragment
fn fs_main(
    @builtin(position) pos: vec4<f32>,
    @location(0) @interpolate(perspective) uv: vec2<f32>,
) -> @location(0) vec4<f32> {
    return vec4<f32>(uv, 0.0, 1.0);
}
"#;
        let wrapped = wrap_wgsl_composite(src, "fs_main").expect("inline attrs must wrap");
        assert!(wrapped.contains("fn lily_srgb_orig_frag(pos: vec4<f32>, uv: vec2<f32>) -> vec4<f32>"));
        assert!(wrapped.contains("lily_composite_out(lily_srgb_orig_frag(pos, uv), pos.xy)"));
        assert_valid_wgsl(&wrapped);
    }

    #[test]
    fn wraps_naga_translated_glsl_shaders() {
        let bd_glsl = r#"
void main() {
    fragColor = vec4(u_bg_main.rgb * 0.4, 0.4);
}
"#;
        let ov_glsl = r#"
void main() {
    fragColor = vec4(u_accent.rgb * 0.1, 0.1);
}
"#;
        for glsl in [bd_glsl, ov_glsl] {
            let wgsl = translate_glsl_fragment_to_wgsl(glsl).expect("GLSL must translate");
            let wrapped = wrap_wgsl_composite(&wgsl, "main")
                .expect("naga-translated GLSL fragment must wrap for composite clipping & sRGB conversion");
            assert!(wrapped.contains("fn lily_srgb_orig_frag("));
            assert!(wrapped.contains("@fragment\nfn main("));
            assert!(wrapped.contains("@group(0) @binding(1)"));
            assert!(wrapped.contains("lily_frag_pos: vec4<f32>"));
            assert_valid_wgsl(&wrapped);
        }
    }

    #[test]
    fn alpha_scale_attenuates_smoothly_with_surface_opacity() {
        let low = crate::shader::backdrop_alpha_scale(0.45);
        let high = crate::shader::backdrop_alpha_scale(0.92);
        assert!(low > high);
        assert!((crate::shader::BACKDROP_ALPHA_MIN..=crate::shader::BACKDROP_ALPHA_MAX).contains(&low));
        assert!((crate::shader::BACKDROP_ALPHA_MIN..=crate::shader::BACKDROP_ALPHA_MAX).contains(&high));
        let ov_low = crate::shader::overlay_alpha_scale(0.45);
        let ov_high = crate::shader::overlay_alpha_scale(0.92);
        assert!(ov_low > ov_high);
        assert!((crate::shader::OVERLAY_ALPHA_MIN..=crate::shader::OVERLAY_ALPHA_MAX).contains(&ov_low));
        assert!((crate::shader::OVERLAY_ALPHA_MIN..=crate::shader::OVERLAY_ALPHA_MAX).contains(&ov_high));
        assert!(crate::shader::backdrop_alpha_scale(0.85) > crate::shader::overlay_alpha_scale(0.85));
    }

    #[test]
    fn local_mouse_uv_maps_pane_coordinates_accurately() {
        let bounds = Rectangle::new(iced::Point::new(1520.0, 40.0), Size::new(400.0, 1000.0));
        assert_eq!(local_mouse_uv(None, bounds), [0.5, 0.5]);
        assert_eq!(
            local_mouse_uv(Some(iced::Point::new(1720.0, 290.0)), bounds),
            [0.5, 0.75]
        );
        assert_eq!(
            local_mouse_uv(Some(iced::Point::new(1520.0, 40.0)), bounds),
            [0.0, 1.0]
        );
        assert_eq!(
            local_mouse_uv(Some(iced::Point::new(1920.0, 1040.0)), bounds),
            [1.0, 0.0]
        );
    }
}
