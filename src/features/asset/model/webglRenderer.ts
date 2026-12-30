/**
 * 依存なしのカスタム WebGL2 3D レンダラ（M29-3。Three.js 不使用、CSP `blob:`/`data:` 完全排除）。
 *
 * - 透過背景（`alpha: true, premultipliedAlpha: true`）で描画し、Kura の `data-canvas-bg` 7 種背景・ライト/ダークに追従。
 * - `gl.texImage2D` に生 `Uint8Array` RGBA8 を直接転送し、`upload()` 完了後は JS 側のバッファ参照を一切保持しない。
 * - `dispose()` で全 `WebGLBuffer`・`WebGLTexture`・`WebGLSampler`・`WebGLVertexArrayObject`・`WebGLProgram` を破棄する。
 */

import type { CanvasBg, ResolvedTheme } from '../../../stores/themeStore';
import {
  type AlphaModeCode,
  KMSH_VERTEX_BYTES,
  type ParsedMeshPack,
  type WrapModeCode,
} from './meshParser';

export interface CameraState {
  yawDeg: number;
  pitchDeg: number;
  distance: number;
  wireframe: boolean;
}

export type RgbaTuple = [number, number, number, number];

const DEFAULT_WIRE_COLOR: RgbaTuple = [0.95, 0.96, 0.98, 0.85];

/** キャンバス背景と解決済みテーマに応じた高コントラストなワイヤーフレーム線色を返す。 */
export function wireColorForBackground(canvasBg: CanvasBg, resolved: ResolvedTheme): RgbaTuple {
  switch (canvasBg) {
    case 'white':
    case 'light-gray':
    case 'checker-light':
      return [0.12, 0.14, 0.18, 0.85];
    case 'gray':
      return resolved === 'light' ? [0.1, 0.12, 0.16, 0.85] : [0.96, 0.97, 0.99, 0.85];
    case 'dark':
    case 'black':
    case 'checker-dark':
      return [0.95, 0.96, 0.98, 0.85];
  }
}

interface GpuSubmesh {
  vao: WebGLVertexArrayObject;
  vbo: WebGLBuffer;
  ibo: WebGLBuffer;
  wireIbo: WebGLBuffer | null;
  wireCount: number;
  indexCount: number;
  baseColorFactor: [number, number, number, number];
  metallicFactor: number;
  roughnessFactor: number;
  alphaCutoff: number;
  alphaMode: AlphaModeCode;
  doubleSided: boolean;
  unlit: boolean;
  flatNormals: boolean;
  textureIndex: number;
  samplerKey: string | null;
  emissiveFactor: [number, number, number];
  center: [number, number, number];
}

interface Uniforms {
  uMvp: WebGLUniformLocation | null;
  uNormalMat: WebGLUniformLocation | null;
  uCameraPos: WebGLUniformLocation | null;
  uBaseColor: WebGLUniformLocation | null;
  uMetallicRoughness: WebGLUniformLocation | null;
  uAlphaCutoff: WebGLUniformLocation | null;
  uAlphaMode: WebGLUniformLocation | null;
  uUnlit: WebGLUniformLocation | null;
  uFlatNormals: WebGLUniformLocation | null;
  uHasTexture: WebGLUniformLocation | null;
  uTexture: WebGLUniformLocation | null;
  uEmissive: WebGLUniformLocation | null;
  uWireMode: WebGLUniformLocation | null;
  uWireColor: WebGLUniformLocation | null;
}

const VERT_SOURCE = `#version 300 es
precision highp float;

layout(location = 0) in vec3 aPosition;
layout(location = 1) in vec3 aNormal;
layout(location = 2) in vec2 aUv;
layout(location = 3) in vec4 aColor;

uniform mat4 uMvp;
uniform mat3 uNormalMat;

out vec3 vWorldPos;
out vec3 vWorldNormal;
out vec2 vUv;
out vec4 vColor;

void main() {
  vWorldPos = aPosition;
  vWorldNormal = uNormalMat * aNormal;
  vUv = aUv;
  vColor = aColor;
  gl_Position = uMvp * vec4(aPosition, 1.0);
}
`;

