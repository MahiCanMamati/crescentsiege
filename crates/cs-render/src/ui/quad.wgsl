@group(0) @binding(0) var image: texture_2d<f32>;
@group(0) @binding(1) var image_sampler: sampler;


struct Quad {
    @location(0) rect: vec4f,
    @location(1) uv: vec4f,
    @location(2) colour: vec4f,
    @location(3) mode: u32,
    @location(4) rotation: vec4f,
    @location(5) pixels: vec4f,
}

struct Varying {
    @builtin(position) position: vec4f,
    @location(0) texel: vec2f,
    @location(1) @interpolate(flat) colour: vec4f,
    @location(2) @interpolate(flat) mode: u32,
    @location(3) @interpolate(flat) pixels: vec4f,
    @location(4) @interpolate(flat) span: vec4f,
}

@vertex
fn vertex(quad: Quad, @builtin(vertex_index) index: u32) -> Varying {
    let corner = vec2f(f32(index & 1u), f32(index >> 1u));
    // Authored integer edges surround the half-integer pixel and texel centres.
    var position = mix(quad.rect.xy, quad.rect.zw, corner);
    var texel = mix(quad.uv.xy, quad.uv.zw, corner);
    if quad.mode == 2u {
        let centre = (quad.rect.xy + quad.rect.zw) * 0.5;
        let offset = position - centre;
        let r = quad.rotation;
        position = centre + vec2f(r.y * offset.x + r.x * offset.y * r.w, r.y * offset.y - r.x * offset.x * r.z);
    }
    if quad.mode == 3u {
        let points = array(quad.rect.xy, quad.rect.zw, quad.uv.xy, quad.uv.xy);
        position = points[index];
        texel = vec2f(0.0);
    }
    return Varying(
        vec4f(position, 0, 1),
        texel,
        quad.colour,
        quad.mode,
        quad.pixels,
        quad.uv,
    );
}

/// Floor division for either sign of numerator and denominator.
fn floor_div(n: i32, d: i32) -> i32 {
    let q = n / d;
    return select(q, q - 1, n % d != 0 && (n < 0) != (d < 0));
}

/// LAY-051 (Q-2006): the pixel `i` places from an image's edge, of `R` pixels showing `U` texels from `u0`,
/// shows texel ⌊u0 + (i + ½) × U ÷ R⌋, computed exactly, so a pixel centre exactly on a texel boundary shows
/// the higher texel. Integral edges and uv are computed in integers; others in float.
fn point_texel(centre: f32, edge0: f32, edge1: f32, uv0: f32, uv1: f32) -> f32 {
    if all(fract(vec4f(edge0, edge1, uv0, uv1)) == vec4f(0.0)) {
        let i = i32(floor(centre)) - i32(edge0);
        let n = (2 * i + 1) * (i32(uv1) - i32(uv0));
        let d = 2 * (i32(edge1) - i32(edge0));
        return f32(i32(uv0) + floor_div(n, d));
    }
    return floor(uv0 + (centre - edge0) * (uv1 - uv0) / (edge1 - edge0));
}

@fragment
fn fragment(input: Varying) -> @location(0) vec4f {
    let size = vec2f(textureDimensions(image, 0));
    var uv = select(input.texel / size, input.texel, input.mode == 2u);
    if input.mode == 4u {
        let p = input.pixels;
        let s = input.span;
        let texel = vec2f(
            point_texel(input.position.x, p.x, p.z, s.x, s.z),
            point_texel(input.position.y, p.y, p.w, s.y, s.w),
        );
        uv = (texel + 0.5) / size;
    }
    let sampled = textureSampleLevel(image, image_sampler, uv, 0);
    let texel = select(sampled, vec4f(1, 1, 1, sampled.r), input.mode == 1u);
    return texel * input.colour;
}
