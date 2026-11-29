// View filter of the frame header (bits 3..5 mode, 8..15 parameter): one filter on the whole board, the same maths
// as `apply_view_filter` in crates/ref-canvas/src/canvas.wgsl. 1 grayscale, 2 contrast, 3 line art, 4..6 one channel.
import { Filter, GlProgram } from 'pixi.js';

const vertex = `in vec2 aPosition;
out vec2 vTextureCoord;
uniform vec4 uInputSize;
uniform vec4 uOutputFrame;
uniform vec4 uOutputTexture;
void main(void) {
  vec2 position = aPosition * uOutputFrame.zw + uOutputFrame.xy;
  position.x = position.x * (2.0 / uOutputTexture.x) - 1.0;
  position.y = position.y * (2.0 * uOutputTexture.z / uOutputTexture.y) - uOutputTexture.z;
  gl_Position = vec4(position, 0.0, 1.0);
  vTextureCoord = aPosition * (uOutputFrame.zw * uInputSize.zw);
}`;

const fragment = `in vec2 vTextureCoord;
out vec4 finalColor;
uniform sampler2D uTexture;
uniform float uMode;
uniform float uParam;
void main(void) {
  vec4 color = texture(uTexture, vTextureCoord);
  if (uMode < 0.5 || color.a <= 1e-6) { finalColor = color; return; }
  float a = color.a;
  vec3 rgb = clamp(color.rgb / a, 0.0, 1.0);
  vec3 outc = rgb;
  float luma = dot(rgb, vec3(0.22897, 0.69174, 0.07929));
  if (uMode < 1.5) outc = vec3(luma);
  else if (uMode < 2.5) outc = clamp((rgb - 0.5) * uParam + 0.5, 0.0, 1.0);
  else if (uMode < 3.5) outc = vec3((luma >= uParam && uParam < 1.0) ? 1.0 : 0.0);
  else if (uMode < 4.5) outc = vec3(rgb.r, 0.0, 0.0);
  else if (uMode < 5.5) outc = vec3(0.0, rgb.g, 0.0);
  else outc = vec3(0.0, 0.0, rgb.b);
  finalColor = vec4(outc * a, a);
}`;

export class ViewFilter extends Filter {
  constructor() {
    super({
      glProgram: GlProgram.from({ vertex, fragment, name: 'miref-view-filter' }),
      resources: { viewUniforms: { uMode: { value: 0, type: 'f32' }, uParam: { value: 0, type: 'f32' } } },
    });
  }

  set(mode: number, param: number) {
    const u = this.resources.viewUniforms.uniforms as { uMode: number; uParam: number };
    u.uMode = mode;
    u.uParam = param;
  }
}

/** Mode 1 also turns the clear colour gray (gpu.rs). Returns 0xRRGGBB. */
export function grayClear(rgb: number): number {
  const r = ((rgb >> 16) & 255) / 255, g = ((rgb >> 8) & 255) / 255, b = (rgb & 255) / 255;
  const y = Math.round(Math.min(1, r * 0.22897 + g * 0.69174 + b * 0.07929) * 255);
  return (y << 16) | (y << 8) | y;
}
