//! 別プロセス ML ワーカー（子の側。OS 非依存）：
//! 1. 要求ヘッダのビルド識別子・寸法・パスを検証し、`AllocMeter` 上限を設定する。
//! 2. `inputPath` の厳密バイト長（`w * h * 4`）と非シンボリックリンクを確認して `Rgba8` を読む。
//! 3. [`MlBackend`] で推論を実行した **直後に `input_buf` を明示 `drop()`** してピーク確保を抑える。
//! 4. 必要なら凍結純整数双線形リサイズで厳密等倍 `Gray8` 化し、全画素 0 なら `Empty` を返す。
//! 5. `CodecSet::pinned().encode_bytes`（`png-kura-enc/1`）で決定的に PNG 符号化し、
//!    `create_new(true)`（POSIX `O_CREAT | O_EXCL`：シンボリックリンク非追従・`0600`）で `outputPath` へ書き出す。

use std::fs::{self, OpenOptions};
use std::io::{BufWriter, Read, Write};
use std::os::unix::fs::OpenOptionsExt;
use std::path::Path;
use std::sync::Arc;
use std::time::Instant;

use kura_engine::NoMonitor;
use kura_engine::codec::{CodecSet, try_vec};
use kura_engine::value::{Image, ImageMeta, PixelFormat, Raster, Value};

use super::birefnet::BIREFNET_BUNDLE_NAME;
use super::inpaint::{LAMA_BUNDLE_NAME, validate_patch_bbox};
use super::resize::resize_gray8_bilinear;
use super::sam2::{
    SAM2_IMAGE_ENCODER_BUNDLE, SAM2_MASK_DECODER_BUNDLE, SAM2_PROMPT_ENCODER_BUNDLE,
    decode_wire_params,
};
use super::wire::{
    self, MAX_DIM, MAX_PIXELS, MlOutputKind, ReplyHead, ReplyStatus, RequestError, RequestHead,
    WireErrorCode,
};
use super::{
    MEMORY_LIMIT, MlBackend, MlBackendError, MlGenerator, alloc_limit_bytes,
    alloc_limit_bytes_patch, alloc_limit_bytes_sam_decode, alloc_limit_bytes_sam_encode,
};
use crate::codec_ext::svg_worker::AllocMeter;

/// 読んだ要求（失敗なら理由）を処理し、標準出力 `output` へ応答フレームを書き出す。
pub fn serve_request(
    backend: &dyn MlBackend,
    stamp: &str,
    request: Result<RequestHead, RequestError>,
    meter: Option<&AllocMeter>,
    metered: bool,
    output: &mut dyn Write,
) -> std::io::Result<()> {
    let req = match request {
        Ok(r) => r,
        Err(RequestError::Foreign(msg)) => {
            return wire::write_error(output, stamp, WireErrorCode::Foreign, msg);
        }
        Err(RequestError::Broken(msg)) => {
            return wire::write_error(
                output,
                stamp,
                WireErrorCode::Internal,
                format!("ML ワーカーへの要求が壊れています: {msg}"),
            );
        }
    };
    if !metered {
        return wire::write_error(
            output,
            stamp,
            WireErrorCode::Internal,
            "ML ワーカーの確保器が確保を数えていません（上限なしでは実行しません）",
        );
    }

    let started = Instant::now();
    let meta = MlGenerator::parse(&req.generator)
        .map(|g| backend.env_meta_for(g))
        .unwrap_or_else(|| backend.env_meta());
    match execute(backend, &req, meter) {
        Ok(ExecOutcome::Generated {
            width,
            height,
            non_zero_pixels,
            bbox,
        }) => wire::write_reply(
            output,
            &ReplyHead {
                stamp: stamp.to_string(),
                status: ReplyStatus::Ok,
                width,
                height,
                non_zero_pixels,
                os_version: meta.os_version,
                compute_device: meta.compute_device,
                elapsed_ms: u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX),
                output_kind: req.output_kind,
                bbox,
                model_corrupt: None,
                error_code: None,
                message: None,
            },
        ),
        Ok(ExecOutcome::Empty) => wire::write_reply(
            output,
            &ReplyHead {
                stamp: stamp.to_string(),
                status: ReplyStatus::Empty,
                width: 0,
                height: 0,
                non_zero_pixels: 0,
                os_version: meta.os_version,
                compute_device: meta.compute_device,
                elapsed_ms: u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX),
                output_kind: req.output_kind,
                bbox: None,
                model_corrupt: None,
                error_code: None,
                message: None,
            },
        ),
        Err(err) => {
            let (code, model_corrupt, msg) = if meter.is_some_and(|m| m.refused() > 0) {
                (WireErrorCode::MemoryLimit, None, MEMORY_LIMIT.to_string())
            } else {
                (err.code, err.model_corrupt, err.message)
            };
            wire::write_error_with_corrupt(output, stamp, code, model_corrupt, msg)
        }
    }
}