export const FRAG_SOURCE = `#version 300 es
precision highp float;

in vec3 vWorldPos;
in vec3 vWorldNormal;
in vec2 vUv;
in vec4 vColor;

uniform vec3 uCameraPos;
uniform vec4 uBaseColor;
uniform vec2 uMetallicRoughness;
uniform float uAlphaCutoff;
uniform int uAlphaMode;
uniform int uUnlit;
uniform int uFlatNormals;
uniform int uHasTexture;
uniform sampler2D uTexture;
uniform vec3 uEmissive;
uniform int uWireMode;
uniform vec4 uWireColor;

out vec4 fragColor;

vec3 srgbToLinear(vec3 c) {
  return pow(max(c, vec3(0.0)), vec3(2.2));
}

vec3 linearToSrgb(vec3 c) {
  return pow(clamp(c, vec3(0.0), vec3(1.0)), vec3(1.0 / 2.2));
}

void main() {
  if (uWireMode == 1) {
    fragColor = vec4(uWireColor.rgb * uWireColor.a, uWireColor.a);
    return;
  }

  vec4 albedo = uBaseColor * vColor;
  if (uHasTexture == 1) {
    vec4 tex = texture(uTexture, vUv);
    albedo.rgb *= srgbToLinear(tex.rgb);
    albedo.a *= tex.a;
  }

  if (uAlphaMode == 1 && albedo.a < uAlphaCutoff) {
    discard;
  }
  float outAlpha = uAlphaMode == 2 ? clamp(albedo.a, 0.0, 1.0) : 1.0;

  if (uUnlit == 1) {
    vec3 unlitSrgb = linearToSrgb(albedo.rgb + uEmissive);
    fragColor = vec4(unlitSrgb * outAlpha, outAlpha);
    return;
  }

  vec3 N;
  if (uFlatNormals == 1) {
    vec3 fc = cross(dFdx(vWorldPos), dFdy(vWorldPos));
    float fcLen = length(fc);
    N = fcLen > 1e-12 ? fc / fcLen : vec3(0.0, 0.0, 1.0);
  } else {
    float nLen = length(vWorldNormal);
    N = nLen > 1e-6 ? vWorldNormal / nLen : vec3(0.0, 1.0, 0.0);
    if (!gl_FrontFacing) {
      N = -N;
    }
  }
  vec3 V = normalize(uCameraPos - vWorldPos);

  float metallic = clamp(uMetallicRoughness.x, 0.0, 1.0);
  float roughness = clamp(uMetallicRoughness.y, 0.04, 1.0);
  float shininess = mix(128.0, 4.0, roughness * roughness);

  // 3点スタジオライティング（キー・フィル・リム）
  vec3 keyDir = normalize(vec3(0.45, 0.72, 0.55));
  vec3 fillDir = normalize(vec3(-0.65, 0.25, 0.45));
  vec3 rimDir = normalize(vec3(-0.20, 0.45, -0.85));

  float keyDiff = max(dot(N, keyDir), 0.0);
  float fillDiff = max(dot(N, fillDir), 0.0);
  float rimDiff = pow(max(1.0 - max(dot(N, V), 0.0), 0.0), 3.0) * max(dot(N, rimDir) * 0.5 + 0.5, 0.0);

  vec3 Hkey = normalize(keyDir + V);
  float specPow = pow(max(dot(N, Hkey), 0.0), shininess);
  vec3 specTint = mix(vec3(0.04), albedo.rgb, metallic);
  vec3 diffuseColor = albedo.rgb * (1.0 - metallic * 0.65);

  vec3 color =
    diffuseColor * (0.28 + 0.72 * keyDiff + 0.28 * fillDiff) +
    specTint * specPow * (0.6 + 0.8 * keyDiff) +
    vec3(0.85, 0.88, 0.96) * rimDiff * 0.35 +
    uEmissive;

  vec3 outSrgb = linearToSrgb(color);
  fragColor = vec4(outSrgb * outAlpha, outAlpha);
}
`;

function glWrap(gl: WebGL2RenderingContext, mode: WrapModeCode): number {
  switch (mode) {
    case 1:
      return gl.CLAMP_TO_EDGE;
    case 2:
      return gl.MIRRORED_REPEAT;
    default:
      return gl.REPEAT;
  }
}

