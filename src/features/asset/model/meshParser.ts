/**
 * `KMSH` v1 バイナリメッシュパックの純粋 TS パーサ（M29-3）。
 * Rust 側の正本: `crates/kura-engine/src/model/mesh_pack.rs`。
 */

export const KMSH_MAGIC = 'KMSH';
export const KMSH_VERSION = 1;
export const KMSH_HEADER_BYTES = 32;
export const KMSH_SUBMESH_BYTES = 80;
export const KMSH_TEXTURE_BYTES = 16;
export const KMSH_VERTEX_FLOATS = 8;
export const KMSH_VERTEX_BYTES = 36;

export const KMSH_FLAG_DOUBLE_SIDED = 1;
export const KMSH_FLAG_UNLIT = 2;
export const KMSH_FLAG_NEAREST = 4;
export const KMSH_FLAG_FLAT_NORMALS = 8;

export type AlphaModeCode = 0 | 1 | 2;
export type WrapModeCode = 0 | 1 | 2;

export interface ParsedSubmesh {
  /** 36 bytes/頂点のインターリーブ生バイト列（pos3 + normal3 + uv2 + color4 u8）。 */
  vertexData: Uint8Array;
  vertexCount: number;
  indices: Uint32Array;
  indexCount: number;
  baseColorFactor: [number, number, number, number];
  metallicFactor: number;
  roughnessFactor: number;
  alphaCutoff: number;
  alphaMode: AlphaModeCode;
  doubleSided: boolean;
  unlit: boolean;
  nearestFilter: boolean;
  flatNormals: boolean;
  textureIndex: number;
  wrapS: WrapModeCode;
  wrapT: WrapModeCode;
  emissiveFactor: [number, number, number];
  /** 頂点重心（半透明サブメッシュの奥から手前ソート用）。 */
  center: [number, number, number];
}

export interface ParsedTexture {
  width: number;
  height: number;
  pixels: Uint8Array;
}

export interface ParsedMeshPack {
  version: number;
  submeshes: ParsedSubmesh[];
  textures: ParsedTexture[];
  totalVertices: number;
  totalIndices: number;
}

export class MeshParseError extends Error {
  constructor(message: string) {
    super(message);
    this.name = 'MeshParseError';
  }
}

function assertRange(totalLen: number, offset: number, length: number, label: string): void {
  if (
    !Number.isSafeInteger(offset) ||
    !Number.isSafeInteger(length) ||
    offset < 0 ||
    length < 0 ||
    offset + length > totalLen
  ) {
    throw new MeshParseError(`${label} がバッファ範囲外です（${offset}+${length} > ${totalLen}）`);
  }
}

function assertAligned4(offset: number, label: string): void {
  if ((offset & 3) !== 0) {
    throw new MeshParseError(`${label} が 4 バイト整列されていません（${offset}）`);
  }
}

function toAlphaMode(raw: number): AlphaModeCode {
  if (raw === 0 || raw === 1 || raw === 2) return raw;
  throw new MeshParseError(`不正な alphaMode です（${raw}）`);
}

function toWrapMode(raw: number): WrapModeCode {
  if (raw === 0 || raw === 1 || raw === 2) return raw;
  return 0;
}

