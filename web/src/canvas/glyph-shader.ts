// Custom WebGL2 (GLSL ES 3.00) distance-field glyph shader for PixiJS 8 Mesh rendering.
// Implements the exact coverage maths of `docs/specs/2026-11-24-sdf-text.md` section 7.2
// and `crates/ref-text/src/field.rs` (`coverage_with`).
import { GlProgram, Shader, UniformGroup, type Renderer, type TextureSource } from 'pixi.js';

export interface GlyphShaderConstants {
  pageSize: number;
  range: number;
  guard: number;
  weightBias: number;
}

export interface ProgramCheckResult {
  ok: boolean;
  reason?: string;
}

const fmtFloat = (n: number): string => {
  const s = Number.isInteger(n) ? `${n}.0` : String(n);
  return s.includes('.') || s.includes('e') || s.includes('E') ? s : `${s}.0`;
};

/** GLSL ES 3.00 vertex shader for interleaved 9-float glyph vertices (`aPosition`, `aUvEm`, `aColor`). */
export function buildGlyphVertexSource(): string {
  return `#version 300 es
in vec2 aPosition;
in vec3 aUvEm;
in vec4 aColor;

uniform mat3 uProjectionMatrix;
uniform mat3 uWorldTransformMatrix;
uniform mat3 uTransformMatrix;
uniform vec4 uColor;
uniform vec4 uWorldColorAlpha;
uniform vec4 uNodeTint;

out vec2 vUv;
flat out float vEm;
out vec4 vColor;

void main() {
  mat3 mvp = uProjectionMatrix * uWorldTransformMatrix * uTransformMatrix;
  gl_Position = vec4((mvp * vec3(aPosition, 1.0)).xy, 0.0, 1.0);
  vUv = aUvEm.xy;
  vEm = aUvEm.z;
  vColor = aColor * uColor * uWorldColorAlpha * uNodeTint;
}`;
}

/** GLSL ES 3.00 fragment shader matching `ref_text::field::coverage` (spec 7.2). */
export function buildGlyphFragmentSource(c: GlyphShaderConstants): string {
  const pageSize = fmtFloat(c.pageSize);
  const range = fmtFloat(c.range);
  const guard = fmtFloat(c.guard);
  const weightBias = fmtFloat(c.weightBias);

  return `#version 300 es
in vec2 vUv;
flat in float vEm;
in vec4 vColor;

uniform sampler2D uPage;
uniform float uBitmap;

out vec4 finalColor;

const float PAGE_SIZE = ${pageSize};
const float RANGE = ${range};
const float GUARD = ${guard};
const float WEIGHT_BIAS = ${weightBias};

float median3(float r, float g, float b) {
  return max(min(r, g), min(max(r, g), b));
}

float ink(float h) {
  if (h <= 0.0) return 0.0;
  if (h <= 1.0 / 3.0) return 2.0 * h * h;
  if (h < 1.0) {
    float m = 1.0 - h;
    return h - 0.25 * m * m;
  }
  return h;
}

float cover(vec2 p, float range, float sharp, float shift) {
  vec4 s = textureLod(uPage, p / PAGE_SIZE, 0.0);
  float m = median3(s.r, s.g, s.b) - 0.5 + shift;
  float t = s.a - 0.5 + shift;
  if (GUARD > 0.0) {
    m = clamp(m, t - GUARD, t + GUARD);
  }
  return clamp(0.5 + m * range * sharp, 0.0, 1.0);
}

void main() {
  if (uBitmap > 0.5) {
    vec2 uv = vUv / vec2(textureSize(uPage, 0));
    finalColor = textureLod(uPage, uv, 0.0) * vColor.a;
    return;
  }
  vec2 duvdx = dFdx(vUv);
  // WebGL's framebuffer Y points up. The rotated sample offsets use screen Y down, like WGSL and Rust.
  vec2 duvdy = -dFdy(vUv);
  float det = duvdx.x * duvdy.y - duvdy.x * duvdx.y;
  float tpp = max(sqrt(abs(det)), 1e-6);
  float ppem = abs(vEm) / tpp;
  float range = RANGE / tpp;
  float sharp = tpp > 1.0 ? 2.0 : 1.0;
  float w = min(0.014 * ppem, 0.35);
  float h = w + (vEm < 0.0 ? 0.015 * ppem : 0.0);
  float grow0 = ink(h) + WEIGHT_BIAS;
  float grow = min(grow0, max(0.0, 0.5 * range - 0.5 / sharp));
  float shift = range > 1e-6 ? grow / range : 0.0;

  float cov;
  if (tpp <= 1.0) {
    cov = cover(vUv, range, sharp, shift);
  } else {
    cov = 0.25 * (
      cover(vUv + duvdx *  0.125 + duvdy *  0.375, range, sharp, shift) +
      cover(vUv + duvdx * -0.375 + duvdy *  0.125, range, sharp, shift) +
      cover(vUv + duvdx * -0.125 + duvdy * -0.375, range, sharp, shift) +
      cover(vUv + duvdx *  0.375 + duvdy * -0.125, range, sharp, shift)
    );
  }
  finalColor = vColor * cov;
}`;
}