function samplerCacheKey(wrapS: WrapModeCode, wrapT: WrapModeCode, nearest: boolean): string {
  return `${wrapS}:${wrapT}:${nearest ? 1 : 0}`;
}

function compileShader(gl: WebGL2RenderingContext, type: number, source: string): WebGLShader {
  const shader = gl.createShader(type);
  if (!shader) {
    throw new Error('シェーダを作成できませんでした');
  }
  gl.shaderSource(shader, source);
  gl.compileShader(shader);
  if (!gl.getShaderParameter(shader, gl.COMPILE_STATUS)) {
    const info = gl.getShaderInfoLog(shader) ?? '';
    gl.deleteShader(shader);
    throw new Error(`シェーダコンパイル失敗: ${info}`);
  }
  return shader;
}

function createProgram(gl: WebGL2RenderingContext): WebGLProgram {
  const vs = compileShader(gl, gl.VERTEX_SHADER, VERT_SOURCE);
  const fs = compileShader(gl, gl.FRAGMENT_SHADER, FRAG_SOURCE);
  const program = gl.createProgram();
  if (!program) {
    gl.deleteShader(vs);
    gl.deleteShader(fs);
    throw new Error('WebGL プログラムを作成できませんでした');
  }
  gl.attachShader(program, vs);
  gl.attachShader(program, fs);
  gl.linkProgram(program);
  gl.deleteShader(vs);
  gl.deleteShader(fs);
  if (!gl.getProgramParameter(program, gl.LINK_STATUS)) {
    const info = gl.getProgramInfoLog(program) ?? '';
    gl.deleteProgram(program);
    throw new Error(`シェーダリンク失敗: ${info}`);
  }
  return program;
}

function normalize3(v: [number, number, number]): [number, number, number] {
  const len = Math.hypot(v[0], v[1], v[2]);
  return len > 0 ? [v[0] / len, v[1] / len, v[2] / len] : [0, 0, 1];
}

function sub3(a: [number, number, number], b: [number, number, number]): [number, number, number] {
  return [a[0] - b[0], a[1] - b[1], a[2] - b[2]];
}

function cross3(
  a: [number, number, number],
  b: [number, number, number],
): [number, number, number] {
  return [a[1] * b[2] - a[2] * b[1], a[2] * b[0] - a[0] * b[2], a[0] * b[1] - a[1] * b[0]];
}

function dot3(a: [number, number, number], b: [number, number, number]): number {
  return a[0] * b[0] + a[1] * b[1] + a[2] * b[2];
}

function buildViewProj(
  yawDeg: number,
  pitchDeg: number,
  distance: number,
  aspect: number,
): { mvp: Float32Array; cameraPos: [number, number, number] } {
  const yaw = (Math.max(-180, Math.min(180, yawDeg)) * Math.PI) / 180;
  const pitch = (Math.max(-85, Math.min(85, pitchDeg)) * Math.PI) / 180;
  const eye: [number, number, number] = [
    Math.sin(yaw) * Math.cos(pitch) * distance,
    Math.sin(pitch) * distance,
    Math.cos(yaw) * Math.cos(pitch) * distance,
  ];
  const f = normalize3(sub3([0, 0, 0], eye));
  const s = normalize3(cross3(f, [0, 1, 0]));
  const u = cross3(s, f);

  // Column-major view matrix
  const view = new Float32Array([
    s[0],
    u[0],
    -f[0],
    0,
    s[1],
    u[1],
    -f[1],
    0,
    s[2],
    u[2],
    -f[2],
    0,
    -dot3(s, eye),
    -dot3(u, eye),
    dot3(f, eye),
    1,
  ]);

  const fov = (40 * Math.PI) / 180;
  const near = 0.05;
  const far = 50.0;
  const t = 1 / Math.tan(fov / 2);
  const safeAspect = Number.isFinite(aspect) && aspect > 0 ? aspect : 1;
  const proj = new Float32Array([
    t / safeAspect,
    0,
    0,
    0,
    0,
    t,
    0,
    0,
    0,
    0,
    (far + near) / (near - far),
    -1,
    0,
    0,
    (2 * far * near) / (near - far),
    0,
  ]);

  const mvp = new Float32Array(16);
  for (let c = 0; c < 4; c += 1) {
    for (let r = 0; r < 4; r += 1) {
      let sum = 0;
      for (let k = 0; k < 4; k += 1) {
        sum += (proj[k * 4 + r] ?? 0) * (view[c * 4 + k] ?? 0);
      }
      mvp[c * 4 + r] = sum;
    }
  }
  return { mvp, cameraPos: eye };
}