/// バイトストリーム対（テスト用：インプロセス往復検証向け）で 1 要求を処理する。
pub fn serve_with(
    backend: &dyn MlBackend,
    stamp: &str,
    input: &mut dyn Read,
    output: &mut dyn Write,
) -> std::io::Result<()> {
    let req = wire::read_request(input, stamp);
    serve_request(backend, stamp, req, None, true, output)
}

enum ExecOutcome {
    Generated {
        width: u32,
        height: u32,
        non_zero_pixels: u64,
        bbox: Option<[u32; 4]>,
    },
    Empty,
}

struct ChildErr {
    code: WireErrorCode,
    model_corrupt: Option<bool>,
    message: String,
}

impl From<(WireErrorCode, String)> for ChildErr {
    fn from((code, message): (WireErrorCode, String)) -> Self {
        Self {
            code,
            model_corrupt: None,
            message,
        }
    }
}

fn execute(
    backend: &dyn MlBackend,
    req: &RequestHead,
    meter: Option<&AllocMeter>,
) -> Result<ExecOutcome, ChildErr> {
    let generator = MlGenerator::parse(&req.generator).ok_or_else(|| {
        ChildErr::from((
            WireErrorCode::Unsupported,
            format!("未対応の ML 生成器です: {}", req.generator),
        ))
    })?;
    if !generator.is_implemented() {
        return Err(ChildErr::from((
            WireErrorCode::Unsupported,
            format!("ML 生成器 {} はこのビルドでは未実装です", req.generator),
        )));
    }
    match (req.output_kind, generator) {
        (
            MlOutputKind::MaskGray8,
            MlGenerator::Foreground | MlGenerator::Person | MlGenerator::BiRefNet,
        )
        | (MlOutputKind::PatchRgba8, MlGenerator::Lama)
        | (MlOutputKind::Embedding, MlGenerator::Sam2)
        | (MlOutputKind::MaskGray8, MlGenerator::Sam2) => {}
        _ => {
            return Err(ChildErr::from((
                WireErrorCode::Unsupported,
                format!(
                    "生成器 {} と出力種別 {:?} の組み合わせはこのビルドでは未対応です",
                    req.generator, req.output_kind
                ),
            )));
        }
    }
    if !req.params.is_object() {
        return Err(ChildErr::from((
            WireErrorCode::Invalid,
            "ML パラメータは JSON オブジェクトである必要があります".into(),
        )));
    }
    if req.width == 0 || req.height == 0 || req.width > MAX_DIM || req.height > MAX_DIM {
        return Err(ChildErr::from((
            WireErrorCode::Invalid,
            format!("画像寸法 {}×{} が対応範囲外です", req.width, req.height),
        )));
    }
    let pixels = u64::from(req.width).saturating_mul(u64::from(req.height));
    if pixels > MAX_PIXELS {
        return Err(ChildErr::from((
            WireErrorCode::Limit,
            format!("画像画素数 {pixels} が上限（{MAX_PIXELS}）を超えています"),
        )));
    }
    let expected_input_bytes = pixels.saturating_mul(4);
    let expected_input_len = usize::try_from(expected_input_bytes).map_err(|_| {
        ChildErr::from((
            WireErrorCode::Limit,
            "入力画素バッファの大きさが扱えません".into(),
        ))
    })?;

    if generator == MlGenerator::Sam2 {
        return match req.output_kind {
            MlOutputKind::Embedding => execute_sam_encode(
                backend,
                req,
                expected_input_bytes,
                expected_input_len,
                meter,
            ),
            MlOutputKind::MaskGray8 => execute_sam_decode(backend, req, pixels, meter),
            MlOutputKind::PatchRgba8 => Err(ChildErr::from((
                WireErrorCode::Unsupported,
                "SAM 2.1 は PatchRgba8 出力に対応していません".into(),
            ))),
        };
    }

    let input_path = Path::new(&req.input_path);
    let output_path = Path::new(&req.output_path);
    if !input_path.is_absolute() || !output_path.is_absolute() {
        return Err(ChildErr::from((
            WireErrorCode::Invalid,
            "入出力パスは絶対パスである必要があります".into(),
        )));
    }
    validate_input_path(input_path, expected_input_bytes)?;
    validate_output_parent(output_path)?;
    let model_dir_opt = if generator == MlGenerator::BiRefNet {
        let model_dir_str = req.model_dir.as_deref().ok_or_else(|| ChildErr {
            code: WireErrorCode::ModelUnavailable,
            model_corrupt: Some(false),
            message: "BiRefNet 要求にモデルディレクトリ（modelDir）がありません".into(),
        })?;
        let dir = Path::new(model_dir_str);
        validate_optional_dir(dir, "モデルディレクトリ").map_err(|(_, msg)| ChildErr {
            code: WireErrorCode::ModelUnavailable,
            model_corrupt: Some(true),
            message: msg,
        })?;
        let bundle_dir = dir.join(BIREFNET_BUNDLE_NAME);
        validate_optional_dir(&bundle_dir, BIREFNET_BUNDLE_NAME).map_err(|(_, msg)| ChildErr {
            code: WireErrorCode::ModelUnavailable,
            model_corrupt: Some(true),
            message: msg,
        })?;
        Some(dir)
    } else if req.output_kind != MlOutputKind::PatchRgba8
        && let Some(model_dir) = req.model_dir.as_deref()
    {
        validate_optional_dir(Path::new(model_dir), "モデルディレクトリ")?;
        None
    } else {
        None
    };
    if let Some(mask_path) = req.mask_path.as_deref() {
        validate_optional_file(Path::new(mask_path), "補助マスクファイル")?;
    }
    if let Some(embedding_dir) = req.embedding_dir.as_deref() {
        validate_optional_dir(Path::new(embedding_dir), "埋め込みディレクトリ")?;
    }

    if req.output_kind == MlOutputKind::PatchRgba8 {
        return execute_patch(
            backend,
            req,
            generator,
            pixels,
            expected_input_bytes,
            expected_input_len,
            meter,
        );
    }

    // 入力読込の前に AllocMeter 上限を `max(input_bytes + w*h, w*h*3) + 64 MiB` へ引き上げる
    if let Some(m) = meter {
        m.set_limit(
            m.used()
                .saturating_add(alloc_limit_bytes(req.width, req.height)),
        );
    }

    // 入力 Rgba8 生バイト列を読み込む
    let input_buf = read_exact_regular_file(
        input_path,
        expected_input_bytes,
        expected_input_len,
        "入力ファイル",
    )?;

    // バックエンドで推論を実行
    let raw_opt = backend
        .run(
            generator,
            req.color_space,
            &input_buf,
            req.width,
            req.height,
            model_dir_opt,
        )
        .map_err(map_backend_error)?;

    // ピークメモリ抑制のため、推論完了直後に 96 MiB 級の入力バッファを明示解放する
    drop(input_buf);

    let Some(super::RawMask {
        width: raw_w,
        height: raw_h,
        pixels: raw_pixels,
    }) = raw_opt
    else {
        return Ok(ExecOutcome::Empty);
    };

    // 必要なら凍結純整数双線形リサイズで厳密等倍 Gray8 へ揃え、元バッファを即解放する
    let mask_pixels = if raw_w == req.width && raw_h == req.height {
        let expected_mask = usize::try_from(pixels).map_err(|_| {
            ChildErr::from((
                WireErrorCode::Limit,
                "出力マスクの大きさが扱えません".into(),
            ))
        })?;
        if raw_pixels.len() != expected_mask {
            return Err(ChildErr::from((
                WireErrorCode::Failed,
                format!(
                    "推論出力マスクのバイト長が寸法と一致しません（期待 {expected_mask}、実測 {}）",
                    raw_pixels.len()
                ),
            )));
        }
        raw_pixels
    } else {
        let resized = resize_gray8_bilinear(&raw_pixels, raw_w, raw_h, req.width, req.height)
            .map_err(|e| ChildErr::from((WireErrorCode::Failed, e)))?;
        drop(raw_pixels);
        resized
    };

    let non_zero_pixels = mask_pixels.iter().filter(|&&b| b != 0).count() as u64;
    if non_zero_pixels == 0 {
        return Ok(ExecOutcome::Empty);
    }

    encode_and_write_png(
        output_path,
        req.width,
        req.height,
        PixelFormat::Gray8,
        mask_pixels,
        "マスク",
    )?;
    Ok(ExecOutcome::Generated {
        width: req.width,
        height: req.height,
        non_zero_pixels,
        bbox: None,
    })
}

