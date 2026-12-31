//! Apple Vision による前景被写体・人物マスク生成（M26 段 2。`kura_core::ml_worker::MlBackend` の macOS 実装）。
//!
//! macOS 以外では「利用できません」を返す空の実装になり、ワークスペース全体および Ubuntu `minimal` CI が
//! 警告ゼロでビルドできる。

#[cfg(target_os = "macos")]
use kura_core::ml_worker::birefnet;
use kura_core::ml_worker::{
    MlBackend, MlBackendError, MlBackendMeta, MlColorSpace, MlGenerator, RawMask, RawPatch, sam2,
};

#[cfg(target_os = "macos")]
fn map_backend_err(e: kura_engine::codec::platform::BackendError) -> MlBackendError {
    match e {
        kura_engine::codec::platform::BackendError::Unsupported(m) => {
            MlBackendError::Unsupported(m)
        }
        kura_engine::codec::platform::BackendError::Invalid(m) => MlBackendError::Invalid(m),
        kura_engine::codec::platform::BackendError::Limit(m) => MlBackendError::Limit(m),
        kura_engine::codec::platform::BackendError::Failed(m)
        | kura_engine::codec::platform::BackendError::Mismatch(m) => MlBackendError::Failed(m),
        kura_engine::codec::platform::BackendError::Canceled => {
            MlBackendError::Failed("中止しました".into())
        }
    }
}

#[cfg(target_os = "macos")]
fn map_coreml_backend_err(e: kura_engine::codec::platform::BackendError) -> MlBackendError {
    match e {
        kura_engine::codec::platform::BackendError::Mismatch(m) => {
            MlBackendError::ModelUnavailable {
                corrupt: true,
                message: m,
            }
        }
        other => map_backend_err(other),
    }
}

/// Apple Vision（`VNGenerateForegroundInstanceMaskRequest` / `VNGeneratePersonSegmentationRequest`）と
/// Core ML LaMa512（`.cpuAndGPU` 固定）を駆動する [`MlBackend`] 実装。別プロセスワーカー `--kura-ml-worker` 内でのみ実行する。
#[derive(Debug, Clone, Copy, Default)]
pub struct VisionMlBackend;

impl MlBackend for VisionMlBackend {
    fn env_meta(&self) -> MlBackendMeta {
        #[cfg(target_os = "macos")]
        {
            let (os_version, compute_device) = crate::bridge::ml_env_info();
            MlBackendMeta {
                os_version,
                compute_device,
            }
        }
        #[cfg(not(target_os = "macos"))]
        {
            MlBackendMeta {
                os_version: String::new(),
                compute_device: String::new(),
            }
        }
    }

    fn env_meta_for(&self, generator: MlGenerator) -> MlBackendMeta {
        #[cfg(target_os = "macos")]
        {
            let (os_version, dev) = crate::bridge::ml_env_info();
            let compute_device = match generator {
                MlGenerator::Lama => kura_core::ml_worker::inpaint::LAMA_COMPUTE_DEVICE.to_string(),
                MlGenerator::Sam2 => sam2::SAM2_COMPUTE_DEVICE.to_string(),
                MlGenerator::BiRefNet => birefnet::BIREFNET_COMPUTE_DEVICE.to_string(),
                _ => dev,
            };
            MlBackendMeta {
                os_version,
                compute_device,
            }
        }
        #[cfg(not(target_os = "macos"))]
        {
            let _ = generator;
            self.env_meta()
        }
    }

    fn run(
        &self,
        generator: MlGenerator,
        color_space: MlColorSpace,
        rgba: &[u8],
        width: u32,
        height: u32,
        model_dir: Option<&std::path::Path>,
    ) -> Result<Option<RawMask>, MlBackendError> {
        #[cfg(target_os = "macos")]
        {
            if generator == MlGenerator::BiRefNet {
                let Some(dir) = model_dir else {
                    return Err(MlBackendError::ModelUnavailable {
                        corrupt: false,
                        message: "BiRefNet モデルディレクトリが指定されていません".into(),
                    });
                };
                let stride = usize::try_from(width)
                    .ok()
                    .and_then(|w| w.checked_mul(4))
                    .ok_or_else(|| MlBackendError::Invalid("画像行幅があふれました".into()))?;
                let res = crate::bridge::ml_birefnet_run(dir, rgba, width, height, stride)
                    .map_err(map_coreml_backend_err)?;
                return Ok(res.map(|(mw, mh, pixels)| RawMask {
                    width: mw,
                    height: mh,
                    pixels,
                }));
            }
            let _ = model_dir;
            let kind = match generator {
                MlGenerator::Foreground => 1,
                MlGenerator::Person => 2,
                MlGenerator::Lama | MlGenerator::Sam2 | MlGenerator::BiRefNet => {
                    return Err(MlBackendError::Unsupported(format!(
                        "Core ML 生成器 {} の推論は未対応です",
                        generator.as_str()
                    )));
                }
            };
            let cs = match color_space {
                MlColorSpace::Srgb => 0,
                MlColorSpace::DisplayP3 => 1,
            };
            let res = crate::bridge::ml_segment_mask(kind, cs, rgba, width, height)
                .map_err(map_backend_err)?;
            Ok(res.map(|(mw, mh, pixels)| RawMask {
                width: mw,
                height: mh,
                pixels,
            }))
        }
        #[cfg(not(target_os = "macos"))]
        {
            let _ = (generator, color_space, rgba, width, height, model_dir);
            Err(MlBackendError::Unsupported(
                "この環境では Apple Vision / Core ML マスク生成を利用できません".into(),
            ))
        }
    }