function buildWireframeIndices(indices: Uint32Array): Uint32Array {
  const triCount = Math.floor(indices.length / 3);
  const edges = new Uint32Array(triCount * 6);
  for (let t = 0; t < triCount; t += 1) {
    const a = indices[t * 3] ?? 0;
    const b = indices[t * 3 + 1] ?? 0;
    const c = indices[t * 3 + 2] ?? 0;
    const o = t * 6;
    edges[o] = a;
    edges[o + 1] = b;
    edges[o + 2] = b;
    edges[o + 3] = c;
    edges[o + 4] = c;
    edges[o + 5] = a;
  }
  return edges;
}

const IDENTITY_MAT3 = new Float32Array([1, 0, 0, 0, 1, 0, 0, 0, 1]);

export class WebGLModelRenderer {
  private readonly gl: WebGL2RenderingContext;
  private readonly canvas: HTMLCanvasElement;
  private readonly program: WebGLProgram;
  private readonly uniforms: Uniforms;
  private readonly onContextLost: (event: Event) => void;
  private submeshes: GpuSubmesh[] = [];
  private textures: WebGLTexture[] = [];
  private samplers = new Map<string, WebGLSampler>();
  private disposed = false;

  constructor(canvas: HTMLCanvasElement, onLost: () => void) {
    const gl = canvas.getContext('webgl2', {
      alpha: true,
      antialias: true,
      preserveDrawingBuffer: false,
      depth: true,
      premultipliedAlpha: true,
    });
    if (!gl) {
      throw new Error('WebGL2 を取得できませんでした');
    }
    this.canvas = canvas;
    this.gl = gl;
    this.program = createProgram(gl);
    this.uniforms = {
      uMvp: gl.getUniformLocation(this.program, 'uMvp'),
      uNormalMat: gl.getUniformLocation(this.program, 'uNormalMat'),
      uCameraPos: gl.getUniformLocation(this.program, 'uCameraPos'),
      uBaseColor: gl.getUniformLocation(this.program, 'uBaseColor'),
      uMetallicRoughness: gl.getUniformLocation(this.program, 'uMetallicRoughness'),
      uAlphaCutoff: gl.getUniformLocation(this.program, 'uAlphaCutoff'),
      uAlphaMode: gl.getUniformLocation(this.program, 'uAlphaMode'),
      uUnlit: gl.getUniformLocation(this.program, 'uUnlit'),
      uFlatNormals: gl.getUniformLocation(this.program, 'uFlatNormals'),
      uHasTexture: gl.getUniformLocation(this.program, 'uHasTexture'),
      uTexture: gl.getUniformLocation(this.program, 'uTexture'),
      uEmissive: gl.getUniformLocation(this.program, 'uEmissive'),
      uWireMode: gl.getUniformLocation(this.program, 'uWireMode'),
      uWireColor: gl.getUniformLocation(this.program, 'uWireColor'),
    };
    this.onContextLost = (event: Event) => {
      event.preventDefault();
      this.dispose();
      onLost();
    };
    canvas.addEventListener('webglcontextlost', this.onContextLost);
  }