fn execute_patch(
    backend: &dyn MlBackend,
    req: &RequestHead,
    generator: MlGenerator,
    pixels: u64,
    expected_input_bytes: u64,
    expected_input_len: usize,
    meter: Option<&AllocMeter>,
) -> Result<ExecOutcome, ChildErr> {
    let model_dir_str = req.model_dir.as_deref().ok_or_else(|| ChildErr {
        code: WireErrorCode::ModelUnavailable,
        model_corrupt: Some(false),
        message: "修復パッチ要求にモデルディレクトリ（modelDir）がありません".into(),
    })?;
    let model_dir = Path::new(model_dir_str);
    validate_optional_dir(model_dir, "モデルディレクトリ").map_err(|(_, msg)| ChildErr {
        code: WireErrorCode::ModelUnavailable,
        model_corrupt: Some(true),
        message: msg,
    })?;
    let bundle_dir = model_dir.join(LAMA_BUNDLE_NAME);
    validate_optional_dir(&bundle_dir, "LaMa512.mlmodelc").map_err(|(_, msg)| ChildErr {
        code: WireErrorCode::ModelUnavailable,
        model_corrupt: Some(true),
        message: msg,
    })?;

    let mask_path_str = req.mask_path.as_deref().ok_or_else(|| {
        ChildErr::from((
            WireErrorCode::Invalid,
            "修復パッチ要求に補助マスクパス（maskPath）がありません".into(),
        ))
    })?;
    let mask_path = Path::new(mask_path_str);
    let expected_mask_len = usize::try_from(pixels).map_err(|_| {
        ChildErr::from((
            WireErrorCode::Limit,
            "補助マスクの大きさが扱えません".into(),
        ))
    })?;
    validate_input_path(mask_path, pixels)?;

    if let Some(m) = meter {
        m.set_limit(
            m.used()
                .saturating_add(alloc_limit_bytes_patch(req.width, req.height)),
        );
    }

    let input_buf = read_exact_regular_file(
        Path::new(&req.input_path),
        expected_input_bytes,
        expected_input_len,
        "入力ファイル",
    )?;
    let mask_buf = read_exact_regular_file(mask_path, pixels, expected_mask_len, "補助マスク")?;

    let patch_opt = backend
        .run_patch(
            generator,
            req.color_space,
            &input_buf,
            &mask_buf,
            req.width,
            req.height,
            model_dir,
        )
        .map_err(map_backend_error)?;

    // ピークメモリ抑制のため、推論完了直後に入力画像と補助マスクを明示解放する
    drop(input_buf);
    drop(mask_buf);

    let Some(super::RawPatch {
        bbox,
        rgba_straight,
    }) = patch_opt
    else {
        return Ok(ExecOutcome::Empty);
    };
    validate_patch_bbox(bbox, req.width, req.height)
        .map_err(|e| ChildErr::from((WireErrorCode::Failed, e)))?;
    let [_, _, bw, bh] = bbox;
    let expected_patch = usize::try_from(
        u64::from(bw)
            .saturating_mul(u64::from(bh))
            .saturating_mul(4),
    )
    .map_err(|_| {
        ChildErr::from((
            WireErrorCode::Limit,
            "修復パッチの大きさが扱えません".into(),
        ))
    })?;
    if rgba_straight.len() != expected_patch {
        return Err(ChildErr::from((
            WireErrorCode::Failed,
            format!(
                "修復パッチのバイト長が bbox と一致しません（期待 {expected_patch}、実測 {}）",
                rgba_straight.len()
            ),
        )));
    }

    let non_zero_pixels = rgba_straight
        .as_chunks::<4>()
        .0
        .iter()
        .filter(|px| px[3] != 0)
        .count() as u64;
    if non_zero_pixels == 0 {
        return Ok(ExecOutcome::Empty);
    }

    encode_and_write_png(
        Path::new(&req.output_path),
        bw,
        bh,
        PixelFormat::Rgba8,
        rgba_straight,
        "修復パッチ",
    )?;
    Ok(ExecOutcome::Generated {
        width: bw,
        height: bh,
        non_zero_pixels,
        bbox: Some(bbox),
    })
}