export function createGlyphProgram(c: GlyphShaderConstants): GlProgram {
  return new GlProgram({
    name: 'miref-glyph-field',
    vertex: buildGlyphVertexSource(),
    fragment: buildGlyphFragmentSource(c),
    preferredVertexPrecision: 'highp',
    preferredFragmentPrecision: 'highp',
  });
}

/** Extracts the WebGL2 context from a PixiJS 8 renderer, or returns null on WebGL1 / WebGPU. */
export function getWebGL2Context(renderer: Renderer): WebGL2RenderingContext | null {
  const r = renderer as unknown as {
    name?: string;
    gl?: WebGL2RenderingContext;
    context?: { webGLVersion?: number };
  };
  if (r.name !== 'webgl' || !r.gl) return null;
  if (r.context?.webGLVersion !== undefined) {
    return r.context.webGLVersion === 2 ? r.gl : null;
  }
  if (typeof WebGL2RenderingContext !== 'undefined' && !(r.gl instanceof WebGL2RenderingContext)) {
    return null;
  }
  return r.gl;
}

/** Compiles and links `program` up-front so WebGL1 / WebGPU / broken drivers fall back to raster cleanly. */
export function checkGlyphProgram(renderer: Renderer, program: GlProgram): ProgramCheckResult {
  const name = (renderer as unknown as { name?: string }).name ?? 'unknown';
  if (name !== 'webgl') return { ok: false, reason: `unsupported renderer: ${name}` };
  const gl = getWebGL2Context(renderer);
  if (!gl) return { ok: false, reason: 'WebGL2 context unavailable (WebGL1 or lost)' };

  const shaderSys = (renderer as unknown as {
    shader?: { _getProgramData?: (p: GlProgram) => { program: WebGLProgram } };
  }).shader;

  if (shaderSys?._getProgramData && typeof gl.getProgramParameter === 'function') {
    try {
      const data = shaderSys._getProgramData(program);
      if (!data?.program || !gl.getProgramParameter(data.program, gl.LINK_STATUS)) {
        const log = typeof gl.getProgramInfoLog === 'function' ? gl.getProgramInfoLog(data?.program) : '';
        return { ok: false, reason: `program link failed${log ? `: ${log}` : ''}` };
      }
      return { ok: true };
    } catch (err) {
      return { ok: false, reason: `shader init threw: ${String(err)}` };
    }
  }

  // Fallback direct compile check when a mock/custom renderer exposes raw GL shader calls without Pixi's shader system.
  if (typeof gl.createShader === 'function' && typeof gl.createProgram === 'function') {
    if (!program.vertex || !program.fragment) {
      return { ok: false, reason: 'missing shader source' };
    }
    const vs = gl.createShader(gl.VERTEX_SHADER);
    const fs = gl.createShader(gl.FRAGMENT_SHADER);
    const prog = gl.createProgram();
    if (!vs || !fs || !prog) {
      if (vs) gl.deleteShader(vs);
      if (fs) gl.deleteShader(fs);
      if (prog) gl.deleteProgram(prog);
      return { ok: false, reason: 'could not allocate GL shader objects' };
    }
    try {
      gl.shaderSource(vs, program.vertex);
      gl.compileShader(vs);
      if (!gl.getShaderParameter(vs, gl.COMPILE_STATUS)) {
        return { ok: false, reason: `vertex shader compile failed: ${gl.getShaderInfoLog(vs) ?? ''}` };
      }
      gl.shaderSource(fs, program.fragment);
      gl.compileShader(fs);
      if (!gl.getShaderParameter(fs, gl.COMPILE_STATUS)) {
        return { ok: false, reason: `fragment shader compile failed: ${gl.getShaderInfoLog(fs) ?? ''}` };
      }
      gl.attachShader(prog, vs);
      gl.attachShader(prog, fs);
      gl.linkProgram(prog);
      if (!gl.getProgramParameter(prog, gl.LINK_STATUS)) {
        return { ok: false, reason: `program link failed: ${gl.getProgramInfoLog(prog) ?? ''}` };
      }
      return { ok: true };
    } finally {
      gl.deleteShader(vs);
      gl.deleteShader(fs);
      gl.deleteProgram(prog);
    }
  }

  return { ok: true };
}

/** Creates a PixiJS 8 `Shader` binding one atlas page texture and one per-node premultiplied tint uniform. */
export function createGlyphShader(
  program: GlProgram,
  pageSource: TextureSource,
  nodeTint: Float32Array,
  bitmap: boolean,
): { shader: Shader; tintGroup: UniformGroup } {
  const tintGroup = new UniformGroup({
    uNodeTint: { value: nodeTint, type: 'vec4<f32>' },
    uBitmap: { value: bitmap ? 1 : 0, type: 'f32' },
  });
  const shader = new Shader({
    glProgram: program,
    resources: {
      uPage: pageSource,
      nodeUniforms: tintGroup,
    },
  });
  return { shader, tintGroup };
}
