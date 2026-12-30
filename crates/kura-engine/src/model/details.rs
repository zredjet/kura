//! 3D モデル（glb）の詳細検査と対話表示の上限（M29-3。OS 非依存・決定的）。
//!
//! - [`inspect_glb_details`] は JSON の塊だけからメッシュ・材質・アニメーション・拡張機能・対話表示の可否を返す
//!   （BIN の復号・テクスチャ展開は行わない）。
//! - [`INTERACTIVE_MODEL_LIMITS`] は `NFR-07`（メモリ 500 MiB 以内）向けに `ModelLimits::default()` より厳しく
//!   制限した値で、超過時は [`super::build_interactive_mesh_pack`] が `EngineError::Limit`（HTTP 413）を返す。

use serde::Serialize;

use super::ModelLimits;
use super::gltf::{self, Root};
use super::info::{self, info_of, triangle_count};
use crate::error::EngineError;
use crate::math;

/// 詳細リスト（メッシュ・材質・アニメーション）の最大件数。
pub const MAX_DETAIL_LIST: usize = 128;

/// 対話 3D ビューア（WebGL2 `KMSH` v1）の上限。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct InteractiveModelLimits {
    /// 入力 glb の最大バイト数。
    pub max_source_bytes: u64,
    /// 最大頂点数（シーンの実体ごと）。
    pub max_vertices: u64,
    /// 最大三角形数（シーンの実体ごと）。
    pub max_triangles: u64,
    /// 展開後テクスチャ 1 枚の長辺上限。
    pub max_texture_dim: u32,
    /// 展開後テクスチャ枚数上限。
    pub max_textures: u64,
    /// 展開後 RGBA8 テクスチャ合計バイト数上限。
    pub max_total_texture_bytes: u64,
    /// 出力 `KMSH` バイナリ総バイト数上限。
    pub max_payload_bytes: u64,
}

/// 対話表示の既定上限（`NFR-07` 500 MiB 予算内）。
pub const INTERACTIVE_MODEL_LIMITS: InteractiveModelLimits = InteractiveModelLimits {
    max_source_bytes: 64 << 20,
    max_vertices: 250_000,
    max_triangles: 300_000,
    max_texture_dim: 1024,
    max_textures: 32,
    max_total_texture_bytes: 32 << 20,
    max_payload_bytes: 40 << 20,
};

impl InteractiveModelLimits {
    /// `gltf::parse`・`scene::load_scene_inner` に渡す [`ModelLimits`] を組み立てる。
    pub fn to_model_limits(self) -> ModelLimits {
        let base = ModelLimits::default();
        ModelLimits {
            max_file_bytes: self.max_source_bytes.min(base.max_file_bytes),
            max_vertices: self.max_vertices.min(base.max_vertices),
            max_triangles: self.max_triangles.min(base.max_triangles),
            max_textures: self.max_textures.min(base.max_textures),
            max_texture_dim: self.max_texture_dim.min(base.max_texture_dim),
            ..base
        }
    }
}

/// メッシュの詳細（最大 [`MAX_DETAIL_LIST`] 件）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct MeshDetail {
    pub name: Option<String>,
    pub primitives: u32,
    pub vertices: u64,
    pub triangles: u64,
}

/// 材質の詳細（最大 [`MAX_DETAIL_LIST`] 件）。
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct MaterialDetail {
    pub name: Option<String>,
    pub base_color_factor: [f32; 4],
    pub metallic_factor: f32,
    pub roughness_factor: f32,
    pub emissive_factor: [f32; 3],
    pub alpha_mode: String,
    pub double_sided: bool,
    pub has_base_color_texture: bool,
    pub has_normal_texture: bool,
    pub has_metallic_roughness_texture: bool,
}

/// アニメーションの詳細（最大 [`MAX_DETAIL_LIST`] 件）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AnimationDetail {
    pub name: Option<String>,
    pub channels: u32,
    pub samplers: u32,
}

