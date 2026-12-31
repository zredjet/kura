//! Core ML `LaMa512` 内容に応じた修復の決定的クロップ・リサイズ・パッチ合成（M32b-2。ADR-289）。
//!
//! macOS Swift バックエンド（`kura-mac`）と OS 非依存テストワーカー（`kura-ml-worker`）および
//! エディタ側キャッシュキー算出（`edit::editor::ml`）がこの同一実装を共有するため、
//! 幾何・前処理・出力形式の食い違いが起きない。
//!
//! 画素規約（`kura-engine` の `png-kura-enc/1`・`layer.blend` v2 と一致）：
//! - 入出力 RGBA8 はすべて **ストレートアルファ**（非乗算）。
//! - 出力パッチの `mask == 0` 画素は厳密に `[0, 0, 0, 0]`（RGB 漏洩ゼロ）とし、
//!   `layer.blend(Normal, Over, opacity=1.0, offset=(bx, by))` で合成した際に非マスク画素が
//!   1 ビット完全不変かつ半透明境界に暗縁が出ないようにする。

use kura_engine::codec::try_vec;

use super::wire::{MAX_DIM, MAX_PIXELS};

/// LaMa512 の固定入力・出力辺長。
pub const LAMA_SIZE: u32 = 512;
/// LaMa512 の 1 チャンネル要素数（`512 * 512`）。
pub const LAMA_PLANE_LEN: usize = (LAMA_SIZE as usize) * (LAMA_SIZE as usize);
/// LaMa512 の 3 チャンネル CHW 要素数（`3 * 512 * 512`）。
pub const LAMA_RGB_LEN: usize = 3 * LAMA_PLANE_LEN;
/// 正規 `params_json` に記録する前処理バージョン。
pub const INPAINT_PREPROCESS_VERSION: u32 = 1;
/// `model_dir` 配下に期待するコンパイル済みモデルバンドル名。
pub const LAMA_BUNDLE_NAME: &str = "LaMa512.mlmodelc";
/// `edit_ml_assets.compute_device` 記録用の装置表記。
pub const LAMA_COMPUTE_DEVICE: &str = "Core ML (LaMa512, cpuAndGPU)";

/// LaMa512 マスク縮小後の境界膨張半径（512×512 スケール上の px）。
const LAMA_MASK_DILATE_RADIUS: usize = 2;
/// クロップ最小余白（元画像 px）。
const MIN_CONTEXT_PAD: u64 = 64;

/// `bbox = [bx, by, bw, bh]` が `img_w × img_h` 内に厳密に収まるか検証する。
pub fn validate_patch_bbox(bbox: [u32; 4], img_w: u32, img_h: u32) -> Result<(), String> {
    let [bx, by, bw, bh] = bbox;
    if bw == 0 || bh == 0 {
        return Err("修復パッチの幅または高さが 0 です".into());
    }
    if u64::from(bx).saturating_add(u64::from(bw)) > u64::from(img_w)
        || u64::from(by).saturating_add(u64::from(bh)) > u64::from(img_h)
    {
        return Err(format!(
            "修復パッチ矩形 [{bx}, {by}, {bw}, {bh}] が画像寸法 {img_w}×{img_h} の外にはみ出しています"
        ));
    }
    Ok(())
}

/// `Gray8` マスクから非ゼロ領域のタイト外接矩形を算出し、周辺文脈を含めた
/// 決定的クロップ矩形 `[bx, by, bw, bh]` を返す。全画素 0 なら `None`。
pub fn compute_inpaint_bbox(mask: &[u8], width: u32, height: u32) -> Option<[u32; 4]> {
    if width == 0 || height == 0 {
        return None;
    }
    let w = width as usize;
    let h = height as usize;
    if mask.len() != w.checked_mul(h)? {
        return None;
    }
    let mut mx0 = width;
    let mut my0 = height;
    let mut mx1 = 0u32;
    let mut my1 = 0u32;
    for y in 0..h {
        let row = &mask[y * w..(y + 1) * w];
        for (x, &v) in row.iter().enumerate() {
            if v > 0 {
                let xu = x as u32;
                let yu = y as u32;
                mx0 = mx0.min(xu);
                my0 = my0.min(yu);
                mx1 = mx1.max(xu + 1);
                my1 = my1.max(yu + 1);
            }
        }
    }
    if mx1 <= mx0 || my1 <= my0 {
        return None;
    }

    let mw = u64::from(mx1 - mx0);
    let mh = u64::from(my1 - my0);
    let m_max = mw.max(mh);
    let pad = MIN_CONTEXT_PAD.max(m_max / 2);
    let side = m_max
        .saturating_add(pad.saturating_mul(2))
        .max(u64::from(LAMA_SIZE));

    let bw = side.min(u64::from(width)) as u32;
    let bh = side.min(u64::from(height)) as u32;

    // マスク中心に揃えて元画像 `[0, width - bw] × [0, height - bh]` へクランプ
    let cx2 = i128::from(mx0) + i128::from(mx1);
    let cy2 = i128::from(my0) + i128::from(my1);
    let bx = (cx2 / 2 - i128::from(bw) / 2).clamp(0, i128::from(width - bw)) as u32;
    let by = (cy2 / 2 - i128::from(bh) / 2).clamp(0, i128::from(height - bh)) as u32;

    Some([bx, by, bw, bh])
}