  /**
   * `KMSH` パックを GPU へ転送する。呼び出し側は戻り後すぐに `pack` の参照を捨ててよい
   * （このクラスも `ArrayBuffer` への参照を保持しない）。
   */
  upload(pack: ParsedMeshPack): void {
    if (this.disposed) return;
    const { gl } = this;
    this.clearResources();

    // いずれかのサブメッシュが linear 補間を使うテクスチャのみ mipmap を生成する
    const usesLinear = new Array<boolean>(pack.textures.length).fill(false);
    for (const sm of pack.submeshes) {
      if (sm.textureIndex >= 0 && !sm.nearestFilter) {
        usesLinear[sm.textureIndex] = true;
      }
    }

    for (let i = 0; i < pack.textures.length; i += 1) {
      const texData = pack.textures[i];
      if (!texData) continue;
      const tex = gl.createTexture();
      if (!tex) {
        this.clearResources();
        throw new Error('WebGL テクスチャを作成できませんでした');
      }
      gl.bindTexture(gl.TEXTURE_2D, tex);
      gl.pixelStorei(gl.UNPACK_ALIGNMENT, 4);
      gl.texImage2D(
        gl.TEXTURE_2D,
        0,
        gl.RGBA,
        texData.width,
        texData.height,
        0,
        gl.RGBA,
        gl.UNSIGNED_BYTE,
        texData.pixels,
      );
      if (usesLinear[i]) {
        gl.generateMipmap(gl.TEXTURE_2D);
        gl.texParameteri(gl.TEXTURE_2D, gl.TEXTURE_MIN_FILTER, gl.LINEAR_MIPMAP_LINEAR);
        gl.texParameteri(gl.TEXTURE_2D, gl.TEXTURE_MAG_FILTER, gl.LINEAR);
      } else {
        gl.texParameteri(gl.TEXTURE_2D, gl.TEXTURE_MIN_FILTER, gl.NEAREST);
        gl.texParameteri(gl.TEXTURE_2D, gl.TEXTURE_MAG_FILTER, gl.NEAREST);
      }
      this.textures.push(tex);
    }
    gl.bindTexture(gl.TEXTURE_2D, null);

    // サブメッシュごとの VAO / VBO / IBO と (wrapS, wrapT, nearest) 別 WebGLSampler を作成
    for (const sm of pack.submeshes) {
      let samplerKey: string | null = null;
      if (sm.textureIndex >= 0 && this.textures[sm.textureIndex]) {
        samplerKey = samplerCacheKey(sm.wrapS, sm.wrapT, sm.nearestFilter);
        if (!this.samplers.has(samplerKey)) {
          const sampler = gl.createSampler();
          if (!sampler) {
            this.clearResources();
            throw new Error('WebGL サンプラーを作成できませんでした');
          }
          gl.samplerParameteri(sampler, gl.TEXTURE_WRAP_S, glWrap(gl, sm.wrapS));
          gl.samplerParameteri(sampler, gl.TEXTURE_WRAP_T, glWrap(gl, sm.wrapT));
          if (sm.nearestFilter) {
            gl.samplerParameteri(sampler, gl.TEXTURE_MIN_FILTER, gl.NEAREST);
            gl.samplerParameteri(sampler, gl.TEXTURE_MAG_FILTER, gl.NEAREST);
          } else {
            gl.samplerParameteri(sampler, gl.TEXTURE_MIN_FILTER, gl.LINEAR_MIPMAP_LINEAR);
            gl.samplerParameteri(sampler, gl.TEXTURE_MAG_FILTER, gl.LINEAR);
          }
          this.samplers.set(samplerKey, sampler);
        }
      }

      const vao = gl.createVertexArray();
      const vbo = gl.createBuffer();
      const ibo = gl.createBuffer();
      if (!vao || !vbo || !ibo) {
        if (vao) gl.deleteVertexArray(vao);
        if (vbo) gl.deleteBuffer(vbo);
        if (ibo) gl.deleteBuffer(ibo);
        this.clearResources();
        throw new Error('WebGL バッファを作成できませんでした');
      }
      gl.bindVertexArray(vao);
      gl.bindBuffer(gl.ARRAY_BUFFER, vbo);
      gl.bufferData(gl.ARRAY_BUFFER, sm.vertexData, gl.STATIC_DRAW);

      gl.enableVertexAttribArray(0);
      gl.vertexAttribPointer(0, 3, gl.FLOAT, false, KMSH_VERTEX_BYTES, 0);
      gl.enableVertexAttribArray(1);
      gl.vertexAttribPointer(1, 3, gl.FLOAT, false, KMSH_VERTEX_BYTES, 12);
      gl.enableVertexAttribArray(2);
      gl.vertexAttribPointer(2, 2, gl.FLOAT, false, KMSH_VERTEX_BYTES, 24);
      gl.enableVertexAttribArray(3);
      gl.vertexAttribPointer(3, 4, gl.UNSIGNED_BYTE, true, KMSH_VERTEX_BYTES, 32);

      gl.bindBuffer(gl.ELEMENT_ARRAY_BUFFER, ibo);
      gl.bufferData(gl.ELEMENT_ARRAY_BUFFER, sm.indices, gl.STATIC_DRAW);
      gl.bindVertexArray(null);

      // ワイヤーフレーム切替用に辺インデックスを即時構築（元 ArrayBuffer への参照を残さない）
      const wireEdges = buildWireframeIndices(sm.indices);
      const wireIbo = gl.createBuffer();
      let wireCount = 0;
      if (wireIbo) {
        gl.bindBuffer(gl.ELEMENT_ARRAY_BUFFER, wireIbo);
        gl.bufferData(gl.ELEMENT_ARRAY_BUFFER, wireEdges, gl.STATIC_DRAW);
        gl.bindBuffer(gl.ELEMENT_ARRAY_BUFFER, null);
        wireCount = wireEdges.length;
      }

      this.submeshes.push({
        vao,
        vbo,
        ibo,
        wireIbo,
        wireCount,
        indexCount: sm.indexCount,
        baseColorFactor: sm.baseColorFactor,
        metallicFactor: sm.metallicFactor,
        roughnessFactor: sm.roughnessFactor,
        alphaCutoff: sm.alphaCutoff,
        alphaMode: sm.alphaMode,
        doubleSided: sm.doubleSided,
        unlit: sm.unlit,
        flatNormals: sm.flatNormals,
        textureIndex: sm.textureIndex,
        samplerKey,
        emissiveFactor: sm.emissiveFactor,
        center: sm.center,
      });
    }
  }