/** `KMSH` v1 バイナリを厳密に検証・解釈して型付き配列ビューを返す。 */
export function parseMeshPack(buffer: ArrayBuffer): ParsedMeshPack {
  const totalLen = buffer.byteLength;
  if (totalLen < KMSH_HEADER_BYTES) {
    throw new MeshParseError(`KMSH ヘッダが短すぎます（${totalLen} bytes）`);
  }
  const view = new DataView(buffer);
  const magic =
    String.fromCharCode(view.getUint8(0)) +
    String.fromCharCode(view.getUint8(1)) +
    String.fromCharCode(view.getUint8(2)) +
    String.fromCharCode(view.getUint8(3));
  if (magic !== KMSH_MAGIC) {
    throw new MeshParseError(`KMSH マジックが不正です（${magic}）`);
  }
  const version = view.getUint32(4, true);
  if (version !== KMSH_VERSION) {
    throw new MeshParseError(`未対応の KMSH バージョンです（${version}）`);
  }
  const submeshCount = view.getUint32(12, true);
  const textureCount = view.getUint32(16, true);
  const totalVertices = view.getUint32(20, true);
  const totalIndices = view.getUint32(24, true);
  const declaredBytes = view.getUint32(28, true);
  if (declaredBytes !== totalLen) {
    throw new MeshParseError(
      `KMSH 総バイト長が一致しません（declared=${declaredBytes}, actual=${totalLen}）`,
    );
  }

  const submeshTableOffset = KMSH_HEADER_BYTES;
  const submeshTableBytes = submeshCount * KMSH_SUBMESH_BYTES;
  assertRange(totalLen, submeshTableOffset, submeshTableBytes, 'サブメッシュ表');

  const textureTableOffset = submeshTableOffset + submeshTableBytes;
  const textureTableBytes = textureCount * KMSH_TEXTURE_BYTES;
  assertRange(totalLen, textureTableOffset, textureTableBytes, 'テクスチャ表');

  const dataStart = textureTableOffset + textureTableBytes;

  // Texture table
  const textures: ParsedTexture[] = [];
  for (let i = 0; i < textureCount; i += 1) {
    const base = textureTableOffset + i * KMSH_TEXTURE_BYTES;
    const width = view.getUint32(base, true);
    const height = view.getUint32(base + 4, true);
    const dataOffset = view.getUint32(base + 8, true);
    const dataLength = view.getUint32(base + 12, true);
    if (width === 0 || height === 0) {
      throw new MeshParseError(`テクスチャ ${i} の寸法が不正です（${width}x${height}）`);
    }
    const expectedLen = width * height * 4;
    if (!Number.isSafeInteger(expectedLen) || dataLength !== expectedLen) {
      throw new MeshParseError(
        `テクスチャ ${i} のデータ長が不正です（expected=${expectedLen}, actual=${dataLength}）`,
      );
    }
    assertAligned4(dataOffset, `テクスチャ ${i} オフセット`);
    if (dataOffset < dataStart) {
      throw new MeshParseError(`テクスチャ ${i} がテーブル領域に重なっています`);
    }
    assertRange(totalLen, dataOffset, dataLength, `テクスチャ ${i} データ`);
    textures.push({
      width,
      height,
      pixels: new Uint8Array(buffer, dataOffset, dataLength),
    });
  }

  // Submesh table
  const submeshes: ParsedSubmesh[] = [];
  let sumVertices = 0;
  let sumIndices = 0;
  for (let i = 0; i < submeshCount; i += 1) {
    const base = submeshTableOffset + i * KMSH_SUBMESH_BYTES;
    const vertexOffset = view.getUint32(base, true);
    const vertexCount = view.getUint32(base + 4, true);
    const indexOffset = view.getUint32(base + 8, true);
    const indexCount = view.getUint32(base + 12, true);

    assertAligned4(vertexOffset, `サブメッシュ ${i} 頂点オフセット`);
    assertAligned4(indexOffset, `サブメッシュ ${i} 索引オフセット`);
    if (vertexOffset < dataStart || indexOffset < dataStart) {
      throw new MeshParseError(`サブメッシュ ${i} がテーブル領域に重なっています`);
    }
    if (indexCount % 3 !== 0) {
      throw new MeshParseError(
        `サブメッシュ ${i} の索引数が 3 の倍数ではありません（${indexCount}）`,
      );
    }
    const vertexBytes = vertexCount * KMSH_VERTEX_BYTES;
    const indexBytes = indexCount * 4;
    assertRange(totalLen, vertexOffset, vertexBytes, `サブメッシュ ${i} 頂点データ`);
    assertRange(totalLen, indexOffset, indexBytes, `サブメッシュ ${i} 索引データ`);

    const vertexData = new Uint8Array(buffer, vertexOffset, vertexBytes);
    const indices = new Uint32Array(buffer, indexOffset, indexCount);
    for (let k = 0; k < indexCount; k += 1) {
      const idx = indices[k] ?? 0;
      if (idx >= vertexCount) {
        throw new MeshParseError(
          `サブメッシュ ${i} の索引 ${k} が頂点数を超えています（${idx} >= ${vertexCount}）`,
        );
      }
    }

    const baseColorFactor: [number, number, number, number] = [
      view.getFloat32(base + 16, true),
      view.getFloat32(base + 20, true),
      view.getFloat32(base + 24, true),
      view.getFloat32(base + 28, true),
    ];
    const metallicFactor = view.getFloat32(base + 32, true);
    const roughnessFactor = view.getFloat32(base + 36, true);
    const alphaCutoff = view.getFloat32(base + 40, true);
    const alphaMode = toAlphaMode(view.getUint32(base + 44, true));
    const flags = view.getUint32(base + 48, true);
    const textureIndex = view.getInt32(base + 52, true);
    if (textureIndex < -1 || textureIndex >= textureCount) {
      throw new MeshParseError(`サブメッシュ ${i} の textureIndex が範囲外です（${textureIndex}）`);
    }
    const wrapS = toWrapMode(view.getUint32(base + 56, true));
    const wrapT = toWrapMode(view.getUint32(base + 60, true));
    const emissiveFactor: [number, number, number] = [
      view.getFloat32(base + 64, true),
      view.getFloat32(base + 68, true),
      view.getFloat32(base + 72, true),
    ];

    let cx = 0;
    let cy = 0;
    let cz = 0;
    for (let v = 0; v < vertexCount; v += 1) {
      const vOff = vertexOffset + v * KMSH_VERTEX_BYTES;
      const px = view.getFloat32(vOff, true);
      const py = view.getFloat32(vOff + 4, true);
      const pz = view.getFloat32(vOff + 8, true);
      const nx = view.getFloat32(vOff + 12, true);
      const ny = view.getFloat32(vOff + 16, true);
      const nz = view.getFloat32(vOff + 20, true);
      const u = view.getFloat32(vOff + 24, true);
      const vCoord = view.getFloat32(vOff + 28, true);
      if (
        !Number.isFinite(px) ||
        !Number.isFinite(py) ||
        !Number.isFinite(pz) ||
        !Number.isFinite(nx) ||
        !Number.isFinite(ny) ||
        !Number.isFinite(nz) ||
        !Number.isFinite(u) ||
        !Number.isFinite(vCoord)
      ) {
        throw new MeshParseError(`サブメッシュ ${i} の頂点 ${v} に非有限値が含まれています`);
      }
      cx += px;
      cy += py;
      cz += pz;
    }
    if (vertexCount > 0) {
      cx /= vertexCount;
      cy /= vertexCount;
      cz /= vertexCount;
    }

    sumVertices += vertexCount;
    sumIndices += indexCount;
    submeshes.push({
      vertexData,
      vertexCount,
      indices,
      indexCount,
      baseColorFactor,
      metallicFactor,
      roughnessFactor,
      alphaCutoff,
      alphaMode,
      doubleSided: (flags & KMSH_FLAG_DOUBLE_SIDED) !== 0,
      unlit: (flags & KMSH_FLAG_UNLIT) !== 0,
      nearestFilter: (flags & KMSH_FLAG_NEAREST) !== 0,
      flatNormals: (flags & KMSH_FLAG_FLAT_NORMALS) !== 0,
      textureIndex,
      wrapS,
      wrapT,
      emissiveFactor,
      center: [cx, cy, cz],
    });
  }

  if (sumVertices !== totalVertices || sumIndices !== totalIndices) {
    throw new MeshParseError(
      `KMSH 合計件数が一致しません（verts ${sumVertices}!=${totalVertices}, indices ${sumIndices}!=${totalIndices}）`,
    );
  }

  return {
    version,
    submeshes,
    textures,
    totalVertices,
    totalIndices,
  };
}
