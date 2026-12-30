//! 3D モデル（`.glb`）の対話表示（`KMSH` v1）・ソフトウェア回転描画（Option A）・詳細検査（M29-3）。
//!
//! - `/model/{hash}/mesh`：[`serve_mesh`] が `INTERACTIVE_MODEL_LIMITS` と `MemoryBudget` のもとで
//!   `KMSH` v1 バイナリパックを生成する。上限超過時は `ModelServeError::TooLarge`（HTTP 413）。
//! - `/model/{hash}/orbit`：[`serve_orbit`] が `ViewDir::Orbit` で任意の `(yaw, pitch, w)` を
//!   決定的にソフトウェア描画し PNG にして返す（Option A フォールバック）。
//! - `item_model_details_get`：[`inspect_details`] が JSON 塊だけからメッシュ・材質・アニメーション・
//!   拡張機能・対話可否をオンデマンドで返す（DB マイグレーション不要）。

use std::fs::File;
use std::io::Read;
use std::path::Path;
use std::sync::Arc;

use kura_engine::budget::{Class, Lease};
use kura_engine::codec::Encoder;
use kura_engine::codec::png::PngCodec;
/// 3D モデルの詳細型（`src-tauri` は `kura-engine` を直接引かずここから使う）。
pub use kura_engine::model::{AnimationDetail, MaterialDetail, MeshDetail, ModelDetails};

use kura_engine::model::{
    INTERACTIVE_MODEL_LIMITS, ModelLimits, RenderOptions, ViewDir,
    build_interactive_mesh_pack_monitored, inspect_glb_details, load_scene, read_info, render,
};
use kura_engine::{EngineError, NoMonitor};

use crate::edit::EngineServices;
use crate::library::Layout;
use crate::serve::{ModelSource, model_source};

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
    /// HTTP ステータスコードへ写す。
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

