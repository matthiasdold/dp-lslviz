//! The wgpu trace renderer: draws a tile's [`ColumnCache`] from a copy of
//! its ring on the GPU.
//!
//! ```text
//! ColumnCache (CPU ring)  ──changed columns only──►  column texture (GPU ring)
//! lanes: row, position, gain, centre, colour  ──────►  lane buffer (tiny, every frame)
//!                                         one draw call per tile:
//!                                         6 vertices per column × one instance per lane
//! ```
//!
//! **Why a texture?** The vertex shader needs random access to the spans.
//! Storage buffers would be the obvious choice, but many downlevel GPUs and
//! wgpu's GL backend can't read them in vertex shaders (AGENTS.md:
//! downlevel defaults only). Loading from a texture works everywhere,
//! including software adapters. `Rg32Float` holds one `[lo, hi]` span per
//! texel, exactly the CPU layout, so uploads are plain copies.
//!
//! Every wgpu handle (`Device`, `Texture`, `Buffer`, …) is a reference-counted
//! pointer: cloning one is like `Arc::clone`, cheap and without allocation.

use std::ops::Range;

use bytemuck::{Pod, Zeroable};

use crate::columns::ColumnCache;

/// Two `f32` per texel: a span's `[lo, hi]`.
const FORMAT: wgpu::TextureFormat = wgpu::TextureFormat::Rg32Float;
/// How the GPU marks a column without data: `lo > hi` (the shader skips
/// it). NaN can't be used: shader compilers may assume there is none.
const EMPTY: [f32; 2] = [1.0, -1.0];
/// Texture widths are rounded up to this, so small width changes (dragging
/// a splitter) don't create a new texture every frame.
const WIDTH_STEP: u32 = 256;

/// Where and how one lane (one channel) is drawn. Sent to the GPU as one
/// instance; rewritten every frame (≈ 24 bytes per lane).
///
/// `#[repr(C)]` fixes the field order and padding like a C struct, and
/// `Pod` ("plain old data") lets `bytemuck` view a `&[Lane]` as bytes
/// without copying. (Python analogy: a NumPy structured dtype.)
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Pod, Zeroable)]
pub struct Lane {
    /// Channel index in the stream (= texture row).
    pub row: u32,
    /// Middle of the lane, physical pixels from the top of the plot.
    pub y_mid: f32,
    /// Physical pixels per signal unit.
    pub ppu: f32,
    /// Signal value drawn on the lane's middle line.
    pub center: f32,
    /// Minimum trace thickness in physical pixels.
    pub thick: f32,
    /// egui's `Color32::to_array()`: sRGB, premultiplied alpha.
    pub colour: [u8; 4],
}

/// The shader's `Params` (see `traces.wgsl`); same layout.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, Pod, Zeroable)]
struct Params {
    size: [f32; 2],
    col_w: f32,
    first_slot: u32,
    cap: u32,
    sweep: u32,
    gap: u32,
    lines: u32,
    shift: u32,
    _pad: [u32; 3],
}

/// How a tile's plot is laid out this frame.
#[derive(Clone, Copy, Debug)]
pub struct View {
    /// Plot size in physical pixels: the viewport egui sets for the paint
    /// callback ([`plot_size_px`]).
    pub size_px: [f32; 2],
    /// Sweep mode: column `c` is drawn at x position `(c + shift) % count`.
    pub sweep: bool,
    /// Sweep mode: see `sweep` ([`sweep_shift`] computes it).
    pub shift: usize,
    /// Sweep mode: leave out the oldest `gap` columns.
    pub gap: usize,
    /// Line mode ([`LiveWindow::lines`](crate::LiveWindow::lines)): lines
    /// from sample to sample instead of min/max spans.
    pub lines: bool,
}

