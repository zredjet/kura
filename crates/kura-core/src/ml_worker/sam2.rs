//! Core ML SAM 2.1 tiny クリック選択の検証・正規化・2 段階埋め込みキャッシュ（M32b-3。
//! docs/research/m32b-coreml-spike.md・docs/editing/ml-selection.md §26.10・ADR-288・ADR-290）。
//!
//! - 点数上限は **`1 <= N <= 14`**（`MaskDecoder.sparse_embedding` が `[1, 2..15, 256]` 列挙型で、
//!   `PromptEncoder` が `N + 1` トークンを出力するため 14 点が絶対上限）。
//! - 座標は `0.1 px` 単位（整数 10 倍）へ量子化して正規 `params_json` を組み立て、浮動小数の表記揺れによる
//!   キャッシュミスを防ぐ。
//! - 埋め込みキャッシュ（`staging/sam2-emb/<blake3-64hex>/`、計 `8.00 MiB`）は原子的公開・`meta.json`
//!   BLAKE3 検証・`O_NOFOLLOW | O_NONBLOCK` 読込・最大 4 件 LRU 回収で安全に管理する。

use std::fs::{self, DirBuilder, OpenOptions};
use std::io::{Read, Write};
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use serde::{Deserialize, Serialize};

use crate::project::sync_status::{O_NOFOLLOW, O_NONBLOCK};
use crate::time::now_ms;

/// SAM 2.1 MaskDecoder (`sparse_embedding: [1, 2..15, 256]`) の絶対点数上限。
pub const SAM2_MAX_POINTS: usize = 14;
/// 前処理・座標変換・マスク後処理の仕様バージョン（変更時にキャッシュを自動分離する）。
pub const SAM2_PREPROCESS_VERSION: u32 = 1;
/// ImageEncoder の入力辺長（1024×1024 BGRA）。
pub const SAM2_IMAGE_SIZE: u32 = 1024;
/// MaskDecoder の出力マスク辺長（256×256 Gray8）。
pub const SAM2_MASK_SIZE: u32 = 256;

/// `feats_s0.f16`（`[1, 32, 256, 256]` Float16）の厳密バイト長（4.00 MiB）。
pub const FEATS_S0_BYTES: u64 = 4_194_304;
/// `feats_s1.f16`（`[1, 64, 128, 128]` Float16）の厳密バイト長（2.00 MiB）。
pub const FEATS_S1_BYTES: u64 = 2_097_152;
/// `image_embedding.f16`（`[1, 256, 64, 64]` Float16）の厳密バイト長（2.00 MiB）。
pub const IMAGE_EMB_BYTES: u64 = 2_097_152;
/// 3 ファイル合計の厳密バイト長（8.00 MiB）。
pub const TOTAL_EMB_BYTES: u64 = FEATS_S0_BYTES + FEATS_S1_BYTES + IMAGE_EMB_BYTES;

/// `staging/sam2-emb/` に保持する埋め込みキャッシュの最大エントリ数（最大 32 MiB）。
pub const SAM2_CACHE_MAX_ENTRIES: usize = 4;
/// `staging/` 直下の埋め込みキャッシュ用サブディレクトリ名。
pub const SAM2_EMB_SUBDIR: &str = "sam2-emb";

/// ImageEncoder の `.mlmodelc` バンドル名（`.cpuAndNeuralEngine` 固定）。
pub const SAM2_IMAGE_ENCODER_BUNDLE: &str = "SAM2_1TinyImageEncoderFLOAT16.mlmodelc";
/// PromptEncoder の `.mlmodelc` バンドル名（`.cpuOnly` 固定）。
pub const SAM2_PROMPT_ENCODER_BUNDLE: &str = "SAM2_1TinyPromptEncoderFLOAT16.mlmodelc";
/// MaskDecoder の `.mlmodelc` バンドル名（`.cpuOnly` 固定）。
pub const SAM2_MASK_DECODER_BUNDLE: &str = "SAM2_1TinyMaskDecoderFLOAT16.mlmodelc";
/// `edit_ml_assets.compute_device` へ記録する計算装置表記。
pub const SAM2_COMPUTE_DEVICE: &str = "Core ML (SAM 2.1 tiny, ANE+CPU)";