/// `edit_ml_assets` キャッシュキー用の正規 `params_json`（キーは辞書順固定、`serde_json` 経由で安全直列化）。
pub fn inpaint_params_json(bbox: [u32; 4], mask_digest: &[u8; 32], model_sha256: &str) -> String {
    #[derive(serde::Serialize)]
    #[serde(rename_all = "camelCase")]
    struct InpaintParams<'a> {
        bbox: [u32; 4],
        mask_digest: &'a str,
        model_sha256: &'a str,
        preprocess_version: u32,
    }
    let mask_hex = blake3::Hash::from(*mask_digest).to_hex();
    let payload = InpaintParams {
        bbox,
        mask_digest: mask_hex.as_str(),
        model_sha256,
        preprocess_version: INPAINT_PREPROCESS_VERSION,
    };
    serde_json::to_string(&payload).unwrap_or_else(|_| "{}".to_string())
}

fn validate_canvas(
    rgba_len: Option<usize>,
    mask_len: usize,
    width: u32,
    height: u32,
) -> Result<(), String> {
    if width == 0 || height == 0 || width > MAX_DIM || height > MAX_DIM {
        return Err(format!("画像寸法 {width}×{height} が範囲外です"));
    }
    let pixels = u64::from(width).saturating_mul(u64::from(height));
    if pixels > MAX_PIXELS {
        return Err(format!("画像画素数 {pixels} が上限を超えています"));
    }
    let expected_mask =
        usize::try_from(pixels).map_err(|_| "画像画素数が扱えません".to_string())?;
    if mask_len != expected_mask {
        return Err(format!(
            "補助マスクのバイト長が寸法と一致しません（期待 {expected_mask}、実測 {mask_len}）"
        ));
    }
    if let Some(len) = rgba_len {
        let expected_rgba = expected_mask
            .checked_mul(4)
            .ok_or_else(|| "入力 RGBA8 サイズが扱えません".to_string())?;
        if len != expected_rgba {
            return Err(format!(
                "入力 RGBA8 のバイト長が寸法と一致しません（期待 {expected_rgba}、実測 {len}）"
            ));
        }
    }
    Ok(())
}

/// 512×512 二値マスク（`0.0` / `1.0`）を Chebyshev 半径 `radius` で穏やかに膨張させる。
fn dilate_binary_mask_512(src: &[f32], radius: usize) -> Result<Vec<f32>, String> {
    if radius == 0 {
        return Ok(src.to_vec());
    }
    let s = LAMA_SIZE as usize;
    let mut horiz = try_vec(LAMA_PLANE_LEN, 0.0_f32)
        .map_err(|e| format!("マスク膨張作業領域を確保できません: {e}"))?;
    for y in 0..s {
        let row = y * s;
        for x in 0..s {
            let x0 = x.saturating_sub(radius);
            let x1 = (x + radius + 1).min(s);
            let mut hit = false;
            for sx in x0..x1 {
                if src[row + sx] > 0.0 {
                    hit = true;
                    break;
                }
            }
            if hit {
                horiz[row + x] = 1.0;
            }
        }
    }
    let mut out = try_vec(LAMA_PLANE_LEN, 0.0_f32)
        .map_err(|e| format!("マスク膨張出力領域を確保できません: {e}"))?;
    for y in 0..s {
        let y0 = y.saturating_sub(radius);
        let y1 = (y + radius + 1).min(s);
        for x in 0..s {
            let mut hit = false;
            for sy in y0..y1 {
                if horiz[sy * s + x] > 0.0 {
                    hit = true;
                    break;
                }
            }
            if hit {
                out[y * s + x] = 1.0;
            }
        }
    }
    Ok(out)
}

