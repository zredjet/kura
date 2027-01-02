//! 3D モデル（`.glb`）の対話表示（`KMSH` v1）・ソフトウェア回転描画（Option A）・詳細検査（M29-3）。
//!
//! - `/model/{hash}/mesh`：[`serve_mesh`] が `INTERACTIVE_MODEL_LIMITS` と `MemoryBudget` のもとで
//!   `KMSH` v1 バイナリパックを生成する。上限超過時は `ModelServeError::TooLarge`（HTTP 413）。
//! - `/model/{hash}/orbit`：[`serve_orbit`] が `ViewDir::Orbit` で任意の `(yaw, pitch, w)` を
//!   決定的にソフトウェア描画し PNG にして返す（Option A フォールバック）。
//! - `item_model_details_get`：[`inspect_details`] が JSON チャンクだけからメッシュ・材質・アニメーション・
//!   拡張機能・対話可否をオンデマンドで返す（DB マイグレーション不要）。

use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::path::Path;
use std::sync::Arc;

use kura_engine::budget::{Class, Lease, MemoryBudget};
use kura_engine::codec::Encoder;
use kura_engine::codec::png::PngCodec;
/// 3D モデルの詳細型（`src-tauri` は `kura-engine` を直接引かずここから使う）。
pub use kura_engine::model::{AnimationDetail, MaterialDetail, MeshDetail, ModelDetails};

use kura_engine::EngineError;
use kura_engine::model::{
    INTERACTIVE_MODEL_LIMITS, KMSH_HEADER_BYTES, KMSH_VERTEX_BYTES, ModelLimits, RenderOptions,
    ViewDir, build_interactive_mesh_pack_monitored, estimate_glb_json_heap,
    inspect_glb_details_with_source_len, load_scene, read_info, render,
};

use crate::edit::EngineServices;
use crate::library::Layout;
use crate::serve::{ModelSource, model_source};

/// glb の見出し（12 バイト）と最初のチャンクの見出し（8 バイト）。
const GLB_HEAD: usize = 20;
/// glb の JSON のチャンクの種類（"JSON"）。
const CHUNK_JSON: u32 = 0x4E4F_534A;

/// `KMSH` バイナリパックの形式版（HTTP ヘッダ `X-Kura-Mesh-Version`）。
pub const MESH_VERSION: u32 = kura_engine::model::KMSH_VERSION;

/// `/model/{hash}/orbit` の幅の上下限と既定値。
pub const ORBIT_MIN_DIM: u32 = 128;
pub const ORBIT_MAX_DIM: u32 = 768;
pub const ORBIT_DEFAULT_DIM: u32 = 512;
pub const ORBIT_MIN_YAW: i32 = -180;
pub const ORBIT_MAX_YAW: i32 = 180;
pub const ORBIT_MIN_PITCH: i32 = -85;
pub const ORBIT_MAX_PITCH: i32 = 85;
pub const ORBIT_DEFAULT_YAW: i32 = 30;
pub const ORBIT_DEFAULT_PITCH: i32 = 20;

/// 3D モデル配信・詳細検査の失敗理由。
#[derive(Debug, thiserror::Error)]
pub enum ModelServeError {
    /// ハッシュに対応するファイルが見つからない（HTTP 404）。
    #[error("3D モデルが見つかりません: {0}")]
    NotFound(String),
    /// `.glb` 以外、または未対応拡張・スキン等（HTTP 415）。
    #[error("この 3D モデルは表示できません: {0}")]
    Unsupported(String),
    /// 対話上限・ファイルサイズ上限・予算上限超過（HTTP 413）。
    #[error("3D モデルが大きすぎます: {0}")]
    TooLarge(String),
    /// メモリ予算が一時的に空いていない・中止（HTTP 503）。
    #[error("混んでいるため 3D モデルを処理できません: {0}")]
    Busy(String),
    /// エンジンを使えない（HTTP 503）。
    #[error("エンジンを使えません: {0}")]
    Unavailable(String),
    /// 読み取り・描画・PNG 符号化の失敗（HTTP 500）。
    #[error("3D モデルを処理できませんでした: {0}")]
    Failed(String),
}

