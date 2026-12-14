//! Draws a tile offscreen on whatever GPU adapter is available (hardware,
//! or a software one such as llvmpipe/lavapipe/WARP) and checks the pixels.
//! Without any adapter the test reports that it was skipped and passes.

use lslviz_core::Writer;
use lslviz_render::{ColumnCache, Lane, LiveWindow, TileTraces, TraceRenderer, View};

const W: u32 = 64; // 64 px × 4 bytes = 256: the row alignment readback needs
const H: u32 = 32;
const TARGET: wgpu::TextureFormat = wgpu::TextureFormat::Rgba8Unorm;

type Gpu = (wgpu::Adapter, wgpu::Device, wgpu::Queue);

/// One device for all tests of this file, created on first use. Tests run
/// in parallel threads, and creating two GL contexts at the same time
/// crashes llvmpipe (SIGSEGV); one shared device is safe, since wgpu devices
/// may be used from any thread. `OnceLock` runs the closure exactly once,
/// even if several threads ask at the same time.
fn device() -> Option<&'static Gpu> {
    static GPU: std::sync::OnceLock<Option<Gpu>> = std::sync::OnceLock::new();
    GPU.get_or_init(create).as_ref()
}

fn create() -> Option<Gpu> {
    if wgpu::Instance::enabled_backend_features().is_empty() {
        return None;
    }
    let instance =
        wgpu::Instance::new(wgpu::InstanceDescriptor::new_without_display_handle_from_env());
    let adapter = pollster::block_on(instance.request_adapter(&wgpu::RequestAdapterOptions {
        power_preference: wgpu::PowerPreference::LowPower,
        force_fallback_adapter: false,
        compatible_surface: None,
        apply_limit_buckets: false,
    }))
    .ok()?;
    eprintln!("adapter: {:?}", adapter.get_info());
    let (device, queue) = pollster::block_on(adapter.request_device(&wgpu::DeviceDescriptor {
        label: Some("test"),
        // The same limits as the app's device on the GL backend.
        required_limits:
            wgpu::Limits::downlevel_webgl2_defaults().using_resolution(adapter.limits()),
        ..Default::default()
    }))
    .ok()?;
    Some((adapter, device, queue))
}

/// Renders `lanes` of a tile showing `win` of `writer` and returns the
/// pixels, one byte (red) per pixel, row by row.
fn render(
    (adapter, device, queue): &Gpu,
    writer: &Writer,
    win: &LiveWindow,
    view: &View,
    lanes: &[Lane],
) -> Vec<u8> {
    let r = TraceRenderer::new(adapter, device, queue, TARGET, 1).expect("Rg32Float usable");
    let mut cache = ColumnCache::default();
    cache.update(&writer.reader(), win);
    let mut tile = TileTraces::new(&r);
    tile.sync(&r, &cache);
    tile.set_view(&r, &cache, view, lanes);
    let draw = tile.draw_call(&r).expect("something to draw");

    let target = device.create_texture(&wgpu::TextureDescriptor {
        label: None,
        size: wgpu::Extent3d {
            width: W,
            height: H,
            depth_or_array_layers: 1,
        },
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format: TARGET,
        usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC,
        view_formats: &[],
    });
    let view_t = target.create_view(&Default::default());
    let readback = device.create_buffer(&wgpu::BufferDescriptor {
        label: None,
        size: u64::from(W * H * 4),
        usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
        mapped_at_creation: false,
    });
    let mut enc = device.create_command_encoder(&Default::default());
    {
        let mut pass = enc.begin_render_pass(&wgpu::RenderPassDescriptor {
            label: None,
            color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                view: &view_t,
                depth_slice: None,
                resolve_target: None,
                ops: wgpu::Operations {
                    load: wgpu::LoadOp::Clear(wgpu::Color::BLACK),
                    store: wgpu::StoreOp::Store,
                },
            })],
            ..Default::default()
        });
        draw.draw(&mut pass);
    }
    enc.copy_texture_to_buffer(
        target.as_image_copy(),
        wgpu::TexelCopyBufferInfo {
            buffer: &readback,
            layout: wgpu::TexelCopyBufferLayout {
                offset: 0,
                bytes_per_row: Some(W * 4),
                rows_per_image: Some(H),
            },
        },
        wgpu::Extent3d {
            width: W,
            height: H,
            depth_or_array_layers: 1,
        },
    );
    queue.submit([enc.finish()]);
    let slice = readback.slice(..);
    slice.map_async(wgpu::MapMode::Read, |r| r.expect("map"));
    device
        .poll(wgpu::PollType::wait_indefinitely())
        .expect("poll");
    let bytes = slice.get_mapped_range().expect("mapped");
    bytes.as_chunks::<4>().0.iter().map(|px| px[0]).collect()
}