/// ストレート `Rgba8`（`width × height`）と `Gray8` マスクから、LaMa512 入力用の
/// `(image_chw_512, mask_chw_512)`（`Float32`、`[0.0, 1.0]`）を決定的に生成する。
pub fn prepare_lama_inputs(
    rgba_straight: &[u8],
    mask: &[u8],
    width: u32,
    height: u32,
    bbox: [u32; 4],
) -> Result<(Vec<f32>, Vec<f32>), String> {
    validate_canvas(Some(rgba_straight.len()), mask.len(), width, height)?;
    validate_patch_bbox(bbox, width, height)?;

    let [bx, by, bw, bh] = bbox;
    let w_usize = width as usize;
    let s = LAMA_SIZE as usize;
    let s_f = LAMA_SIZE as f64;
    let bw_f = f64::from(bw);
    let bh_f = f64::from(bh);

    // 1. クロップマスクを 512×512 へ保守的にリサイズ（縮小時は max-pool で 1px 細線消失を防ぐ）
    let mut mask_raw = try_vec(LAMA_PLANE_LEN, 0.0_f32)
        .map_err(|e| format!("LaMa マスク領域を確保できません: {e}"))?;
    let downscale_x = bw > LAMA_SIZE;
    let downscale_y = bh > LAMA_SIZE;
    for y in 0..s {
        let (sy0, sy1) = if downscale_y {
            let a = (u64::from(y as u32) * u64::from(bh) / u64::from(LAMA_SIZE)) as usize;
            let b = ((u64::from(y as u32 + 1) * u64::from(bh)).div_ceil(u64::from(LAMA_SIZE)))
                .min(u64::from(bh)) as usize;
            (a, b.max(a + 1).min(bh as usize))
        } else {
            let sy = ((y as u64 * u64::from(bh)) / u64::from(LAMA_SIZE)) as usize;
            let sy = sy.min(bh as usize - 1);
            (sy, sy + 1)
        };
        for x in 0..s {
            let (sx0, sx1) = if downscale_x {
                let a = (u64::from(x as u32) * u64::from(bw) / u64::from(LAMA_SIZE)) as usize;
                let b = ((u64::from(x as u32 + 1) * u64::from(bw)).div_ceil(u64::from(LAMA_SIZE)))
                    .min(u64::from(bw)) as usize;
                (a, b.max(a + 1).min(bw as usize))
            } else {
                let sx = ((x as u64 * u64::from(bw)) / u64::from(LAMA_SIZE)) as usize;
                let sx = sx.min(bw as usize - 1);
                (sx, sx + 1)
            };
            let mut hit = false;
            'pool: for py in sy0..sy1 {
                let row = (by as usize + py) * w_usize + bx as usize;
                for px in sx0..sx1 {
                    if mask[row + px] > 0 {
                        hit = true;
                        break 'pool;
                    }
                }
            }
            if hit {
                mask_raw[y * s + x] = 1.0;
            }
        }
    }
    let mut mask_chw = dilate_binary_mask_512(&mask_raw, LAMA_MASK_DILATE_RADIUS)?;
    drop(mask_raw);

    // 2. クロップ RGB を 512×512 ストレート RGB [0,1] CHW へ変換：
    //    - 縮小軸は面積（ボックス）平均、拡大軸は双線形補間を使う。
    //    - 対象マスク内 (`mask > 0`) および完全透過画素 (`a == 0`) は RGB サンプリングから必ず除外し、
    //      対象色の漏れや透過背景からの黒滲みをゼロにする。
    //    - 周囲に有効な非マスク不透明画素が 1 つもないセルは `mask_chw = 1.0`（穴扱い）へ昇格する。
    let mut image_chw = try_vec(LAMA_RGB_LEN, 0.0_f32)
        .map_err(|e| format!("LaMa 入力画像領域を確保できません: {e}"))?;
    let mut has_valid_context = false;

    if downscale_x || downscale_y {
        let mut x_ranges: Vec<(usize, usize)> = Vec::new();
        x_ranges
            .try_reserve_exact(s)
            .map_err(|e| format!("X 面積平均範囲表を確保できません: {e}"))?;
        let mut x_taps: Vec<(usize, usize, f64)> = Vec::new();
        if !downscale_x {
            let bw_last = (bw - 1) as f64;
            x_taps
                .try_reserve_exact(s)
                .map_err(|e| format!("X タップ表を確保できません: {e}"))?;
            for x in 0..s {
                let sx = (((x as f64 + 0.5) * bw_f / s_f) - 0.5).clamp(0.0, bw_last);
                let x0 = sx.floor() as usize;
                let x1 = (x0 + 1).min(bw as usize - 1);
                let fx = sx - x0 as f64;
                x_taps.push((x0, x1, fx));
                x_ranges.push((x0, (x1 + 1).min(bw as usize)));
            }
        } else {
            for x in 0..s {
                let a = (u64::from(x as u32) * u64::from(bw) / u64::from(LAMA_SIZE)) as usize;
                let b = ((u64::from(x as u32 + 1) * u64::from(bw)).div_ceil(u64::from(LAMA_SIZE)))
                    .min(u64::from(bw)) as usize;
                x_ranges.push((a, b.max(a + 1).min(bw as usize)));
            }
        }

        let bh_last = (bh - 1) as f64;
        for y in 0..s {
            let (sy0, sy1, y_pair) = if downscale_y {
                let a = (u64::from(y as u32) * u64::from(bh) / u64::from(LAMA_SIZE)) as usize;
                let b = ((u64::from(y as u32 + 1) * u64::from(bh)).div_ceil(u64::from(LAMA_SIZE)))
                    .min(u64::from(bh)) as usize;
                (a, b.max(a + 1).min(bh as usize), None)
            } else {
                let sy = (((y as f64 + 0.5) * bh_f / s_f) - 0.5).clamp(0.0, bh_last);
                let y0 = sy.floor() as usize;
                let y1 = (y0 + 1).min(bh as usize - 1);
                let fy = sy - y0 as f64;
                (y0, (y1 + 1).min(bh as usize), Some((y0, y1, fy)))
            };

            for x in 0..s {
                let idx = y * s + x;
                if mask_chw[idx] > 0.0 {
                    continue;
                }
                let mut sum_w = 0.0_f64;
                let mut sum_r = 0.0_f64;
                let mut sum_g = 0.0_f64;
                let mut sum_b = 0.0_f64;
                let (sx0, sx1) = x_ranges[x];
                for py in sy0..sy1 {
                    let wy = match y_pair {
                        Some((y0, y1, fy)) => {
                            if y0 == y1 {
                                1.0
                            } else if py == y0 {
                                1.0 - fy
                            } else {
                                fy
                            }
                        }
                        None => 1.0,
                    };
                    let row = (by as usize + py) * w_usize + bx as usize;
                    for px in sx0..sx1 {
                        let p_idx = row + px;
                        if mask[p_idx] > 0 {
                            continue;
                        }
                        let off = p_idx * 4;
                        let a = f64::from(rgba_straight[off + 3]) / 255.0;
                        if a <= 0.0 {
                            continue;
                        }
                        let wx = if downscale_x {
                            1.0
                        } else {
                            let (x0, x1, fx) = x_taps[x];
                            if x0 == x1 {
                                1.0
                            } else if px == x0 {
                                1.0 - fx
                            } else {
                                fx
                            }
                        };
                        let w_eff = wx * wy * a;
                        sum_w += w_eff;
                        sum_r += w_eff * (f64::from(rgba_straight[off]) / 255.0);
                        sum_g += w_eff * (f64::from(rgba_straight[off + 1]) / 255.0);
                        sum_b += w_eff * (f64::from(rgba_straight[off + 2]) / 255.0);
                    }
                }
                if sum_w > 0.0 {
                    has_valid_context = true;
                    image_chw[idx] = (sum_r / sum_w).clamp(0.0, 1.0) as f32;
                    image_chw[LAMA_PLANE_LEN + idx] = (sum_g / sum_w).clamp(0.0, 1.0) as f32;
                    image_chw[2 * LAMA_PLANE_LEN + idx] = (sum_b / sum_w).clamp(0.0, 1.0) as f32;
                } else {
                    // 非マスクかつ不透明な周囲画素が皆無 → 黒ではなく穴として LaMa へ委ねる
                    mask_chw[idx] = 1.0;
                }
            }
        }
    } else {
        let bw_last = (bw - 1) as f64;
        let bh_last = (bh - 1) as f64;
        let mut x_taps: Vec<(usize, usize, f64)> = Vec::new();
        x_taps
            .try_reserve_exact(s)
            .map_err(|e| format!("X タップ表を確保できません: {e}"))?;
        for x in 0..s {
            let sx = (((x as f64 + 0.5) * bw_f / s_f) - 0.5).clamp(0.0, bw_last);
            let x0 = sx.floor() as usize;
            let x1 = (x0 + 1).min(bw as usize - 1);
            let fx = sx - x0 as f64;
            x_taps.push((x0, x1, fx));
        }

        for y in 0..s {
            let sy = (((y as f64 + 0.5) * bh_f / s_f) - 0.5).clamp(0.0, bh_last);
            let y0 = sy.floor() as usize;
            let y1 = (y0 + 1).min(bh as usize - 1);
            let fy = sy - y0 as f64;
            let wy0 = 1.0 - fy;
            let wy1 = fy;
            let row0 = (by as usize + y0) * w_usize + bx as usize;
            let row1 = (by as usize + y1) * w_usize + bx as usize;

            for (x, &(x0, x1, fx)) in x_taps.iter().enumerate() {
                let idx = y * s + x;
                // 穴（mask == 1.0）の入力 RGB は 0.0 にして元オブジェクト色の漏れを防ぐ
                if mask_chw[idx] > 0.0 {
                    continue;
                }
                let wx0 = 1.0 - fx;
                let wx1 = fx;
                let coords = [
                    (row0 + x0, wx0 * wy0),
                    (row0 + x1, wx1 * wy0),
                    (row1 + x0, wx0 * wy1),
                    (row1 + x1, wx1 * wy1),
                ];
                let mut sum_w = 0.0_f64;
                let mut sum_r = 0.0_f64;
                let mut sum_g = 0.0_f64;
                let mut sum_b = 0.0_f64;
                for (p_idx, w_geom) in coords {
                    // 対象マスク画素は絶対に背景色へ混ぜない（小領域の対象色漏れ根絶）
                    if mask[p_idx] > 0 {
                        continue;
                    }
                    let off = p_idx * 4;
                    let a = f64::from(rgba_straight[off + 3]) / 255.0;
                    if a <= 0.0 {
                        continue;
                    }
                    let w_eff = w_geom * a;
                    sum_w += w_eff;
                    sum_r += w_eff * (f64::from(rgba_straight[off]) / 255.0);
                    sum_g += w_eff * (f64::from(rgba_straight[off + 1]) / 255.0);
                    sum_b += w_eff * (f64::from(rgba_straight[off + 2]) / 255.0);
                }
                if sum_w > 0.0 {
                    has_valid_context = true;
                    image_chw[idx] = (sum_r / sum_w).clamp(0.0, 1.0) as f32;
                    image_chw[LAMA_PLANE_LEN + idx] = (sum_g / sum_w).clamp(0.0, 1.0) as f32;
                    image_chw[2 * LAMA_PLANE_LEN + idx] = (sum_b / sum_w).clamp(0.0, 1.0) as f32;
                } else {
                    // 完全透過背景やマスク直隣接で有効画素がない場合は穴扱いにして黒滲みを防ぐ
                    mask_chw[idx] = 1.0;
                }
            }
        }
    }

    if !has_valid_context {
        return Err(
            "修復の参照元となる不透明な周囲の画素がありません（全面選択または全透明の画像では修復できません）"
                .into(),
        );
    }

    Ok((image_chw, mask_chw))
}