/// Sweep mode: the shift that draws column `c` at x position
/// `(c + shift) mod count` such that a column starting at time `t` lands at
/// `⌊t / col_s⌋ mod count` (`col_s` = seconds per column). Tiles with the
/// same window then agree on where a moment is drawn, whatever their rate.
///
/// `offset` is the stream's time at sample 0 in columns: `t0 / col_s` with
/// `t0 = time(n) − n / rate`. It is constant for a regular stream, but
/// timestamps carry jitter, and a shift that flipped between two values
/// would move every drawn column by one, frame after frame (flicker). So
/// `prev`, the shift used last frame, is kept unless the offset has moved
/// more than a quarter column beyond it.
pub fn sweep_shift(offset: f64, count: usize, prev: Option<usize>) -> usize {
    let n = count.max(1) as f64;
    let off = offset.rem_euclid(n);
    if let Some(p) = prev {
        // Distance from `p` to `off` around the ring, in [−n/2, n/2).
        let d = (off - p as f64 + n / 2.0).rem_euclid(n) - n / 2.0;
        if d > -0.25 && d < 1.25 {
            return p;
        }
    }
    (off.floor() as usize) % count.max(1)
}

/// A plot rectangle's size in physical pixels, rounded the way egui rounds
/// a paint callback's viewport (each edge to the nearest pixel).
pub fn plot_size_px(min: [f32; 2], max: [f32; 2], pixels_per_point: f32) -> [f32; 2] {
    let px = |v: f32| (v * pixels_per_point).round();
    [px(max[0]) - px(min[0]), px(max[1]) - px(min[1])]
}

/// Shared by all tiles: the pipeline and the device. Create once, when the
/// window's wgpu device is known.
pub struct TraceRenderer {
    device: wgpu::Device,
    queue: wgpu::Queue,
    pipeline: wgpu::RenderPipeline,
    layout: wgpu::BindGroupLayout,
    max_dim: u32,
}

impl TraceRenderer {
    /// Builds the pipeline for a render target of format `target` with
    /// `samples` samples per pixel (egui's MSAA setting; 1 = off) and no
    /// depth buffer, as egui's render pass has.
    ///
    /// `None` if the adapter can't sample the column texture format; the
    /// caller then draws traces another way (capability check, AGENTS.md).
    pub fn new(
        adapter: &wgpu::Adapter,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        target: wgpu::TextureFormat,
        samples: u32,
    ) -> Option<TraceRenderer> {
        let needed = wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST;
        if !adapter
            .get_texture_format_features(FORMAT)
            .allowed_usages
            .contains(needed)
        {
            log::warn!("GPU cannot sample {FORMAT:?}; drawing traces without the GPU renderer");
            return None;
        }
        let shader = device.create_shader_module(wgpu::include_wgsl!("traces.wgsl"));
        let layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("traces"),
            entries: &[
                wgpu::BindGroupLayoutEntry {
                    binding: 0,
                    visibility: wgpu::ShaderStages::VERTEX,
                    ty: wgpu::BindingType::Texture {
                        // `textureLoad` only: no sampler, no filtering.
                        sample_type: wgpu::TextureSampleType::Float { filterable: false },
                        view_dimension: wgpu::TextureViewDimension::D2,
                        multisampled: false,
                    },
                    count: None,
                },
                wgpu::BindGroupLayoutEntry {
                    binding: 1,
                    visibility: wgpu::ShaderStages::VERTEX,
                    ty: wgpu::BindingType::Buffer {
                        ty: wgpu::BufferBindingType::Uniform,
                        has_dynamic_offset: false,
                        min_binding_size: None,
                    },
                    count: None,
                },
            ],
        });
        let pipeline_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("traces"),
            bind_group_layouts: &[Some(&layout)],
            immediate_size: 0,
        });
        // One `Lane` per instance. `vertex_attr_array!` is a wgpu macro that
        // lists the fields with their shader locations and computes the
        // byte offsets (they must match `Lane`'s `#[repr(C)]` layout).
        let lane_attributes = wgpu::vertex_attr_array![
            0 => Uint32, 1 => Float32, 2 => Float32, 3 => Float32, 4 => Float32, 5 => Unorm8x4
        ];
        let lanes = wgpu::VertexBufferLayout {
            array_stride: size_of::<Lane>() as wgpu::BufferAddress,
            step_mode: wgpu::VertexStepMode::Instance,
            attributes: &lane_attributes,
        };
        let pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("traces"),
            layout: Some(&pipeline_layout),
            vertex: wgpu::VertexState {
                module: &shader,
                entry_point: Some("vs_main"),
                compilation_options: Default::default(),
                buffers: &[Some(lanes)],
            },
            primitive: wgpu::PrimitiveState::default(), // triangle list, no culling
            depth_stencil: None,
            multisample: wgpu::MultisampleState {
                count: samples.max(1),
                ..Default::default()
            },
            fragment: Some(wgpu::FragmentState {
                module: &shader,
                entry_point: Some(if target.is_srgb() {
                    "fs_linear"
                } else {
                    "fs_gamma"
                }),
                compilation_options: Default::default(),
                targets: &[Some(wgpu::ColorTargetState {
                    format: target,
                    // Like egui: colours have premultiplied alpha.
                    blend: Some(wgpu::BlendState::PREMULTIPLIED_ALPHA_BLENDING),
                    write_mask: wgpu::ColorWrites::ALL,
                })],
            }),
            multiview_mask: None,
            cache: None,
        });
        Some(TraceRenderer {
            device: device.clone(),
            queue: queue.clone(),
            pipeline,
            layout,
            max_dim: device.limits().max_texture_dimension_2d,
        })
    }

    /// Most columns per tile (texture width limit; 8192 on egui's device).
    pub fn max_columns(&self) -> usize {
        self.max_dim as usize
    }

    /// Most channels per stream (texture height limit).
    pub fn max_channels(&self) -> usize {
        self.max_dim as usize
    }
}

