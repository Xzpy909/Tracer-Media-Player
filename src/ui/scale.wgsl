// Draws the picture at the size it has in the window.

struct Settings {
    // Size of the picture and of its place in the window, in pixels.
    picture_size: vec2<f32>,
    shown_size: vec2<f32>,
    // How to turn the picture: a place in it is rotation * (place - 0.5) + 0.5.
    rotation: vec4<f32>,
}

@group(0) @binding(0) var<uniform> settings: Settings;
@group(0) @binding(1) var picture: texture_2d<f32>;
@group(0) @binding(2) var smoothly: sampler;

struct Corner {
    @builtin(position) position: vec4<f32>,
    @location(0) place: vec2<f32>,
}

@vertex
fn vertex(@builtin(vertex_index) index: u32) -> Corner {
    let place = vec2(f32(index & 1u), f32(index >> 1u)) * 2.0;
    return Corner(vec4(place.x * 2.0 - 1.0, 1.0 - place.y * 2.0, 0.0, 1.0), place);
}

fn at(place: vec2<f32>) -> vec3<f32> {
    return textureSampleLevel(picture, smoothly, place, 0.0).rgb;
}

// Catmull-Rom, with 9 reads in place of 16.
fn enlarge(place: vec2<f32>) -> vec3<f32> {
    let pixel = place * settings.picture_size;
    let center = floor(pixel - 0.5) + 0.5;
    let f = pixel - center;
    let w0 = f * (-0.5 + f * (1.0 - 0.5 * f));
    let w1 = 1.0 + f * f * (-2.5 + 1.5 * f);
    let w2 = f * (0.5 + f * (2.0 - 1.5 * f));
    let w3 = f * f * (-0.5 + 0.5 * f);
    let middle = w1 + w2;
    let p0 = (center - 1.0) / settings.picture_size;
    let p1 = (center + w2 / middle) / settings.picture_size;
    let p3 = (center + 2.0) / settings.picture_size;
    var sum = at(vec2(p0.x, p0.y)) * w0.x * w0.y;
    sum += at(vec2(p1.x, p0.y)) * middle.x * w0.y;
    sum += at(vec2(p3.x, p0.y)) * w3.x * w0.y;
    sum += at(vec2(p0.x, p1.y)) * w0.x * middle.y;
    sum += at(vec2(p1.x, p1.y)) * middle.x * middle.y;
    sum += at(vec2(p3.x, p1.y)) * w3.x * middle.y;
    sum += at(vec2(p0.x, p3.y)) * w0.x * w3.y;
    sum += at(vec2(p1.x, p3.y)) * middle.x * w3.y;
    sum += at(vec2(p3.x, p3.y)) * w3.x * w3.y;
    return sum;
}

// The average of what one pixel of the window covers.
fn shrink(place: vec2<f32>, footprint: vec2<f32>, ratio: vec2<f32>) -> vec3<f32> {
    let count = vec2<i32>(clamp(ceil(ratio), vec2(1.0), vec2(8.0)));
    var sum = vec3(0.0);
    for (var y = 0; y < count.y; y++) {
        for (var x = 0; x < count.x; x++) {
            let part = (vec2(f32(x), f32(y)) + 0.5) / vec2<f32>(count) - 0.5;
            sum += at(place + part * footprint);
        }
    }
    return sum / f32(count.x * count.y);
}

@fragment
fn fragment(corner: Corner) -> @location(0) vec4<f32> {
    let turn = mat2x2(settings.rotation.xy, settings.rotation.zw);
    let place = turn * (corner.place - 0.5) + 0.5;
    let footprint = abs(turn * (1.0 / settings.shown_size));
    let ratio = footprint * settings.picture_size;
    var rgb: vec3<f32>;
    if all(ratio <= vec2(1.0)) {
        rgb = enlarge(place);
    } else {
        rgb = shrink(place, footprint, ratio);
    }
    // A little noise hides the steps between the 256 levels of the screen.
    let noise = fract(52.9829189 * fract(dot(corner.position.xy, vec2(0.06711056, 0.00583715))));
    return vec4(rgb + (noise - 0.5) / 255.0, 1.0);
}