/// LaMa512 の出力 `rgb_chw_512`（CHW `Float32` ストレート RGB `[0.0, 1.0]`）を `bbox` 寸法 `(bw, bh)` へ
/// 双線形リサイズし、元マスクのアルファで合成したストレート `Rgba8` パッチを返す。
///
/// - 全入力浮動小数値に `is_finite()` 防御を施し、NaN / Inf が 1 つでもあれば即エラーにする。
/// - `mask == 0` 画素は厳密に `[0, 0, 0, 0]` とし、`layer.blend` 合成後の非マスク画素 1 ビット不変を保証する。
pub fn compose_lama_patch(
    rgb_chw_512: &[f32],
    mask: &[u8],
    width: u32,
    height: u32,
    bbox: [u32; 4],
) -> Result<Vec<u8>, String> {
    validate_canvas(None, mask.len(), width, height)?;
    validate_patch_bbox(bbox, width, height)?;
    if rgb_chw_512.len() != LAMA_RGB_LEN {
        return Err(format!(
            "LaMa512 出力要素数が一致しません（期待 {LAMA_RGB_LEN}、実測 {}）",
            rgb_chw_512.len()
        ));
    }
    if rgb_chw_512.iter().any(|v| !v.is_finite()) {
        return Err("LaMa512 推論結果に無効な数値（NaN/Inf）が含まれています".into());
    }

    let [bx, by, bw, bh] = bbox;
    let w_usize = width as usize;
    let bw_usize = bw as usize;
    let bh_usize = bh as usize;
    let patch_bytes = bw_usize
        .checked_mul(bh_usize)
        .and_then(|n| n.checked_mul(4))
        .ok_or_else(|| "修復パッチのバイト長があふれました".to_string())?;
    let mut out = try_vec(patch_bytes, 0u8)
        .map_err(|e| format!("修復パッチ出力領域を確保できません: {e}"))?;

    let s = LAMA_SIZE as usize;
    let s_f = LAMA_SIZE as f64;
    let s_last = (LAMA_SIZE - 1) as f64;
    let bw_f = f64::from(bw);
    let bh_f = f64::from(bh);

    let mut x_taps: Vec<(usize, usize, f64)> = Vec::new();
    x_taps
        .try_reserve_exact(bw_usize)
        .map_err(|e| format!("パッチ X タップ表を確保できません: {e}"))?;
    for lx in 0..bw_usize {
        let sx = (((lx as f64 + 0.5) * s_f / bw_f) - 0.5).clamp(0.0, s_last);
        let x0 = sx.floor() as usize;
        let x1 = (x0 + 1).min(s - 1);
        let fx = sx - x0 as f64;
        x_taps.push((x0, x1, fx));
    }

    let plane_r = &rgb_chw_512[..LAMA_PLANE_LEN];
    let plane_g = &rgb_chw_512[LAMA_PLANE_LEN..2 * LAMA_PLANE_LEN];
    let plane_b = &rgb_chw_512[2 * LAMA_PLANE_LEN..];

    let quant = |v: f64| -> u8 { (v.clamp(0.0, 1.0) * 255.0 + 0.5).floor() as u8 };

    for ly in 0..bh_usize {
        let sy = (((ly as f64 + 0.5) * s_f / bh_f) - 0.5).clamp(0.0, s_last);
        let y0 = sy.floor() as usize;
        let y1 = (y0 + 1).min(s - 1);
        let fy = sy - y0 as f64;
        let wy0 = 1.0 - fy;
        let wy1 = fy;
        let mask_row = (by as usize + ly) * w_usize + bx as usize;
        let out_row = ly * bw_usize * 4;

        for (lx, &(x0, x1, fx)) in x_taps.iter().enumerate() {
            let a = mask[mask_row + lx];
            if a == 0 {
                // 非マスク画素は [0, 0, 0, 0]（RGB 漏洩ゼロ）
                continue;
            }
            let wx0 = 1.0 - fx;
            let wx1 = fx;
            let w00 = wx0 * wy0;
            let w10 = wx1 * wy0;
            let w01 = wx0 * wy1;
            let w11 = wx1 * wy1;
            let i00 = y0 * s + x0;
            let i10 = y0 * s + x1;
            let i01 = y1 * s + x0;
            let i11 = y1 * s + x1;

            let r = w00 * f64::from(plane_r[i00])
                + w10 * f64::from(plane_r[i10])
                + w01 * f64::from(plane_r[i01])
                + w11 * f64::from(plane_r[i11]);
            let g = w00 * f64::from(plane_g[i00])
                + w10 * f64::from(plane_g[i10])
                + w01 * f64::from(plane_g[i01])
                + w11 * f64::from(plane_g[i11]);
            let b = w00 * f64::from(plane_b[i00])
                + w10 * f64::from(plane_b[i10])
                + w01 * f64::from(plane_b[i01])
                + w11 * f64::from(plane_b[i11]);

            let dst = out_row + lx * 4;
            out[dst] = quant(r);
            out[dst + 1] = quant(g);
            out[dst + 2] = quant(b);
            out[dst + 3] = a;
        }
    }

    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn compute_bbox_empty_small_and_large_context_windows() {
        assert_eq!(compute_inpaint_bbox(&[0u8; 64], 8, 8), None);

        // 小画像（< 512）は全体 [0, 0, W, H]
        let mut small = vec![0u8; 200 * 150];
        small[50 * 200 + 80] = 255;
        assert_eq!(
            compute_inpaint_bbox(&small, 200, 150),
            Some([0, 0, 200, 150])
        );

        // 大画像上の小マスクは 512×512 正方形文脈ウィンドウをマスク中心に配置
        let (w, h) = (1200u32, 900u32);
        let mut large = vec![0u8; (w * h) as usize];
        large[(400 * w + 600) as usize] = 255;
        let bbox = compute_inpaint_bbox(&large, w, h).unwrap();
        assert_eq!(bbox[2], 512);
        assert_eq!(bbox[3], 512);
        assert!(bbox[0] <= 600 && bbox[0] + bbox[2] > 600);
        assert!(bbox[1] <= 400 && bbox[1] + bbox[3] > 400);

        // 隅のマスクは画像範囲内へクランプされる
        let mut corner = vec![0u8; (w * h) as usize];
        corner[0] = 128;
        let cbox = compute_inpaint_bbox(&corner, w, h).unwrap();
        assert_eq!(cbox, [0, 0, 512, 512]);
        assert!(validate_patch_bbox(cbox, w, h).is_ok());

        // 大きいマスク（600×200）は max(64, 300) = 300 余白 → 1200×900 へクランプ
        let mut big = vec![0u8; (w * h) as usize];
        for y in 300..500 {
            for x in 300..900 {
                big[(y * w + x) as usize] = 255;
            }
        }
        let bbox_big = compute_inpaint_bbox(&big, w, h).unwrap();
        assert_eq!(bbox_big, [0, 0, 1200, 900]);
    }

    #[test]
    fn downscale_mask_preserves_thin_1px_stroke_and_compose_guards_non_finite_and_alpha() {
        let (w, h) = (1024u32, 1024u32);
        let mut rgba = vec![0u8; (w * h * 4) as usize];
        for i in 0..(w * h) as usize {
            rgba[i * 4] = 80;
            rgba[i * 4 + 1] = 160;
            rgba[i * 4 + 2] = 240;
            rgba[i * 4 + 3] = 255;
        }
        let mut mask = vec![0u8; (w * h) as usize];
        // 1px の細い水平線
        for x in 100..900 {
            mask[(512 * w + x) as usize] = 200;
        }
        let bbox = compute_inpaint_bbox(&mask, w, h).unwrap();
        assert_eq!(bbox, [0, 0, 1024, 1024]);
        let (img_chw, mask_chw) = prepare_lama_inputs(&rgba, &mask, w, h, bbox).unwrap();
        assert_eq!(img_chw.len(), LAMA_RGB_LEN);
        assert_eq!(mask_chw.len(), LAMA_PLANE_LEN);
        // max-pool により 1px 線が 512×512 でも 1 画素も消えずに残ること
        assert!(mask_chw.iter().filter(|&&v| v == 1.0).count() >= 400);
        // マスク画素の入力 RGB はゼロ化され、非マスク画素は元 RGB を保持
        assert!(
            mask_chw
                .iter()
                .zip(img_chw[..LAMA_PLANE_LEN].iter())
                .all(|(&m, &r)| {
                    if m > 0.0 {
                        r == 0.0
                    } else {
                        (r - 80.0 / 255.0).abs() < 0.02
                    }
                })
        );

        // NaN / Inf は compose_lama_patch で即拒否
        let mut bad = vec![0.5_f32; LAMA_RGB_LEN];
        bad[42] = f32::NAN;
        assert!(compose_lama_patch(&bad, &mask, w, h, bbox).is_err());
        bad[42] = f32::INFINITY;
        assert!(compose_lama_patch(&bad, &mask, w, h, bbox).is_err());

        // 正常出力は非マスクが厳密 [0,0,0,0]、マスク部が元アルファ 200 のストレート RGBA8
        let good = vec![0.5_f32; LAMA_RGB_LEN];
        let patch = compose_lama_patch(&good, &mask, w, h, bbox).unwrap();
        assert_eq!(&patch[0..4], &[0, 0, 0, 0]);
        let stroke_off = ((512 * w + 500) * 4) as usize;
        assert_eq!(&patch[stroke_off..stroke_off + 4], &[128, 128, 128, 200]);
    }

    #[test]
    fn params_json_keys_are_strictly_sorted() {
        let json_str = inpaint_params_json([10, 20, 512, 512], &[0xab; 32], &"cd".repeat(32));
        let v: serde_json::Value = serde_json::from_str(&json_str).unwrap();
        let keys: Vec<&str> = v.as_object().unwrap().keys().map(String::as_str).collect();
        assert_eq!(
            keys,
            vec!["bbox", "maskDigest", "modelSha256", "preprocessVersion"]
        );
        assert_eq!(v["preprocessVersion"], 1);
    }

    #[test]
    fn layer_blend_preserves_unmasked_pixels_bit_for_bit_and_soft_edges_have_no_dark_halo() {
        use kura_engine::NoMonitor;
        use kura_engine::codec::CodecSet;
        use kura_engine::doc::{Graph, InputRole, InputSlot, Node, NodeId, PortRef};
        use kura_engine::geom::IPoint;
        use kura_engine::ops::layer::blend::{BlendParams, LayerBlendMode, LayerComposite};
        use kura_engine::render::InputValue;
        use kura_engine::value::{Image, ImageMeta, PixelFormat, Raster, Value};
        use kura_engine::{Digest, Engine, Limits};
        use std::collections::BTreeMap;
        use std::sync::Arc;

        let (w, h) = (32u32, 24u32);
        let mut base_px = vec![0u8; (w * h * 4) as usize];
        let mut mask = vec![0u8; (w * h) as usize];
        for y in 0..h {
            for x in 0..w {
                let off = ((y * w + x) * 4) as usize;
                // 明るい背景色（半透明境界で黒縁が出ないことを数値確認）
                base_px[off] = 200;
                base_px[off + 1] = 200;
                base_px[off + 2] = 200;
                base_px[off + 3] = 255;
                if x == 16 && y == 12 {
                    mask[(y * w + x) as usize] = 128; // 半透明境界
                } else if (17..=20).contains(&x) && (10..=14).contains(&y) {
                    mask[(y * w + x) as usize] = 255;
                }
            }
        }
        let bbox = compute_inpaint_bbox(&mask, w, h).unwrap();
        assert_eq!(bbox, [0, 0, w, h]);
        // 一様 200/255 を返す理想 LaMa 出力
        let model_out = vec![200.0_f32 / 255.0; LAMA_RGB_LEN];
        let patch_px = compose_lama_patch(&model_out, &mask, w, h, bbox).unwrap();

        // png-kura-enc/1 経由で往復符号化・復号（本番経路と同じ）
        let patch_val = Value::Image(Arc::new(Image {
            px: Raster::from_rows(bbox[2], bbox[3], PixelFormat::Rgba8, None, &patch_px).unwrap(),
            meta: ImageMeta::default(),
        }));
        let (png_bytes, _) = CodecSet::pinned()
            .encode_bytes(&patch_val, "png", &serde_json::json!({}), &NoMonitor)
            .unwrap();
        let (decoded_patch, _) = CodecSet::pinned()
            .decode(
                &mut std::io::Cursor::new(png_bytes.as_slice()),
                "png",
                &kura_engine::doc::DecodeOptions::default(),
                &Limits::default(),
                &NoMonitor,
            )
            .unwrap();
        let base_val = Value::Image(Arc::new(Image {
            px: Raster::from_rows(w, h, PixelFormat::Rgba8, None, &base_px).unwrap(),
            meta: ImageMeta::default(),
        }));

        let mut g = Graph::new_single();
        g.inputs.push(InputSlot {
            id: kura_engine::doc::InputId(1),
            role: InputRole::Fixed {
                hash: kura_engine::Digest([1u8; 32]),
            },
            decode: kura_engine::doc::DecodeOptions::default(),
        });
        g.nodes.push(Node {
            id: NodeId(1),
            op: "layer.blend".into(),
            v: 2,
            params: serde_json::to_value(BlendParams {
                mode: LayerBlendMode::Normal,
                opacity: 1.0,
                offset: IPoint {
                    x: i64::from(bbox[0]),
                    y: i64::from(bbox[1]),
                },
                composite: LayerComposite::Over,
            })
            .unwrap(),
            inputs: vec![
                PortRef::Input {
                    id: kura_engine::doc::InputId(0),
                },
                PortRef::Input {
                    id: kura_engine::doc::InputId(1),
                },
            ],
            seed: 0,
            enabled: true,
            meta: None,
        });
        g.next_id = 2;
        g.outputs[0].from = PortRef::Node { id: NodeId(1) };
        let engine = Engine::new().unwrap();
        let shapes = BTreeMap::from([
            (kura_engine::doc::InputId(0), base_val.shape()),
            (kura_engine::doc::InputId(1), decoded_patch.shape()),
        ]);
        let plan = engine.compile(&g, &shapes).unwrap();
        let inputs = BTreeMap::from([
            (
                kura_engine::doc::InputId(0),
                InputValue {
                    value: base_val,
                    source: Digest([0u8; 32]),
                },
            ),
            (
                kura_engine::doc::InputId(1),
                InputValue {
                    value: decoded_patch,
                    source: Digest([1u8; 32]),
                },
            ),
        ]);
        let out = engine.render(&plan, &inputs, &NoMonitor).unwrap();
        let Value::Image(out_img) = &out.outputs[0].value else {
            panic!("expected image");
        };
        let out_bytes = out_img.px.to_rows().unwrap();
        // 全画素で [200, 200, 200, 255] と 1 ビット完全一致（暗縁ゼロ・非マスク不変）
        assert_eq!(out_bytes, base_px);
    }

    #[test]
    fn prepare_lama_inputs_excludes_masked_color_on_small_and_downscaled_crops() {
        for (w, h) in [(64u32, 64u32), (32u32, 32u32), (4000u32, 32u32)] {
            let mut rgba = vec![0u8; (w * h * 4) as usize];
            let mut mask = vec![0u8; (w * h) as usize];
            let hole_x0 = w / 4;
            let hole_x1 = (w / 2).max(hole_x0 + 2);
            let hole_y0 = h / 4;
            let hole_y1 = (h / 2).max(hole_y0 + 2);
            for y in 0..h {
                for x in 0..w {
                    let idx = (y * w + x) as usize;
                    let off = idx * 4;
                    if (hole_x0..hole_x1).contains(&x) && (hole_y0..hole_y1).contains(&y) {
                        // 鮮やかな赤（マスク対象色）
                        rgba[off] = 255;
                        rgba[off + 1] = 0;
                        rgba[off + 2] = 0;
                        rgba[off + 3] = 255;
                        mask[idx] = 255;
                    } else {
                        // 鮮やかな青緑（非マスク背景）
                        rgba[off] = 0;
                        rgba[off + 1] = 160;
                        rgba[off + 2] = 220;
                        rgba[off + 3] = 255;
                    }
                }
            }
            let bbox = compute_inpaint_bbox(&mask, w, h).unwrap();
            let (image_chw, mask_chw) = prepare_lama_inputs(&rgba, &mask, w, h, bbox).unwrap();
            let mut seen_ctx = 0usize;
            for i in 0..LAMA_PLANE_LEN {
                if mask_chw[i] == 0.0 {
                    seen_ctx += 1;
                    let r = image_chw[i];
                    let g = image_chw[LAMA_PLANE_LEN + i];
                    let b = image_chw[2 * LAMA_PLANE_LEN + i];
                    assert!(
                        r < 1e-4
                            && (g - 160.0 / 255.0).abs() < 0.02
                            && (b - 220.0 / 255.0).abs() < 0.02,
                        "サイズ {w}×{h} の非マスク画素 {i} へ赤対象色が漏れました: ({r}, {g}, {b})"
                    );
                }
            }
            assert!(seen_ctx > 0, "有効な非マスク文脈が 0 でした（{w}×{h}）");
        }

        // 縮小軸（4000×32）の面積平均確認：左右端が黒/白の交互ストライプのとき平均約 0.5 になること
        let (w, h) = (4000u32, 32u32);
        let mut rgba = vec![0u8; (w * h * 4) as usize];
        let mut mask = vec![0u8; (w * h) as usize];
        for y in 0..h {
            for x in 0..w {
                let idx = (y * w + x) as usize;
                let off = idx * 4;
                let v = if x % 2 == 0 { 0u8 } else { 255u8 };
                rgba[off] = v;
                rgba[off + 1] = v;
                rgba[off + 2] = v;
                rgba[off + 3] = 255;
            }
        }
        // 左右両端をマスクして全幅（4000px > 512px）クロップにさせ、面積平均を確実に通す
        mask[(16 * w) as usize] = 255;
        mask[(16 * w + 3999) as usize] = 255;
        let bbox = compute_inpaint_bbox(&mask, w, h).unwrap();
        assert_eq!(bbox[2], 4000);
        let (image_chw, mask_chw) = prepare_lama_inputs(&rgba, &mask, w, h, bbox).unwrap();
        let idx = 16 * LAMA_SIZE as usize + 100;
        assert_eq!(mask_chw[idx], 0.0);
        assert!(
            (image_chw[idx] - 0.5).abs() < 0.1,
            "面積平均が効いておらず 0/1 点サンプリングになっています: {}",
            image_chw[idx]
        );
    }

    #[test]
    fn prepare_lama_inputs_treats_transparent_neighbors_as_holes_without_black_bleed() {
        let (w, h) = (64u32, 64u32);
        let mut rgba = vec![0u8; (w * h * 4) as usize];
        let mut mask = vec![0u8; (w * h) as usize];
        for y in 0..h {
            for x in 0..w {
                let idx = (y * w + x) as usize;
                let off = idx * 4;
                if x < 24 {
                    // 完全透明・黒 RGB（黒滲みソース）
                    rgba[off + 3] = 0;
                } else {
                    rgba[off] = 240;
                    rgba[off + 1] = 240;
                    rgba[off + 2] = 240;
                    rgba[off + 3] = 255;
                }
            }
        }
        mask[(32 * w + 40) as usize] = 255;
        let bbox = compute_inpaint_bbox(&mask, w, h).unwrap();
        let (image_chw, mask_chw) = prepare_lama_inputs(&rgba, &mask, w, h, bbox).unwrap();
        for i in 0..LAMA_PLANE_LEN {
            if mask_chw[i] == 0.0 {
                assert!(
                    image_chw[i] > 0.9,
                    "透明黒背景が非マスク画素 {i} へ滲みました: {}",
                    image_chw[i]
                );
            }
        }
        // 完全透明側（x = 0, y = 32）は黒ではなく穴扱い（mask_chw == 1.0）
        assert_eq!(mask_chw[32 * LAMA_SIZE as usize], 1.0);
    }

    #[test]
    fn prepare_lama_inputs_rejects_zero_valid_context() {
        // 1. 全面選択
        let (w, h) = (16u32, 16u32);
        let rgba = vec![200u8; (w * h * 4) as usize];
        let full_mask = vec![255u8; (w * h) as usize];
        let bbox = compute_inpaint_bbox(&full_mask, w, h).unwrap();
        assert!(prepare_lama_inputs(&rgba, &full_mask, w, h, bbox).is_err());

        // 2. 全透明画像
        let clear_rgba = vec![0u8; (w * h * 4) as usize];
        let mut small_mask = vec![0u8; (w * h) as usize];
        small_mask[0] = 255;
        assert!(prepare_lama_inputs(&clear_rgba, &small_mask, w, h, bbox).is_err());

        // 3. 1×1 全面選択
        let one_rgba = [100u8, 120, 140, 255];
        let one_mask = [255u8];
        let one_bbox = compute_inpaint_bbox(&one_mask, 1, 1).unwrap();
        assert!(prepare_lama_inputs(&one_rgba, &one_mask, 1, 1, one_bbox).is_err());
    }
}