/// The GPU copy of one tile's column ring, plus its lanes.
pub struct TileTraces {
    params: wgpu::Buffer,
    /// Column texture and the bind group that refers to it.
    texture: Option<(wgpu::Texture, wgpu::BindGroup)>,
    lanes: Option<wgpu::Buffer>,
    lanes_cap: usize,
    n_lanes: u32,
    count: u32,
    /// Upload buffer, kept between frames.
    staging: Vec<[f32; 2]>,
}

impl TileTraces {
    pub fn new(r: &TraceRenderer) -> TileTraces {
        TileTraces {
            params: r.device.create_buffer(&wgpu::BufferDescriptor {
                label: Some("trace params"),
                size: size_of::<Params>() as wgpu::BufferAddress,
                usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
                mapped_at_creation: false,
            }),
            texture: None,
            lanes: None,
            lanes_cap: 0,
            n_lanes: 0,
            count: 0,
            staging: Vec::new(),
        }
    }

    /// Copies what changed in `cache` since the last call to the GPU. Call
    /// after every [`ColumnCache::update`].
    ///
    /// **Hot path:** while scrolling, one small texture write per frame (the
    /// new columns of all channels). A new texture only when the tile gets
    /// wider than the current one or the channel count changes.
    pub fn sync(&mut self, r: &TraceRenderer, cache: &ColumnCache) {
        let (w, h) = (cache.cap() as u32, cache.channels() as u32);
        self.count = 0;
        if w == 0 || h == 0 || w > r.max_dim || h > r.max_dim {
            return; // nothing to draw (the caller keeps within the limits)
        }
        let fits = self
            .texture
            .as_ref()
            .is_some_and(|(t, _)| t.width() >= w && t.height() == h);
        if fits {
            for range in cache.changed() {
                self.upload(r, cache, range);
            }
        } else {
            self.create_texture(r, w.next_multiple_of(WIDTH_STEP).min(r.max_dim), h);
            self.upload(r, cache, cache.valid());
        }
        self.count = w;
    }