/// 埋め込みキャッシュ内の各ファイル名。
pub const FEATS_S0_FILE: &str = "feats_s0.f16";
pub const FEATS_S1_FILE: &str = "feats_s1.f16";
pub const IMAGE_EMB_FILE: &str = "image_embedding.f16";
pub const EMB_META_FILE: &str = "meta.json";

/// `meta.json` のスキーマバージョン。
const EMB_META_VERSION: u32 = 1;
/// `meta.json` の読み込み上限バイト数。
const MAX_META_BYTES: u64 = 4096;
/// ストリーミング検証用の読み込み塊サイズ（64 KiB、必ず 2 の倍数）。
const VERIFY_CHUNK_BYTES: usize = 64 * 1024;

/// 同一ミリ秒内でも LRU 順序が一意になる単調増加タイムスタンプ。
static LRU_CLOCK: AtomicU64 = AtomicU64::new(1);

fn next_lru_stamp() -> u64 {
    let wall = u64::try_from(now_ms()).unwrap_or(0);
    let mut cur = LRU_CLOCK.load(Ordering::Relaxed);
    loop {
        let next = cur.max(wall).saturating_add(1);
        match LRU_CLOCK.compare_exchange_weak(cur, next, Ordering::AcqRel, Ordering::Relaxed) {
            Ok(_) => return next,
            Err(actual) => cur = actual,
        }
    }
}

/// SAM 2.1 クリック選択の 1 点プロンプト（画像座標系 `[0..=width, 0..=height]`）。
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct SamPoint {
    /// 画像 X 座標（px、`0.0..=width`）。
    pub x: f32,
    /// 画像 Y 座標（px、`0.0..=height`）。
    pub y: f32,
    /// `true` = 対象を追加（positive, label=1）、`false` = 除外（negative, label=0）。
    pub positive: bool,
}

/// 点列の個数（`1..=14`）・有限性・画像境界を厳密検証する。
pub fn validate_sam_points(points: &[SamPoint], width: u32, height: u32) -> Result<(), String> {
    if width == 0 || height == 0 {
        return Err("対象画像の寸法は 1 以上である必要があります".into());
    }
    if points.is_empty() {
        return Err("クリック点を 1 つ以上指定してください".into());
    }
    if points.len() > SAM2_MAX_POINTS {
        return Err(format!("クリック点は最大 {SAM2_MAX_POINTS} 点までです"));
    }
    let max_x = width as f32;
    let max_y = height as f32;
    for (i, p) in points.iter().enumerate() {
        if !p.x.is_finite() || !p.y.is_finite() {
            return Err(format!(
                "クリック点 #{} の座標に無効な数値（NaN/Inf）が含まれています",
                i + 1
            ));
        }
        if p.x < 0.0 || p.x > max_x || p.y < 0.0 || p.y > max_y {
            return Err(format!(
                "クリック点 #{}（{:.1}, {:.1}）が画像範囲（{width}×{height}）の外です",
                i + 1,
                p.x,
                p.y
            ));
        }
    }
    Ok(())
}

/// 検証済み座標を `0.1 px` 単位の整数 10 倍へ丸める（`0..=dim*10` へクランプ）。
fn quantize_tenths(v: f32, dim: u32) -> i32 {
    let max_q = i64::from(dim).saturating_mul(10);
    let q = (f64::from(v) * 10.0).round() as i64;
    q.clamp(0, max_q) as i32
}

