struct Camera { row0: vec4f, row1: vec4f, viewport: vec4f, state: vec4f, origin: vec4f }
struct Shape {
    row0: vec4f, row1: vec4f, rect: vec4f, fill: vec4f, stroke: vec4f,
    params: vec4f, uv: vec4f, grid: vec4f, timing: vec4f,
    adjust0: vec4f, adjust1: vec4f, adjust2: vec4f,
}
var<immediate> camera: Camera;
@group(0) @binding(1) var<storage, read> shapes: array<Shape>;
@group(1) @binding(0) var picture: texture_2d<f32>;
@group(1) @binding(1) var picture_sampler: sampler;
struct Out {
    @builtin(position) position: vec4f,
    @location(0) local: vec2f,
    @location(1) @interpolate(flat) index: u32,
    @location(2) edge: f32,
    @location(3) glyph: vec3f,
}
@vertex fn vs(@location(0) point: vec2f, @location(1) index: u32, @location(2) edge: f32, @location(3) normal: vec2f) -> Out {
    let s = shapes[index];
    let axis_x = vec2f(dot(camera.row0.xy, vec2f(s.row0.x, s.row1.x)), dot(camera.row1.xy, vec2f(s.row0.x, s.row1.x)))*camera.viewport.z;
    let axis_y = vec2f(dot(camera.row0.xy, vec2f(s.row0.y, s.row1.y)), dot(camera.row1.xy, vec2f(s.row0.y, s.row1.y)))*camera.viewport.z;
    let det = max(abs(axis_x.x*axis_y.y-axis_x.y*axis_y.x), 1e-20);
    let pad = vec2f(length(vec2f(axis_y.y, axis_y.x)), length(vec2f(axis_x.y, axis_x.x)))/det*1.5;
    var p = point;
    if s.params.y < 4.0 { p = s.rect.xy + point*(s.rect.zw+vec2f(s.params.z*0.5)+pad); }
    // Subtract the split f64 origins before adding local vertices. This keeps
    // subpixel offsets when the board and camera are far from the world origin.
    let translation = (vec2f(s.row0.z,s.row1.z)-camera.origin.xy)+(vec2f(s.row0.w,s.row1.w)-camera.origin.zw);
    let world = vec2f(dot(s.row0.xy,p),dot(s.row1.xy,p))+translation;
    var screen = vec2f(dot(camera.row0.xy,world)+camera.row0.z, dot(camera.row1.xy,world)+camera.row1.z);
    // Text rastered at screen scale stays sharp only when its pixels land on device pixels.
    if s.timing.z > 0.5 && (s.params.y < 5.0 || camera.viewport.w > 0.5) && abs(axis_x.y) < 1e-6 && abs(axis_y.x) < 1e-6 {
        let corner = s.rect.xy-s.rect.zw;
        let placed = vec2f(dot(s.row0.xy,corner),dot(s.row1.xy,corner))+translation;
        let device = vec2f(dot(camera.row0.xy,placed)+camera.row0.z,dot(camera.row1.xy,placed)+camera.row1.z)*camera.viewport.z;
        screen += (round(device)-device)/camera.viewport.z;
    }
    var path_alpha = 1.0;
    // Winding fills have zero normals and use the render target's multisample coverage.
    if (s.params.y == 4.0 || s.params.y == 5.0) && length(normal) > 0.0 {
        let n = vec2f(axis_y.y*normal.x-axis_x.y*normal.y,-axis_y.x*normal.x+axis_x.x*normal.y);
        let sign_det = sign(axis_x.x*axis_y.y-axis_x.y*axis_y.x);
        var outer = 0.5;
        if s.params.z > 0.0 {
            let projected_width = s.params.z*det/max(length(n),1e-20);
            path_alpha = min(projected_width,1.0);
            outer = 1.0-path_alpha*0.5;
        }
        let offset = normalize(n)*sign_det*(outer-edge);
        screen += offset/camera.viewport.z;
        if s.params.y == 5.0 {
            // Feather the lasso's coverage while keeping its image anchored to the original quad.
            p += vec2f(axis_y.y*offset.x-axis_y.x*offset.y, axis_x.x*offset.y-axis_x.y*offset.x)
                * (sign_det/det);
        }
    }
    var out: Out;
    out.position = vec4f(screen/camera.viewport.xy*vec2f(2.0,-2.0)+vec2f(-1.0,1.0),0.0,1.0);
    out.local = p; out.index = index; out.edge = edge*path_alpha; out.glyph = vec3f(normal,edge);
    return out;
}
fn coverage(distance: f32, pixel: f32) -> f32 { return clamp(0.5-distance/max(pixel,1e-10),0.0,1.0); }
fn p3_to_srgb(rgb: vec3f) -> vec3f {
    let linear = select(pow((rgb+vec3f(0.055))/1.055,vec3f(2.4)),rgb/12.92,rgb<=vec3f(0.04045));
    let srgb = max(mat3x3f(vec3f(1.2249401,-0.0420569,-0.0196376),vec3f(-0.2249404,1.0420571,-0.0786361),vec3f(0.0,0.0,1.0982735))*linear,vec3f(0.0));
    return select(1.055*pow(srgb,vec3f(1.0/2.4))-vec3f(0.055),srgb*12.92,srgb<=vec3f(0.0031308));
}
fn desaturate(value: vec4f) -> vec4f {
    let rgb = p3_to_srgb(value.rgb / max(value.a, 1e-8));
    return vec4f(vec3f(dot(rgb, vec3f(1.0 / 3.0)) * value.a), value.a);
}
fn apply_view_filter(color: vec4f, mode: f32, param: f32) -> vec4f {
    if mode < 0.5 || color.a <= 1e-6 { return color; }
    let a = color.a;
    let rgb = clamp(color.rgb / a, vec3f(0.0), vec3f(1.0));
    var out = rgb;
    if mode < 1.5 {
        out = vec3f(dot(rgb, vec3f(0.22897, 0.69174, 0.07929)));
    } else if mode < 2.5 {
        out = clamp((rgb - vec3f(0.5)) * param + vec3f(0.5), vec3f(0.0), vec3f(1.0));
    } else if mode < 3.5 {
        let luma = dot(rgb, vec3f(0.22897, 0.69174, 0.07929));
        out = vec3f(select(0.0, 1.0, luma >= param && param < 1.0));
    } else if mode < 4.5 {
        out = vec3f(rgb.r, 0.0, 0.0);
    } else if mode < 5.5 {
        out = vec3f(0.0, rgb.g, 0.0);
    } else {
        out = vec3f(0.0, 0.0, rgb.b);
    }
    return vec4f(out * a, a);
}
fn srgb_to_p3(value: vec4f) -> vec4f {
    let rgb = value.rgb/max(value.a,1e-8);
    let linear = select(pow((rgb+vec3f(0.055))/1.055,vec3f(2.4)),rgb/12.92,rgb<=vec3f(0.04045));
    let p3 = mat3x3f(vec3f(0.8225929,0.0331995,0.0170853),vec3f(0.177534,0.9667835,0.0723957),vec3f(0.0,0.0,0.9103015))*linear;
    let encoded = select(1.055*pow(p3,vec3f(1.0/2.4))-vec3f(0.055),p3*12.92,p3<=vec3f(0.0031308));
    return vec4f(encoded*value.a,value.a);
}
fn adjust_rgb(texel: vec4f, input_p3: bool) -> vec3f {
    let rgb = clamp(texel.rgb / max(texel.a, 1e-6), vec3f(0.0), vec3f(1.0));
    if input_p3 { return clamp(p3_to_srgb(rgb), vec3f(0.0), vec3f(1.0)); }
    return rgb;
}