impl ModelServeError {
    /// HTTP ステータスコードへ変換する。
    pub fn status(&self) -> u16 {
        match self {
            Self::NotFound(_) => 404,
            Self::Unsupported(_) => 415,
            Self::TooLarge(_) => 413,
            Self::Busy(_) | Self::Unavailable(_) => 503,
            Self::Failed(_) => 500,
        }
    }
}

fn map_engine_err(err: EngineError) -> ModelServeError {
    match err {
        EngineError::Limit(m) => ModelServeError::TooLarge(m),
        EngineError::Unsupported(m) => ModelServeError::Unsupported(m),
        EngineError::Canceled => ModelServeError::Busy("処理が中断されました".into()),
        other => ModelServeError::Failed(other.to_string()),
    }
}

fn acquire_initial(
    budget: &Arc<kura_engine::budget::MemoryBudget>,
    bytes: u64,
) -> Result<Lease, ModelServeError> {
    let total = budget.total();
    if bytes > total {
        return Err(ModelServeError::TooLarge(format!(
            "メモリ予算を超えます（必要 {bytes} / 上限 {total} バイト）"
        )));
    }
    budget
        .try_acquire(bytes, Class::Interactive)
        .map_err(|e| ModelServeError::Failed(e.to_string()))?
        .ok_or_else(|| ModelServeError::Busy("メモリ予算が空いていません".into()))
}

fn grow_lease(
    lease: &mut Lease,
    budget: &kura_engine::budget::MemoryBudget,
    need: u64,
) -> Result<(), ModelServeError> {
    let total = budget.total();
    if need > total {
        return Err(ModelServeError::TooLarge(format!(
            "メモリ予算を超えます（必要 {need} / 上限 {total} バイト）"
        )));
    }
    match lease.try_grow_to(need) {
        Ok(true) => Ok(()),
        Ok(false) => Err(ModelServeError::Busy("メモリ予算が空いていません".into())),
        Err(EngineError::Limit(m)) => Err(ModelServeError::TooLarge(m)),
        Err(e) => Err(ModelServeError::Failed(e.to_string())),
    }
}

struct GlbHead {
    file: File,
    head: [u8; GLB_HEAD],
    json_len: u64,
    is_json_chunk: bool,
    source_len: u64,
}

fn open_glb_head(
    path: &Path,
    max_file_bytes: u64,
    max_json_bytes: u64,
) -> Result<GlbHead, ModelServeError> {
    let mut file = File::open(path).map_err(|err| {
        if err.kind() == std::io::ErrorKind::NotFound {
            ModelServeError::NotFound(path.display().to_string())
        } else {
            ModelServeError::Failed(err.to_string())
        }
    })?;
    let source_len = file
        .metadata()
        .map_err(|e| ModelServeError::Failed(e.to_string()))?
        .len();
    if source_len > max_file_bytes {
        return Err(ModelServeError::TooLarge(format!(
            "ファイルが上限を超えています（{source_len} / {max_file_bytes} バイト）"
        )));
    }
    let mut head = [0u8; GLB_HEAD];
    file.read_exact(&mut head)
        .map_err(|_| ModelServeError::Failed("glb の見出しが短すぎます".into()))?;
    let word = |at: usize| u32::from_le_bytes([head[at], head[at + 1], head[at + 2], head[at + 3]]);
    let is_json_chunk = word(16) == CHUNK_JSON;
    let json_len = if is_json_chunk {
        let len = u64::from(word(12));
        if len > max_json_bytes {
            return Err(ModelServeError::TooLarge(format!(
                "glb の JSON が大きすぎます（{len} / {max_json_bytes} バイト）"
            )));
        }
        let total = (GLB_HEAD as u64).saturating_add(len);
        if total > source_len {
            return Err(ModelServeError::Failed(
                "JSON のチャンクがファイルを超えます".into(),
            ));
        }
        len
    } else {
        0
    };
    Ok(GlbHead {
        file,
        head,
        json_len,
        is_json_chunk,
        source_len,
    })
}

