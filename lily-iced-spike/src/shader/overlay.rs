use std::sync::{Arc, Mutex};

use iced::mouse;
use iced::wgpu;
use iced::widget::shader::{Action, Pipeline, Primitive, Program, Viewport};
use iced::{Event, Rectangle, Size};

use super::backdrop::BackdropPipeline;
use super::{
    last_cursor_pos, local_mouse_uv, CompiledShader, ShaderClock, ShaderCompositeUniforms,
    ShaderUniforms, OVERLAY_ALPHA_DEFAULT,
};

pub const DEFAULT_OVERLAY_NOOP_WGSL: &str = r#"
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
fn fs_main(_in: VertexOut) -> @location(0) vec4<f32> {
    return vec4<f32>(0.0, 0.0, 0.0, 0.0);
}
"#;

/// Click-through foreground shader (`shaders/overlay.wgsl` or `shaders/overlay.frag`) layered
/// above widgets via `stack!`. Does not capture pointer events or set a cursor interaction.
#[derive(Clone, Debug)]
pub struct OverlayShader {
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

impl Default for OverlayShader {
    fn default() -> Self {
        Self {
            slot: 0,
            radii: [0.0; 4],
            alpha_scale: OVERLAY_ALPHA_DEFAULT,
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

impl OverlayShader {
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

impl<Message> Program<Message> for OverlayShader {
    type State = Option<iced::Point>;
    type Primitive = OverlayPrimitive;

    fn update(
        &self,
        state: &mut Self::State,
        _event: &Event,
        _bounds: Rectangle,
        cursor: mouse::Cursor,
    ) -> Option<Action<Message>> {
        if let Some(p) = cursor.position() {
            *state = Some(p);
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

        OverlayPrimitive {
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
pub struct OverlayPrimitive {
    slot: usize,
    radii: [f32; 4],
    alpha_scale: f32,
    uniforms: ShaderUniforms,
    custom_shader: Option<CompiledShader>,
    shader_revision: u64,
    last_error: Arc<Mutex<Option<String>>>,
}

pub struct OverlayPipeline {
    format: wgpu::TextureFormat,
    bind_group_layout: wgpu::BindGroupLayout,
    slots: Vec<(wgpu::Buffer, wgpu::Buffer, wgpu::BindGroup)>,
    pipeline: wgpu::RenderPipeline,
    loaded_revision: u64,
}

impl Pipeline for OverlayPipeline {
    fn new(device: &wgpu::Device, _queue: &wgpu::Queue, format: wgpu::TextureFormat) -> Self {
        let bind_group_layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("lily-overlay-bgl"),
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

        let slots = vec![BackdropPipeline::create_uniform_slot(
            device,
            &bind_group_layout,
            "lily-overlay-slot",
        )];

        let pipeline = BackdropPipeline::try_build_pipeline(
            device,
            format,
            &bind_group_layout,
            DEFAULT_OVERLAY_NOOP_WGSL,
            "lily-overlay-default",
        )
        .expect("default overlay WGSL must compile");

        Self {
            format,
            bind_group_layout,
            slots,
            pipeline,
            loaded_revision: 0,
        }
    }
}

impl Primitive for OverlayPrimitive {
    type Pipeline = OverlayPipeline;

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
                    "lily-overlay-custom",
                ),
                None => BackdropPipeline::try_build_pipeline(
                    device,
                    pipeline.format,
                    &pipeline.bind_group_layout,
                    DEFAULT_OVERLAY_NOOP_WGSL,
                    "lily-overlay-default",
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
                        DEFAULT_OVERLAY_NOOP_WGSL,
                        "lily-overlay-fallback",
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
                "lily-overlay-slot",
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