// Un-premultiply each tap before interpolation. A filtered sample near a transparent texel
// can have tiny alpha yet recover the full colour of an opaque neighbour when divided by it.
fn sharpen_sample(at: vec2f, last: vec2f, input_p3: bool, nearest: bool) -> vec3f {
    if nearest {
        return adjust_rgb(textureLoad(picture, vec2i(round(at)), 0), input_p3);
    }
    let low = floor(at);
    let high = min(low + 1.0, last);
    let weight = at - low;
    let a = adjust_rgb(textureLoad(picture, vec2i(low), 0), input_p3);
    let b = adjust_rgb(textureLoad(picture, vec2i(vec2f(high.x, low.y)), 0), input_p3);
    let c = adjust_rgb(textureLoad(picture, vec2i(vec2f(low.x, high.y)), 0), input_p3);
    let d = adjust_rgb(textureLoad(picture, vec2i(high), 0), input_p3);
    return mix(mix(a, b, weight.x), mix(c, d, weight.x), weight.y);
}

fn apply_image_adjust(texel: vec4f, s: Shape, uv: vec2f) -> vec4f {
    let input_p3 = s.grid.x > 0.5 && s.timing.w < 0.5;
    var rgb = adjust_rgb(texel, input_p3);
    if abs(s.adjust2.x) > 1e-4 {
        let dimensions = vec2f(textureDimensions(picture));
        // Clamp the kernel's center and all its neighbours in texel space.
        let first = ceil(s.uv.xy * dimensions - 0.5);
        let last = clamp(floor((s.uv.xy + s.uv.zw) * dimensions - 0.5), vec2f(0.0), dimensions - 1.0);
        let lo = clamp(first, vec2f(0.0), last);
        let center = clamp(uv * dimensions - 0.5, lo, last);
        let dx = vec2f(1.0, 0.0);
        let dy = vec2f(0.0, 1.0);
        let nearest = s.grid.y > 0.5;
        let left = sharpen_sample(max(center - dx, lo), last, input_p3, nearest);
        let right = sharpen_sample(min(center + dx, last), last, input_p3, nearest);
        let up = sharpen_sample(max(center - dy, lo), last, input_p3, nearest);
        let down = sharpen_sample(min(center + dy, last), last, input_p3, nearest);
        rgb = sharpen_sample(center, last, input_p3, nearest);
        rgb = clamp(rgb + s.adjust2.x * (rgb - 0.25 * (left + right + up + down)), vec3f(0.0), vec3f(1.0));
    }
    let black = s.adjust2.y;
    let gamma = log(0.5) / log(clamp(s.adjust2.z, 0.05, 0.95));
    let levels = clamp((rgb - black) / max(s.adjust2.w - black, 0.001), vec3f(0.0), vec3f(1.0));
    rgb = pow(levels, vec3f(gamma)) * exp2(s.adjust0.x * 2.0);
    let weights = vec3f(0.2126, 0.7152, 0.0722);
    let luma = clamp(dot(rgb, weights), 0.0, 1.0);
    let shadow = 1.0 - luma;
    rgb += rgb * (s.adjust0.w * 0.6 * shadow * shadow + s.adjust0.z * 0.6 * luma * luma);
    let contrast = s.adjust0.y * 0.75;
    let slope = select(1.0 / max(1.0 - contrast, 0.1), 1.0 + contrast, contrast > 0.0);
    rgb = (rgb - 0.5) * slope + 0.5;
    rgb += s.adjust1.y * vec3f(0.15, 0.0, -0.15) + s.adjust1.z * vec3f(0.075, -0.15, 0.075);
    rgb = mix(vec3f(dot(rgb, weights)), rgb, 1.0 + s.adjust1.x);
    let sepia = vec3f(dot(rgb, vec3f(0.393, 0.769, 0.189)),
        dot(rgb, vec3f(0.349, 0.686, 0.168)), dot(rgb, vec3f(0.272, 0.534, 0.131)));
    rgb = clamp(mix(rgb, sepia, s.adjust1.w), vec3f(0.0), vec3f(1.0));
    if s.params.w > 0.5 { rgb = vec3f(dot(rgb, vec3f(1.0 / 3.0))); }
    let adjusted = vec4f(rgb * texel.a, texel.a);
    if s.grid.x > 0.5 { return srgb_to_p3(adjusted); }
    return adjusted;
}