fn execute_sam_encode(
    backend: &dyn MlBackend,
    req: &RequestHead,
    expected_input_bytes: u64,
    expected_input_len: usize,
    meter: Option<&AllocMeter>,
) -> Result<ExecOutcome, ChildErr> {
    if !req.output_path.is_empty() {
        return Err(ChildErr::from((
            WireErrorCode::Invalid,
            "SAM 2.1 エンコード要求では outputPath を空にする必要があります".into(),
        )));
    }
    let input_path = Path::new(&req.input_path);
    if !input_path.is_absolute() {
        return Err(ChildErr::from((
            WireErrorCode::Invalid,
            "入力パスは絶対パスである必要があります".into(),
        )));
    }
    let model_dir_str = req.model_dir.as_deref().ok_or_else(|| ChildErr {
        code: WireErrorCode::ModelUnavailable,
        model_corrupt: Some(false),
        message: "SAM 2.1 エンコード要求にモデルディレクトリ（modelDir）がありません".into(),
    })?;
    let emb_dir_str = req.embedding_dir.as_deref().ok_or_else(|| {
        ChildErr::from((
            WireErrorCode::Invalid,
            "SAM 2.1 エンコード要求に埋め込み出力ディレクトリ（embeddingDir）がありません".into(),
        ))
    })?;
    let model_dir = Path::new(model_dir_str);
    validate_optional_dir(model_dir, "モデルディレクトリ").map_err(|(_, msg)| ChildErr {
        code: WireErrorCode::ModelUnavailable,
        model_corrupt: Some(true),
        message: msg,
    })?;
    validate_optional_dir(
        &model_dir.join(SAM2_IMAGE_ENCODER_BUNDLE),
        SAM2_IMAGE_ENCODER_BUNDLE,
    )
    .map_err(|(_, msg)| ChildErr {
        code: WireErrorCode::ModelUnavailable,
        model_corrupt: Some(true),
        message: msg,
    })?;
    let emb_dir = Path::new(emb_dir_str);
    validate_optional_dir(emb_dir, "埋め込み出力ディレクトリ")?;
    validate_input_path(input_path, expected_input_bytes)?;

    if let Some(m) = meter {
        m.set_limit(
            m.used()
                .saturating_add(alloc_limit_bytes_sam_encode(req.width, req.height)),
        );
    }

    let input_buf = read_exact_regular_file(
        input_path,
        expected_input_bytes,
        expected_input_len,
        "入力ファイル",
    )?;

    let res = backend
        .run_sam_encode(
            MlGenerator::Sam2,
            req.color_space,
            &input_buf,
            req.width,
            req.height,
            model_dir,
            emb_dir,
        )
        .map_err(map_backend_error);
    drop(input_buf);
    res?;

    Ok(ExecOutcome::Generated {
        width: req.width,
        height: req.height,
        non_zero_pixels: 0,
        bbox: None,
    })
}