/// Rows (y) that have at least one lit pixel in columns `xs`.
fn lit_rows(px: &[u8], xs: std::ops::Range<u32>) -> Vec<u32> {
    (0..H)
        .filter(|&y| xs.clone().any(|x| px[(y * W + x) as usize] > 128))
        .collect()
}

#[test]
fn draws_spans_where_the_data_is() {
    let Some(gpu) = device() else {
        eprintln!("no GPU adapter (not even a software one): skipped");
        return;
    };
    // Channel 0: +2 for the first half, −2 for the second half.
    // Channel 1: always 0 (not drawn below: only lane row 0 is).
    let n = 640;
    let data: Vec<f32> = (0..n)
        .flat_map(|i| [if i < n / 2 { 2.0 } else { -2.0 }, 0.0])
        .collect();
    let mut writer = Writer::new(2, 10_000);
    writer.push_interleaved(&data);
    // 64 columns of 10 samples: columns 0..32 are +2, 32..64 are −2.
    let win = LiveWindow {
        first: 0,
        count: W as usize,
        spc: 10.0,
    };
    let view = View {
        size_px: [W as f32, H as f32],
        sweep: false,
        gap: 0,
        lines: false,
        shift: 0,
    };
    let lane = Lane {
        row: 0,
        y_mid: 16.0,
        ppu: 4.0, // ±2 → ±8 px
        center: 0.0,
        thick: 1.0,
        colour: [255; 4],
    };
    let px = render(gpu, &writer, &win, &view, &[lane]);
    // +2 is drawn at y = 16 − 8 = 8, −2 at y = 24, each 1 px thick.
    assert_eq!(lit_rows(&px, 0..32), vec![8], "left half at +2");
    assert_eq!(lit_rows(&px, 33..64), vec![24], "right half at −2");
    // Column 32 is stretched up to its left neighbour (y 8 … 24, the end
    // exclusive), so the step is one connected line.
    assert_eq!(lit_rows(&px, 32..33), (8..24).collect::<Vec<_>>(), "edge");

    // Sweep mode with a gap: the 8 oldest columns are left out. With
    // `first = 0`, slot = column, so they are x = 0..8.
    let sweep = View {
        sweep: true,
        gap: 8,
        ..view
    };
    let px = render(gpu, &writer, &win, &sweep, &[lane]);
    assert!(lit_rows(&px, 0..8).is_empty(), "gap before the sweep line");
    assert_eq!(lit_rows(&px, 8..31), vec![8]);
}

#[test]
fn line_mode_draws_from_sample_to_sample() {
    let Some(gpu) = device() else {
        eprintln!("no GPU adapter (not even a software one): skipped");
        return;
    };
    // 64 samples rising by 1/4 per sample: one per column, a diagonal.
    let data: Vec<f32> = (0..64).map(|i| i as f32 / 4.0).collect();
    let mut writer = Writer::new(1, 1_000);
    writer.push_interleaved(&data);
    let win = LiveWindow {
        first: 0,
        count: W as usize,
        spc: 1.0,
    };
    let view = View {
        size_px: [W as f32, H as f32],
        sweep: false,
        gap: 0,
        lines: true,
        shift: 0,
    };
    let lane = Lane {
        row: 0,
        y_mid: 16.0,
        ppu: 1.0,
        center: 8.0,
        thick: 1.0,
        colour: [255; 4],
    };
    let px = render(gpu, &writer, &win, &view, &[lane]);
    // Sample i is at x = i + 0.5, y = 16 − (i/4 − 8) = 24 − i/4.
    for x in [4u32, 20, 40, 60] {
        let y = 24.0 - (x as f32 - 0.5) / 4.0;
        let rows = lit_rows(&px, x..x + 1);
        assert!(!rows.is_empty(), "x = {x}: nothing drawn");
        assert!(
            rows.iter().all(|&r| (r as f32 + 0.5 - y).abs() <= 1.5),
            "x = {x}: rows {rows:?}, expected near {y}"
        );
    }
    // Nothing right of the newest sample (x = 63.5).
    assert!(
        lit_rows(&px, 0..W).len() < 20,
        "a thin diagonal, not a band"
    );
}
