// Image adjustment math matches ref-core/color.rs and ref-canvas/canvas.wgsl.
import { Filter, GlProgram, GpuProgram, Matrix, defaultFilterVert, type FilterSystem, type RenderSurface, type Sprite, type Texture } from 'pixi.js';

const fragment = `#version 300 es
in vec2 vTextureCoord;
out vec4 finalColor;
uniform sampler2D uTexture;
uniform sampler2D uPicture;
uniform mat3 uSpriteMatrix;
uniform vec4 uCrop;
uniform vec4 uAdjust0;
uniform vec4 uAdjust1;
uniform vec4 uAdjust2;
uniform vec4 uStyle;

vec3 straight(vec4 texel) { return clamp(texel.rgb / max(texel.a, 1e-6), 0.0, 1.0); }
vec3 samplePicture(vec2 uv) { return straight(textureLod(uPicture, uv, 0.0)); }

// The unadjusted grayscale look previously baked by desaturateRgba.
vec3 unadjustedGray(vec3 rgb) {
  vec3 linear = mix(pow((rgb + 0.055) / 1.055, vec3(2.4)), rgb / 12.92, lessThanEqual(rgb, vec3(0.04045)));
  vec3 srgb = max(mat3(1.2249401, -0.0420569, -0.0196376, -0.2249404, 1.0420571, -0.0786361,
    0.0, 0.0, 1.0982735) * linear, 0.0);
  vec3 encoded = mix(1.055 * pow(srgb, vec3(1.0 / 2.4)) - 0.055, srgb * 12.92, lessThanEqual(srgb, vec3(0.0031308)));
  return vec3(dot(clamp(encoded, 0.0, 1.0), vec3(1.0 / 3.0)));
}

void main() {
  vec4 texel = texture(uTexture, vTextureCoord);
  vec3 rgb = straight(texel);
  if (uStyle.w > 1.5) {
    finalColor = vec4(unadjustedGray(rgb) * uStyle.rgb * texel.a, texel.a);
    return;
  }
  if (abs(uAdjust2.x) > 1e-4) {
    vec2 dimensions = vec2(textureSize(uPicture, 0));
    vec2 step = 1.0 / dimensions;
    vec2 uv = uCrop.xy + (uSpriteMatrix * vec3(vTextureCoord, 1.0)).xy * uCrop.zw;
    vec2 first = ceil(uCrop.xy * dimensions - 0.5);
    vec2 last = clamp(floor((uCrop.xy + uCrop.zw) * dimensions - 0.5), vec2(0.0), dimensions - 1.0);
    vec2 lo = (clamp(first, vec2(0.0), last) + 0.5) * step;
    vec2 hi = (last + 0.5) * step;
    vec2 dx = vec2(step.x, 0.0), dy = vec2(0.0, step.y);
    vec3 neighbors = samplePicture(clamp(uv - dx, lo, hi)) + samplePicture(clamp(uv + dx, lo, hi))
                   + samplePicture(clamp(uv - dy, lo, hi)) + samplePicture(clamp(uv + dy, lo, hi));
    rgb = samplePicture(clamp(uv, lo, hi));
    rgb = clamp(rgb + uAdjust2.x * (rgb - 0.25 * neighbors), 0.0, 1.0);
  }
  float black = uAdjust2.y;
  float gamma = log(0.5) / log(clamp(uAdjust2.z, 0.05, 0.95));
  vec3 levels = clamp((rgb - black) / max(uAdjust2.w - black, 0.001), 0.0, 1.0);
  rgb = pow(levels, vec3(gamma)) * exp2(uAdjust0.x * 2.0);
  vec3 weights = vec3(0.2126, 0.7152, 0.0722);
  float luma = clamp(dot(rgb, weights), 0.0, 1.0);
  float shadow = 1.0 - luma;
  rgb += rgb * (uAdjust0.w * 0.6 * shadow * shadow + uAdjust0.z * 0.6 * luma * luma);
  float contrast = uAdjust0.y * 0.75;
  float slope = contrast > 0.0 ? 1.0 + contrast : 1.0 / max(1.0 - contrast, 0.1);
  rgb = (rgb - 0.5) * slope + 0.5;
  rgb += uAdjust1.y * vec3(0.15, 0.0, -0.15) + uAdjust1.z * vec3(0.075, -0.15, 0.075);
  rgb = mix(vec3(dot(rgb, weights)), rgb, 1.0 + uAdjust1.x);
  vec3 sepia = vec3(dot(rgb, vec3(0.393, 0.769, 0.189)),
    dot(rgb, vec3(0.349, 0.686, 0.168)), dot(rgb, vec3(0.272, 0.534, 0.131)));
  rgb = clamp(mix(rgb, sepia, uAdjust1.w), 0.0, 1.0);
  if (uStyle.w > 0.5) rgb = vec3(dot(rgb, vec3(1.0 / 3.0)));
  finalColor = vec4(rgb * uStyle.rgb * texel.a, texel.a);
}`;