fn execute_sam_decode(
    backend: &dyn MlBackend,
    req: &RequestHead,
    pixels: u64,
    meter: Option<&AllocMeter>,
) -> Result<ExecOutcome, ChildErr> {
    if !req.input_path.is_empty() {
        return Err(ChildErr::from((
            WireErrorCode::Invalid,
            "SAM 2.1 デコード要求では inputPath を空にする必要があります".into(),
        )));
    }
    let output_path = Path::new(&req.output_path);
    if !output_path.is_absolute() {
        return Err(ChildErr::from((
            WireErrorCode::Invalid,
            "出力パスは絶対パスである必要があります".into(),
        )));
    }
    let points = decode_wire_params(&req.params, req.width, req.height)
        .map_err(|e| ChildErr::from((WireErrorCode::Invalid, e)))?;
    let model_dir_str = req.model_dir.as_deref().ok_or_else(|| ChildErr {
        code: WireErrorCode::ModelUnavailable,
        model_corrupt: Some(false),
        message: "SAM 2.1 デコード要求にモデルディレクトリ（modelDir）がありません".into(),
    })?;
    let emb_dir_str = req.embedding_dir.as_deref().ok_or_else(|| {
        ChildErr::from((
            WireErrorCode::Invalid,
            "SAM 2.1 デコード要求に埋め込みディレクトリ（embeddingDir）がありません".into(),
        ))
    })?;
    let model_dir = Path::new(model_dir_str);
    validate_optional_dir(model_dir, "モデルディレクトリ").map_err(|(_, msg)| ChildErr {
        code: WireErrorCode::ModelUnavailable,
        model_corrupt: Some(true),
        message: msg,
    })?;
    validate_optional_dir(
        &model_dir.join(SAM2_PROMPT_ENCODER_BUNDLE),
        SAM2_PROMPT_ENCODER_BUNDLE,
    )
    .map_err(|(_, msg)| ChildErr {
        code: WireErrorCode::ModelUnavailable,
        model_corrupt: Some(true),
        message: msg,
    })?;
    validate_optional_dir(
        &model_dir.join(SAM2_MASK_DECODER_BUNDLE),
        SAM2_MASK_DECODER_BUNDLE,
    )
    .map_err(|(_, msg)| ChildErr {
        code: WireErrorCode::ModelUnavailable,
        model_corrupt: Some(true),
        message: msg,
    })?;
    let emb_dir = Path::new(emb_dir_str);
    validate_optional_dir(emb_dir, "埋め込みディレクトリ")?;
    validate_output_parent(output_path)?;

    if let Some(m) = meter {
        m.set_limit(
            m.used()
                .saturating_add(alloc_limit_bytes_sam_decode(req.width, req.height)),
        );
    }

    let raw_opt = backend
        .run_sam_decode(
            MlGenerator::Sam2,
            req.width,
            req.height,
            &points,
            model_dir,
            emb_dir,
        )
        .map_err(map_backend_error)?;
    let Some(super::RawMask {
        width: raw_w,
        height: raw_h,
        pixels: raw_pixels,
    }) = raw_opt
    else {
        return Ok(ExecOutcome::Empty);
    };

    let mask_pixels = if raw_w == req.width && raw_h == req.height {
        let expected_mask = usize::try_from(pixels).map_err(|_| {
            ChildErr::from((
                WireErrorCode::Limit,
                "出力マスクの大きさが扱えません".into(),
            ))
        })?;
        if raw_pixels.len() != expected_mask {
            return Err(ChildErr::from((
                WireErrorCode::Failed,
                format!(
                    "推論出力マスクのバイト長が寸法と一致しません（期待 {expected_mask}、実測 {}）",
                    raw_pixels.len()
                ),
            )));
        }
        raw_pixels
    } else {
        let resized = resize_gray8_bilinear(&raw_pixels, raw_w, raw_h, req.width, req.height)
            .map_err(|e| ChildErr::from((WireErrorCode::Failed, e)))?;
        drop(raw_pixels);
        resized
    };

    let non_zero_pixels = mask_pixels.iter().filter(|&&b| b != 0).count() as u64;
    if non_zero_pixels == 0 {
        return Ok(ExecOutcome::Empty);
    }

    encode_and_write_png(
        output_path,
        req.width,
        req.height,
        PixelFormat::Gray8,
        mask_pixels,
        "マスク",
    )?;
    Ok(ExecOutcome::Generated {
        width: req.width,
        height: req.height,
        non_zero_pixels,
        bbox: None,
    })
}