/// 点列を検証し、正規キャッシュキーと 100% 一致する `0.1 px` 量子化済み座標へ揃える。
pub fn quantize_sam_points(
    points: &[SamPoint],
    width: u32,
    height: u32,
) -> Result<Vec<SamPoint>, String> {
    validate_sam_points(points, width, height)?;
    Ok(points
        .iter()
        .map(|p| SamPoint {
            x: quantize_tenths(p.x, width) as f32 / 10.0,
            y: quantize_tenths(p.y, height) as f32 / 10.0,
            positive: p.positive,
        })
        .collect())
}

/// `edit_ml_assets.params_json` 用の正規 JSON 構造体（キー順を `modelSha256`, `points`, `preprocessVersion` 固定）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct CanonicalSam2Params {
    model_sha256: String,
    points: Vec<[i32; 3]>,
    preprocess_version: u32,
}

/// `edit_ml_assets.params_json` に格納する決定的な正規パラメータ JSON を生成する。
pub fn sam2_params_json(
    points: &[SamPoint],
    width: u32,
    height: u32,
    model_sha256: &str,
) -> Result<String, String> {
    validate_sam_points(points, width, height)?;
    let encoded_pts: Vec<[i32; 3]> = points
        .iter()
        .map(|p| {
            [
                quantize_tenths(p.x, width),
                quantize_tenths(p.y, height),
                i32::from(p.positive),
            ]
        })
        .collect();
    let payload = CanonicalSam2Params {
        model_sha256: model_sha256.to_string(),
        points: encoded_pts,
        preprocess_version: SAM2_PREPROCESS_VERSION,
    };
    serde_json::to_string(&payload).map_err(|e| format!("SAM 2.1 パラメータの直列化に失敗: {e}"))
}

/// `edit_ml_assets.params_json` から保存済みクリック点列を復元する（`ml_regenerate_mask` 用）。
pub fn parse_sam2_params_json(params_json: &str) -> Result<Vec<SamPoint>, String> {
    let parsed: CanonicalSam2Params = serde_json::from_str(params_json)
        .map_err(|e| format!("SAM 2.1 のクリック点情報を読み込めません: {e}"))?;
    if parsed.preprocess_version != SAM2_PREPROCESS_VERSION {
        return Err(format!(
            "非互換の SAM 2.1 前処理バージョン（{}）です",
            parsed.preprocess_version
        ));
    }
    if parsed.points.is_empty() || parsed.points.len() > SAM2_MAX_POINTS {
        return Err(format!(
            "保存されたクリック点数（{}）が範囲（1..={SAM2_MAX_POINTS}）外です",
            parsed.points.len()
        ));
    }
    let mut out = Vec::with_capacity(parsed.points.len());
    for (i, [x10, y10, lbl]) in parsed.points.into_iter().enumerate() {
        if x10 < 0 || y10 < 0 || (lbl != 0 && lbl != 1) {
            return Err(format!("保存されたクリック点 #{} の値が不正です", i + 1));
        }
        out.push(SamPoint {
            x: x10 as f32 / 10.0,
            y: y10 as f32 / 10.0,
            positive: lbl == 1,
        });
    }
    Ok(out)
}

/// 親→子ワイヤ `RequestHead.params` 用の Stage 2 デコード引数。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Sam2DecodeWireParams {
    points: Vec<SamPoint>,
}

/// Stage 2 デコード要求用の `RequestHead.params` JSON 値を構築する。
pub fn encode_decode_wire_params(points: &[SamPoint]) -> serde_json::Value {
    serde_json::json!({ "points": points })
}

/// 子プロセス側で `RequestHead.params` からクリック点列を復元・検証する。
pub fn decode_wire_params(
    value: &serde_json::Value,
    width: u32,
    height: u32,
) -> Result<Vec<SamPoint>, String> {
    let parsed: Sam2DecodeWireParams = serde_json::from_value(value.clone())
        .map_err(|e| format!("SAM 2.1 デコードの params が不正です: {e}"))?;
    validate_sam_points(&parsed.points, width, height)?;
    Ok(parsed.points)
}

