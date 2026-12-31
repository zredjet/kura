//! 対話 3D ビューア向けバイナリメッシュパック（`KMSH` v1。OS 非依存・決定的・4 バイト整列 LE）。
//!
//! フォーマット（すべてリトルエンディアン、全セクション 4 バイト整列）:
//! - Header（32 bytes）:
//!   - `[0..4]` magic: `"KMSH"`
//!   - `[4..8]` version: `u32` = `1`
//!   - `[8..12]` flags: `u32` = `0`
//!   - `[12..16]` submeshCount: `u32`
//!   - `[16..20]` textureCount: `u32`
//!   - `[20..24]` totalVertices: `u32`
//!   - `[24..28]` totalIndices: `u32`
//!   - `[28..32]` totalBytes: `u32`（`bytes.len()` と一致）
//! - Submesh Table（`submeshCount * 80` bytes）:
//!   - `[0..4]` vertexOffset: `u32`
//!   - `[4..8]` vertexCount: `u32`
//!   - `[8..12]` indexOffset: `u32`
//!   - `[12..16]` indexCount: `u32`（3 の倍数）
//!   - `[16..32]` baseColorFactor: `[f32; 4]`
//!   - `[32..36]` metallicFactor: `f32`
//!   - `[36..40]` roughnessFactor: `f32`
//!   - `[40..44]` alphaCutoff: `f32`
//!   - `[44..48]` alphaMode: `u32`（0=OPAQUE, 1=MASK, 2=BLEND）
//!   - `[48..52]` flags: `u32`（bit0=doubleSided, bit1=unlit, bit2=nearestFilter, bit3=flatNormals）
//!   - `[52..56]` textureIndex: `i32`（なしは -1）
//!   - `[56..60]` wrapS: `u32`（0=Repeat, 1=Clamp, 2=Mirror）
//!   - `[60..64]` wrapT: `u32`（0=Repeat, 1=Clamp, 2=Mirror）
//!   - `[64..76]` emissiveFactor: `[f32; 3]`
//!   - `[76..80]` reserved: `u32` = `0`
//! - Texture Table（`textureCount * 16` bytes）:
//!   - `[0..4]` width: `u32`
//!   - `[4..8]` height: `u32`
//!   - `[8..12]` dataOffset: `u32`
//!   - `[12..16]` dataLength: `u32`（`width * height * 4` と一致）
//! - Vertex Buffers: 各サブメッシュのインターリーブ 36 bytes/頂点
//!   - `[0..12]` `pos: [f32; 3]`
//!   - `[12..24]` `normal: [f32; 3]`
//!   - `[24..32]` `uv: [f32; 2]`
//!   - `[32..36]` `color: [u8; 4]`（正規化線形 RGBA8、未指定時は `[255, 255, 255, 255]`）
//! - Index Buffers: 各サブメッシュのローカル `u32` 三角形インデックス
//! - Texture Buffers: 各テクスチャの生 RGBA8 画素（sRGB ストレート。`blob:` / `data:` を一切使わない）

use super::details::InteractiveModelLimits;
use super::info::read_info;
use super::scene::{AlphaMode, Scene, Wrap, load_scene_inner};
use crate::error::EngineError;
use crate::math;
use crate::monitor::{Monitor, NoMonitor};

pub const KMSH_MAGIC: &[u8; 4] = b"KMSH";
pub const KMSH_VERSION: u32 = 1;
pub const KMSH_HEADER_BYTES: usize = 32;
pub const KMSH_SUBMESH_BYTES: usize = 80;
pub const KMSH_TEXTURE_BYTES: usize = 16;
pub const KMSH_VERTEX_FLOATS: usize = 8;
pub const KMSH_VERTEX_BYTES: usize = 36;

pub const KMSH_FLAG_DOUBLE_SIDED: u32 = 1;
pub const KMSH_FLAG_UNLIT: u32 = 2;
pub const KMSH_FLAG_NEAREST: u32 = 4;
pub const KMSH_FLAG_FLAT_NORMALS: u32 = 8;

fn wrap_code(w: Wrap) -> u32 {
    match w {
        Wrap::Repeat => 0,
        Wrap::Clamp => 1,
        Wrap::Mirror => 2,
    }
}