/// 見出しと JSON のチャンクだけを読み（BIN は読まない）、`estimate_glb_json_heap` で見積もった確保量を
/// `serde_json` 実行前に `MemoryBudget` へ計上する。
fn read_json_chunk_leased(
    glb: &mut GlbHead,
    budget: &Arc<MemoryBudget>,
    limits: &ModelLimits,
) -> Result<(Vec<u8>, Lease), ModelServeError> {
    let total = (GLB_HEAD as u64).saturating_add(glb.json_len);
    let mut lease = acquire_initial(budget, total)?;
    if !glb.is_json_chunk {
        let bytes = glb.head.to_vec();
        let json_heap = estimate_glb_json_heap(&bytes, limits).map_err(map_engine_err)?;
        grow_lease(&mut lease, budget, total.saturating_add(json_heap))?;
        return Ok((bytes, lease));
    }
    let total_usize = usize::try_from(total)
        .map_err(|_| ModelServeError::Failed("JSON のチャンクがファイルを超えます".into()))?;
    let mut bytes = Vec::new();
    bytes
        .try_reserve_exact(total_usize)
        .map_err(|_| ModelServeError::TooLarge("glb の JSON を読む領域を確保できません".into()))?;
    bytes.extend_from_slice(&glb.head);
    (&mut glb.file)
        .take(glb.json_len)
        .read_to_end(&mut bytes)
        .map_err(|e| ModelServeError::Failed(e.to_string()))?;
    if bytes.len() != total_usize {
        return Err(ModelServeError::Failed(
            "JSON のチャンクが途中で切れています".into(),
        ));
    }
    let total_u32 = u32::try_from(total)
        .map_err(|_| ModelServeError::Failed("glb の JSON が大きすぎます".into()))?;
    bytes[8..12].copy_from_slice(&total_u32.to_le_bytes());
    let json_heap = estimate_glb_json_heap(&bytes, limits).map_err(map_engine_err)?;
    grow_lease(&mut lease, budget, total.saturating_add(json_heap))?;
    Ok((bytes, lease))
}

/// すでに開いているハンドルを先頭へ巻き戻し、`max_bytes`（=`source_len`）まで読む（TOCTOU で予算外読込を防ぐ）。
fn read_full_from_open(file: &mut File, max_bytes: u64) -> Result<Vec<u8>, ModelServeError> {
    file.seek(SeekFrom::Start(0))
        .map_err(|e| ModelServeError::Failed(e.to_string()))?;
    let mut buf = Vec::new();
    buf.try_reserve_exact(usize::try_from(max_bytes).unwrap_or(0))
        .map_err(|_| ModelServeError::TooLarge("ファイルを読み込む領域を確保できません".into()))?;
    file.take(max_bytes.saturating_add(1))
        .read_to_end(&mut buf)
        .map_err(|e| ModelServeError::Failed(e.to_string()))?;
    if buf.len() as u64 > max_bytes {
        return Err(ModelServeError::TooLarge(format!(
            "ファイルが上限を超えています（{} / {max_bytes} バイト）",
            buf.len()
        )));
    }
    Ok(buf)
}

fn lookup_glb(layout: &Layout, hash: &str) -> Result<std::path::PathBuf, ModelServeError> {
    match model_source(layout, hash) {
        ModelSource::Missing => Err(ModelServeError::NotFound(hash.to_string())),
        ModelSource::NotGlb => Err(ModelServeError::Unsupported(
            "glb 以外の 3D 形式には対応していません".into(),
        )),
        ModelSource::Found(path) => Ok(path),
    }
}

