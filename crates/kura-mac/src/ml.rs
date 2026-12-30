//! Apple Vision による前景被写体・人物マスク生成（M26 段 2。`kura_core::ml_worker::MlBackend` の macOS 実装）。
//!
//! macOS 以外では「利用できません」を返す空の実装になり、ワークスペース全体および Ubuntu `minimal` CI が
//! 警告ゼロでビルドできる。

use kura_core::ml_worker::{
    MlBackend, MlBackendError, MlBackendMeta, MlColorSpace, MlGenerator, RawMask,
};

/// Apple Vision（`VNGenerateForegroundInstanceMaskRequest` / `VNGeneratePersonSegmentationRequest`）を
/// 駆動する [`MlBackend`] 実装。別プロセス働き手 `--kura-ml-worker` 内でのみ実行する。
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

    fn run(
        &self,
        generator: MlGenerator,
        color_space: MlColorSpace,
        rgba: &[u8],
        width: u32,
        height: u32,
    ) -> Result<Option<RawMask>, MlBackendError> {
        #[cfg(target_os = "macos")]
        {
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
            let res = crate::bridge::ml_segment_mask(kind, cs, rgba, width, height).map_err(
                |e| match e {
                    kura_engine::codec::platform::BackendError::Unsupported(m) => {
                        MlBackendError::Unsupported(m)
                    }
                    kura_engine::codec::platform::BackendError::Invalid(m) => {
                        MlBackendError::Invalid(m)
                    }
                    kura_engine::codec::platform::BackendError::Limit(m) => {
                        MlBackendError::Limit(m)
                    }
                    kura_engine::codec::platform::BackendError::Failed(m)
                    | kura_engine::codec::platform::BackendError::Mismatch(m) => {
                        MlBackendError::Failed(m)
                    }
                    kura_engine::codec::platform::BackendError::Canceled => {
                        MlBackendError::Failed("中止しました".into())
                    }
                },
            )?;
            Ok(res.map(|(mw, mh, pixels)| RawMask {
                width: mw,
                height: mh,
                pixels,
            }))
        }
        #[cfg(not(target_os = "macos"))]
        {
            let _ = (generator, color_space, rgba, width, height);
            Err(MlBackendError::Unsupported(
                "この環境では Apple Vision マスク生成を利用できません".into(),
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
            .run(MlGenerator::Foreground, MlColorSpace::Srgb, &[0; 16], 2, 2)
            .unwrap_err();
        assert!(matches!(err, MlBackendError::Unsupported(_)));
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
                .run(MlGenerator::Foreground, MlColorSpace::Srgb, &[], 0, 0)
                .is_err()
        );
        assert!(
            backend
                .run(MlGenerator::Foreground, MlColorSpace::Srgb, &[0u8; 8], 8, 8)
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
                    128
                )
                .unwrap(),
            None
        );
        assert_eq!(
            backend
                .run(MlGenerator::Person, MlColorSpace::Srgb, &solid, 128, 128)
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
            .run(MlGenerator::Foreground, MlColorSpace::DisplayP3, &img, w, h)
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
            .run(MlGenerator::Person, MlColorSpace::Srgb, &img, w, h)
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
            .run(MlGenerator::Person, MlColorSpace::Srgb, &odd_img, ow, oh)
            .unwrap();
        if let Some(p) = odd_person {
            assert!(p.width > 0 && p.height > 0);
            assert_eq!(p.pixels.len(), (p.width * p.height) as usize);
        }
    }
}