/// 内容アドレス埋め込みキャッシュキー（64 桁小文字 16 進 BLAKE3）を計算する。
pub fn embedding_cache_key(
    input_digest: &[u8; 32],
    model_sha256: &str,
    width: u32,
    height: u32,
) -> String {
    let mut h = blake3::Hasher::new();
    h.update(b"kura.sam2.emb/1");
    h.update(input_digest);
    h.update(model_sha256.as_bytes());
    h.update(&width.to_le_bytes());
    h.update(&height.to_le_bytes());
    h.finalize().to_hex().to_string()
}

/// キャッシュキーが 64 桁の小文字 16 進文字列か（ディレクトリトラバーサル防止）。
pub fn is_valid_cache_key(key: &str) -> bool {
    key.len() == 64 && key.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

/// `staging/sam2-emb/` ルートパスを返す。
pub fn embedding_cache_root(staging_dir: &Path) -> PathBuf {
    staging_dir.join(SAM2_EMB_SUBDIR)
}

/// `staging/sam2-emb/<key>/` のパスを返す（不正キーは拒否）。
pub fn embedding_entry_dir(staging_dir: &Path, key: &str) -> Result<PathBuf, String> {
    if !is_valid_cache_key(key) {
        return Err("SAM 2.1 埋め込みキャッシュキーが不正です".into());
    }
    Ok(embedding_cache_root(staging_dir).join(key))
}

/// `staging/sam2-emb/<key>/meta.json` の内容。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct EmbMeta {
    pub version: u32,
    pub key: String,
    pub feats_s0_blake3: String,
    pub feats_s1_blake3: String,
    pub image_embedding_blake3: String,
    pub touched_ms: u64,
}

/// IEEE 754 binary16 ビット表現が有限（Inf / NaN でない）か。
#[inline]
pub const fn is_finite_f16_bits(bits: u16) -> bool {
    (bits & 0x7C00) != 0x7C00
}

fn open_nofollow_regular_file(path: &Path) -> Result<fs::File, String> {
    let mut opts = OpenOptions::new();
    opts.read(true);
    let flags = O_NOFOLLOW | O_NONBLOCK;
    if flags != 0 {
        opts.custom_flags(flags);
    }
    let f = opts
        .open(path)
        .map_err(|e| format!("ファイルを開けません（{}）: {e}", path.display()))?;
    let meta = f
        .metadata()
        .map_err(|e| format!("ファイル情報を読めません（{}）: {e}", path.display()))?;
    if !meta.file_type().is_file() {
        return Err(format!("通常ファイルではありません（{}）", path.display()));
    }
    Ok(f)
}

/// `.f16` ファイルを `O_NOFOLLOW | O_NONBLOCK` で開き、厳密バイト長・全 Float16 要素の有限性・BLAKE3 を検証する。
fn verify_and_hash_f16_file(path: &Path, expected_bytes: u64) -> Result<String, String> {
    let mut f = open_nofollow_regular_file(path)?;
    let meta = f
        .metadata()
        .map_err(|e| format!("埋め込みファイル情報を読めません: {e}"))?;
    if meta.len() != expected_bytes {
        return Err(format!(
            "埋め込みファイル {} の大きさが一致しません（期待 {expected_bytes}、実測 {}）",
            path.display(),
            meta.len()
        ));
    }
    let mut hasher = blake3::Hasher::new();
    let mut buf = vec![0u8; VERIFY_CHUNK_BYTES];
    let mut total = 0u64;
    let mut carry: Option<u8> = None;
    loop {
        let n = f
            .read(&mut buf)
            .map_err(|e| format!("埋め込みファイルを読めません: {e}"))?;
        if n == 0 {
            break;
        }
        total = total.saturating_add(n as u64);
        if total > expected_bytes {
            return Err(format!(
                "埋め込みファイル {} が期待バイト長を超えました",
                path.display()
            ));
        }
        let slice = &buf[..n];
        hasher.update(slice);

        // 全 Float16 要素が有限値（非 NaN / 非 Inf）であることをチャンク境界を跨いでも正確に検証
        let mut idx = 0usize;
        if let Some(lo) = carry.take() {
            let bits = u16::from_le_bytes([lo, slice[0]]);
            if !is_finite_f16_bits(bits) {
                return Err(format!(
                    "埋め込みファイル {} に無効な数値（NaN/Inf）が含まれています",
                    path.display()
                ));
            }
            idx = 1;
        }
        while idx + 1 < slice.len() {
            let bits = u16::from_le_bytes([slice[idx], slice[idx + 1]]);
            if !is_finite_f16_bits(bits) {
                return Err(format!(
                    "埋め込みファイル {} に無効な数値（NaN/Inf）が含まれています",
                    path.display()
                ));
            }
            idx += 2;
        }
        if idx < slice.len() {
            carry = Some(slice[idx]);
        }
    }
    if carry.is_some() || total != expected_bytes {
        return Err(format!(
            "埋め込みファイル {} の読込長が一致しません（期待 {expected_bytes}、実測 {total}）",
            path.display()
        ));
    }
    Ok(hasher.finalize().to_hex().to_string())
}