/// オンデマンドで `.glb` の詳細情報（メッシュ・材質・アニメーション・拡張機能・対話可否）を読む。
/// 見出しと JSON のチャンクだけを読み（BIN は読まない）、実ファイルサイズ `source_len` で対話上限を判定する。
pub fn inspect_details(
    engine: &EngineServices,
    layout: &Layout,
    hash: &str,
    ext: &str,
) -> Result<ModelDetails, ModelServeError> {
    if !ext.eq_ignore_ascii_case("glb") {
        return Err(ModelServeError::Unsupported(format!(
            "glb 以外の 3D 形式（{ext}）には対応していません"
        )));
    }
    let path = lookup_glb(layout, hash)?;
    let limits = ModelLimits::default();
    let mut glb = open_glb_head(&path, limits.max_file_bytes, limits.max_json_bytes)?;
    let runtime = engine
        .runtime()
        .map_err(|e| ModelServeError::Unavailable(e.to_string()))?;
    let (json_bytes, lease) = read_json_chunk_leased(&mut glb, runtime.budget(), &limits)?;
    let details = inspect_glb_details_with_source_len(&json_bytes, glb.source_len, &limits)
        .map_err(map_engine_err)?;
    drop(json_bytes);
    drop(lease);
    Ok(details)
}

/// `/model/{hash}/mesh` 向けに `KMSH` v1 バイナリパックを生成する。
pub fn serve_mesh(
    engine: &EngineServices,
    layout: &Layout,
    hash: &str,
) -> Result<Vec<u8>, ModelServeError> {
    let path = lookup_glb(layout, hash)?;
    let interactive = INTERACTIVE_MODEL_LIMITS;
    let model_limits = interactive.to_model_limits();
    let mut glb = open_glb_head(
        &path,
        interactive.max_source_bytes,
        model_limits.max_json_bytes,
    )?;
    let runtime = engine
        .runtime()
        .map_err(|e| ModelServeError::Unavailable(e.to_string()))?;
    let budget = runtime.budget();
    let (json_bytes, mut lease) = read_json_chunk_leased(&mut glb, budget, &model_limits)?;

    let info = read_info(&json_bytes, &model_limits).map_err(map_engine_err)?;
    drop(json_bytes);
    if !info.unsupported.is_empty() {
        return Err(ModelServeError::Unsupported(format!(
            "描けない 3D モデルです（{}）",
            info.unsupported.join("・")
        )));
    }
    if info.vertices > interactive.max_vertices {
        return Err(ModelServeError::TooLarge(format!(
            "頂点が上限を超えています（{}）",
            info.vertices
        )));
    }
    if info.triangles > interactive.max_triangles {
        return Err(ModelServeError::TooLarge(format!(
            "三角形が上限を超えています（{}）",
            info.triangles
        )));
    }
    if info.triangles == 0 || info.vertices == 0 {
        return Err(ModelServeError::Unsupported(
            "描ける三角形がありません".into(),
        ));
    }

    let geom_payload = (KMSH_HEADER_BYTES as u64)
        .saturating_add(info.vertices.saturating_mul(KMSH_VERTEX_BYTES as u64))
        .saturating_add(info.triangles.saturating_mul(12));
    let payload_est = if info.images == 0 {
        geom_payload
    } else {
        interactive.max_payload_bytes
    };
    let need = glb
        .source_len
        .saturating_add(info.estimate_load_bytes(&model_limits))
        .saturating_add(payload_est);
    grow_lease(&mut lease, budget, need)?;

    let bytes = read_full_from_open(&mut glb.file, glb.source_len)?;
    let cancel = engine.closing();
    let pack = runtime
        .preview(|_| build_interactive_mesh_pack_monitored(&bytes, &interactive, cancel))
        .map_err(map_engine_err)?;
    drop(bytes);
    drop(lease);
    Ok(pack)
}