fn read_exact_regular_file(
    path: &Path,
    expected_bytes: u64,
    expected_len: usize,
    label: &str,
) -> Result<Vec<u8>, (WireErrorCode, String)> {
    let mut buf = try_vec(expected_len, 0u8)
        .map_err(|e| (WireErrorCode::MemoryLimit, format!("{MEMORY_LIMIT}: {e}")))?;
    let mut f = fs::File::open(path)
        .map_err(|e| (WireErrorCode::Io, format!("{label}を開けません: {e}")))?;
    let meta = f
        .metadata()
        .map_err(|e| (WireErrorCode::Io, format!("{label}情報を読めません: {e}")))?;
    if !meta.file_type().is_file() {
        return Err((
            WireErrorCode::Invalid,
            format!("開いた{label}が通常ファイルではありません"),
        ));
    }
    if meta.len() != expected_bytes {
        return Err((
            WireErrorCode::Invalid,
            format!(
                "{label}のバイト長が一致しません（期待 {expected_bytes}、実測 {}）",
                meta.len()
            ),
        ));
    }
    f.read_exact(&mut buf)
        .map_err(|e| (WireErrorCode::Io, format!("{label}を読めません: {e}")))?;
    Ok(buf)
}

fn encode_and_write_png(
    output_path: &Path,
    width: u32,
    height: u32,
    format: PixelFormat,
    pixels: Vec<u8>,
    label: &str,
) -> Result<(), (WireErrorCode, String)> {
    // 途中失敗時に部分出力ファイルが残らないよう RAII 掃除ガードを張る
    struct PartialFileGuard<'a> {
        path: &'a Path,
        armed: bool,
    }
    impl Drop for PartialFileGuard<'_> {
        fn drop(&mut self) {
            if self.armed {
                let _ = fs::remove_file(self.path);
            }
        }
    }

    let raster = Raster::from_rows(width, height, format, None, &pixels).map_err(|e| {
        (
            WireErrorCode::Failed,
            format!("{label} Raster を組み立てられません: {e}"),
        )
    })?;
    drop(pixels);
    let val = Value::Image(Arc::new(Image {
        px: raster,
        meta: ImageMeta::default(),
    }));
    let codecs = CodecSet::pinned();
    let encoder = codecs.encoder("png", &val.shape()).ok_or_else(|| {
        (
            WireErrorCode::Failed,
            format!("{label} PNG エンコーダが利用できません"),
        )
    })?;

    // POSIX `O_CREAT | O_EXCL`（`create_new(true)`）は既存ファイルとシンボリックリンク（壊れリンク含む）を必ず拒否する
    let out_file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(output_path)
        .map_err(|e| {
            (
                WireErrorCode::Io,
                format!("出力{label}ファイルを作成できません: {e}"),
            )
        })?;
    let mut partial = PartialFileGuard {
        path: output_path,
        armed: true,
    };

    // 全バイト列をメモリへ二重保持せず、`BufWriter` 経由で直接ストリーミング符号化する
    let mut writer = BufWriter::new(out_file);
    encoder
        .encode(&val, "png", &serde_json::json!({}), &mut writer, &NoMonitor)
        .map_err(|e| {
            (
                WireErrorCode::Failed,
                format!("{label} PNG を符号化できません: {e}"),
            )
        })?;
    drop(val);
    let mut out_file = writer.into_inner().map_err(|e| {
        (
            WireErrorCode::Io,
            format!("出力{label}ファイルを書き込めません: {e}"),
        )
    })?;
    out_file.flush().map_err(|e| {
        (
            WireErrorCode::Io,
            format!("出力{label}ファイルをフラッシュできません: {e}"),
        )
    })?;
    partial.armed = false;
    Ok(())
}