/// 3D モデル（glb）の詳細情報。
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ModelDetails {
    pub vertices: u64,
    pub triangles: u64,
    pub meshes: u32,
    pub primitives: u64,
    pub materials: u32,
    pub textures: u32,
    pub images: u32,
    pub nodes: u32,
    pub animations: u32,
    pub skins: u32,
    pub bounds_min: Option<[f32; 3]>,
    pub bounds_max: Option<[f32; 3]>,
    pub has_normals: bool,
    pub has_uvs: bool,
    pub has_vertex_colors: bool,
    pub mesh_list: Vec<MeshDetail>,
    pub meshes_truncated: bool,
    pub material_list: Vec<MaterialDetail>,
    pub materials_truncated: bool,
    pub animation_list: Vec<AnimationDetail>,
    pub animations_truncated: bool,
    pub extensions_used: Vec<String>,
    pub extensions_required: Vec<String>,
    pub unsupported: Vec<String>,
    pub interactive_eligible: bool,
    /// `interactive_eligible == false` の理由コード（`unsupported`・`source_too_large`・`too_many_vertices`・
    /// `too_many_triangles`・`too_many_textures`・`no_geometry`）。
    pub fallback_reason: Option<String>,
}

fn clamp01(x: f64) -> f32 {
    if x.is_nan() {
        0.0
    } else {
        math::min(math::max(x, 0.0), 1.0) as f32
    }
}

fn count_u32(n: usize) -> u32 {
    u32::try_from(n).unwrap_or(u32::MAX)
}

fn referenced_base_color_images(root: &Root) -> u64 {
    let mut imgs = std::collections::BTreeSet::new();
    for m in &root.materials {
        if let Some(ti) = m
            .pbr_metallic_roughness
            .as_ref()
            .and_then(|p| p.base_color_texture.as_ref())
            && let Some(tex) = root.textures.get(ti.index as usize)
            && let Some(img) = tex
                .extensions
                .webp
                .as_ref()
                .and_then(|w| w.source)
                .or(tex.source)
        {
            imgs.insert(img);
        }
    }
    imgs.len() as u64
}

fn evaluate_interactive(
    source_bytes: u64,
    info: &info::ModelInfo,
    used_images: u64,
    limits: &InteractiveModelLimits,
) -> (bool, Option<String>) {
    if !info.unsupported.is_empty() {
        return (false, Some("unsupported".into()));
    }
    if source_bytes > limits.max_source_bytes {
        return (false, Some("source_too_large".into()));
    }
    if info.triangles == 0 || info.vertices == 0 {
        return (false, Some("no_geometry".into()));
    }
    if info.vertices > limits.max_vertices {
        return (false, Some("too_many_vertices".into()));
    }
    if info.triangles > limits.max_triangles {
        return (false, Some("too_many_triangles".into()));
    }
    let geom_payload = (super::KMSH_HEADER_BYTES as u64)
        .saturating_add(
            info.vertices
                .saturating_mul(super::KMSH_VERTEX_BYTES as u64),
        )
        .saturating_add(info.triangles.saturating_mul(12));
    if geom_payload > limits.max_payload_bytes {
        return (false, Some("payload_too_large".into()));
    }
    if used_images > limits.max_textures {
        return (false, Some("too_many_textures".into()));
    }
    (true, None)
}

fn collect_attribute_flags(root: &Root) -> Result<(bool, bool, bool), EngineError> {
    let mut has_normals = false;
    let mut has_uvs = false;
    let mut has_vertex_colors = false;
    for inst in gltf::walk(root)? {
        let Some(mesh) = root
            .nodes
            .get(inst.node as usize)
            .and_then(|n| n.mesh)
            .and_then(|m| root.meshes.get(m as usize))
        else {
            continue;
        };
        for p in &mesh.primitives {
            if p.attributes.get("POSITION").is_none() {
                continue;
            }
            if p.attributes.get("NORMAL").is_some() {
                has_normals = true;
            }
            if p.attributes.get("TEXCOORD_0").is_some() {
                has_uvs = true;
            }
            if p.attributes.get("COLOR_0").is_some() {
                has_vertex_colors = true;
            }
            if has_normals && has_uvs && has_vertex_colors {
                return Ok((true, true, true));
            }
        }
    }
    Ok((has_normals, has_uvs, has_vertex_colors))
}

/// glb の JSON 塊から詳細情報（ジオメトリ統計・メッシュ/材質/アニメーション一覧・対話可否）を抽出する。
pub fn inspect_glb_details(
    bytes: &[u8],
    limits: &ModelLimits,
) -> Result<ModelDetails, EngineError> {
    inspect_glb_details_with_source_len(bytes, bytes.len() as u64, limits)
}

