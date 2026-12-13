// The viewport's final pass: the scene image, in its working colour, encoded for the host's target as the engine's
// display pass encodes a window's frame, and scaled to the host's rectangle (the pass's viewport).
@group(0) @binding(0) var scene: texture_2d<f32>;

override linear_scene: bool;
override srgb_output: bool;
override brightness: f32;

struct Corner {
    @builtin(position) position: vec4f,
    @location(0) uv: vec2f,
}

@vertex
fn fullscreen(@builtin(vertex_index) vertex: u32) -> Corner {
    let positions = array(vec2f(-1, -1), vec2f(3, -1), vec2f(-1, 3));
    let position = positions[vertex];
    var corner: Corner;
    corner.position = vec4f(position, 0, 1);
    corner.uv = vec2f(position.x * 0.5 + 0.5, 0.5 - position.y * 0.5);
    return corner;
}

fn encode_srgb(rgb: vec3f) -> vec3f {
    return select(1.055 * pow(rgb, vec3f(1.0 / 2.4)) - 0.055, 12.92 * rgb, rgb <= vec3f(0.0031308));
}

fn decode_srgb(rgb: vec3f) -> vec3f {
    return select(pow((rgb + 0.055) / 1.055, vec3f(2.4)), rgb / 12.92, rgb <= vec3f(0.04045));
}

@fragment
fn compose(corner: Corner) -> @location(0) vec4f {
    let size = vec2f(textureDimensions(scene));
    let texel = vec2i(clamp(floor(corner.uv * size), vec2f(0), size - vec2f(1)));
    let color = textureLoad(scene, texel, 0);
    var rgb = clamp(color.rgb, vec3f(0), vec3f(1));
    if brightness == 1.0 && linear_scene == srgb_output {
        return vec4f(rgb, color.a);
    }
    if linear_scene {
        rgb = encode_srgb(rgb);
    }
    rgb = pow(clamp(rgb, vec3f(0), vec3f(1)), vec3f(brightness));
    if srgb_output {
        // The attachment encodes this value on store.
        rgb = decode_srgb(rgb);
    }
    return vec4f(rgb, color.a);
}