fn norm3_or_up(v: [f64; 3]) -> [f32; 3] {
    let len = (v[0] * v[0] + v[1] * v[1] + v[2] * v[2]).sqrt();
    if len > 0.0 && len.is_finite() {
        [
            (v[0] / len) as f32,
            (v[1] / len) as f32,
            (v[2] / len) as f32,
        ]
    } else {
        [0.0, 1.0, 0.0]
    }
}

fn quantize_color(c: [f32; 4]) -> [u8; 4] {
    let q = |v: f32| {
        if v.is_nan() {
            0
        } else {
            (math::min32(math::max32(v, 0.0), 1.0) * 255.0 + 0.5) as u8
        }
    };
    [q(c[0]), q(c[1]), q(c[2]), q(c[3])]
}

struct PackedVertex {
    pos: [f32; 3],
    normal: [f32; 3],
    uv: [f32; 2],
    color: [u8; 4],
}

struct PackedSubmesh {
    vertices: Vec<PackedVertex>,
    indices: Vec<u32>,
    material: u32,
    flat_normals: bool,
}

/// 対話表示向け `KMSH` v1 バイナリパックを生成する（キャンセル監視なし）。
pub fn build_interactive_mesh_pack(
    bytes: &[u8],
    limits: &InteractiveModelLimits,
) -> Result<Vec<u8>, EngineError> {
    build_interactive_mesh_pack_monitored(bytes, limits, &NoMonitor)
}