/// `/model/{hash}/orbit` 向けに指定アングルのソフトウェア描画 PNG を返す（Option A フォールバック）。
pub fn serve_orbit(
    engine: &EngineServices,
    layout: &Layout,
    hash: &str,
    yaw_deg: i32,
    pitch_deg: i32,
    width: u32,
) -> Result<Vec<u8>, ModelServeError> {
    let path = lookup_glb(layout, hash)?;
    let limits = ModelLimits::default();
    let mut glb = open_glb_head(&path, limits.max_file_bytes, limits.max_json_bytes)?;
    let yaw = yaw_deg.clamp(ORBIT_MIN_YAW, ORBIT_MAX_YAW);
    let pitch = pitch_deg.clamp(ORBIT_MIN_PITCH, ORBIT_MAX_PITCH);
    let size = width.clamp(ORBIT_MIN_DIM, ORBIT_MAX_DIM);
    let samples = if size <= 512 { 2 } else { 1 };

    let runtime = engine
        .runtime()
        .map_err(|e| ModelServeError::Unavailable(e.to_string()))?;
    let budget = runtime.budget();
    let (json_bytes, mut lease) = read_json_chunk_leased(&mut glb, budget, &limits)?;

    let info = read_info(&json_bytes, &limits).map_err(map_engine_err)?;
    drop(json_bytes);
    if !info.unsupported.is_empty() {
        return Err(ModelServeError::Unsupported(format!(
            "描けない 3D モデルです（{}）",
            info.unsupported.join("・")
        )));
    }
    if info.vertices > limits.max_vertices {
        return Err(ModelServeError::TooLarge(format!(
            "頂点が上限を超えています（{}）",
            info.vertices
        )));
    }
    if info.triangles > limits.max_triangles {
        return Err(ModelServeError::TooLarge(format!(
            "三角形が上限を超えています（{}）",
            info.triangles
        )));
    }
    if info.triangles == 0 || info.vertices == 0 {
        return Err(ModelServeError::Unsupported(
            "描ける三角形がありません".into(),
        ));
    }
    let opts = RenderOptions {
        size,
        samples,
        view: ViewDir::Orbit {
            yaw_deg: yaw,
            pitch_deg: pitch,
        },
    };
    let render_buf = u64::from(size)
        .saturating_mul(u64::from(size))
        .saturating_mul(u64::from(samples) * u64::from(samples))
        .saturating_mul(20)
        .saturating_add(
            u64::from(size)
                .saturating_mul(u64::from(size))
                .saturating_mul(8),
        );
    let need = glb
        .source_len
        .saturating_add(info.estimate_load_bytes(&limits))
        .saturating_add(render_buf);
    // BIN を読む前に予算を確保し、巨大ファイルで予算超過なら即 413/503 で拒否する
    grow_lease(&mut lease, budget, need)?;

    let bytes = read_full_from_open(&mut glb.file, glb.source_len)?;
    let cancel = engine.closing();
    let png = runtime
        .preview(|_| -> Result<Vec<u8>, EngineError> {
            let scene = load_scene(&bytes, &limits, cancel)?;
            let rendered = render(&scene, &opts, &limits, cancel)?;
            drop(scene);
            let mut out = Vec::new();
            PngCodec.encode(
                &rendered,
                "png",
                &serde_json::json!({ "compression": "fast" }),
                &mut out,
                cancel,
            )?;
            Ok(out)
        })
        .map_err(map_engine_err)?;
    drop(bytes);
    drop(lease);
    Ok(png)
}

#[cfg(test)]
mod tests {
    use std::path::Path;
    use std::sync::Arc;

    use kura_engine::budget::Class;
    use kura_engine::codec::CodecSet;
    use kura_engine::model::{KMSH_MAGIC, KMSH_VERSION};
    use kura_test_support::model_build::sample_glbs;

    use super::*;
    use crate::edit::{EngineFactory, RuntimeConfig};
    use crate::library::parse_hex32;