  render(camera: CameraState, wireColor: RgbaTuple = DEFAULT_WIRE_COLOR): void {
    if (this.disposed) return;
    const { gl, canvas, uniforms } = this;
    const width = Math.max(1, canvas.width);
    const height = Math.max(1, canvas.height);
    gl.viewport(0, 0, width, height);
    gl.depthMask(true);
    gl.colorMask(true, true, true, true);
    gl.clearColor(0, 0, 0, 0);
    gl.clear(gl.COLOR_BUFFER_BIT | gl.DEPTH_BUFFER_BIT);
    gl.enable(gl.DEPTH_TEST);
    gl.depthFunc(gl.LEQUAL);

    gl.useProgram(this.program);
    const { mvp, cameraPos } = buildViewProj(
      camera.yawDeg,
      camera.pitchDeg,
      camera.distance,
      width / height,
    );
    gl.uniformMatrix4fv(uniforms.uMvp, false, mvp);
    gl.uniformMatrix3fv(uniforms.uNormalMat, false, IDENTITY_MAT3);
    gl.uniform3f(uniforms.uCameraPos, cameraPos[0], cameraPos[1], cameraPos[2]);
    gl.uniform1i(uniforms.uTexture, 0);
    gl.uniform4f(uniforms.uWireColor, wireColor[0], wireColor[1], wireColor[2], wireColor[3]);

    const opaque: GpuSubmesh[] = [];
    const blended: GpuSubmesh[] = [];
    for (const sm of this.submeshes) {
      if (sm.alphaMode === 2) blended.push(sm);
      else opaque.push(sm);
    }

    // 奥から手前へソート
    blended.sort((a, b) => {
      const da =
        (a.center[0] - cameraPos[0]) ** 2 +
        (a.center[1] - cameraPos[1]) ** 2 +
        (a.center[2] - cameraPos[2]) ** 2;
      const db =
        (b.center[0] - cameraPos[0]) ** 2 +
        (b.center[1] - cameraPos[1]) ** 2 +
        (b.center[2] - cameraPos[2]) ** 2;
      return db - da;
    });

    if (camera.wireframe) {
      gl.enable(gl.BLEND);
      gl.blendFunc(gl.ONE, gl.ONE_MINUS_SRC_ALPHA);
    } else {
      gl.disable(gl.BLEND);
    }
    gl.depthMask(true);
    try {
      for (const sm of opaque) {
        this.drawSubmesh(sm, camera.wireframe);
      }
    } finally {
      if (camera.wireframe) {
        gl.disable(gl.BLEND);
      }
    }

    if (blended.length > 0) {
      gl.enable(gl.BLEND);
      gl.blendFunc(gl.ONE, gl.ONE_MINUS_SRC_ALPHA);
      gl.depthMask(false);
      try {
        for (const sm of blended) {
          this.drawSubmesh(sm, camera.wireframe);
        }
      } finally {
        gl.depthMask(true);
        gl.disable(gl.BLEND);
      }
    }
  }