fn glyph_ink(h: f32) -> f32 {
    if h <= 0.0 { return 0.0; }
    if h <= (1.0/3.0) { return 2.0*h*h; }
    if h < 1.0 { let m = 1.0-h; return h-0.25*m*m; }
    return h;
}
fn glyph_cover(p: vec2f, shift: f32, scale: f32) -> f32 {
    let s = textureSampleLevel(picture,picture_sampler,p/1024.0,0.0);
    var m = max(min(s.r,s.g),min(max(s.r,s.g),s.b))-0.5+shift;
    let t = s.a-0.5+shift;
    m = clamp(m,t-0.125,t+0.125);
    return clamp(0.5+m*scale,0.0,1.0);
}
@fragment fn fs(in: Out) -> @location(0) vec4f {
    let duv_dx = dpdx(in.glyph.xy);
    let duv_dy = dpdy(in.glyph.xy);
    let s = shapes[in.index];
    let p = in.local-s.rect.xy;
    let half_size = max(s.rect.zw,vec2f(1e-10));
    let radius = min(s.params.x,min(half_size.x,half_size.y));
    let q = abs(p)-half_size+vec2f(radius);
    var distance = min(max(q.x,q.y),0.0)+length(max(q,vec2f(0.0)))-radius;
    if s.params.y == 1.0 {
        // Implicit ellipse with derivative normalization in device pixels.
        distance = (length(p/half_size)-1.0)*min(half_size.x,half_size.y);
    } else if s.params.y == 2.0 && s.grid.w > 0.5 {
        distance = (length(p/half_size)-1.0)*min(half_size.x,half_size.y);
    }
    let pixel = max(length(vec2f(dpdx(distance),dpdy(distance))),1e-10);
    let fill_coverage = coverage(distance,pixel);
    let stroke_coverage = coverage(abs(distance)-max(s.params.z,pixel)*0.5,pixel)*min(s.params.z/pixel,1.0);
    var result = s.fill*fill_coverage;
    let stroke = s.stroke*stroke_coverage;
    result = stroke + result*(1.0-stroke.a);
    if s.params.y == 2.0 || s.params.y == 5.0 {
        let lasso = s.params.y == 5.0;
        let quad_uv = p / half_size * 0.5 + vec2f(0.5);
        let lasso_uv = clamp(in.local / max(s.rect.zw * 2.0, vec2f(1e-6)), vec2f(0.0), vec2f(1.0));
        let uv = s.uv.xy + select(quad_uv, lasso_uv, lasso) * s.uv.zw;
        var texel = textureSample(picture, picture_sampler, uv);
        if s.timing.y > 0.5 {
            texel = apply_image_adjust(texel, s, uv);
        } else {
            if s.timing.w > 0.5 { texel = srgb_to_p3(texel); }
            if s.params.w > 0.5 { texel = desaturate(texel); }
        }
        let fade = clamp((camera.state.x-s.timing.x)/0.12,0.0,1.0);
        let mask = select(fill_coverage, clamp(in.edge, 0.0, 1.0), lasso);
        result = mix(s.stroke, texel * s.fill, fade) * mask;
    }
    if s.params.y == 3.0 {
        // PureRef grid: every mark is exactly one device pixel (snapped to the pixel grid), one ink for all of
        // them (no major/minor fade). White at 0.2345 over the #1d1d1d Canvas is PureRef's #525252; the outside layer is drawn at half alpha (0.117 over #181818 = #333333).
        let spacing = max(s.grid.x,1e-5);
        let cell = (in.local-s.grid.yz)/spacing;
        let nearest_cell = round(cell);
        let dark = camera.state.z > 0.5;
        let px = max(length(vec2f(dpdx(in.local.x),dpdy(in.local.x))),1e-10);
        let centre = (floor((s.grid.yz+nearest_cell*spacing)/px)+0.5)*px;
        let delta = abs(in.local-centre);
        let half = px*0.6;
        var mark: f32;
        if s.grid.w == 1.0 {
            mark = select(0.0,1.0,delta.x < half && delta.y < half);
        } else {
            mark = select(0.0,1.0,delta.x < half || delta.y < half);
        }
        let opacity = mark*select(0.12,0.2345,dark);
        result = s.fill*opacity*fill_coverage;
    }
    if s.params.y == 4.0 { result = s.fill*clamp(in.edge,0.0,1.0); }
    if s.timing.y > 1.5 && (s.params.y < 2.0 || s.params.y == 4.0) {
        // A picture on its way: a soft band of light crosses its stand-in every 1.6 s.
        let along = in.local.x/max(s.rect.z*2.0,1e-6)+in.local.y/max(s.rect.w*2.0,1e-6)*0.25;
        let band = (along-(fract(camera.state.x/1.6)*2.2-0.45))*3.2;
        result = vec4f(min(result.rgb+vec3f(0.14*exp(-band*band)*result.a),vec3f(result.a)),result.a);
    }
    if s.params.y == 7.0 {
        let det = duv_dx.x*duv_dy.y-duv_dy.x*duv_dx.y;
        let tpp = max(sqrt(abs(det)),1e-6);
        let ppem = abs(in.glyph.z)/tpp;
        let range = 8.0/tpp;
        let sharp = select(1.0,2.0,tpp > 1.0);
        let w = min(0.014*ppem,0.35);
        let h = w+select(0.0,0.015*ppem,in.glyph.z < 0.0);
        let grow0 = glyph_ink(h)+0.016;
        let grow = min(grow0,max(0.0,0.5*range-0.5/sharp));
        let shift = select(0.0,grow/range,range > 1e-6);
        let k = range*sharp;
        var cov: f32;
        if tpp <= 1.0 {
            cov = glyph_cover(in.glyph.xy,shift,k);
        } else {
            cov = (glyph_cover(in.glyph.xy+duv_dx*0.125+duv_dy*0.375,shift,k)
                +glyph_cover(in.glyph.xy-duv_dx*0.375+duv_dy*0.125,shift,k)
                +glyph_cover(in.glyph.xy-duv_dx*0.125-duv_dy*0.375,shift,k)
                +glyph_cover(in.glyph.xy+duv_dx*0.375-duv_dy*0.125,shift,k))*0.25;
        }
        result = s.fill*cov;
    }
    if s.params.y == 6.0 {
        let uv = in.glyph.xy/vec2f(textureDimensions(picture));
        var texel = textureSampleLevel(picture,picture_sampler,uv,0.0);
        if s.timing.w > 0.5 { texel = srgb_to_p3(texel); }
        result = texel*s.fill.a;
    }
    if camera.state.y > 0.5 { result = apply_view_filter(result, camera.state.y, camera.state.w); }
    return result;
}