    fn run_patch(
        &self,
        generator: MlGenerator,
        _color_space: MlColorSpace,
        rgba_straight: &[u8],
        mask_gray8: &[u8],
        width: u32,
        height: u32,
        model_dir: &std::path::Path,
    ) -> Result<Option<RawPatch>, MlBackendError> {
        #[cfg(target_os = "macos")]
        {
            if generator != MlGenerator::Lama {
                return Err(MlBackendError::Unsupported(format!(
                    "修復パッチ生成（{}）は未対応です",
                    generator.as_str()
                )));
            }
            let Some(bbox) =
                kura_core::ml_worker::inpaint::compute_inpaint_bbox(mask_gray8, width, height)
            else {
                return Ok(None);
            };
            let bundle_dir = model_dir.join(kura_core::ml_worker::inpaint::LAMA_BUNDLE_NAME);
            if !bundle_dir.is_dir() {
                return Err(MlBackendError::ModelUnavailable {
                    corrupt: true,
                    message: "LaMa512.mlmodelc が見つからないか破損しています".into(),
                });
            }
            let (image_chw, mask_chw) = kura_core::ml_worker::inpaint::prepare_lama_inputs(
                rgba_straight,
                mask_gray8,
                width,
                height,
                bbox,
            )
            .map_err(MlBackendError::Invalid)?;
            let rgb_chw = crate::bridge::ml_lama_run(model_dir, &image_chw, &mask_chw)
                .map_err(map_coreml_backend_err)?;
            let rgba_patch = kura_core::ml_worker::inpaint::compose_lama_patch(
                &rgb_chw, mask_gray8, width, height, bbox,
            )
            .map_err(MlBackendError::Failed)?;
            Ok(Some(RawPatch {
                bbox,
                rgba_straight: rgba_patch,
            }))
        }
        #[cfg(not(target_os = "macos"))]
        {
            let _ = (
                generator,
                rgba_straight,
                mask_gray8,
                width,
                height,
                model_dir,
            );
            Err(MlBackendError::Unsupported(
                "この環境では Core ML 修復を利用できません".into(),
            ))
        }
    }

    fn run_sam_encode(
        &self,
        generator: MlGenerator,
        _color_space: MlColorSpace,
        rgba_straight: &[u8],
        width: u32,
        height: u32,
        model_dir: &std::path::Path,
        out_emb_dir: &std::path::Path,
    ) -> Result<(), MlBackendError> {
        #[cfg(target_os = "macos")]
        {
            if generator != MlGenerator::Sam2 {
                return Err(MlBackendError::Unsupported(format!(
                    "埋め込みエンコード（{}）は未対応です",
                    generator.as_str()
                )));
            }
            if !model_dir.join(sam2::SAM2_IMAGE_ENCODER_BUNDLE).is_dir() {
                return Err(MlBackendError::ModelUnavailable {
                    corrupt: true,
                    message:
                        "SAM2_1TinyImageEncoderFLOAT16.mlmodelc が見つからないか破損しています"
                            .into(),
                });
            }
            crate::bridge::ml_sam2_encode(model_dir, rgba_straight, width, height, out_emb_dir)
                .map_err(map_coreml_backend_err)
        }
        #[cfg(not(target_os = "macos"))]
        {
            let _ = (
                generator,
                rgba_straight,
                width,
                height,
                model_dir,
                out_emb_dir,
            );
            Err(MlBackendError::Unsupported(
                "この環境では Core ML SAM 2.1 を利用できません".into(),
            ))
        }
    }

