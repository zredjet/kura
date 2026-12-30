import { describe, expect, it } from 'vitest';

import {
  KMSH_FLAG_DOUBLE_SIDED,
  KMSH_FLAG_FLAT_NORMALS,
  KMSH_FLAG_NEAREST,
  KMSH_HEADER_BYTES,
  KMSH_SUBMESH_BYTES,
  KMSH_TEXTURE_BYTES,
  KMSH_VERTEX_BYTES,
  MeshParseError,
  parseMeshPack,
} from './meshParser';

interface BuildOpts {
  magic?: string;
  version?: number;
  declaredBytesDelta?: number;
  vertexOffsetDelta?: number;
  indexValue?: number;
  textureIndex?: number;
  texDataLenDelta?: number;
  alphaMode?: number;
  flags?: number;
  vertexPos0X?: number;
  vertexNorm0Y?: number;
  vertexUv0U?: number;
}

function buildKmsh(opts: BuildOpts = {}): ArrayBuffer {
  const vertexCount = 3;
  const indexCount = 3;
  const texW = 2;
  const texH = 2;
  const texLen = texW * texH * 4;

  const vOffset = KMSH_HEADER_BYTES + KMSH_SUBMESH_BYTES + KMSH_TEXTURE_BYTES;
  const vBytes = vertexCount * KMSH_VERTEX_BYTES;
  const iOffset = vOffset + vBytes;
  const iBytes = indexCount * 4;
  const tOffset = iOffset + iBytes;
  const totalBytes = tOffset + texLen;

  const buf = new ArrayBuffer(totalBytes);
  const dv = new DataView(buf);
  const u8 = new Uint8Array(buf);

  const magic = opts.magic ?? 'KMSH';
  for (let i = 0; i < 4; i += 1) {
    u8[i] = magic.charCodeAt(i);
  }
  dv.setUint32(4, opts.version ?? 1, true);
  dv.setUint32(8, 0, true);
  dv.setUint32(12, 1, true); // submeshCount
  dv.setUint32(16, 1, true); // textureCount
  dv.setUint32(20, vertexCount, true);
  dv.setUint32(24, indexCount, true);
  dv.setUint32(28, totalBytes + (opts.declaredBytesDelta ?? 0), true);

  // Submesh entry
  const sm = KMSH_HEADER_BYTES;
  dv.setUint32(sm, vOffset + (opts.vertexOffsetDelta ?? 0), true);
  dv.setUint32(sm + 4, vertexCount, true);
  dv.setUint32(sm + 8, iOffset, true);
  dv.setUint32(sm + 12, indexCount, true);
  dv.setFloat32(sm + 16, 0.8, true);
  dv.setFloat32(sm + 20, 0.4, true);
  dv.setFloat32(sm + 24, 0.2, true);
  dv.setFloat32(sm + 28, 1.0, true);
  dv.setFloat32(sm + 32, 0.5, true);
  dv.setFloat32(sm + 36, 0.25, true);
  dv.setFloat32(sm + 40, 0.5, true);
  dv.setUint32(sm + 44, opts.alphaMode ?? 0, true);
  dv.setUint32(
    sm + 48,
    opts.flags ?? KMSH_FLAG_DOUBLE_SIDED | KMSH_FLAG_NEAREST | KMSH_FLAG_FLAT_NORMALS,
    true,
  );
  dv.setInt32(sm + 52, opts.textureIndex ?? 0, true);
  dv.setUint32(sm + 56, 1, true); // Clamp
  dv.setUint32(sm + 60, 2, true); // Mirror
  dv.setFloat32(sm + 64, 0.1, true);
  dv.setFloat32(sm + 68, 0.2, true);
  dv.setFloat32(sm + 72, 0.3, true);
  dv.setUint32(sm + 76, 0, true);

  // Texture entry
  const tx = sm + KMSH_SUBMESH_BYTES;
  dv.setUint32(tx, texW, true);
  dv.setUint32(tx + 4, texH, true);
  dv.setUint32(tx + 8, tOffset, true);
  dv.setUint32(tx + 12, texLen + (opts.texDataLenDelta ?? 0), true);

  // Vertices (36 bytes/vertex: pos3 + normal3 + uv2 + color4 u8)
  const verts = [
    [
      opts.vertexPos0X ?? 0,
      0,
      0,
      0,
      opts.vertexNorm0Y ?? 0,
      1,
      opts.vertexUv0U ?? 0,
      0,
      [255, 0, 0, 255],
    ],
    [1, 0, 0, 0, 0, 1, 1, 0, [0, 255, 0, 128]],
    [0, 1, 0, 0, 0, 1, 0, 1, [0, 0, 255, 255]],
  ] as const;
  for (let i = 0; i < verts.length; i += 1) {
    const off = vOffset + i * KMSH_VERTEX_BYTES;
    const v = verts[i]!;
    for (let k = 0; k < 8; k += 1) {
      dv.setFloat32(off + k * 4, v[k] as number, true);
    }
    const c = v[8];
    u8[off + 32] = c[0];
    u8[off + 33] = c[1];
    u8[off + 34] = c[2];
    u8[off + 35] = c[3];
  }

  // Indices
  const id = new Uint32Array(buf, iOffset, indexCount);
  id.set([0, 1, opts.indexValue ?? 2]);

  // Texture RGBA8
  u8.fill(255, tOffset, tOffset + texLen);
  u8[tOffset] = 12;
  u8[tOffset + 1] = 34;
  u8[tOffset + 2] = 56;
  u8[tOffset + 3] = 255;

  return buf;
}