    fn create_texture(&mut self, r: &TraceRenderer, width: u32, height: u32) {
        let texture = r.device.create_texture(&wgpu::TextureDescriptor {
            label: Some("trace columns"),
            size: wgpu::Extent3d {
                width,
                height,
                depth_or_array_layers: 1,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: FORMAT,
            usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
            view_formats: &[],
        });
        let view = texture.create_view(&wgpu::TextureViewDescriptor::default());
        let bind_group = r.device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("traces"),
            layout: &r.layout,
            entries: &[
                wgpu::BindGroupEntry {
                    binding: 0,
                    resource: wgpu::BindingResource::TextureView(&view),
                },
                wgpu::BindGroupEntry {
                    binding: 1,
                    resource: self.params.as_entire_binding(),
                },
            ],
        });
        self.texture = Some((texture, bind_group));
    }

    /// Uploads the absolute columns `cols` (at most one ring's worth): one
    /// rectangle per contiguous run of slots, all channels at once.
    fn upload(&mut self, r: &TraceRenderer, cache: &ColumnCache, cols: Range<u64>) {
        let Some((texture, _)) = &self.texture else {
            return;
        };
        let channels = cache.channels();
        let cap = cache.cap();
        let mut c = cols.start;
        while c < cols.end {
            let s0 = cache.slot(c);
            let len = ((cols.end - c) as usize).min(cap - s0);
            stage(&mut self.staging, cache, s0, len);
            r.queue.write_texture(
                wgpu::TexelCopyTextureInfo {
                    texture,
                    mip_level: 0,
                    origin: wgpu::Origin3d {
                        x: s0 as u32,
                        y: 0,
                        z: 0,
                    },
                    aspect: wgpu::TextureAspect::All,
                },
                bytemuck::cast_slice(&self.staging),
                wgpu::TexelCopyBufferLayout {
                    offset: 0,
                    bytes_per_row: Some((len * size_of::<[f32; 2]>()) as u32),
                    rows_per_image: Some(channels as u32),
                },
                wgpu::Extent3d {
                    width: len as u32,
                    height: channels as u32,
                    depth_or_array_layers: 1,
                },
            );
            c += len as u64;
        }
    }

    /// Sets this frame's layout and lanes (drawn in order: the last one on
    /// top). Only small writes; no signal data.
    pub fn set_view(
        &mut self,
        r: &TraceRenderer,
        cache: &ColumnCache,
        view: &View,
        lanes: &[Lane],
    ) {
        let params = Params {
            size: view.size_px,
            col_w: view.size_px[0] / cache.cap().max(1) as f32,
            first_slot: cache.slot(cache.valid().start) as u32,
            cap: cache.cap() as u32,
            sweep: u32::from(view.sweep),
            gap: view.gap as u32,
            lines: u32::from(view.lines),
            shift: (view.shift % cache.cap().max(1)) as u32,
            _pad: [0; 3],
        };
        r.queue
            .write_buffer(&self.params, 0, bytemuck::bytes_of(&params));
        if lanes.len() > self.lanes_cap {
            self.lanes_cap = lanes.len().next_power_of_two();
            self.lanes = Some(r.device.create_buffer(&wgpu::BufferDescriptor {
                label: Some("trace lanes"),
                size: (self.lanes_cap * size_of::<Lane>()) as wgpu::BufferAddress,
                usage: wgpu::BufferUsages::VERTEX | wgpu::BufferUsages::COPY_DST,
                mapped_at_creation: false,
            }));
        }
        if let Some(buf) = &self.lanes
            && !lanes.is_empty()
        {
            r.queue.write_buffer(buf, 0, bytemuck::cast_slice(lanes));
        }
        self.n_lanes = lanes.len() as u32;
    }

    /// What the paint callback needs to draw this tile this frame. `None`
    /// if there is nothing to draw.
    pub fn draw_call(&self, r: &TraceRenderer) -> Option<TileDraw> {
        let (_, bind_group) = self.texture.as_ref()?;
        let lanes = self.lanes.as_ref()?;
        (self.count > 0 && self.n_lanes > 0).then(|| TileDraw {
            pipeline: r.pipeline.clone(),
            bind_group: bind_group.clone(),
            lanes: lanes.clone(),
            n_lanes: self.n_lanes,
            vertices: self.count * 6,
        })
    }
}

