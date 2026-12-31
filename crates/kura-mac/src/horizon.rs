//! Vision の `VNDetectHorizonRequest` による水平線検出（M19 段 7。`kura_core::edit::HorizonDetector` の macOS 実装）。
//!
//! macOS 以外では「利用できません」を返す空の実装になり、ワークスペース全体がビルドできる。

use kura_core::edit::{HorizonDetector, HorizonSuggestion};

/// 採用する最小信頼度（0〜1）。これ未満は未検出として扱う。
const MIN_CONFIDENCE: f32 = 0.25;

/// Vision の `VNDetectHorizonRequest` を使った水平線検出器。
#[derive(Debug, Clone, Copy, Default)]
pub struct MacHorizonDetector;

/// ラジアン（時計回り正）を `[-180, 180]` 度の `0.1°` 刻みへ正規化する（非有限なら None）。
fn normalize_deg(rad: f64) -> Option<f64> {
    if !rad.is_finite() {
        return None;
    }
    let mut deg = rad.to_degrees() % 360.0;
    if deg > 180.0 {
        deg -= 360.0;
    } else if deg < -180.0 {
        deg += 360.0;
    }
    let rounded = (deg * 10.0).round() / 10.0;
    Some(if rounded == 0.0 { 0.0 } else { rounded })
}