fn validate_input_path(path: &Path, expected_len: u64) -> Result<(), (WireErrorCode, String)> {
    let meta = fs::symlink_metadata(path).map_err(|e| {
        (
            WireErrorCode::Io,
            format!("入力ファイルのメタデータを読めません: {e}"),
        )
    })?;
    if !meta.file_type().is_file() {
        return Err((
            WireErrorCode::Invalid,
            "入力ファイルが通常ファイルではありません（シンボリックリンク不可）".into(),
        ));
    }
    if meta.len() != expected_len {
        return Err((
            WireErrorCode::Invalid,
            format!(
                "入力ファイルのバイト長が寸法と一致しません（期待 {expected_len}、実測 {}）",
                meta.len()
            ),
        ));
    }
    Ok(())
}

fn validate_output_parent(output_path: &Path) -> Result<(), (WireErrorCode, String)> {
    let parent = output_path.parent().ok_or_else(|| {
        (
            WireErrorCode::Invalid,
            "出力ファイルに親フォルダがありません".into(),
        )
    })?;
    let pmeta = fs::symlink_metadata(parent).map_err(|e| {
        (
            WireErrorCode::Io,
            format!("出力先親フォルダを確認できません: {e}"),
        )
    })?;
    if !pmeta.file_type().is_dir() {
        return Err((
            WireErrorCode::Invalid,
            "出力先親フォルダが通常ディレクトリではありません（シンボリックリンク不可）".into(),
        ));
    }
    Ok(())
}

fn validate_optional_dir(path: &Path, label: &str) -> Result<(), (WireErrorCode, String)> {
    if !path.is_absolute() {
        return Err((
            WireErrorCode::Invalid,
            format!("{label}は絶対パスである必要があります"),
        ));
    }
    let meta = fs::symlink_metadata(path)
        .map_err(|e| (WireErrorCode::Io, format!("{label}を確認できません: {e}")))?;
    if !meta.file_type().is_dir() {
        return Err((
            WireErrorCode::Invalid,
            format!("{label}が通常ディレクトリではありません（シンボリックリンク不可）"),
        ));
    }
    Ok(())
}

fn validate_optional_file(path: &Path, label: &str) -> Result<(), (WireErrorCode, String)> {
    if !path.is_absolute() {
        return Err((
            WireErrorCode::Invalid,
            format!("{label}は絶対パスである必要があります"),
        ));
    }
    let meta = fs::symlink_metadata(path)
        .map_err(|e| (WireErrorCode::Io, format!("{label}を確認できません: {e}")))?;
    if !meta.file_type().is_file() {
        return Err((
            WireErrorCode::Invalid,
            format!("{label}が通常ファイルではありません（シンボリックリンク不可）"),
        ));
    }
    Ok(())
}