    const HASH_GLB: &str = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";
    const HASH_PNG: &str = "fedcba9876543210fedcba9876543210fedcba9876543210fedcba9876543210";
    const HASH_TEX: &str = "1122334455667788112233445566778811223344556677881122334455667788";
    const HASH_SPARSE: &str = "9988776655443322998877665544332299887766554433229988776655443322";

    struct Factory(u64);

    impl EngineFactory for Factory {
        fn runtime_config(&self) -> RuntimeConfig {
            RuntimeConfig {
                cores: Some(2),
                budget: Some(self.0),
                ..RuntimeConfig::default()
            }
        }
        fn codecs(&self, _work_dir: &Path) -> CodecSet {
            CodecSet::pinned()
        }
    }

    fn write_blob(layout: &Layout, hex_hash: &str, ext: &str, bytes: &[u8]) {
        let h = parse_hex32(hex_hash).unwrap();
        let path = layout.content_path(&h, ext);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, bytes).unwrap();
    }

    fn sample(name: &str) -> Vec<u8> {
        sample_glbs()
            .unwrap()
            .into_iter()
            .find(|(n, _)| *n == name)
            .unwrap()
            .1
    }

    #[test]
    fn serves_mesh_orbit_details_and_error_statuses() {
        let dir = tempfile::tempdir().unwrap();
        let layout = Layout::new(dir.path());
        let engine = EngineServices::new(Arc::new(Factory(128 << 20)), layout.staging_dir());

        write_blob(&layout, HASH_GLB, "glb", &sample("cube"));
        write_blob(&layout, HASH_PNG, "png", b"not-a-glb");

        // 404 & 415
        let missing = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
        assert_eq!(
            serve_mesh(&engine, &layout, missing).unwrap_err().status(),
            404
        );
        assert_eq!(
            serve_mesh(&engine, &layout, HASH_PNG).unwrap_err().status(),
            415
        );
        assert_eq!(
            serve_orbit(&engine, &layout, missing, 0, 0, 256)
                .unwrap_err()
                .status(),
            404
        );
        assert_eq!(
            serve_orbit(&engine, &layout, HASH_PNG, 0, 0, 256)
                .unwrap_err()
                .status(),
            415
        );
        assert_eq!(
            inspect_details(&engine, &layout, HASH_PNG, "png")
                .unwrap_err()
                .status(),
            415
        );

        // 200 mesh (KMSH v1)
        let pack = serve_mesh(&engine, &layout, HASH_GLB).unwrap();
        assert_eq!(&pack[..4], KMSH_MAGIC);
        assert_eq!(
            u32::from_le_bytes(pack[4..8].try_into().unwrap()),
            KMSH_VERSION
        );

        // 200 orbit (valid PNG, different angles differ)
        let png_a = serve_orbit(&engine, &layout, HASH_GLB, 0, 0, 128).unwrap();
        let png_b = serve_orbit(&engine, &layout, HASH_GLB, 70, 30, 128).unwrap();
        assert_eq!(&png_a[..8], b"\x89PNG\r\n\x1a\n");
        assert_eq!(&png_b[..8], b"\x89PNG\r\n\x1a\n");
        assert_ne!(png_a, png_b);

        // 200 details
        let details = inspect_details(&engine, &layout, HASH_GLB, "glb").unwrap();
        assert_eq!(details.vertices, 24);
        assert_eq!(details.triangles, 12);
        assert!(details.interactive_eligible);

        // 503 on MemoryBudget contention
        let runtime = engine.runtime().unwrap();
        let _full = runtime
            .budget()
            .try_acquire(runtime.budget().total(), Class::Interactive)
            .unwrap()
            .unwrap();
        assert_eq!(
            serve_mesh(&engine, &layout, HASH_GLB).unwrap_err().status(),
            503
        );
        assert_eq!(
            serve_orbit(&engine, &layout, HASH_GLB, 0, 0, 128)
                .unwrap_err()
                .status(),
            503
        );
    }

    #[test]
    fn inspect_details_reads_only_json_and_orbit_rejects_huge_bin_before_read() {
        let dir = tempfile::tempdir().unwrap();
        let layout = Layout::new(dir.path());
        // 予算 128 MiB に対して実ファイル 200 MiB（スパース）の glb
        let mut cube = sample("cube");
        let sparse_len: u64 = 200 << 20;
        cube[8..12].copy_from_slice(&(sparse_len as u32).to_le_bytes());
        let h = parse_hex32(HASH_SPARSE).unwrap();
        let path = layout.content_path(&h, "glb");
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        let f = std::fs::File::create(&path).unwrap();
        std::io::Write::write_all(&mut &f, &cube).unwrap();
        f.set_len(sparse_len).unwrap();

        let small_engine = EngineServices::new(Arc::new(Factory(128 << 20)), layout.staging_dir());
        // inspect_details は BIN を読まず JSON だけで成功し、実サイズ 200 MiB を source_too_large と判定する
        let details = inspect_details(&small_engine, &layout, HASH_SPARSE, "glb").unwrap();
        assert_eq!(details.vertices, 24);
        assert!(!details.interactive_eligible);
        assert_eq!(details.fallback_reason.as_deref(), Some("source_too_large"));

        // serve_orbit は BIN 読込前に予算超過（413）で拒否する
        assert_eq!(
            serve_orbit(&small_engine, &layout, HASH_SPARSE, 0, 0, 128)
                .unwrap_err()
                .status(),
            413
        );

        // 0 三角形かつ巨大スパース BIN（200 MiB）の glb は BIN 読込・予算確保前に 415 で即拒否
        let zero_json = serde_json::json!({
            "asset": { "version": "2.0" },
            "scene": 0,
            "scenes": [{ "nodes": [0] }],
            "nodes": [{ "mesh": 0 }],
            "meshes": [{ "primitives": [] }]
        });
        let mut zero_glb = kura_test_support::model_build::glb_bytes(&zero_json, &[]);
        zero_glb[8..12].copy_from_slice(&(sparse_len as u32).to_le_bytes());
        let zero_hash = "7766554433221100776655443322110077665544332211007766554433221100";
        let zero_path = layout.content_path(&parse_hex32(zero_hash).unwrap(), "glb");
        std::fs::create_dir_all(zero_path.parent().unwrap()).unwrap();
        let zf = std::fs::File::create(&zero_path).unwrap();
        std::io::Write::write_all(&mut &zf, &zero_glb).unwrap();
        zf.set_len(sparse_len).unwrap();
        assert_eq!(
            serve_orbit(&small_engine, &layout, zero_hash, 0, 0, 128)
                .unwrap_err()
                .status(),
            415
        );
    }

    #[test]
    fn textured_glb_reserves_estimate_load_bytes_in_budget() {
        let dir = tempfile::tempdir().unwrap();
        let layout = Layout::new(dir.path());
        write_blob(&layout, HASH_TEX, "glb", &sample("textured_quad"));

        // 128 MiB 予算では estimate_load_bytes（max_texture_pixels * 16 = 256 MiB 含む）で 413 拒否
        let tight = EngineServices::new(Arc::new(Factory(128 << 20)), layout.staging_dir());
        assert_eq!(
            serve_mesh(&tight, &layout, HASH_TEX).unwrap_err().status(),
            413
        );
        assert_eq!(
            serve_orbit(&tight, &layout, HASH_TEX, 0, 0, 128)
                .unwrap_err()
                .status(),
            413
        );

        // 512 MiB 予算なら正常に KMSH v1 と PNG を返す
        let ample = EngineServices::new(Arc::new(Factory(512 << 20)), layout.staging_dir());
        let pack = serve_mesh(&ample, &layout, HASH_TEX).unwrap();
        assert_eq!(&pack[..4], KMSH_MAGIC);
        let png = serve_orbit(&ample, &layout, HASH_TEX, 15, 10, 128).unwrap();
        assert_eq!(&png[..8], b"\x89PNG\r\n\x1a\n");
    }
}