fn read_emb_meta(emb_dir: &Path) -> Result<EmbMeta, String> {
    let meta_path = emb_dir.join(EMB_META_FILE);
    let f = open_nofollow_regular_file(&meta_path)?;
    let fmeta = f
        .metadata()
        .map_err(|e| format!("meta.json 情報を読めません: {e}"))?;
    if fmeta.len() == 0 || fmeta.len() > MAX_META_BYTES {
        return Err("meta.json の大きさが範囲外です".into());
    }
    let mut raw = Vec::new();
    f.take(MAX_META_BYTES.saturating_add(1))
        .read_to_end(&mut raw)
        .map_err(|e| format!("meta.json を読めません: {e}"))?;
    if raw.len() as u64 > MAX_META_BYTES {
        return Err("meta.json の大きさが上限を超えました".into());
    }
    serde_json::from_slice::<EmbMeta>(&raw).map_err(|e| format!("meta.json が壊れています: {e}"))
}

fn is_real_dir(path: &Path) -> bool {
    fs::symlink_metadata(path).is_ok_and(|m| m.file_type().is_dir())
}

/// キャッシュ済み `staging/sam2-emb/<key>/` の非シンボリックリンク性・`meta.json`・3 ファイル厳密サイズ・
/// 全要素有限性・BLAKE3 ダイジェストをすべて検証する。
pub fn validate_cached_embedding(emb_dir: &Path, expected_key: &str) -> bool {
    if !is_valid_cache_key(expected_key) || !is_real_dir(emb_dir) {
        return false;
    }
    let Ok(meta) = read_emb_meta(emb_dir) else {
        return false;
    };
    if meta.version != EMB_META_VERSION || meta.key != expected_key {
        return false;
    }
    let checks = [
        (FEATS_S0_FILE, FEATS_S0_BYTES, meta.feats_s0_blake3.as_str()),
        (FEATS_S1_FILE, FEATS_S1_BYTES, meta.feats_s1_blake3.as_str()),
        (
            IMAGE_EMB_FILE,
            IMAGE_EMB_BYTES,
            meta.image_embedding_blake3.as_str(),
        ),
    ];
    for (file, expected_len, expected_hash) in checks {
        let Ok(actual) = verify_and_hash_f16_file(&emb_dir.join(file), expected_len) else {
            return false;
        };
        if actual != expected_hash {
            return false;
        }
    }
    true
}

