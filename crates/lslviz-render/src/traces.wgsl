// Min/max trace spans of one tile, drawn as one quad per lane and column.
//
// No vertex buffer for the quads: the vertex shader derives the column and
// the quad corner from the vertex index and reads the span from the column
// ring texture. Per lane (one instance each) it gets where and how to draw
// it. So scrolling uploads only new texture columns, and gain, offset and
// colour changes only rewrite the small lane buffer.

struct Params {
    // Plot size in physical pixels (the viewport egui set for this tile).
    size: vec2<f32>,
    // Width of one column in physical pixels.
    col_w: f32,
    // Ring slot of the oldest column in the window.
    first_slot: u32,
    // Ring length (= columns in the window).
    cap: u32,
    // 1: sweep mode (column c is drawn at x position (c + shift) % cap),
    // 0: scrolling.
    sweep: u32,
    // Sweep mode: the oldest `gap` columns are left out (the gap in front
    // of the sweep line).
    gap: u32,
    // 1: line mode (one sample per column): each column draws the line from
    // its sample to the next column's sample.
    lines: u32,
    // Sweep mode: see `sweep`. Aligns the sweep lines of all tiles in time.
    shift: u32,
    _pad0: u32,
    _pad1: u32,
    _pad2: u32,
};

@group(0) @binding(0) var spans: texture_2d<f32>;
@group(0) @binding(1) var<uniform> p: Params;

struct Lane {
    // Texture row = channel index in the stream.
    @location(0) row: u32,
    // Middle of the lane, pixels from the top of the plot.
    @location(1) y_mid: f32,
    // Pixels per signal unit (negative values never occur).
    @location(2) ppu: f32,
    // Signal value drawn on the lane's middle line.
    @location(3) center: f32,
    // Minimum trace thickness in pixels.
    @location(4) thick: f32,
    // Colour as egui stores it (sRGB-encoded, premultiplied alpha).
    @location(5) colour: vec4<f32>,
};

struct VsOut {
    @builtin(position) pos: vec4<f32>,
    @location(0) colour: vec4<f32>,
};

@vertex
fn vs_main(@builtin(vertex_index) v: u32, lane: Lane) -> VsOut {
    let i = v / 6u;      // x position (column) in the plot
    let corner = v % 6u; // two triangles: 0 1 2 | 3 4 5
    // Sweep: x position i shows the column c with (c + shift) % cap == i,
    // whose slot is c % cap.
    var slot = (i + p.cap - p.shift % p.cap) % p.cap;
    if p.sweep == 0u {
        slot = (p.first_slot + i) % p.cap;
    }
    // Age in columns: 0 = oldest column of the window.
    let k = (slot + p.cap - p.first_slot) % p.cap;
    let s = textureLoad(spans, vec2<i32>(i32(slot), i32(lane.row)), 0).xy;

    var out: VsOut;
    out.colour = lane.colour;
    // Empty columns are stored as lo > hi. All six corners then land on
    // the same point outside the viewport: no area, nothing drawn.
    if s.x > s.y || k < p.gap {
        out.pos = vec4<f32>(2.0, 2.0, 0.0, 1.0);
        return out;
    }
    if p.lines == 1u {
        out.pos = line_corner(i, slot, k, corner, s.x, lane);
        return out;
    }
    // Pixels grow downwards; larger values are drawn higher. Clamped just
    // outside the plot, so huge values don't lose precision.
    let top = clamp(lane.y_mid - (s.y - lane.center) * lane.ppu, -1.0, p.size.y + 1.0);
    let bottom = max(
        clamp(lane.y_mid - (s.x - lane.center) * lane.ppu, -1.0, p.size.y + 1.0),
        top + lane.thick,
    );
    let x0 = f32(i) * p.col_w;
    let x1 = x0 + max(p.col_w, 1.0);
    var x = x0;
    var y = top;
    if corner == 1u || corner == 4u || corner == 5u {
        x = x1;
    }
    if corner == 2u || corner == 3u || corner == 5u {
        y = bottom;
    }
    out.pos = vec4<f32>(x / p.size.x * 2.0 - 1.0, 1.0 - y / p.size.y * 2.0, 0.0, 1.0);
    return out;
}

// Line mode: corner `corner` of a quad around the segment from this
// column's sample (value `v`) to the next column's, `lane.thick` wide.
fn line_corner(i: u32, slot: u32, k: u32, corner: u32, v: f32, lane: Lane) -> vec4<f32> {
    let hidden = vec4<f32>(2.0, 2.0, 0.0, 1.0);
    // The newest column has no next one.
    if k + 1u >= p.cap {
        return hidden;
    }
    let next = textureLoad(spans, vec2<i32>(i32((slot + 1u) % p.cap), i32(lane.row)), 0).xy;
    if next.x > next.y {
        return hidden;
    }
    // Far outside the plot only the direction matters; limit the values so
    // they keep their precision.
    let lim = 4.0 * p.size.y;
    let a = vec2<f32>(
        (f32(i) + 0.5) * p.col_w,
        clamp(lane.y_mid - (v - lane.center) * lane.ppu, -lim, lim),
    );
    let b = vec2<f32>(
        a.x + p.col_w,
        clamp(lane.y_mid - (next.x - lane.center) * lane.ppu, -lim, lim),
    );
    // Unit direction and normal, half a line width long. Extending both
    // ends by half a width closes the joints between segments.
    let d = normalize(b - a) * (0.5 * lane.thick);
    let n = vec2<f32>(-d.y, d.x);
    var q = a - d + n;
    switch corner {
        case 1u, 4u: { q = b + d + n; }
        case 2u, 3u: { q = a - d - n; }
        case 5u: { q = b + d - n; }
        default: {}
    }
    return vec4<f32>(q.x / p.size.x * 2.0 - 1.0, 1.0 - q.y / p.size.y * 2.0, 0.0, 1.0);
}

// egui blends in gamma space when the window's framebuffer is not sRGB:
// pass the colour through as it is.
@fragment
fn fs_gamma(in: VsOut) -> @location(0) vec4<f32> {
    return in.colour;
}

// sRGB framebuffer: the hardware encodes on write, so decode first.
@fragment
fn fs_linear(in: VsOut) -> @location(0) vec4<f32> {
    let c = in.colour.rgb;
    let cutoff = c < vec3<f32>(0.04045);
    let lower = c / vec3<f32>(12.92);
    let higher = pow((c + vec3<f32>(0.055)) / vec3<f32>(1.055), vec3<f32>(2.4));
    return vec4<f32>(select(higher, lower, cutoff), in.colour.a);
}