/// JSON 塊だけを読み込んだときに、元のファイルサイズ `source_len` を用いて詳細情報を抽出する。
pub fn inspect_glb_details_with_source_len(
    bytes: &[u8],
    source_len: u64,
    limits: &ModelLimits,
) -> Result<ModelDetails, EngineError> {
    let glb = gltf::parse(bytes, limits)?;
    let root = &glb.root;
    let info = info_of(root, limits)?;
    let (has_normals, has_uvs, has_vertex_colors) = collect_attribute_flags(root)?;

    let meshes_truncated = root.meshes.len() > MAX_DETAIL_LIST;
    let mut mesh_list = Vec::with_capacity(root.meshes.len().min(MAX_DETAIL_LIST));
    for m in root.meshes.iter().take(MAX_DETAIL_LIST) {
        let mut vertices = 0u64;
        let mut triangles = 0u64;
        for p in &m.primitives {
            let mode = p.mode.unwrap_or(4);
            let Some(pos) = p
                .attributes
                .get("POSITION")
                .and_then(|a| root.accessors.get(a as usize))
            else {
                continue;
            };
            vertices = vertices.saturating_add(pos.count);
            let n = p
                .indices
                .and_then(|i| root.accessors.get(i as usize))
                .map_or(pos.count, |a| a.count);
            triangles = triangles.saturating_add(triangle_count(mode, n));
        }
        mesh_list.push(MeshDetail {
            name: m.name.as_deref().map(str::to_string),
            primitives: count_u32(m.primitives.len()),
            vertices,
            triangles,
        });
    }

    let materials_truncated = root.materials.len() > MAX_DETAIL_LIST;
    let mut material_list = Vec::with_capacity(root.materials.len().min(MAX_DETAIL_LIST));
    for m in root.materials.iter().take(MAX_DETAIL_LIST) {
        let pbr = m.pbr_metallic_roughness.as_ref();
        let base_color_factor = pbr
            .and_then(|p| p.base_color_factor)
            .unwrap_or([1.0; 4])
            .map(clamp01);
        let metallic_factor = clamp01(pbr.and_then(|p| p.metallic_factor).unwrap_or(1.0));
        let roughness_factor = clamp01(pbr.and_then(|p| p.roughness_factor).unwrap_or(1.0));
        let emissive_factor = m.emissive_factor.unwrap_or([0.0; 3]).map(clamp01);
        let alpha_mode = match m.alpha_mode.as_deref() {
            Some("MASK") => "MASK",
            Some("BLEND") => "BLEND",
            _ => "OPAQUE",
        }
        .to_string();
        material_list.push(MaterialDetail {
            name: m.name.as_deref().map(str::to_string),
            base_color_factor,
            metallic_factor,
            roughness_factor,
            emissive_factor,
            alpha_mode,
            double_sided: m.double_sided,
            has_base_color_texture: pbr.and_then(|p| p.base_color_texture.as_ref()).is_some(),
            has_normal_texture: m.normal_texture,
            has_metallic_roughness_texture: pbr.is_some_and(|p| p.metallic_roughness_texture),
        });
    }

    let animations_truncated = root.animations.len() > MAX_DETAIL_LIST;
    let mut animation_list = Vec::with_capacity(root.animations.len().min(MAX_DETAIL_LIST));
    for a in root.animations.iter().take(MAX_DETAIL_LIST) {
        animation_list.push(AnimationDetail {
            name: a.name.clone(),
            channels: a.channels,
            samplers: a.samplers,
        });
    }

    let (bounds_min, bounds_max) = match info.bounds {
        Some(b) => {
            let lo = [b.min[0] as f32, b.min[1] as f32, b.min[2] as f32];
            let hi = [b.max[0] as f32, b.max[1] as f32, b.max[2] as f32];
            if lo.iter().all(|c| c.is_finite()) && hi.iter().all(|c| c.is_finite()) {
                (Some(lo), Some(hi))
            } else {
                (None, None)
            }
        }
        None => (None, None),
    };
    let (interactive_eligible, fallback_reason) = evaluate_interactive(
        source_len,
        &info,
        referenced_base_color_images(root),
        &INTERACTIVE_MODEL_LIMITS,
    );

    Ok(ModelDetails {
        vertices: info.vertices,
        triangles: info.triangles,
        meshes: info.meshes,
        primitives: info.parts,
        materials: info.materials,
        textures: info.textures,
        images: info.images,
        nodes: info.nodes,
        animations: info.animations,
        skins: info.skins,
        bounds_min,
        bounds_max,
        has_normals,
        has_uvs,
        has_vertex_colors,
        mesh_list,
        meshes_truncated,
        material_list,
        materials_truncated,
        animation_list,
        animations_truncated,
        extensions_used: info.extensions_used,
        extensions_required: info.extensions_required,
        unsupported: info.unsupported,
        interactive_eligible,
        fallback_reason,
    })
}