/// Fills `staging` with slots `s0 .. s0 + len` of every channel, as a
/// row-major rectangle (`channels` rows of `len` spans), empty columns
/// marked as [`EMPTY`].
///
/// **Hot path:** no allocation once `staging` has grown to a full ring.
/// (`write_texture` itself copies into wgpu's own staging memory; that part
/// is wgpu's.)
fn stage(staging: &mut Vec<[f32; 2]>, cache: &ColumnCache, s0: usize, len: usize) {
    staging.clear();
    for ch in 0..cache.channels() {
        staging.extend(
            cache.channel(ch)[s0..s0 + len]
                .iter()
                .map(|s| if s[0].is_nan() { EMPTY } else { *s }),
        );
    }
}

/// One tile's draw call, handed to egui's paint callback. Cheap to clone;
/// `Send + Sync` like all wgpu handles.
#[derive(Clone)]
pub struct TileDraw {
    pipeline: wgpu::RenderPipeline,
    bind_group: wgpu::BindGroup,
    lanes: wgpu::Buffer,
    n_lanes: u32,
    vertices: u32,
}

impl TileDraw {
    /// Records the draw into `pass`, whose viewport must be the plot.
    pub fn draw(&self, pass: &mut wgpu::RenderPass<'_>) {
        pass.set_pipeline(&self.pipeline);
        pass.set_bind_group(0, &self.bind_group, &[]);
        let bytes = u64::from(self.n_lanes) * size_of::<Lane>() as u64;
        pass.set_vertex_buffer(0, self.lanes.slice(..bytes));
        pass.draw(0..self.vertices, 0..self.n_lanes);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::LiveWindow;
    use lslviz_core::Writer;
    use lslviz_testutil::assert_no_alloc;

    #[test]
    fn sweep_shift_ignores_jitter_but_follows_real_drift() {
        assert_eq!(sweep_shift(1_234.4, 100, None), 34);
        assert_eq!(sweep_shift(-0.5, 100, None), 99);
        // Jitter around a column boundary: the shift stays.
        for off in [1_234.99, 1_235.01, 1_234.8, 1_235.2] {
            assert_eq!(sweep_shift(off, 100, Some(34)), 34, "{off}");
        }
        // Drift beyond the hysteresis: follows.
        assert_eq!(sweep_shift(1_235.3, 100, Some(34)), 35);
        assert_eq!(sweep_shift(1_233.7, 100, Some(34)), 33);
        // Around the wrap of the ring.
        assert_eq!(sweep_shift(100.1, 100, Some(99)), 99);
    }

    #[test]
    fn staging_is_row_major_marks_gaps_and_does_not_allocate() {
        let mut w = Writer::new(2, 1_000);
        // Channel 0 = sample index, channel 1 = its negative.
        let data: Vec<f32> = (0..100).flat_map(|i| [i as f32, -(i as f32)]).collect();
        w.push_interleaved(&data);
        let mut cache = ColumnCache::default();
        // Columns 8..12 of 10 samples: 8 and 9 have data, 10 and 11 not yet.
        let win = LiveWindow {
            first: 8,
            count: 4,
            spc: 10.0,
        };
        cache.update(&w.reader(), &win);
        let mut staging = Vec::new();
        let s0 = cache.slot(8); // slot 0
        stage(&mut staging, &cache, s0, 4);
        assert_eq!(staging.len(), 8);
        // Column 9 (90 … 99) is stretched down to column 8's max (89).
        assert_eq!(&staging[..4], &[[80.0, 89.0], [89.0, 99.0], EMPTY, EMPTY]);
        assert_eq!(staging[4], [-89.0, -80.0]);
        assert_no_alloc(|| {
            for _ in 0..10 {
                stage(&mut staging, &cache, s0, 4);
                stage(&mut staging, &cache, s0 + 1, 2);
            }
        });
    }

    #[test]
    fn lane_and_params_layouts_match_the_shader() {
        // traces.wgsl: Lane = 6 attributes over 24 bytes, Params = 48 bytes
        // (uniform structs are padded to 16).
        assert_eq!(size_of::<Lane>(), 24);
        assert_eq!(size_of::<Params>(), 48);
    }
}