const source = `
struct FilterUniforms {
  inputSize: vec4f,
  inputPixel: vec4f,
  inputClamp: vec4f,
  outputFrame: vec4f,
  globalFrame: vec4f,
  outputTexture: vec4f,
}
struct ImageUniforms {
  uSpriteMatrix: mat3x3f,
  uCrop: vec4f,
  uAdjust0: vec4f,
  uAdjust1: vec4f,
  uAdjust2: vec4f,
  uStyle: vec4f,
}
@group(0) @binding(0) var<uniform> filterUniforms: FilterUniforms;
@group(0) @binding(1) var uTexture: texture_2d<f32>;
@group(0) @binding(2) var uSampler: sampler;
@group(1) @binding(0) var<uniform> imageUniforms: ImageUniforms;
@group(1) @binding(1) var uPicture: texture_2d<f32>;
@group(1) @binding(2) var uPictureSampler: sampler;

struct VertexOut {
  @builtin(position) position: vec4f,
  @location(0) uv: vec2f,
}
@vertex fn vs(@location(0) aPosition: vec2f) -> VertexOut {
  let frame = filterUniforms.outputFrame;
  let output = filterUniforms.outputTexture;
  var position = aPosition * frame.zw + frame.xy;
  position.x = position.x * (2.0 / output.x) - 1.0;
  position.y = position.y * (2.0 * output.z / output.y) - output.z;
  return VertexOut(vec4f(position, 0.0, 1.0), aPosition * frame.zw * filterUniforms.inputSize.zw);
}

fn straight(texel: vec4f) -> vec3f { return clamp(texel.rgb / max(texel.a, 1e-6), vec3f(0.0), vec3f(1.0)); }
fn samplePicture(uv: vec2f) -> vec3f { return straight(textureSampleLevel(uPicture, uPictureSampler, uv, 0.0)); }

fn unadjustedGray(rgb: vec3f) -> vec3f {
  let linear = select(pow((rgb + 0.055) / 1.055, vec3f(2.4)), rgb / 12.92, rgb <= vec3f(0.04045));
  let srgb = max(mat3x3f(vec3f(1.2249401, -0.0420569, -0.0196376), vec3f(-0.2249404, 1.0420571, -0.0786361),
    vec3f(0.0, 0.0, 1.0982735)) * linear, vec3f(0.0));
  let encoded = select(1.055 * pow(srgb, vec3f(1.0 / 2.4)) - 0.055, srgb * 12.92, srgb <= vec3f(0.0031308));
  return vec3f(dot(clamp(encoded, vec3f(0.0), vec3f(1.0)), vec3f(1.0 / 3.0)));
}

@fragment fn fs(@location(0) inputUV: vec2f) -> @location(0) vec4f {
  let texel = textureSample(uTexture, uSampler, inputUV);
  let s = imageUniforms;
  var rgb = straight(texel);
  if s.uStyle.w > 1.5 {
    return vec4f(unadjustedGray(rgb) * s.uStyle.rgb * texel.a, texel.a);
  }
  if abs(s.uAdjust2.x) > 1e-4 {
    let dimensions = vec2f(textureDimensions(uPicture));
    let step = 1.0 / dimensions;
    let uv = s.uCrop.xy + (s.uSpriteMatrix * vec3f(inputUV, 1.0)).xy * s.uCrop.zw;
    let first = ceil(s.uCrop.xy * dimensions - 0.5);
    let last = clamp(floor((s.uCrop.xy + s.uCrop.zw) * dimensions - 0.5), vec2f(0.0), dimensions - 1.0);
    let lo = (clamp(first, vec2f(0.0), last) + 0.5) * step;
    let hi = (last + 0.5) * step;
    let dx = vec2f(step.x, 0.0);
    let dy = vec2f(0.0, step.y);
    let neighbors = samplePicture(clamp(uv - dx, lo, hi)) + samplePicture(clamp(uv + dx, lo, hi))
                  + samplePicture(clamp(uv - dy, lo, hi)) + samplePicture(clamp(uv + dy, lo, hi));
    rgb = samplePicture(clamp(uv, lo, hi));
    rgb = clamp(rgb + s.uAdjust2.x * (rgb - 0.25 * neighbors), vec3f(0.0), vec3f(1.0));
  }
  let black = s.uAdjust2.y;
  let gamma = log(0.5) / log(clamp(s.uAdjust2.z, 0.05, 0.95));
  let levels = clamp((rgb - black) / max(s.uAdjust2.w - black, 0.001), vec3f(0.0), vec3f(1.0));
  rgb = pow(levels, vec3f(gamma)) * exp2(s.uAdjust0.x * 2.0);
  let weights = vec3f(0.2126, 0.7152, 0.0722);
  let luma = clamp(dot(rgb, weights), 0.0, 1.0);
  let shadow = 1.0 - luma;
  rgb += rgb * (s.uAdjust0.w * 0.6 * shadow * shadow + s.uAdjust0.z * 0.6 * luma * luma);
  let contrast = s.uAdjust0.y * 0.75;
  let slope = select(1.0 / max(1.0 - contrast, 0.1), 1.0 + contrast, contrast > 0.0);
  rgb = (rgb - 0.5) * slope + 0.5;
  rgb += s.uAdjust1.y * vec3f(0.15, 0.0, -0.15) + s.uAdjust1.z * vec3f(0.075, -0.15, 0.075);
  rgb = mix(vec3f(dot(rgb, weights)), rgb, 1.0 + s.uAdjust1.x);
  let sepia = vec3f(dot(rgb, vec3f(0.393, 0.769, 0.189)),
    dot(rgb, vec3f(0.349, 0.686, 0.168)), dot(rgb, vec3f(0.272, 0.534, 0.131)));
  rgb = clamp(mix(rgb, sepia, s.uAdjust1.w), vec3f(0.0), vec3f(1.0));
  if s.uStyle.w > 0.5 { rgb = vec3f(dot(rgb, vec3f(1.0 / 3.0))); }
  return vec4f(rgb * s.uStyle.rgb * texel.a, texel.a);
}`;