  private drawSubmesh(sm: GpuSubmesh, wireframe: boolean): void {
    const { gl, uniforms } = this;
    if (sm.doubleSided || wireframe) {
      gl.disable(gl.CULL_FACE);
    } else {
      gl.enable(gl.CULL_FACE);
      gl.cullFace(gl.BACK);
    }
    gl.bindVertexArray(sm.vao);

    if (wireframe && sm.wireIbo && sm.wireCount > 0) {
      gl.uniform1i(uniforms.uWireMode, 1);
      gl.bindBuffer(gl.ELEMENT_ARRAY_BUFFER, sm.wireIbo);
      gl.drawElements(gl.LINES, sm.wireCount, gl.UNSIGNED_INT, 0);
      gl.bindBuffer(gl.ELEMENT_ARRAY_BUFFER, sm.ibo);
      gl.bindVertexArray(null);
      return;
    }

    gl.uniform1i(uniforms.uWireMode, 0);
    gl.uniform4f(
      uniforms.uBaseColor,
      sm.baseColorFactor[0],
      sm.baseColorFactor[1],
      sm.baseColorFactor[2],
      sm.baseColorFactor[3],
    );
    gl.uniform2f(uniforms.uMetallicRoughness, sm.metallicFactor, sm.roughnessFactor);
    gl.uniform1f(uniforms.uAlphaCutoff, sm.alphaCutoff);
    gl.uniform1i(uniforms.uAlphaMode, sm.alphaMode);
    gl.uniform1i(uniforms.uUnlit, sm.unlit ? 1 : 0);
    gl.uniform1i(uniforms.uFlatNormals, sm.flatNormals ? 1 : 0);
    gl.uniform3f(
      uniforms.uEmissive,
      sm.emissiveFactor[0],
      sm.emissiveFactor[1],
      sm.emissiveFactor[2],
    );
    const tex = sm.textureIndex >= 0 ? this.textures[sm.textureIndex] : undefined;
    const sampler = sm.samplerKey ? this.samplers.get(sm.samplerKey) : undefined;
    if (tex && sampler) {
      gl.activeTexture(gl.TEXTURE0);
      gl.bindTexture(gl.TEXTURE_2D, tex);
      gl.bindSampler(0, sampler);
      gl.uniform1i(uniforms.uHasTexture, 1);
    } else {
      gl.bindSampler(0, null);
      gl.uniform1i(uniforms.uHasTexture, 0);
    }
    gl.bindBuffer(gl.ELEMENT_ARRAY_BUFFER, sm.ibo);
    gl.drawElements(gl.TRIANGLES, sm.indexCount, gl.UNSIGNED_INT, 0);
    gl.bindSampler(0, null);
    gl.bindVertexArray(null);
  }

  private clearResources(): void {
    const { gl } = this;
    for (const sm of this.submeshes) {
      gl.deleteBuffer(sm.vbo);
      gl.deleteBuffer(sm.ibo);
      if (sm.wireIbo) gl.deleteBuffer(sm.wireIbo);
      gl.deleteVertexArray(sm.vao);
    }
    this.submeshes = [];
    for (const sampler of this.samplers.values()) {
      gl.deleteSampler(sampler);
    }
    this.samplers.clear();
    for (const tex of this.textures) {
      gl.deleteTexture(tex);
    }
    this.textures = [];
  }

  dispose(): void {
    if (this.disposed) return;
    this.disposed = true;
    this.canvas.removeEventListener('webglcontextlost', this.onContextLost);
    this.clearResources();
    this.gl.deleteProgram(this.program);
  }
}