/// キャッシュヒット時に `meta.json` の `touched_ms` を更新して LRU 順位を最新にする。
pub fn touch_embedding_entry(emb_dir: &Path) {
    if !is_real_dir(emb_dir) {
        return;
    }
    let Ok(mut meta) = read_emb_meta(emb_dir) else {
        return;
    };
    meta.touched_ms = next_lru_stamp();
    let Ok(bytes) = serde_json::to_vec(&meta) else {
        return;
    };
    let tmp_meta = emb_dir.join(format!(".meta-{}.tmp", std::process::id()));
    let _ = fs::remove_file(&tmp_meta);
    if let Ok(mut f) = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&tmp_meta)
    {
        if f.write_all(&bytes).is_ok() && f.flush().is_ok() {
            let _ = fs::rename(&tmp_meta, emb_dir.join(EMB_META_FILE));
        } else {
            let _ = fs::remove_file(&tmp_meta);
        }
    }
}

/// 子プロセスが書き出した一時ディレクトリ `tmp_dir` の 3 ファイル（厳密サイズ・有限値・BLAKE3）を検証し、
/// `meta.json` 作成・fsync・原子的リネームで `cache_root/<key>/` へ公開した後、古いエントリを
/// 最大 [`SAM2_CACHE_MAX_ENTRIES`] 件へ LRU 掃除する。
pub fn publish_embedding_atomic(
    cache_root: &Path,
    tmp_dir: &Path,
    key: &str,
) -> Result<PathBuf, String> {
    if !is_valid_cache_key(key) {
        return Err("SAM 2.1 埋め込みキャッシュキーが不正です".into());
    }
    if !is_real_dir(tmp_dir) {
        return Err("SAM 2.1 一時埋め込みディレクトリが見つからないか不正です".into());
    }
    if !cache_root.exists() {
        DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(cache_root)
            .map_err(|e| format!("SAM 2.1 キャッシュルートを作成できません: {e}"))?;
    } else if !is_real_dir(cache_root) {
        return Err("SAM 2.1 キャッシュルートが通常ディレクトリではありません".into());
    }

    let s0_path = tmp_dir.join(FEATS_S0_FILE);
    let s1_path = tmp_dir.join(FEATS_S1_FILE);
    let emb_path = tmp_dir.join(IMAGE_EMB_FILE);

    let s0_hash = verify_and_hash_f16_file(&s0_path, FEATS_S0_BYTES)?;
    let s1_hash = verify_and_hash_f16_file(&s1_path, FEATS_S1_BYTES)?;
    let emb_hash = verify_and_hash_f16_file(&emb_path, IMAGE_EMB_BYTES)?;

    for p in [&s0_path, &s1_path, &emb_path] {
        let f = open_nofollow_regular_file(p)?;
        let _ = f.sync_all();
    }

    let meta = EmbMeta {
        version: EMB_META_VERSION,
        key: key.to_string(),
        feats_s0_blake3: s0_hash,
        feats_s1_blake3: s1_hash,
        image_embedding_blake3: emb_hash,
        touched_ms: next_lru_stamp(),
    };
    let meta_bytes =
        serde_json::to_vec(&meta).map_err(|e| format!("meta.json を直列化できません: {e}"))?;
    let meta_path = tmp_dir.join(EMB_META_FILE);
    {
        let mut f = OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&meta_path)
            .map_err(|e| format!("meta.json を作成できません: {e}"))?;
        f.write_all(&meta_bytes)
            .map_err(|e| format!("meta.json を書き込めません: {e}"))?;
        f.flush()
            .map_err(|e| format!("meta.json をフラッシュできません: {e}"))?;
        let _ = f.sync_all();
    }
    if let Ok(dir_fd) = fs::File::open(tmp_dir) {
        let _ = dir_fd.sync_all();
    }

    let final_dir = cache_root.join(key);
    if fs::symlink_metadata(&final_dir).is_ok() {
        if validate_cached_embedding(&final_dir, key) {
            touch_embedding_entry(&final_dir);
            let _ = fs::remove_dir_all(tmp_dir);
            evict_lru_embeddings(cache_root, Some(key));
            return Ok(final_dir);
        }
        // 既存エントリが壊れている・シンボリックリンクなら除去してから差し替える
        if is_real_dir(&final_dir) {
            let _ = fs::remove_dir_all(&final_dir);
        } else {
            let _ = fs::remove_file(&final_dir);
        }
    }

    fs::rename(tmp_dir, &final_dir)
        .map_err(|e| format!("SAM 2.1 埋め込みキャッシュを原子的に公開できません: {e}"))?;
    if let Ok(root_fd) = fs::File::open(cache_root) {
        let _ = root_fd.sync_all();
    }
    evict_lru_embeddings(cache_root, Some(key));
    Ok(final_dir)
}