fn read_bounded(path: &Path, max_bytes: u64) -> Result<Vec<u8>, ModelServeError> {
    let file = File::open(path).map_err(|err| {
        if err.kind() == std::io::ErrorKind::NotFound {
            ModelServeError::NotFound(path.display().to_string())
        } else {
            ModelServeError::Failed(err.to_string())
        }
    })?;
    let len = file
        .metadata()
        .map_err(|e| ModelServeError::Failed(e.to_string()))?
        .len();
    if len > max_bytes {
        return Err(ModelServeError::TooLarge(format!(
            "ファイルが上限を超えています（{len} / {max_bytes} バイト）"
        )));
    }
    let mut buf = Vec::new();
    buf.try_reserve_exact(usize::try_from(len).unwrap_or(0))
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

fn file_len(path: &Path) -> Result<u64, ModelServeError> {
    std::fs::metadata(path).map(|m| m.len()).map_err(|err| {
        if err.kind() == std::io::ErrorKind::NotFound {
            ModelServeError::NotFound(path.display().to_string())
        } else {
            ModelServeError::Failed(err.to_string())
        }
    })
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
    let len = file_len(&path)?;
    if len > limits.max_file_bytes {
        return Err(ModelServeError::TooLarge(format!(
            "ファイルが上限を超えています（{len} / {} バイト）",
            limits.max_file_bytes
        )));
    }
    let runtime = engine
        .runtime()
        .map_err(|e| ModelServeError::Unavailable(e.to_string()))?;
    let budget = runtime.budget();
    let _lease = acquire_initial(budget, len.saturating_add(4 << 20))?;
    let bytes = read_bounded(&path, limits.max_file_bytes)?;
    let details = inspect_glb_details(&bytes, &limits).map_err(map_engine_err)?;
    drop(bytes);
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
    let len = file_len(&path)?;
    if len > interactive.max_source_bytes {
        return Err(ModelServeError::TooLarge(format!(
            "対話表示のファイル上限を超えています（{len} / {} バイト）",
            interactive.max_source_bytes
        )));
    }
    let runtime = engine
        .runtime()
        .map_err(|e| ModelServeError::Unavailable(e.to_string()))?;
    let budget = runtime.budget();
    let mut lease = acquire_initial(budget, len.saturating_add(2 << 20))?;
    let bytes = read_bounded(&path, interactive.max_source_bytes)?;

    let model_limits = interactive.to_model_limits();
    let info = read_info(&bytes, &model_limits).map_err(map_engine_err)?;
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

    let tex_est = if info.images == 0 {
        0
    } else {
        interactive.max_total_texture_bytes.saturating_add(16 << 20)
    };
    let geom_est = info
        .vertices
        .saturating_mul(128)
        .saturating_add(info.triangles.saturating_mul(52));
    let need = len
        .saturating_add(info.json_heap)
        .saturating_add(geom_est)
        .saturating_add(tex_est);
    grow_lease(&mut lease, budget, need)?;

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
    let len = file_len(&path)?;
    if len > limits.max_file_bytes {
        return Err(ModelServeError::TooLarge(format!(
            "ファイルが上限を超えています（{len} / {} バイト）",
            limits.max_file_bytes
        )));
    }
    let yaw = yaw_deg.clamp(ORBIT_MIN_YAW, ORBIT_MAX_YAW);
    let pitch = pitch_deg.clamp(ORBIT_MIN_PITCH, ORBIT_MAX_PITCH);
    let size = width.clamp(ORBIT_MIN_DIM, ORBIT_MAX_DIM);
    let samples = if size <= 512 { 2 } else { 1 };

    let runtime = engine
        .runtime()
        .map_err(|e| ModelServeError::Unavailable(e.to_string()))?;
    let budget = runtime.budget();
    let mut lease = acquire_initial(budget, len.saturating_add(2 << 20))?;
    let bytes = read_bounded(&path, limits.max_file_bytes)?;

    let info = read_info(&bytes, &limits).map_err(map_engine_err)?;
    if !info.unsupported.is_empty() {
        return Err(ModelServeError::Unsupported(format!(
            "描けない 3D モデルです（{}）",
            info.unsupported.join("・")
        )));
    }
    let opts = RenderOptions {
        size,
        samples,
        view: ViewDir::Orbit {
            yaw_deg: yaw,
            pitch_deg: pitch,
        },
    };
    let tex_est = if info.images == 0 {
        0
    } else {
        // ソフトウェア描画のテクスチャ展開上限を安全に見積もる
        u64::from(info.images)
            .min(limits.max_textures)
            .saturating_mul(
                u64::from(limits.max_texture_dim).saturating_mul(u64::from(limits.max_texture_dim))
                    * 4,
            )
            .saturating_add(16 << 20)
    };
    let render_buf = u64::from(size)
        .saturating_mul(u64::from(size))
        .saturating_mul(u64::from(samples) * u64::from(samples))
        .saturating_mul(20);
    let need = len
        .saturating_add(info.json_heap)
        .saturating_add(info.vertices.saturating_mul(96))
        .saturating_add(info.triangles.saturating_mul(40))
        .saturating_add(tex_est)
        .saturating_add(render_buf);
    grow_lease(&mut lease, budget, need)?;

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
                &NoMonitor,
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
    use kura_engine::model::{KMSH_MAGIC, KMSH_VERSION, sample_glbs};

    use super::*;
    use crate::edit::{EngineFactory, RuntimeConfig};
    use crate::library::parse_hex32;

    const HASH_GLB: &str = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";
    const HASH_PNG: &str = "fedcba9876543210fedcba9876543210fedcba9876543210fedcba9876543210";

    struct Factory;

    impl EngineFactory for Factory {
        fn runtime_config(&self) -> RuntimeConfig {
            RuntimeConfig {
                cores: Some(2),
                budget: Some(128 << 20),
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

    fn cube_glb() -> Vec<u8> {
        sample_glbs()
            .unwrap()
            .into_iter()
            .find(|(n, _)| *n == "cube")
            .unwrap()
            .1
    }

    #[test]
    fn serves_mesh_orbit_details_and_error_statuses() {
        let dir = tempfile::tempdir().unwrap();
        let layout = Layout::new(dir.path());
        let engine = EngineServices::new(Arc::new(Factory), layout.staging_dir());

        write_blob(&layout, HASH_GLB, "glb", &cube_glb());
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
}