export class AdjustFilter extends Filter {
  constructor(private readonly sprite: Sprite) {
    const picture = sprite.texture.source;
    super({
      glProgram: GlProgram.from({
        vertex: defaultFilterVert, fragment, name: 'miref-adjust-filter', preferredFragmentPrecision: 'highp',
      }),
      gpuProgram: GpuProgram.from({ vertex: { source, entryPoint: 'vs' }, fragment: { source, entryPoint: 'fs' } }),
      resolution: 'inherit',
      antialias: 'inherit',
      resources: {
        imageUniforms: {
          uSpriteMatrix: { value: new Matrix(), type: 'mat3x3<f32>' },
          uCrop: { value: new Float32Array(4), type: 'vec4<f32>' },
          uAdjust0: { value: new Float32Array(4), type: 'vec4<f32>' },
          uAdjust1: { value: new Float32Array(4), type: 'vec4<f32>' },
          uAdjust2: { value: new Float32Array(4), type: 'vec4<f32>' },
          uStyle: { value: new Float32Array(4), type: 'vec4<f32>' },
        },
        uPicture: picture,
        uPictureSampler: picture.style,
      },
    });
  }

  set(adjust: Float32Array | undefined, tint: number, grayscale: boolean, crop: readonly number[]) {
    const u = this.resources.imageUniforms.uniforms;
    if (adjust) {
      u.uCrop.set(crop);
      u.uAdjust0.set(adjust.subarray(0, 4));
      u.uAdjust1.set(adjust.subarray(4, 8));
      u.uAdjust2.set(adjust.subarray(8, 12));
    } else {
      u.uAdjust2[0] = 0;
    }
    // uStyle.w selects color adjustment, adjustment with grayscale, or grayscale alone.
    const mode = adjust ? Number(grayscale) : 2;
    u.uStyle.set([(tint >> 16) / 255, ((tint >> 8) & 255) / 255, (tint & 255) / 255, mode]);
  }

  override apply(manager: FilterSystem, input: Texture, output: RenderSurface, clear: boolean) {
    const picture = this.sprite.texture.source;
    const u = this.resources.imageUniforms.uniforms;
    if (Math.abs(u.uAdjust2[0]) > 1e-4) {
      // Sample the original crop rather than the screen-sized filter buffer. This keeps the kernel
      // one source texel wide under zoom, rotation, and flips, and avoids sharpening the mask edge.
      manager.calculateSpriteMatrix(u.uSpriteMatrix, this.sprite);
    }
    // The sprite can acquire its first texture or a new LOD after the filter is created.
    const imageGroup = this.groups[1];
    imageGroup.setResource(picture, 1);
    imageGroup.setResource(picture.style, 2);
    manager.applyFilter(this, input, output, clear);
  }
}