fn map_backend_error(e: MlBackendError) -> ChildErr {
    match e {
        MlBackendError::Unsupported(m) => ChildErr::from((WireErrorCode::Unsupported, m)),
        MlBackendError::ModelUnavailable { corrupt, message } => ChildErr {
            code: WireErrorCode::ModelUnavailable,
            model_corrupt: Some(corrupt),
            message,
        },
        MlBackendError::Invalid(m) => ChildErr::from((WireErrorCode::Invalid, m)),
        MlBackendError::Limit(m) => ChildErr::from((WireErrorCode::Limit, m)),
        MlBackendError::Failed(m) => ChildErr::from((WireErrorCode::Failed, m)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ml_worker::{MlBackendMeta, MlColorSpace, RawMask};
    use kura_engine::Limits;
    use kura_engine::doc::DecodeOptions;

    struct FakeBackend {
        mode: &'static str,
    }

    impl MlBackend for FakeBackend {
        fn env_meta(&self) -> MlBackendMeta {
            MlBackendMeta {
                os_version: "test-os".into(),
                compute_device: "test-device".into(),
            }
        }

        fn run(
            &self,
            _generator: MlGenerator,
            _color_space: MlColorSpace,
            _rgba: &[u8],
            width: u32,
            height: u32,
            _model_dir: Option<&Path>,
        ) -> Result<Option<RawMask>, MlBackendError> {
            match self.mode {
                "empty" => Ok(None),
                "all_zero" => Ok(Some(RawMask {
                    width,
                    height,
                    pixels: vec![0u8; (width * height) as usize],
                })),
                "half_size" => {
                    let mw = (width / 2).max(1);
                    let mh = (height / 2).max(1);
                    let mut px = vec![0u8; (mw * mh) as usize];
                    for y in 0..mh {
                        for x in 0..mw {
                            px[(y * mw + x) as usize] = if x >= mw / 2 { 255 } else { 0 };
                        }
                    }
                    Ok(Some(RawMask {
                        width: mw,
                        height: mh,
                        pixels: px,
                    }))
                }
                _ => Ok(Some(RawMask {
                    width,
                    height,
                    pixels: vec![200u8; (width * height) as usize],
                })),
            }
        }
    }

    #[test]
    fn child_encodes_deterministic_gray8_png_and_handles_empty_and_symlink_rejection() {
        let dir = tempfile::tempdir().unwrap();
        let in_path = dir.path().join("input.raw");
        let out_path = dir.path().join("output.png");
        let (w, h) = (16u32, 12u32);
        fs::write(&in_path, vec![128u8; (w * h * 4) as usize]).unwrap();

        let stamp = crate::ml_worker::build_stamp();
        let req = RequestHead {
            protocol: wire::PROTOCOL_VERSION,
            stamp: stamp.clone(),
            generator: MlGenerator::Person.as_str().into(),
            params: serde_json::json!({}),
            width: w,
            height: h,
            color_space: MlColorSpace::Srgb,
            input_path: in_path.to_string_lossy().into_owned(),
            output_path: out_path.to_string_lossy().into_owned(),
            deadline_ms: 5_000,
            output_kind: MlOutputKind::MaskGray8,
            model_dir: None,
            mask_path: None,
            embedding_dir: None,
        };
        let mut req_bytes = Vec::new();
        wire::write_request(&mut req_bytes, &req).unwrap();

        // 1. half_size 出力を純整数リサイズ → 決定的 Gray8 PNG 出力
        let mut out_bytes = Vec::new();
        serve_with(
            &FakeBackend { mode: "half_size" },
            &stamp,
            &mut req_bytes.as_slice(),
            &mut out_bytes,
        )
        .unwrap();
        let mut r = wire::ReplyReader::new(&stamp);
        r.push(&out_bytes).unwrap();
        let reply = r.finish().unwrap();
        assert_eq!(reply.status, ReplyStatus::Ok);
        assert_eq!((reply.width, reply.height), (w, h));
        assert!(reply.non_zero_pixels > 0);
        let png = fs::read(&out_path).unwrap();
        let (decoded, _) = CodecSet::pinned()
            .decode(
                &mut std::io::Cursor::new(png.as_slice()),
                "png",
                &DecodeOptions::default(),
                &Limits::default(),
                &NoMonitor,
            )
            .unwrap();
        let Value::Image(img) = decoded else {
            panic!("expected image");
        };
        assert_eq!(img.px.format(), PixelFormat::Gray8);
        assert_eq!((img.px.width(), img.px.height()), (w, h));

        // 2. 既存 output.png 上書き拒否（O_CREAT | O_EXCL）
        let mut out_dup = Vec::new();
        serve_with(
            &FakeBackend { mode: "ok" },
            &stamp,
            &mut req_bytes.as_slice(),
            &mut out_dup,
        )
        .unwrap();
        let mut r = wire::ReplyReader::new(&stamp);
        r.push(&out_dup).unwrap();
        let dup_reply = r.finish().unwrap();
        assert_eq!(dup_reply.status, ReplyStatus::Error);
        assert_eq!(dup_reply.error_code, Some(WireErrorCode::Io));

        // 3. シンボリックリンク出力拒否（壊れリンク含む）
        let sym_out = dir.path().join("sym_out.png");
        std::os::unix::fs::symlink(dir.path().join("target.png"), &sym_out).unwrap();
        let req_sym = RequestHead {
            output_path: sym_out.to_string_lossy().into_owned(),
            ..req.clone()
        };
        let mut req_sym_bytes = Vec::new();
        wire::write_request(&mut req_sym_bytes, &req_sym).unwrap();
        let mut out_sym = Vec::new();
        serve_with(
            &FakeBackend { mode: "ok" },
            &stamp,
            &mut req_sym_bytes.as_slice(),
            &mut out_sym,
        )
        .unwrap();
        let mut r = wire::ReplyReader::new(&stamp);
        r.push(&out_sym).unwrap();
        let sym_reply = r.finish().unwrap();
        assert_eq!(sym_reply.status, ReplyStatus::Error);
        assert!(!dir.path().join("target.png").exists());

        // 4. 全画素 0 マスクは Empty として扱い、出力ファイルを作らない
        let empty_out = dir.path().join("empty.png");
        let req_empty = RequestHead {
            output_path: empty_out.to_string_lossy().into_owned(),
            ..req
        };
        let mut req_empty_bytes = Vec::new();
        wire::write_request(&mut req_empty_bytes, &req_empty).unwrap();
        let mut out_empty = Vec::new();
        serve_with(
            &FakeBackend { mode: "all_zero" },
            &stamp,
            &mut req_empty_bytes.as_slice(),
            &mut out_empty,
        )
        .unwrap();
        let mut r = wire::ReplyReader::new(&stamp);
        r.push(&out_empty).unwrap();
        let empty_reply = r.finish().unwrap();
        assert_eq!(empty_reply.status, ReplyStatus::Empty);
        assert!(!empty_out.exists());
    }
}