    fn run_sam_decode(
        &self,
        generator: MlGenerator,
        src_width: u32,
        src_height: u32,
        points: &[sam2::SamPoint],
        model_dir: &std::path::Path,
        emb_dir: &std::path::Path,
    ) -> Result<Option<RawMask>, MlBackendError> {
        #[cfg(target_os = "macos")]
        {
            if generator != MlGenerator::Sam2 {
                return Err(MlBackendError::Unsupported(format!(
                    "クリック選択デコード（{}）は未対応です",
                    generator.as_str()
                )));
            }
            sam2::validate_sam_points(points, src_width, src_height)
                .map_err(MlBackendError::Invalid)?;
            if !model_dir.join(sam2::SAM2_PROMPT_ENCODER_BUNDLE).is_dir()
                || !model_dir.join(sam2::SAM2_MASK_DECODER_BUNDLE).is_dir()
            {
                return Err(MlBackendError::ModelUnavailable {
                    corrupt: true,
                    message:
                        "SAM 2.1 の PromptEncoder / MaskDecoder が見つからないか破損しています"
                            .into(),
                });
            }
            let res =
                crate::bridge::ml_sam2_decode(model_dir, emb_dir, src_width, src_height, points)
                    .map_err(map_coreml_backend_err)?;
            Ok(res.map(|(mw, mh, pixels)| RawMask {
                width: mw,
                height: mh,
                pixels,
            }))
        }
        #[cfg(not(target_os = "macos"))]
        {
            let _ = (generator, src_width, src_height, points, model_dir, emb_dir);
            Err(MlBackendError::Unsupported(
                "この環境では Core ML SAM 2.1 を利用できません".into(),
            ))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(not(target_os = "macos"))]
    #[test]
    fn non_macos_backend_returns_unsupported() {
        let backend = VisionMlBackend;
        let meta = backend.env_meta();
        assert!(meta.os_version.is_empty());
        assert!(meta.compute_device.is_empty());
        let err = backend
            .run(
                MlGenerator::Foreground,
                MlColorSpace::Srgb,
                &[0; 16],
                2,
                2,
                None,
            )
            .unwrap_err();
        assert!(matches!(err, MlBackendError::Unsupported(_)));
        let patch_err = backend
            .run_patch(
                MlGenerator::Lama,
                MlColorSpace::Srgb,
                &[0; 16],
                &[0; 4],
                2,
                2,
                std::path::Path::new("/nonexistent"),
            )
            .unwrap_err();
        assert!(matches!(patch_err, MlBackendError::Unsupported(_)));
        let sam_enc_err = backend
            .run_sam_encode(
                MlGenerator::Sam2,
                MlColorSpace::Srgb,
                &[0; 16],
                2,
                2,
                std::path::Path::new("/nonexistent"),
                std::path::Path::new("/nonexistent"),
            )
            .unwrap_err();
        assert!(matches!(sam_enc_err, MlBackendError::Unsupported(_)));
        let sam_dec_err = backend
            .run_sam_decode(
                MlGenerator::Sam2,
                2,
                2,
                &[sam2::SamPoint {
                    x: 1.0,
                    y: 1.0,
                    positive: true,
                }],
                std::path::Path::new("/nonexistent"),
                std::path::Path::new("/nonexistent"),
            )
            .unwrap_err();
        assert!(matches!(sam_dec_err, MlBackendError::Unsupported(_)));
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn lama_env_meta_and_invalid_paths_and_buffers() {
        let backend = VisionMlBackend;
        let meta = backend.env_meta_for(MlGenerator::Lama);
        assert!(meta.os_version.starts_with("macOS "));
        assert_eq!(
            meta.compute_device,
            kura_core::ml_worker::inpaint::LAMA_COMPUTE_DEVICE
        );
        // 空マスクはモデル読み込み前に Ok(None) を返すこと
        let empty = backend
            .run_patch(
                MlGenerator::Lama,
                MlColorSpace::Srgb,
                &[0u8; 4 * 4 * 4],
                &[0u8; 4 * 4],
                4,
                4,
                std::path::Path::new("/nonexistent-model-dir"),
            )
            .unwrap();
        assert!(empty.is_none());
        // 不正バッファ長は Err
        assert!(
            backend
                .run_patch(
                    MlGenerator::Lama,
                    MlColorSpace::Srgb,
                    &[0u8; 8],
                    &[255u8; 4],
                    2,
                    2,
                    std::path::Path::new("/nonexistent-model-dir"),
                )
                .is_err()
        );
        // 存在しないモデルディレクトリは安全に Err を返す（パニックしない）
        assert!(
            backend
                .run_patch(
                    MlGenerator::Lama,
                    MlColorSpace::Srgb,
                    &vec![128u8; 8 * 8 * 4],
                    &[255u8; 8 * 8],
                    8,
                    8,
                    std::path::Path::new("/nonexistent-model-dir"),
                )
                .is_err()
        );
        // 未対応生成器は Unsupported
        let err = backend
            .run_patch(
                MlGenerator::Foreground,
                MlColorSpace::Srgb,
                &[0u8; 4 * 4 * 4],
                &[255u8; 4 * 4],
                4,
                4,
                std::path::Path::new("/nonexistent-model-dir"),
            )
            .unwrap_err();
        assert!(matches!(err, MlBackendError::Unsupported(_)));
    }

    /// 実機 Core ML `LaMa512.mlmodelc`（`.cpuAndGPU` 固定）のスモークテスト。
    /// `KURA_TEST_LAMA_MODEL_DIR` に `LaMa512.mlmodelc` を含むディレクトリを指定して `--ignored` 実行する。
    #[cfg(target_os = "macos")]
    #[test]
    #[ignore]
    fn lama_real_model_smoke_cpu_and_gpu() {
        let dir_str = std::env::var("KURA_TEST_LAMA_MODEL_DIR")
            .expect("KURA_TEST_LAMA_MODEL_DIR must point to directory containing LaMa512.mlmodelc");
        let model_dir = std::path::Path::new(&dir_str);
        assert!(
            model_dir.join("LaMa512.mlmodelc").is_dir(),
            "missing LaMa512.mlmodelc in {dir_str}"
        );

        let backend = VisionMlBackend;
        let meta = backend.env_meta_for(MlGenerator::Lama);
        assert!(meta.compute_device.contains("cpuAndGPU"));

        // 640×480 の明るい空色背景に、中央へ赤い四角い不要物を描いた画像
        let (w, h) = (640u32, 480u32);
        let mut rgba = vec![0u8; (w * h * 4) as usize];
        let mut mask = vec![0u8; (w * h) as usize];
        for y in 0..h {
            for x in 0..w {
                let off = ((y * w + x) * 4) as usize;
                let in_obj = (280..360).contains(&x) && (200..280).contains(&y);
                if in_obj {
                    rgba[off] = 230;
                    rgba[off + 1] = 20;
                    rgba[off + 2] = 20;
                    rgba[off + 3] = 255;
                    mask[(y * w + x) as usize] = 255;
                } else {
                    rgba[off] = 100;
                    rgba[off + 1] = 160;
                    rgba[off + 2] = 220;
                    rgba[off + 3] = 255;
                }
            }
        }
        let started = std::time::Instant::now();
        let patch = backend
            .run_patch(
                MlGenerator::Lama,
                MlColorSpace::Srgb,
                &rgba,
                &mask,
                w,
                h,
                model_dir,
            )
            .unwrap()
            .expect("expected generated LaMa patch");
        let elapsed = started.elapsed();
        let [bx, by, bw, bh] = patch.bbox;
        assert!(bw > 0 && bh > 0 && bx + bw <= w && by + bh <= h);
        assert_eq!(patch.rgba_straight.len(), (bw * bh * 4) as usize);

        // 非マスク画素は [0, 0, 0, 0] でリークゼロ、マスク内は赤い物体が背景の青系に近づくこと
        let mut sum_r = 0u64;
        let mut sum_g = 0u64;
        let mut sum_b = 0u64;
        let mut masked_count = 0u64;
        for py in 0..bh {
            for px in 0..bw {
                let m = mask[((by + py) * w + (bx + px)) as usize];
                let off = ((py * bw + px) * 4) as usize;
                let p = &patch.rgba_straight[off..off + 4];
                if m == 0 {
                    assert_eq!(p, &[0, 0, 0, 0], "non-masked pixel leaked at ({px},{py})");
                } else {
                    assert_eq!(p[3], m);
                    sum_r += u64::from(p[0]);
                    sum_g += u64::from(p[1]);
                    sum_b += u64::from(p[2]);
                    masked_count += 1;
                }
            }
        }
        let avg_r = sum_r / masked_count;
        let avg_g = sum_g / masked_count;
        let avg_b = sum_b / masked_count;
        eprintln!(
            "LaMa512 smoke ok: bbox={:?}, elapsed={:?}, avg_rgb=({avg_r},{avg_g},{avg_b}), device={}",
            patch.bbox, elapsed, meta.compute_device
        );
        // マゼンタ破損（高 R/B・低 G）や元の赤のまま（R >> B）になっていないこと
        assert!(
            avg_b > avg_r && avg_g > 80,
            "LaMa output looks corrupted or unfilled: avg_rgb=({avg_r},{avg_g},{avg_b})"
        );
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn sam2_env_meta_and_invalid_inputs() {
        let backend = VisionMlBackend;
        let meta = backend.env_meta_for(MlGenerator::Sam2);
        assert!(meta.os_version.starts_with("macOS "));
        assert_eq!(meta.compute_device, sam2::SAM2_COMPUTE_DEVICE);

        // モデル不在は ModelUnavailable { corrupt: true }
        let enc_err = backend
            .run_sam_encode(
                MlGenerator::Sam2,
                MlColorSpace::Srgb,
                &[128u8; 4 * 4 * 4],
                4,
                4,
                std::path::Path::new("/nonexistent-sam2-dir"),
                std::path::Path::new("/tmp"),
            )
            .unwrap_err();
        assert!(matches!(
            enc_err,
            MlBackendError::ModelUnavailable { corrupt: true, .. }
        ));

        // 点数 0 は Invalid
        let dec_zero = backend
            .run_sam_decode(
                MlGenerator::Sam2,
                16,
                16,
                &[],
                std::path::Path::new("/nonexistent-sam2-dir"),
                std::path::Path::new("/tmp"),
            )
            .unwrap_err();
        assert!(matches!(dec_zero, MlBackendError::Invalid(_)));

        // 点数 15 は Invalid
        let pts15: Vec<sam2::SamPoint> = (0..15)
            .map(|i| sam2::SamPoint {
                x: i as f32,
                y: 1.0,
                positive: true,
            })
            .collect();
        let dec_15 = backend
            .run_sam_decode(
                MlGenerator::Sam2,
                16,
                16,
                &pts15,
                std::path::Path::new("/nonexistent-sam2-dir"),
                std::path::Path::new("/tmp"),
            )
            .unwrap_err();
        assert!(matches!(dec_15, MlBackendError::Invalid(_)));
    }

    /// 実機 Core ML SAM 2.1 tiny 2 段階スモークテスト（ImageEncoder `.cpuAndNeuralEngine` → 8.00 MiB →
    /// PromptEncoder + MaskDecoder `.cpuOnly`、positive + negative 点プロンプト）。
    /// `KURA_TEST_SAM2_MODEL_DIR` に 3 つの `.mlmodelc` を含むディレクトリを指定して `--ignored` 実行する。
    #[cfg(target_os = "macos")]
    #[test]
    #[ignore]
    fn sam2_real_model_two_stage_smoke_ane_and_cpu() {
        let dir_str = std::env::var("KURA_TEST_SAM2_MODEL_DIR").expect(
            "KURA_TEST_SAM2_MODEL_DIR must point to directory containing SAM2_1Tiny*.mlmodelc",
        );
        let model_dir = std::path::Path::new(&dir_str);
        for bundle in [
            sam2::SAM2_IMAGE_ENCODER_BUNDLE,
            sam2::SAM2_PROMPT_ENCODER_BUNDLE,
            sam2::SAM2_MASK_DECODER_BUNDLE,
        ] {
            assert!(
                model_dir.join(bundle).is_dir(),
                "missing {bundle} in {dir_str}"
            );
        }

        let backend = VisionMlBackend;
        let meta = backend.env_meta_for(MlGenerator::Sam2);
        assert_eq!(meta.compute_device, sam2::SAM2_COMPUTE_DEVICE);

        // 640×480 の暗いスレート背景に、左右 2 つの明るい矩形（左=オレンジ, 右=青緑）を描いた合成画像
        let (w, h) = (640u32, 480u32);
        let mut rgba = vec![0u8; (w * h * 4) as usize];
        for y in 0..h {
            for x in 0..w {
                let off = ((y * w + x) * 4) as usize;
                let in_left = (100..260).contains(&x) && (140..340).contains(&y);
                let in_right = (380..540).contains(&x) && (140..340).contains(&y);
                let (r, g, b) = if in_left {
                    (240, 140, 50)
                } else if in_right {
                    (60, 210, 190)
                } else {
                    (24, 30, 42)
                };
                rgba[off] = r;
                rgba[off + 1] = g;
                rgba[off + 2] = b;
                rgba[off + 3] = 255;
            }
        }

        let emb_tmp = tempfile::tempdir().unwrap();
        let t_enc = std::time::Instant::now();
        backend
            .run_sam_encode(
                MlGenerator::Sam2,
                MlColorSpace::Srgb,
                &rgba,
                w,
                h,
                model_dir,
                emb_tmp.path(),
            )
            .unwrap();
        let enc_elapsed = t_enc.elapsed();

        // 3 つの .f16 ファイルが厳密 8.00 MiB で書かれていること
        assert_eq!(
            std::fs::metadata(emb_tmp.path().join(sam2::FEATS_S0_FILE))
                .unwrap()
                .len(),
            sam2::FEATS_S0_BYTES
        );
        assert_eq!(
            std::fs::metadata(emb_tmp.path().join(sam2::FEATS_S1_FILE))
                .unwrap()
                .len(),
            sam2::FEATS_S1_BYTES
        );
        assert_eq!(
            std::fs::metadata(emb_tmp.path().join(sam2::IMAGE_EMB_FILE))
                .unwrap()
                .len(),
            sam2::IMAGE_EMB_BYTES
        );

        // Stage 2 (1 click): 左オレンジ矩形の中心 (180, 240) を positive クリック
        let t_dec1 = std::time::Instant::now();
        let mask1 = backend
            .run_sam_decode(
                MlGenerator::Sam2,
                w,
                h,
                &[sam2::SamPoint {
                    x: 180.0,
                    y: 240.0,
                    positive: true,
                }],
                model_dir,
                emb_tmp.path(),
            )
            .unwrap()
            .expect("1-click positive mask expected");
        let dec1_elapsed = t_dec1.elapsed();
        assert_eq!((mask1.width, mask1.height), (256, 256));
        assert_eq!(mask1.pixels.len(), 256 * 256);

        let sample_at = |m: &RawMask, img_x: u32, img_y: u32| -> u8 {
            let mx = (img_x * m.width / w).min(m.width - 1);
            let my = (img_y * m.height / h).min(m.height - 1);
            m.pixels[(my * m.width + mx) as usize]
        };
        let left_v = sample_at(&mask1, 180, 240);
        let right_v = sample_at(&mask1, 460, 240);
        let bg_v = sample_at(&mask1, 20, 20);
        assert!(
            left_v >= 200 && right_v <= 50 && bg_v <= 50,
            "1-click SAM2 mask mismatch: left={left_v}, right={right_v}, bg={bg_v}"
        );

        // Stage 2 (2 clicks: positive 左 + positive 右、さらに negative で右を除外)
        let t_dec2 = std::time::Instant::now();
        let mask_both = backend
            .run_sam_decode(
                MlGenerator::Sam2,
                w,
                h,
                &[
                    sam2::SamPoint {
                        x: 180.0,
                        y: 240.0,
                        positive: true,
                    },
                    sam2::SamPoint {
                        x: 460.0,
                        y: 240.0,
                        positive: true,
                    },
                ],
                model_dir,
                emb_tmp.path(),
            )
            .unwrap()
            .expect("2-click positive mask expected");
        let dec2_elapsed = t_dec2.elapsed();
        let mask_refined = backend
            .run_sam_decode(
                MlGenerator::Sam2,
                w,
                h,
                &[
                    sam2::SamPoint {
                        x: 180.0,
                        y: 240.0,
                        positive: true,
                    },
                    sam2::SamPoint {
                        x: 460.0,
                        y: 240.0,
                        positive: false,
                    },
                ],
                model_dir,
                emb_tmp.path(),
            )
            .unwrap()
            .expect("positive+negative mask expected");
        let both_left = sample_at(&mask_both, 180, 240);
        let both_right = sample_at(&mask_both, 460, 240);
        let ref_left = sample_at(&mask_refined, 180, 240);
        let ref_right = sample_at(&mask_refined, 460, 240);
        let ref_bg = sample_at(&mask_refined, 20, 20);
        eprintln!(
            "SAM 2.1 tiny smoke ok: enc={enc_elapsed:?}, dec1={dec1_elapsed:?}, dec2={dec2_elapsed:?}, \
             1click=(L:{left_v},R:{right_v},BG:{bg_v}), both=(L:{both_left},R:{both_right}), \
             pos+neg=(L:{ref_left},R:{ref_right},BG:{ref_bg}), device={}",
            meta.compute_device
        );
        assert!(
            both_left >= 180 && both_right >= 180,
            "2-positive mask should cover both rects: left={both_left}, right={both_right}"
        );
        assert!(
            ref_left >= 200 && ref_right <= 50 && ref_bg <= 50,
            "pos+neg mask mismatch: left={ref_left}, right={ref_right}, bg={ref_bg}"
        );
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn vision_ml_env_meta_and_invalid_inputs_and_solid_empty_and_synthetic_foreground() {
        let backend = VisionMlBackend;

        // 1. 環境メタデータが取得できること
        let meta = backend.env_meta();
        assert!(
            meta.os_version.starts_with("macOS "),
            "unexpected os_version: {}",
            meta.os_version
        );
        assert_eq!(meta.compute_device, "Apple Vision");

        // 2. 不正寸法・不足バッファはクラッシュせず Err を返す
        assert!(
            backend
                .run(MlGenerator::Foreground, MlColorSpace::Srgb, &[], 0, 0, None)
                .is_err()
        );
        assert!(
            backend
                .run(
                    MlGenerator::Foreground,
                    MlColorSpace::Srgb,
                    &[0u8; 8],
                    8,
                    8,
                    None,
                )
                .is_err()
        );

        // 3. 一様単色画像は前景・人物ともにクラッシュせず Ok(None)（または全 0 なら None）
        let solid = vec![128u8; 128 * 128 * 4];
        assert_eq!(
            backend
                .run(
                    MlGenerator::Foreground,
                    MlColorSpace::Srgb,
                    &solid,
                    128,
                    128,
                    None,
                )
                .unwrap(),
            None
        );
        assert_eq!(
            backend
                .run(
                    MlGenerator::Person,
                    MlColorSpace::Srgb,
                    &solid,
                    128,
                    128,
                    None,
                )
                .unwrap(),
            None
        );

        // 4. 明瞭な前景物体（暗い風景の上に立体感ある明るい球体＋影）で vision.foreground/1 を実機検証
        //    さらに Display P3 色空間指定・`ml_worker::child::serve_with` 経由の Gray8 PNG 符号化まで通す
        let (w, h) = (512u32, 384u32);
        let mut img = vec![0u8; (w * h * 4) as usize];
        let (cx, cy, rad) = (256.0_f64, 192.0_f64, 96.0_f64);
        for y in 0..h {
            for x in 0..w {
                let off = ((y * w + x) * 4) as usize;
                let dx = f64::from(x) - cx;
                let dy = f64::from(y) - cy;
                let d2 = dx * dx + dy * dy;
                let (r, g, b) = if d2 <= rad * rad {
                    // 陰影のある鮮やかなオレンジ球体（明瞭な前景被写体）
                    let z = (rad * rad - d2).sqrt() / rad;
                    let lx = (-0.4 * (dx / rad) - 0.5 * (dy / rad) + 0.75 * z).clamp(0.15, 1.0);
                    ((245.0 * lx) as u8, (120.0 * lx) as u8, (55.0 * lx) as u8)
                } else {
                    // 穏やかな暗青グレーの単調背景
                    let t = f64::from(y) / f64::from(h);
                    (
                        (24.0 + 18.0 * t) as u8,
                        (32.0 + 22.0 * t) as u8,
                        (44.0 + 26.0 * t) as u8,
                    )
                };
                img[off] = r;
                img[off + 1] = g;
                img[off + 2] = b;
                img[off + 3] = 255;
            }
        }
        let fg = backend
            .run(
                MlGenerator::Foreground,
                MlColorSpace::DisplayP3,
                &img,
                w,
                h,
                None,
            )
            .unwrap()
            .expect("明瞭な前景球体が検出されるはず");
        assert_eq!((fg.width, fg.height), (w, h));
        assert_eq!(fg.pixels.len(), (w * h) as usize);
        let center_alpha = fg.pixels[((192 * w) + 256) as usize];
        let corner_alpha = fg.pixels[0];
        assert!(
            center_alpha >= 128 && corner_alpha <= 64,
            "前景マスクの内外が合いません: center={center_alpha}, corner={corner_alpha}"
        );

        // 5. vision.person/1 が正常実行できること（球体のみなので未検出または有効な Gray8 寸法）
        let person = backend
            .run(MlGenerator::Person, MlColorSpace::Srgb, &img, w, h, None)
            .unwrap();
        if let Some(p) = person {
            assert!(p.width > 0 && p.height > 0);
            assert_eq!(p.pixels.len(), (p.width * p.height) as usize);
        }

        // 6. child::serve_with を経由して決定的 Gray8 PNG まで通し動作すること
        let dir = tempfile::tempdir().unwrap();
        let in_path = dir.path().join("in.raw");
        let out_path = dir.path().join("out.png");
        std::fs::write(&in_path, &img).unwrap();
        let stamp = kura_core::ml_worker::build_stamp();
        let req = kura_core::ml_worker::wire::RequestHead {
            protocol: kura_core::ml_worker::wire::PROTOCOL_VERSION,
            stamp: stamp.clone(),
            generator: MlGenerator::Foreground.as_str().into(),
            params: serde_json::json!({}),
            width: w,
            height: h,
            color_space: MlColorSpace::DisplayP3,
            input_path: in_path.to_string_lossy().into_owned(),
            output_path: out_path.to_string_lossy().into_owned(),
            deadline_ms: 15_000,
            output_kind: kura_core::ml_worker::wire::MlOutputKind::MaskGray8,
            model_dir: None,
            mask_path: None,
            embedding_dir: None,
        };
        let mut req_buf = Vec::new();
        kura_core::ml_worker::wire::write_request(&mut req_buf, &req).unwrap();
        let mut reply_buf = Vec::new();
        kura_core::ml_worker::child::serve_with(
            &backend,
            &stamp,
            &mut req_buf.as_slice(),
            &mut reply_buf,
        )
        .unwrap();
        let mut reader = kura_core::ml_worker::wire::ReplyReader::new(&stamp);
        reader.push(&reply_buf).unwrap();
        let reply = reader.finish().unwrap();
        assert_eq!(reply.status, kura_core::ml_worker::wire::ReplyStatus::Ok);
        assert_eq!((reply.width, reply.height), (w, h));
        assert!(reply.non_zero_pixels > 0);
        assert!(out_path.is_file());

        // 7. 64 バイト境界非整列の奇数寸法（333×251）で CoreVideo の行パディング（bytesPerRow > width）を
        //    経由しても行ストライドずれなく前景・人物とも安全に処理できること
        let (ow, oh) = (333u32, 251u32);
        let mut odd_img = vec![0u8; (ow * oh * 4) as usize];
        let (ocx, ocy, orad) = (166.5_f64, 125.5_f64, 64.0_f64);
        for y in 0..oh {
            for x in 0..ow {
                let off = ((y * ow + x) * 4) as usize;
                let dx = f64::from(x) - ocx;
                let dy = f64::from(y) - ocy;
                let d2 = dx * dx + dy * dy;
                let (r, g, b) = if d2 <= orad * orad {
                    let z = (orad * orad - d2).sqrt() / orad;
                    let lx = (-0.4 * (dx / orad) - 0.5 * (dy / orad) + 0.75 * z).clamp(0.15, 1.0);
                    ((245.0 * lx) as u8, (120.0 * lx) as u8, (55.0 * lx) as u8)
                } else {
                    let t = f64::from(y) / f64::from(oh);
                    (
                        (24.0 + 18.0 * t) as u8,
                        (32.0 + 22.0 * t) as u8,
                        (44.0 + 26.0 * t) as u8,
                    )
                };
                odd_img[off] = r;
                odd_img[off + 1] = g;
                odd_img[off + 2] = b;
                odd_img[off + 3] = 255;
            }
        }
        let odd_fg = backend
            .run(
                MlGenerator::Foreground,
                MlColorSpace::Srgb,
                &odd_img,
                ow,
                oh,
                None,
            )
            .unwrap()
            .expect("非整列奇数寸法 333×251 でも前景球体が検出されるはず");
        assert_eq!((odd_fg.width, odd_fg.height), (ow, oh));
        assert_eq!(odd_fg.pixels.len(), (ow * oh) as usize);
        let odd_center = odd_fg.pixels[((oh / 2) * ow + (ow / 2)) as usize];
        let corners = [
            odd_fg.pixels[0],
            odd_fg.pixels[(ow - 1) as usize],
            odd_fg.pixels[((oh - 1) * ow) as usize],
            odd_fg.pixels[(oh * ow - 1) as usize],
        ];
        assert!(
            odd_center >= 128 && corners.iter().all(|&c| c <= 64),
            "333×251 行ストライドずれ疑い: center={odd_center}, corners={corners:?}"
        );
        let odd_person = backend
            .run(
                MlGenerator::Person,
                MlColorSpace::Srgb,
                &odd_img,
                ow,
                oh,
                None,
            )
            .unwrap();
        if let Some(p) = odd_person {
            assert!(p.width > 0 && p.height > 0);
            assert_eq!(p.pixels.len(), (p.width * p.height) as usize);
        }
    }

    /// 実機 M4 Max 向け BiRefNet-lite（`.cpuAndGPU` 固定）スモークテスト（M32b-4）。
    /// `KURA_TEST_BIREFNET_MODEL_DIR` に `birefnet-lite.mlmodelc` を含むディレクトリを指定して `--ignored` 実行する。
    #[cfg(target_os = "macos")]
    #[test]
    #[ignore]
    fn real_birefnet_coreml_cpu_and_gpu_smoke_test() {
        let dir_str = std::env::var("KURA_TEST_BIREFNET_MODEL_DIR").expect(
            "KURA_TEST_BIREFNET_MODEL_DIR must point to directory containing birefnet-lite.mlmodelc",
        );
        let model_dir = std::path::PathBuf::from(dir_str);
        assert!(
            model_dir.join(birefnet::BIREFNET_BUNDLE_NAME).is_dir(),
            "missing {} in {}",
            birefnet::BIREFNET_BUNDLE_NAME,
            model_dir.display()
        );

        let backend = VisionMlBackend;
        let meta = backend.env_meta_for(MlGenerator::BiRefNet);
        assert_eq!(meta.compute_device, birefnet::BIREFNET_COMPUTE_DEVICE);

        // 暗い背景上に明瞭な立体楕円被写体（ストレート RGBA8）を描画
        let (w, h) = (512u32, 384u32);
        let mut rgba = vec![0u8; (w * h * 4) as usize];
        let (cx, cy, rx, ry) = (256.0_f64, 192.0_f64, 105.0_f64, 118.0_f64);
        for y in 0..h {
            for x in 0..w {
                let off = ((y * w + x) * 4) as usize;
                let nx = (f64::from(x) - cx) / rx;
                let ny = (f64::from(y) - cy) / ry;
                let d2 = nx * nx + ny * ny;
                let (r, g, b) = if d2 <= 1.0 {
                    let z = (1.0 - d2).sqrt();
                    let lx = (-0.35 * nx - 0.45 * ny + 0.8 * z).clamp(0.18, 1.0);
                    (
                        (242.0 * lx).round() as u8,
                        (118.0 * lx).round() as u8,
                        (62.0 * lx).round() as u8,
                    )
                } else {
                    (18, 22, 30)
                };
                rgba[off] = r;
                rgba[off + 1] = g;
                rgba[off + 2] = b;
                rgba[off + 3] = 255;
            }
        }

        // ウォームアップ 1 回
        let _ = backend
            .run(
                MlGenerator::BiRefNet,
                MlColorSpace::Srgb,
                &rgba,
                w,
                h,
                Some(&model_dir),
            )
            .unwrap()
            .expect("warmup should detect oval subject");

        // 計測実行（< 500ms）
        let t0 = std::time::Instant::now();
        let mask = backend
            .run(
                MlGenerator::BiRefNet,
                MlColorSpace::Srgb,
                &rgba,
                w,
                h,
                Some(&model_dir),
            )
            .unwrap()
            .expect("BiRefNet should detect oval subject");
        let elapsed_ms = t0.elapsed().as_secs_f64() * 1000.0;
        assert_eq!((mask.width, mask.height), (1024, 1024));
        assert_eq!(mask.pixels.len(), 1024 * 1024);

        let fg_center = mask.pixels[512 * 1024 + 512];
        let bg_corner = mask.pixels[0];
        let soft_edge_count = mask
            .pixels
            .iter()
            .filter(|&&v| (3..=254).contains(&v))
            .count();
        eprintln!(
            "BiRefNet M4 Max smoke: elapsed={elapsed_ms:.1}ms, fg_center={fg_center}, bg_corner={bg_corner}, soft_edge_count={soft_edge_count}"
        );
        assert!(
            fg_center >= 240,
            "前景中央のアルファ値が低すぎます: {fg_center}"
        );
        assert_eq!(bg_corner, 0, "背景四隅は厳密に 0 であるべき: {bg_corner}");
        assert!(
            soft_edge_count > 0,
            "柔らかいエッジ画素（3..=254）が含まれるべき"
        );
        assert!(
            elapsed_ms < 500.0,
            "M4 Max 実機推論が遅すぎます: {elapsed_ms:.1}ms"
        );
    }
}