/// `cache_root` 配下の公開済みエントリを最大 [`SAM2_CACHE_MAX_ENTRIES`] 件へ古い順に回収する。
pub fn evict_lru_embeddings(cache_root: &Path, protect_key: Option<&str>) {
    if !is_real_dir(cache_root) {
        return;
    }
    let Ok(rd) = fs::read_dir(cache_root) else {
        return;
    };
    let mut entries: Vec<(u64, String, PathBuf)> = Vec::new();
    for entry in rd.flatten() {
        let name = entry.file_name();
        let Some(name_str) = name.to_str() else {
            continue;
        };
        if name_str.starts_with(".tmp-") {
            continue;
        }
        let path = entry.path();
        if !is_valid_cache_key(name_str) || !is_real_dir(&path) {
            if is_real_dir(&path) {
                let _ = fs::remove_dir_all(&path);
            } else {
                let _ = fs::remove_file(&path);
            }
            continue;
        }
        let stamp = read_emb_meta(&path).map(|m| m.touched_ms).unwrap_or(0);
        entries.push((stamp, name_str.to_string(), path));
    }
    if entries.len() <= SAM2_CACHE_MAX_ENTRIES {
        return;
    }
    // 古い順（touched_ms 昇順、同値時はキー昇順）で並べる
    entries.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.cmp(&b.1)));
    let mut remaining = entries.len();
    for (_, name, path) in entries {
        if remaining <= SAM2_CACHE_MAX_ENTRIES {
            break;
        }
        if protect_key == Some(name.as_str()) {
            continue;
        }
        let _ = fs::remove_dir_all(&path);
        remaining = remaining.saturating_sub(1);
    }
}