describe('parseMeshPack', () => {
  it('正常な 36 B/頂点 KMSH v1 パック（COLOR_0・flatNormals 含む）を解釈できる', () => {
    expect(KMSH_VERTEX_BYTES).toBe(36);
    const pack = parseMeshPack(buildKmsh());
    expect(pack.version).toBe(1);
    expect(pack.totalVertices).toBe(3);
    expect(pack.totalIndices).toBe(3);
    expect(pack.submeshes).toHaveLength(1);
    expect(pack.textures).toHaveLength(1);

    const sm = pack.submeshes[0]!;
    expect(sm.doubleSided).toBe(true);
    expect(sm.nearestFilter).toBe(true);
    expect(sm.flatNormals).toBe(true);
    expect(sm.unlit).toBe(false);
    expect(sm.textureIndex).toBe(0);
    expect(sm.wrapS).toBe(1);
    expect(sm.wrapT).toBe(2);
    expect(sm.alphaMode).toBe(0);
    expect(sm.metallicFactor).toBeCloseTo(0.5);
    expect(sm.roughnessFactor).toBeCloseTo(0.25);
    expect(sm.indices).toEqual(Uint32Array.from([0, 1, 2]));
    expect(sm.vertexData.byteLength).toBe(3 * 36);
    expect(Array.from(sm.vertexData.slice(32, 36))).toEqual([255, 0, 0, 255]);
    expect(Array.from(sm.vertexData.slice(36 + 32, 36 + 36))).toEqual([0, 255, 0, 128]);
    expect(Array.from(sm.vertexData.slice(72 + 32, 72 + 36))).toEqual([0, 0, 255, 255]);

    const tex = pack.textures[0]!;
    expect(tex.width).toBe(2);
    expect(tex.height).toBe(2);
    expect(Array.from(tex.pixels.slice(0, 4))).toEqual([12, 34, 56, 255]);
  });

  it('壊れたヘッダ・マジック・バージョン・整列・範囲外・非有限頂点属性を拒否する', () => {
    expect(() => parseMeshPack(new ArrayBuffer(12))).toThrow(MeshParseError);
    expect(() => parseMeshPack(buildKmsh({ magic: 'NOPE' }))).toThrow(MeshParseError);
    expect(() => parseMeshPack(buildKmsh({ version: 2 }))).toThrow(MeshParseError);
    expect(() => parseMeshPack(buildKmsh({ declaredBytesDelta: 4 }))).toThrow(MeshParseError);
    expect(() => parseMeshPack(buildKmsh({ vertexOffsetDelta: 2 }))).toThrow(MeshParseError);
    expect(() => parseMeshPack(buildKmsh({ vertexOffsetDelta: -4 }))).toThrow(MeshParseError);
    expect(() => parseMeshPack(buildKmsh({ indexValue: 9 }))).toThrow(MeshParseError);
    expect(() => parseMeshPack(buildKmsh({ textureIndex: 5 }))).toThrow(MeshParseError);
    expect(() => parseMeshPack(buildKmsh({ texDataLenDelta: -4 }))).toThrow(MeshParseError);
    expect(() => parseMeshPack(buildKmsh({ alphaMode: 9 }))).toThrow(MeshParseError);
    expect(() => parseMeshPack(buildKmsh({ vertexPos0X: Number.NaN }))).toThrow(MeshParseError);
    expect(() => parseMeshPack(buildKmsh({ vertexNorm0Y: Number.POSITIVE_INFINITY }))).toThrow(
      MeshParseError,
    );
    expect(() => parseMeshPack(buildKmsh({ vertexUv0U: Number.NEGATIVE_INFINITY }))).toThrow(
      MeshParseError,
    );
  });

  it('Rust の kura-engine が生成した実 KMSH v1 バイナリ（sample "alpha"）を往復解釈できる', () => {
    // kura_engine::model::build_interactive_mesh_pack(&sample("alpha"), &INTERACTIVE_MODEL_LIMITS) の出力（528 B）
    const bytes = new Uint8Array([
      75, 77, 83, 72, 1, 0, 0, 0, 0, 0, 0, 0, 2, 0, 0, 0, 0, 0, 0, 0, 8, 0, 0, 0, 12, 0, 0, 0, 16,
      2, 0, 0, 192, 0, 0, 0, 4, 0, 0, 0, 224, 1, 0, 0, 6, 0, 0, 0, 205, 204, 76, 62, 205, 204, 204,
      62, 0, 0, 128, 63, 0, 0, 128, 63, 0, 0, 128, 63, 0, 0, 128, 63, 0, 0, 0, 63, 1, 0, 0, 0, 10,
      0, 0, 0, 255, 255, 255, 255, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0,
      0, 0, 80, 1, 0, 0, 4, 0, 0, 0, 248, 1, 0, 0, 6, 0, 0, 0, 0, 0, 128, 63, 0, 0, 0, 0, 0, 0, 0,
      0, 0, 0, 0, 63, 0, 0, 128, 63, 0, 0, 128, 63, 0, 0, 0, 63, 2, 0, 0, 0, 10, 0, 0, 0, 255, 255,
      255, 255, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 106, 65, 50,
      191, 106, 65, 50, 191, 106, 65, 50, 190, 0, 0, 0, 0, 0, 0, 128, 63, 0, 0, 0, 0, 0, 0, 0, 0, 0,
      0, 0, 0, 255, 255, 255, 51, 106, 65, 50, 63, 106, 65, 50, 191, 106, 65, 50, 190, 0, 0, 0, 0,
      0, 0, 128, 63, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 255, 255, 255, 51, 106, 65, 50, 63, 106,
      65, 50, 63, 106, 65, 50, 190, 0, 0, 0, 0, 0, 0, 128, 63, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0,
      255, 255, 255, 255, 106, 65, 50, 191, 106, 65, 50, 63, 106, 65, 50, 190, 0, 0, 0, 0, 0, 0,
      128, 63, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 255, 255, 255, 255, 106, 65, 178, 190, 106, 65,
      178, 190, 106, 65, 50, 62, 0, 0, 0, 0, 0, 0, 128, 63, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 255,
      255, 255, 255, 106, 65, 178, 62, 106, 65, 178, 190, 106, 65, 50, 62, 0, 0, 0, 0, 0, 0, 128,
      63, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 255, 255, 255, 255, 106, 65, 178, 62, 106, 65, 178,
      62, 106, 65, 50, 62, 0, 0, 0, 0, 0, 0, 128, 63, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 255, 255,
      255, 255, 106, 65, 178, 190, 106, 65, 178, 62, 106, 65, 50, 62, 0, 0, 0, 0, 0, 0, 128, 63, 0,
      0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 255, 255, 255, 255, 0, 0, 0, 0, 1, 0, 0, 0, 2, 0, 0, 0, 0, 0,
      0, 0, 2, 0, 0, 0, 3, 0, 0, 0, 0, 0, 0, 0, 1, 0, 0, 0, 2, 0, 0, 0, 0, 0, 0, 0, 2, 0, 0, 0, 3,
      0, 0, 0,
    ]);
    const pack = parseMeshPack(bytes.buffer);
    expect(pack.version).toBe(1);
    expect(pack.submeshes).toHaveLength(2);
    expect(pack.textures).toHaveLength(0);
    expect(pack.totalVertices).toBe(8);
    expect(pack.totalIndices).toBe(12);

    const mask = pack.submeshes[0]!;
    expect(mask.alphaMode).toBe(1);
    expect(mask.unlit).toBe(true);
    expect(mask.flatNormals).toBe(true);
    expect(Array.from(mask.vertexData.slice(32, 36))).toEqual([255, 255, 255, 51]);
    expect(Array.from(mask.vertexData.slice(72 + 32, 72 + 36))).toEqual([255, 255, 255, 255]);

    const blend = pack.submeshes[1]!;
    expect(blend.alphaMode).toBe(2);
    expect(blend.unlit).toBe(true);
    expect(blend.flatNormals).toBe(true);
    expect(blend.baseColorFactor[3]).toBeCloseTo(0.5);
  });
});