impl HorizonDetector for MacHorizonDetector {
    fn detect_horizon(
        &self,
        rgba: &[u8],
        width: u32,
        height: u32,
    ) -> Result<Option<HorizonSuggestion>, String> {
        #[cfg(target_os = "macos")]
        {
            let Some((rad, confidence)) = crate::bridge::detect_horizon_rgba8(rgba, width, height)
                .map_err(|e| match e {
                    kura_engine::codec::platform::BackendError::Unsupported(m)
                    | kura_engine::codec::platform::BackendError::Failed(m)
                    | kura_engine::codec::platform::BackendError::Invalid(m)
                    | kura_engine::codec::platform::BackendError::Mismatch(m)
                    | kura_engine::codec::platform::BackendError::Limit(m) => m,
                    kura_engine::codec::platform::BackendError::Canceled => "中止しました".into(),
                })?
            else {
                return Ok(None);
            };
            if !confidence.is_finite() || confidence < MIN_CONFIDENCE {
                return Ok(None);
            }
            let Some(angle_deg) = normalize_deg(rad) else {
                return Ok(None);
            };
            Ok(Some(HorizonSuggestion {
                angle_deg,
                confidence,
            }))
        }
        #[cfg(not(target_os = "macos"))]
        {
            let _ = (rgba, width, height);
            Err("この環境では水平検出を利用できません".into())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalize_deg_wraps_and_rounds_to_tenth() {
        assert_eq!(normalize_deg(0.0), Some(0.0));
        assert_eq!(normalize_deg(-0.0), Some(0.0));
        assert_eq!(normalize_deg(7.24_f64.to_radians()), Some(7.2));
        assert_eq!(normalize_deg((-7.26_f64).to_radians()), Some(-7.3));
        assert_eq!(normalize_deg(185.0_f64.to_radians()), Some(-175.0));
        assert_eq!(normalize_deg(f64::NAN), None);
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn vision_horizon_round_trip_levels_tilted_synthetic_images() {
        use std::collections::BTreeMap;
        use std::sync::Arc;

        use kura_engine::doc::{Graph, InputId};
        use kura_engine::geom::IRect;
        use kura_engine::op::Op;
        use kura_engine::ops::image::rotate::Rotate;
        use kura_engine::render::{Engine, InputValue};
        use kura_engine::value::{Image, ImageMeta, PixelFormat, Raster, Value};
        use kura_engine::{Digest, NoMonitor};
        use serde_json::json;

        // 水平線が明瞭な 640×480 の合成風景画像（上半分：空グラデーション＋薄い雲、下半分：暗い海＋波の横筋）
        let (w, h) = (640u32, 480u32);
        let mut base_rgba = vec![0u8; (w * h * 4) as usize];
        for y in 0..h {
            for x in 0..w {
                let off = ((y * w + x) * 4) as usize;
                let (r, g, b) = if y < h / 2 {
                    // 明るい青空（上ほど少し濃く、地平線付近は明るく）
                    let t = f64::from(y) / f64::from(h / 2);
                    let r = (130.0 + 95.0 * t) as u8;
                    let g = (175.0 + 60.0 * t) as u8;
                    let b = (225.0 + 25.0 * t) as u8;
                    (r, g, b)
                } else {
                    // 暗い海（地平線直下に鋭い明暗差＋緩やかな横筋）
                    let dy = y - h / 2;
                    let wave = if (dy % 12) < 3 { 10u8 } else { 0u8 };
                    let t = f64::from(dy) / f64::from(h / 2);
                    let r = (28.0 + 16.0 * (1.0 - t)) as u8 + wave / 2;
                    let g = (52.0 + 22.0 * (1.0 - t)) as u8 + wave;
                    let b = (78.0 + 28.0 * (1.0 - t)) as u8 + wave;
                    (r, g, b)
                };
                base_rgba[off] = r;
                base_rgba[off + 1] = g;
                base_rgba[off + 2] = b;
                base_rgba[off + 3] = 255;
            }
        }
        let base_val = Value::Image(Arc::new(Image {
            px: Raster::from_rows(w, h, PixelFormat::Rgba8, None, &base_rgba).unwrap(),
            meta: ImageMeta::default(),
        }));
        let engine = Engine::new().unwrap();
        let rotate_image = |src: &Value, angle: f64| -> (Value, Vec<u8>, u32, u32) {
            let mut g = Graph::new_single();
            g.push_linear(
                Rotate::ID,
                1,
                json!({ "angle": angle, "canvas": "crop", "filter": "bilinear" }),
                0,
            )
            .unwrap();
            let mut inputs = BTreeMap::new();
            inputs.insert(
                InputId(0),
                InputValue {
                    value: src.clone(),
                    source: Digest([0; 32]),
                },
            );
            let shapes = inputs.iter().map(|(&k, v)| (k, v.value.shape())).collect();
            let plan = engine.compile(&g, &shapes).unwrap();
            let out = engine.render(&plan, &inputs, &NoMonitor).unwrap();
            let val = out.outputs[0].value.clone();
            let Value::Image(img) = &val else {
                panic!("image expected");
            };
            let (ow, oh) = (img.px.width(), img.px.height());
            let mut buf = vec![0u8; (ow * oh * 4) as usize];
            img.px
                .read_rect(IRect::new(0, 0, ow, oh), &mut buf)
                .unwrap();
            (val, buf, ow, oh)
        };

        let det = MacHorizonDetector;
        // 元の画像を +7.0° / -7.0° 傾けた 2 枚それぞれについて、
        // 提案角は元の傾きを打ち消す逆符号（-7.0° ± 1.5° / +7.0° ± 1.5°）で、
        // 提案角を image.rotate へ適用した結果を再検出すると |残留角| < 1.5° になることを実機検証する。
        for tilt in [7.0_f64, -7.0_f64] {
            let (tilted_val, tilted_rgba, tw, th) = rotate_image(&base_val, tilt);
            let got = det
                .detect_horizon(&tilted_rgba, tw, th)
                .unwrap()
                .unwrap_or_else(|| panic!("tilt={tilt} で水平線が検出されませんでした"));
            let want = -tilt;
            assert!(
                (got.angle_deg - want).abs() <= 1.5,
                "tilt={tilt}: expected correction ≈ {want}°, got {:?} (符号・精度確認)",
                got
            );
            let (_leveled_val, leveled_rgba, lw, lh) = rotate_image(&tilted_val, got.angle_deg);
            if let Some(residual) = det.detect_horizon(&leveled_rgba, lw, lh).unwrap() {
                assert!(
                    residual.angle_deg.abs() < 1.5,
                    "tilt={tilt}: 補正後の残留角が大きすぎます: {:?}",
                    residual
                );
            }
        }

        // 一様単色画像は未検出（Ok(None)）
        let solid = vec![128u8; 64 * 64 * 4];
        assert_eq!(det.detect_horizon(&solid, 64, 64).unwrap(), None);

        // 不正サイズ・不足バッファはクラッシュせず Err を返す
        assert!(det.detect_horizon(&[0u8; 16], 4, 4).is_err());
        assert!(det.detect_horizon(&[0u8; 10], 64, 64).is_err());
    }
}