/// 対話表示向け `KMSH` v1 バイナリパックを生成する（キャンセル監視あり）。
/// 上限超過時は `EngineError::Limit` を返す（サーバー側で HTTP 413 へコピーする）。
pub fn build_interactive_mesh_pack_monitored(
    bytes: &[u8],
    limits: &InteractiveModelLimits,
    mon: &dyn Monitor,
) -> Result<Vec<u8>, EngineError> {
    if bytes.len() as u64 > limits.max_source_bytes {
        return Err(EngineError::Limit(format!(
            "対話表示の glb が大きすぎます（{} バイト）",
            bytes.len()
        )));
    }
    let model_limits = limits.to_model_limits();
    let info = read_info(bytes, &model_limits)?;
    if !info.unsupported.is_empty() {
        return Err(EngineError::Unsupported(format!(
            "描けない 3D モデルです（{}）",
            info.unsupported.join("・")
        )));
    }
    if info.vertices > limits.max_vertices {
        return Err(EngineError::Limit(format!(
            "頂点が多すぎます（{}）",
            info.vertices
        )));
    }
    if info.triangles > limits.max_triangles {
        return Err(EngineError::Limit(format!(
            "三角形が多すぎます（{}）",
            info.triangles
        )));
    }
    if info.triangles == 0 || info.vertices == 0 {
        return Err(EngineError::Unsupported("描ける三角形がありません".into()));
    }

    let scene = load_scene_inner(
        bytes,
        &model_limits,
        Some(limits.max_total_texture_bytes),
        mon,
    )?;
    if scene.triangles.is_empty() {
        return Err(EngineError::Unsupported("描ける三角形がありません".into()));
    }

    let Scene {
        positions,
        normals,
        uvs,
        colors,
        triangles,
        parts,
        materials,
        textures,
        ..
    } = scene;

    // 3 頂点すべてが有限座標の三角形だけでバウンディングボックス中心・半径を求める（raster.rs と一致）
    let tri_finite = |tri: &[u32; 3]| {
        tri.iter().all(|&vi| {
            let p = positions[vi as usize];
            p[0].is_finite() && p[1].is_finite() && p[2].is_finite()
        })
    };
    let (mut lo, mut hi) = ([f64::INFINITY; 3], [f64::NEG_INFINITY; 3]);
    let mut any_finite = false;
    for tri in &triangles {
        if !tri_finite(&tri.v) {
            continue;
        }
        any_finite = true;
        for &vi in &tri.v {
            let p = positions[vi as usize];
            for k in 0..3 {
                let c = f64::from(p[k]);
                lo[k] = math::min(lo[k], c);
                hi[k] = math::max(hi[k], c);
            }
        }
    }
    if !any_finite {
        return Err(EngineError::Unsupported("描ける三角形がありません".into()));
    }
    let center = [
        (lo[0] + hi[0]) * 0.5,
        (lo[1] + hi[1]) * 0.5,
        (lo[2] + hi[2]) * 0.5,
    ];
    let mut max_r2 = 0.0f64;
    for tri in &triangles {
        if !tri_finite(&tri.v) {
            continue;
        }
        for &vi in &tri.v {
            let p = positions[vi as usize];
            let dx = f64::from(p[0]) - center[0];
            let dy = f64::from(p[1]) - center[1];
            let dz = f64::from(p[2]) - center[2];
            let r2 = dx * dx + dy * dy + dz * dz;
            if r2.is_finite() {
                max_r2 = math::max(max_r2, r2);
            }
        }
    }
    let radius = max_r2.sqrt();
    let inv_scale = if radius > 0.0 && radius.is_finite() {
        1.0 / radius
    } else {
        1.0
    };

    // パートごとに三角形を集め、ローカル頂点インデックスへ詰め直す
    let mut part_tris: Vec<Vec<[u32; 3]>> = Vec::new();
    part_tris
        .try_reserve_exact(parts.len())
        .map_err(|_| EngineError::Limit("サブメッシュを確保できません".into()))?;
    part_tris.resize_with(parts.len(), Vec::new);
    for tri in &triangles {
        if !tri_finite(&tri.v) {
            continue;
        }
        if let Some(bucket) = part_tris.get_mut(tri.part as usize) {
            bucket.push(tri.v);
        }
    }
    drop(triangles);

    let mut submeshes: Vec<PackedSubmesh> = Vec::new();
    let mut remap: Vec<u32> = crate::codec::try_vec(positions.len(), u32::MAX)?;
    let mut total_vertices = 0u64;
    let mut total_indices = 0u64;

    for (part_idx, tris) in part_tris.into_iter().enumerate() {
        if mon.canceled() {
            return Err(EngineError::Canceled);
        }
        if tris.is_empty() {
            continue;
        }
        let part = parts[part_idx];
        let mat = materials
            .get(part.material as usize)
            .copied()
            .unwrap_or_default();
        let uv_xform = mat.texture.and_then(|t| t.transform);
        let flat_normals = !part.normals || normals.is_empty();

        let mut local_verts: Vec<PackedVertex> = Vec::new();
        let mut local_indices: Vec<u32> = Vec::new();
        local_indices
            .try_reserve_exact(tris.len().saturating_mul(3))
            .map_err(|_| EngineError::Limit("索引を確保できません".into()))?;
        let mut used_globals: Vec<u32> = Vec::new();

        for raw_tri in tris {
            let tri = if part.flip {
                [raw_tri[0], raw_tri[2], raw_tri[1]]
            } else {
                raw_tri
            };
            for g in tri {
                let gi = g as usize;
                let li = if remap[gi] != u32::MAX {
                    remap[gi]
                } else {
                    let next = u32::try_from(local_verts.len())
                        .map_err(|_| EngineError::Limit("頂点が多すぎます".into()))?;
                    let p = positions[gi];
                    let pos = [
                        ((f64::from(p[0]) - center[0]) * inv_scale) as f32,
                        ((f64::from(p[1]) - center[1]) * inv_scale) as f32,
                        ((f64::from(p[2]) - center[2]) * inv_scale) as f32,
                    ];
                    let normal = if !flat_normals {
                        let nn = normals[gi];
                        norm3_or_up([f64::from(nn[0]), f64::from(nn[1]), f64::from(nn[2])])
                    } else {
                        [0.0, 1.0, 0.0]
                    };
                    let mut uv = if !uvs.is_empty() {
                        let u = uvs[gi];
                        [u[0], u[1]]
                    } else {
                        [0.0, 0.0]
                    };
                    if let Some(m) = uv_xform {
                        uv = [
                            m[0] * uv[0] + m[2] * uv[1] + m[4],
                            m[1] * uv[0] + m[3] * uv[1] + m[5],
                        ];
                    }
                    // uv_xform 適用後に非有限値を必ずサニタイズする
                    uv = [
                        if uv[0].is_finite() { uv[0] } else { 0.0 },
                        if uv[1].is_finite() { uv[1] } else { 0.0 },
                    ];
                    let color = if part.colors && !colors.is_empty() {
                        quantize_color(colors[gi])
                    } else {
                        [255, 255, 255, 255]
                    };
                    local_verts.push(PackedVertex {
                        pos,
                        normal,
                        uv,
                        color,
                    });
                    remap[gi] = next;
                    used_globals.push(g);
                    next
                };
                local_indices.push(li);
            }
        }
        for g in used_globals {
            remap[g as usize] = u32::MAX;
        }
        if local_indices.is_empty() || local_verts.is_empty() {
            continue;
        }

        total_vertices = total_vertices.saturating_add(local_verts.len() as u64);
        total_indices = total_indices.saturating_add(local_indices.len() as u64);
        submeshes.push(PackedSubmesh {
            vertices: local_verts,
            indices: local_indices,
            material: part.material,
            flat_normals,
        });
    }

    // 出力バッファ確保前に不要な元ジオメトリを即解放してピークメモリを抑える
    drop(remap);
    drop(positions);
    drop(normals);
    drop(uvs);
    drop(colors);
    drop(parts);

    if submeshes.is_empty() {
        return Err(EngineError::Unsupported("描ける三角形がありません".into()));
    }

    let submesh_table_bytes = (submeshes.len() as u64).saturating_mul(KMSH_SUBMESH_BYTES as u64);
    let texture_table_bytes = (textures.len() as u64).saturating_mul(KMSH_TEXTURE_BYTES as u64);
    let vertex_bytes = total_vertices.saturating_mul(KMSH_VERTEX_BYTES as u64);
    let index_bytes = total_indices.saturating_mul(4);
    let texture_bytes: u64 = textures
        .iter()
        .map(|t| t.rgba.len() as u64)
        .fold(0u64, u64::saturating_add);
    if texture_bytes > limits.max_total_texture_bytes {
        return Err(EngineError::Limit(format!(
            "テクスチャの総容量が大きすぎます（{texture_bytes} バイト）"
        )));
    }
    let total_bytes = (KMSH_HEADER_BYTES as u64)
        .saturating_add(submesh_table_bytes)
        .saturating_add(texture_table_bytes)
        .saturating_add(vertex_bytes)
        .saturating_add(index_bytes)
        .saturating_add(texture_bytes);
    if total_bytes > limits.max_payload_bytes {
        return Err(EngineError::Limit(format!(
            "対話表示パックが大きすぎます（{total_bytes} バイト）"
        )));
    }
    let total_bytes_u32 = u32::try_from(total_bytes)
        .map_err(|_| EngineError::Limit("対話表示パックが大きすぎます".into()))?;
    let total_bytes_usize = usize::try_from(total_bytes)
        .map_err(|_| EngineError::Limit("対話表示パックが大きすぎます".into()))?;
    let submesh_count_u32 = u32::try_from(submeshes.len())
        .map_err(|_| EngineError::Limit("サブメッシュが多すぎます".into()))?;
    let texture_count_u32 = u32::try_from(textures.len())
        .map_err(|_| EngineError::Limit("テクスチャが多すぎます".into()))?;
    let total_vertices_u32 =
        u32::try_from(total_vertices).map_err(|_| EngineError::Limit("頂点が多すぎます".into()))?;
    let total_indices_u32 =
        u32::try_from(total_indices).map_err(|_| EngineError::Limit("索引が多すぎます".into()))?;

    let mut out = Vec::new();
    out.try_reserve_exact(total_bytes_usize)
        .map_err(|_| EngineError::Limit("対話表示パックを確保できません".into()))?;

    // Header
    out.extend_from_slice(KMSH_MAGIC);
    out.extend_from_slice(&KMSH_VERSION.to_le_bytes());
    out.extend_from_slice(&0u32.to_le_bytes());
    out.extend_from_slice(&submesh_count_u32.to_le_bytes());
    out.extend_from_slice(&texture_count_u32.to_le_bytes());
    out.extend_from_slice(&total_vertices_u32.to_le_bytes());
    out.extend_from_slice(&total_indices_u32.to_le_bytes());
    out.extend_from_slice(&total_bytes_u32.to_le_bytes());

    let mut cursor = (KMSH_HEADER_BYTES as u64 + submesh_table_bytes + texture_table_bytes) as u32;

    let mut vertex_offsets = Vec::with_capacity(submeshes.len());
    for sm in &submeshes {
        vertex_offsets.push(cursor);
        cursor += (sm.vertices.len() * KMSH_VERTEX_BYTES) as u32;
    }
    let mut index_offsets = Vec::with_capacity(submeshes.len());
    for sm in &submeshes {
        index_offsets.push(cursor);
        cursor += (sm.indices.len() * 4) as u32;
    }
    let mut texture_offsets = Vec::with_capacity(textures.len());
    for tex in &textures {
        texture_offsets.push(cursor);
        cursor += tex.rgba.len() as u32;
    }
    debug_assert_eq!(cursor, total_bytes_u32);

    // Submesh Table
    for (i, sm) in submeshes.iter().enumerate() {
        let mat = materials
            .get(sm.material as usize)
            .copied()
            .unwrap_or_default();
        let (alpha_mode, alpha_cutoff) = match mat.alpha {
            AlphaMode::Opaque => (0u32, 0.5f32),
            AlphaMode::Mask(c) => (1u32, c),
            AlphaMode::Blend => (2u32, 0.5f32),
        };
        let mut flags = 0u32;
        if mat.double_sided {
            flags |= KMSH_FLAG_DOUBLE_SIDED;
        }
        if mat.unlit {
            flags |= KMSH_FLAG_UNLIT;
        }
        if sm.flat_normals {
            flags |= KMSH_FLAG_FLAT_NORMALS;
        }
        let (texture_index, wrap_s, wrap_t) = match mat.texture {
            Some(tr) => {
                if tr.nearest {
                    flags |= KMSH_FLAG_NEAREST;
                }
                (
                    i32::try_from(tr.texture).unwrap_or(-1),
                    wrap_code(tr.wrap[0]),
                    wrap_code(tr.wrap[1]),
                )
            }
            None => (-1i32, 0u32, 0u32),
        };
        out.extend_from_slice(&vertex_offsets[i].to_le_bytes());
        out.extend_from_slice(&(sm.vertices.len() as u32).to_le_bytes());
        out.extend_from_slice(&index_offsets[i].to_le_bytes());
        out.extend_from_slice(&(sm.indices.len() as u32).to_le_bytes());
        for c in mat.base {
            out.extend_from_slice(&c.to_le_bytes());
        }
        out.extend_from_slice(&mat.metallic_factor.to_le_bytes());
        out.extend_from_slice(&mat.roughness_factor.to_le_bytes());
        out.extend_from_slice(&alpha_cutoff.to_le_bytes());
        out.extend_from_slice(&alpha_mode.to_le_bytes());
        out.extend_from_slice(&flags.to_le_bytes());
        out.extend_from_slice(&texture_index.to_le_bytes());
        out.extend_from_slice(&wrap_s.to_le_bytes());
        out.extend_from_slice(&wrap_t.to_le_bytes());
        for e in mat.emissive {
            out.extend_from_slice(&e.to_le_bytes());
        }
        out.extend_from_slice(&0u32.to_le_bytes());
    }

    // Texture Table
    for (i, tex) in textures.iter().enumerate() {
        out.extend_from_slice(&tex.w.to_le_bytes());
        out.extend_from_slice(&tex.h.to_le_bytes());
        out.extend_from_slice(&texture_offsets[i].to_le_bytes());
        out.extend_from_slice(&(tex.rgba.len() as u32).to_le_bytes());
    }

    // Vertex Data (36 bytes/vertex: pos3 + normal3 + uv2 + color4 u8)
    for sm in &submeshes {
        for v in &sm.vertices {
            for f in v.pos {
                out.extend_from_slice(&f.to_le_bytes());
            }
            for f in v.normal {
                out.extend_from_slice(&f.to_le_bytes());
            }
            for f in v.uv {
                out.extend_from_slice(&f.to_le_bytes());
            }
            out.extend_from_slice(&v.color);
        }
    }

    // Index Data
    for sm in &submeshes {
        for idx in &sm.indices {
            out.extend_from_slice(&idx.to_le_bytes());
        }
    }

    // Texture Data
    for tex in &textures {
        out.extend_from_slice(&tex.rgba);
    }

    debug_assert_eq!(out.len(), total_bytes_usize);
    Ok(out)
}
