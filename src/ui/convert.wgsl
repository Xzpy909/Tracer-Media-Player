// Turns the planes of a picture into RGB, at the size of the picture.

struct Settings {
    // Each row gives a color from Y, Cb, Cr and 1.
    red: vec4<f32>,
    green: vec4<f32>,
    blue: vec4<f32>,
    // Where the color sample for a luma sample is: (x + zw) * xy.
    chroma: vec4<f32>,
    // How brightness is coded: 0 as usual, 1 PQ, 2 HLG, 3 as usual with the
    // colors of BT.2020.
    transfer: u32,
    has_color: u32,
}

@group(0) @binding(0) var<uniform> settings: Settings;
@group(0) @binding(1) var luma: texture_2d<u32>;
@group(0) @binding(2) var cb: texture_2d<u32>;
@group(0) @binding(3) var cr: texture_2d<u32>;

@vertex
fn vertex(@builtin(vertex_index) index: u32) -> @builtin(position) vec4<f32> {
    // One triangle that covers everything.
    let corner = vec2(f32(index & 1u), f32(index >> 1u)) * 4.0 - 1.0;
    return vec4(corner, 0.0, 1.0);
}

fn chroma_at(place: vec2<i32>) -> vec2<f32> {
    let size = vec2<i32>(textureDimensions(cb));
    let inside = clamp(place, vec2(0), size - 1);
    return vec2(f32(textureLoad(cb, inside, 0).r), f32(textureLoad(cr, inside, 0).r));
}

fn chroma_for(pixel: vec2<i32>) -> vec2<f32> {
    let place = (vec2<f32>(pixel) + settings.chroma.zw) * settings.chroma.xy;
    let whole = floor(place);
    let part = place - whole;
    let start = vec2<i32>(whole);
    let top = mix(chroma_at(start), chroma_at(start + vec2(1, 0)), part.x);
    let bottom = mix(chroma_at(start + vec2(0, 1)), chroma_at(start + vec2(1, 1)), part.x);
    return mix(top, bottom, part.y);
}

// To light, where 1 is white in an ordinary video. That is 203 cd/m².
fn from_pq(coded: vec3<f32>) -> vec3<f32> {
    let power = pow(clamp(coded, vec3(0.0), vec3(1.0)), vec3(1.0 / 78.84375));
    let light = max(power - 0.8359375, vec3(0.0)) / (18.8515625 - 18.6875 * power);
    return pow(light, vec3(1.0 / 0.1593017578125)) * (10000.0 / 203.0);
}

fn from_hlg(coded: vec3<f32>) -> vec3<f32> {
    let low = coded * coded / 3.0;
    let high = (exp((coded - 0.55991073) / 0.17883277) + 0.28466892) / 12.0;
    let scene = select(low, high, coded > vec3(0.5));
    let brightness = dot(scene, vec3(0.2627, 0.678, 0.0593));
    // For a screen with 1000 cd/m².
    return scene * pow(max(brightness, 1e-6), 0.2) * (1000.0 / 203.0);
}

// Leaves dark parts alone and squeezes what an ordinary screen cannot show.
fn tone_down(light: vec3<f32>) -> vec3<f32> {
    let knee = 0.6;
    let peak = 1000.0 / 203.0;
    let brightest = max(light.r, max(light.g, light.b));
    if brightest <= knee {
        return light;
    }
    let above = (min(brightest, peak) - knee) / (1.0 - knee);
    let most = (peak - knee) / (1.0 - knee);
    let squeezed = above * (1.0 + above / (most * most)) / (1.0 + above);
    return light * ((knee + squeezed * (1.0 - knee)) / brightest);
}

fn bt2020_to_bt709(light: vec3<f32>) -> vec3<f32> {
    let columns = mat3x3(
        vec3(1.6605, -0.1246, -0.0182),
        vec3(-0.5876, 1.1329, -0.1006),
        vec3(-0.0728, -0.0083, 1.1187),
    );
    return columns * light;
}

@fragment
fn fragment(@builtin(position) position: vec4<f32>) -> @location(0) vec4<f32> {
    let pixel = vec2<i32>(position.xy);
    var sample = vec4(f32(textureLoad(luma, pixel, 0).r), 0.0, 0.0, 1.0);
    if settings.has_color != 0u {
        let color = chroma_for(pixel);
        sample.y = color.x;
        sample.z = color.y;
    }
    var rgb = vec3(
        dot(settings.red, sample),
        dot(settings.green, sample),
        dot(settings.blue, sample),
    );
    if settings.transfer == 0u {
        return vec4(clamp(rgb, vec3(0.0), vec3(1.0)), 1.0);
    }
    if settings.transfer == 3u {
        rgb = pow(max(rgb, vec3(0.0)), vec3(2.4));
    } else if settings.transfer == 1u {
        rgb = tone_down(from_pq(rgb));
    } else {
        rgb = tone_down(from_hlg(max(rgb, vec3(0.0))));
    }
    rgb = clamp(bt2020_to_bt709(rgb), vec3(0.0), vec3(1.0));
    return vec4(pow(rgb, vec3(1.0 / 2.4)), 1.0);
}