/// セッション閉鎖時などに `staging/sam2-emb/` 配下の埋め込みキャッシュを安全に片付ける。
pub fn clear_embedding_cache(staging_dir: &Path) {
    let root = embedding_cache_root(staging_dir);
    if is_real_dir(&root) {
        let _ = fs::remove_dir_all(&root);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pt(x: f32, y: f32, positive: bool) -> SamPoint {
        SamPoint { x, y, positive }
    }

    fn write_valid_f16_set(dir: &Path, fill_u16: u16) {
        fs::create_dir_all(dir).unwrap();
        let le = fill_u16.to_le_bytes();
        for (name, len) in [
            (FEATS_S0_FILE, FEATS_S0_BYTES as usize),
            (FEATS_S1_FILE, FEATS_S1_BYTES as usize),
            (IMAGE_EMB_FILE, IMAGE_EMB_BYTES as usize),
        ] {
            let mut buf = vec![0u8; len];
            for chunk in buf.as_chunks_mut::<2>().0 {
                *chunk = le;
            }
            fs::write(dir.join(name), &buf).unwrap();
        }
    }

    #[test]
    fn point_validation_enforces_bounds_count_and_finiteness() {
        // 0 点は拒否
        assert!(validate_sam_points(&[], 100, 100).is_err());
        // 14 点は受理
        let pts14: Vec<SamPoint> = (0..14)
            .map(|i| pt(i as f32 * 5.0, i as f32 * 4.0, i % 2 == 0))
            .collect();
        assert!(validate_sam_points(&pts14, 100, 100).is_ok());
        // 15 点は拒否
        let mut pts15 = pts14.clone();
        pts15.push(pt(50.0, 50.0, true));
        assert!(validate_sam_points(&pts15, 100, 100).is_err());
        // NaN / Inf / 範囲外は拒否
        assert!(validate_sam_points(&[pt(f32::NAN, 10.0, true)], 100, 100).is_err());
        assert!(validate_sam_points(&[pt(10.0, f32::INFINITY, false)], 100, 100).is_err());
        assert!(validate_sam_points(&[pt(-0.1, 10.0, true)], 100, 100).is_err());
        assert!(validate_sam_points(&[pt(100.1, 10.0, true)], 100, 100).is_err());
        assert!(validate_sam_points(&[pt(10.0, 100.1, true)], 100, 100).is_err());
        // ちょうど境界 (0.0, 100.0) は受理
        assert!(validate_sam_points(&[pt(0.0, 100.0, true)], 100, 100).is_ok());
    }

    #[test]
    fn canonical_params_json_is_deterministic_quantized_and_round_trips() {
        let a = sam2_params_json(
            &[pt(12.34, 56.78, true), pt(100.0, 200.01, false)],
            300,
            300,
            "abc123",
        )
        .unwrap();
        let b = sam2_params_json(
            &[pt(12.31, 56.82, true), pt(100.04, 199.99, false)],
            300,
            300,
            "abc123",
        )
        .unwrap();
        assert_eq!(a, b);
        assert_eq!(
            a,
            r#"{"modelSha256":"abc123","points":[[123,568,1],[1000,2000,0]],"preprocessVersion":1}"#
        );
        let parsed = parse_sam2_params_json(&a).unwrap();
        assert_eq!(parsed, vec![pt(12.3, 56.8, true), pt(100.0, 200.0, false)]);
    }

    #[test]
    fn embedding_cache_atomic_publish_validation_corruption_and_lru_eviction() {
        let dir = tempfile::tempdir().unwrap();
        let cache_root = embedding_cache_root(dir.path());
        let mut keys = Vec::new();
        for i in 0..6u8 {
            let key = embedding_cache_key(&[i; 32], "model-sha", 64, 48);
            assert!(is_valid_cache_key(&key));
            let tmp = cache_root.join(format!(".tmp-test-{i}"));
            // 0x3800 = Float16(0.5)
            write_valid_f16_set(&tmp, 0x3800);
            let published = publish_embedding_atomic(&cache_root, &tmp, &key).unwrap();
            assert!(!tmp.exists());
            assert!(validate_cached_embedding(&published, &key));
            keys.push(key);
        }
        // 最大 4 件に保たれ、最古 2 件 (0, 1) が回収され最新 4 件 (2..=5) が残る
        assert!(!cache_root.join(&keys[0]).exists());
        assert!(!cache_root.join(&keys[1]).exists());
        for k in &keys[2..] {
            assert!(validate_cached_embedding(&cache_root.join(k), k));
        }

        // 1 バイト改ざん（ハッシュ不一致）を検知して拒否
        let victim = cache_root.join(&keys[2]);
        let mut data = fs::read(victim.join(IMAGE_EMB_FILE)).unwrap();
        data[0] ^= 0x01;
        fs::write(victim.join(IMAGE_EMB_FILE), &data).unwrap();
        assert!(!validate_cached_embedding(&victim, &keys[2]));

        // 切り詰めファイルを拒否
        let trunc = cache_root.join(&keys[3]);
        fs::write(trunc.join(FEATS_S1_FILE), vec![0u8; 16]).unwrap();
        assert!(!validate_cached_embedding(&trunc, &keys[3]));

        // NaN (0x7E00) を含む一時ディレクトリは公開時に拒否
        let bad_key = embedding_cache_key(&[0xEE; 32], "model-sha", 64, 48);
        let bad_tmp = cache_root.join(".tmp-nan");
        write_valid_f16_set(&bad_tmp, 0x7E00);
        assert!(publish_embedding_atomic(&cache_root, &bad_tmp, &bad_key).is_err());

        // clear_embedding_cache で全体掃除
        clear_embedding_cache(dir.path());
        assert!(!cache_root.exists());
    }
}
