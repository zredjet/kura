//! 人物マスク等の低解像度 `Gray8` 出力をキャンバス原解像度へ拡大・縮小する純整数凍結双線形補間
//! （M26 段 2。docs/editing.md §26.1・ADR-272）。
//!
//! 浮動小数・`libm`・SIMD を一切使わず、`i128` / `u128` の厳密整数演算と半整数切り上げ（half-up）のみで
//! 計算するため、`x86_64` / `aarch64` 間で 1 ビット完全一致する。

use kura_engine::codec::try_vec;

use super::wire::{MAX_DIM, MAX_PIXELS};

/// `mw × mh` の `Gray8` マスクを `dst_w × dst_h` へ純整数双線形補間する。
///
/// 凍結式（画素中心揃え・端クランプ・`u128` 累積・半整数切り上げ）：
/// - $n_x = (2x + 1) \cdot mw - dst\_w$、$n_y = (2y + 1) \cdot mh - dst\_h$
/// - $n_x \le 0$ は左端 `0`、$n_x \ge 2 (mw - 1) \cdot dst\_w$ は右端 `mw - 1`、
///   それ以外は $x_0 = \lfloor n_x / (2 \cdot dst\_w) \rfloor$、$x_1 = x_0 + 1$、
///   $w_x = n_x \bmod (2 \cdot dst\_w)$（分母 $2 \cdot dst\_w$）。$y$ も同型。
/// - 出力画素は $\lfloor (\sum p \cdot w + \text{den}/2) / \text{den} \rfloor$（$\text{den} = 4 \cdot dst\_w \cdot dst\_h$）。
pub fn resize_gray8_bilinear(
    src: &[u8],
    mw: u32,
    mh: u32,
    dst_w: u32,
    dst_h: u32,
) -> Result<Vec<u8>, String> {
    if mw == 0 || mh == 0 || dst_w == 0 || dst_h == 0 {
        return Err("マスクのリサイズ寸法は 1 以上である必要があります".into());
    }
    if mw > MAX_DIM || mh > MAX_DIM || dst_w > MAX_DIM || dst_h > MAX_DIM {
        return Err("マスクのリサイズ寸法が上限を超えています".into());
    }
    let src_pixels = u64::from(mw).saturating_mul(u64::from(mh));
    let dst_pixels = u64::from(dst_w).saturating_mul(u64::from(dst_h));
    if src_pixels > MAX_PIXELS || dst_pixels > MAX_PIXELS {
        return Err("マスクの画素数が上限を超えています".into());
    }
    let expected_src =
        usize::try_from(src_pixels).map_err(|_| "マスクの入力サイズが扱えません".to_string())?;
    if src.len() != expected_src {
        return Err(format!(
            "マスク入力のバイト長が寸法と一致しません（期待 {expected_src}、実測 {}）",
            src.len()
        ));
    }
    let dst_len =
        usize::try_from(dst_pixels).map_err(|_| "マスクの出力サイズが扱えません".to_string())?;
    let mut out =
        try_vec(dst_len, 0u8).map_err(|e| format!("マスク出力領域を確保できません: {e}"))?;

    if mw == dst_w && mh == dst_h {
        out.copy_from_slice(src);
        return Ok(out);
    }

    let mw_i = i128::from(mw);
    let mh_i = i128::from(mh);
    let dw_i = i128::from(dst_w);
    let dh_i = i128::from(dst_h);
    let dx = 2u128 * u128::from(dst_w);
    let dy = 2u128 * u128::from(dst_h);
    let den = dx * dy;
    let half_den = den / 2;

    // X 軸のタップ座標・重みを前計算（最大 16,384 要素で数十 KiB）
    let max_nx = 2 * (mw_i - 1) * dw_i;
    let mw_last = (mw - 1) as usize;
    let mut x_taps: Vec<(usize, usize, u128)> = Vec::new();
    x_taps
        .try_reserve_exact(dst_w as usize)
        .map_err(|e| format!("X タップ表を確保できません: {e}"))?;
    for x in 0..dst_w {
        let nx = (2 * i128::from(x) + 1) * mw_i - dw_i;
        let tap = if nx <= 0 {
            (0usize, 0usize, 0u128)
        } else if nx >= max_nx {
            (mw_last, mw_last, 0u128)
        } else {
            let nx_u = nx as u128;
            let x0 = (nx_u / dx) as usize;
            let wx = nx_u % dx;
            (x0, x0 + 1, wx)
        };
        x_taps.push(tap);
    }

    let max_ny = 2 * (mh_i - 1) * dh_i;
    let mh_last = (mh - 1) as usize;
    let mw_usize = mw as usize;
    let dw_usize = dst_w as usize;

    for y in 0..dst_h {
        let ny = (2 * i128::from(y) + 1) * mh_i - dh_i;
        let (y0, y1, wy) = if ny <= 0 {
            (0usize, 0usize, 0u128)
        } else if ny >= max_ny {
            (mh_last, mh_last, 0u128)
        } else {
            let ny_u = ny as u128;
            let y0 = (ny_u / dy) as usize;
            let wy = ny_u % dy;
            (y0, y0 + 1, wy)
        };
        let wy0 = dy - wy;
        let row0 = &src[y0 * mw_usize..(y0 + 1) * mw_usize];
        let row1 = &src[y1 * mw_usize..(y1 + 1) * mw_usize];
        let out_row = &mut out[(y as usize) * dw_usize..(y as usize + 1) * dw_usize];

        for (x, &(x0, x1, wx)) in x_taps.iter().enumerate() {
            let wx0 = dx - wx;
            let p00 = u128::from(row0[x0]);
            let p10 = u128::from(row0[x1]);
            let p01 = u128::from(row1[x0]);
            let p11 = u128::from(row1[x1]);
            let num = p00 * wx0 * wy0 + p10 * wx * wy0 + p01 * wx0 * wy + p11 * wx * wy;
            out_row[x] = ((num + half_den) / den) as u8;
        }
    }

    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejects_zero_dims_and_bad_lengths() {
        assert!(resize_gray8_bilinear(&[], 0, 4, 4, 4).is_err());
        assert!(resize_gray8_bilinear(&[], 4, 0, 4, 4).is_err());
        assert!(resize_gray8_bilinear(&[1, 2, 3, 4], 2, 2, 0, 2).is_err());
        assert!(resize_gray8_bilinear(&[1, 2, 3, 4], 2, 2, 2, 0).is_err());
        assert!(resize_gray8_bilinear(&[1, 2, 3], 2, 2, 4, 4).is_err());
        assert!(resize_gray8_bilinear(&[0], 1, 1, MAX_DIM + 1, 1).is_err());
    }

    #[test]
    fn identity_and_constants_are_exact() {
        let src: Vec<u8> = (0u8..24).map(|i| i.wrapping_mul(11)).collect();
        assert_eq!(resize_gray8_bilinear(&src, 6, 4, 6, 4).unwrap(), src);

        for c in [0u8, 1, 127, 128, 255] {
            let flat = vec![c; 15];
            let up = resize_gray8_bilinear(&flat, 5, 3, 17, 11).unwrap();
            assert!(up.iter().all(|&v| v == c), "const {c} upscale");
            let down = resize_gray8_bilinear(&flat, 5, 3, 2, 2).unwrap();
            assert!(down.iter().all(|&v| v == c), "const {c} downscale");
        }
    }

    #[test]
    fn upscale_2x2_to_4x4_matches_hand_computed_center_aligned_values() {
        // 入力 2×2: [0, 255 / 0, 255]
        // x=0: n_x = 1*2 - 4 = -2 <= 0 -> 0
        // x=1: n_x = 3*2 - 4 = 2, dx=8 -> wx=2 -> 255 * 2 / 8 = 63.75 -> 64
        // x=2: n_x = 5*2 - 4 = 6, dx=8 -> wx=6 -> 255 * 6 / 8 = 191.25 -> 191
        // x=3: n_x = 7*2 - 4 = 10 >= 8 -> 255
        let src = [0u8, 255, 0, 255];
        let out = resize_gray8_bilinear(&src, 2, 2, 4, 4).unwrap();
        for y in 0..4 {
            assert_eq!(&out[y * 4..(y + 1) * 4], &[0, 64, 191, 255]);
        }
    }

    #[test]
    fn monotone_input_preserves_monotonicity_and_flip_symmetry() {
        let (mw, mh) = (7u32, 5u32);
        let mut src = vec![0u8; (mw * mh) as usize];
        for y in 0..mh {
            for x in 0..mw {
                src[(y * mw + x) as usize] = (x * 28 + y * 15).min(255) as u8;
            }
        }
        let out = resize_gray8_bilinear(&src, mw, mh, 23, 19).unwrap();
        for y in 0..19 {
            for x in 1..23 {
                assert!(out[y * 23 + x] >= out[y * 23 + x - 1]);
            }
        }
        for y in 1..19 {
            for x in 0..23 {
                assert!(out[y * 23 + x] >= out[(y - 1) * 23 + x]);
            }
        }

        // 左右反転対称性（厳密な半整数タイを避けた偶数値入力で確認）
        let sym_src: Vec<u8> = [0u8, 40, 120, 200, 240]
            .into_iter()
            .cycle()
            .take(15)
            .collect();
        let mut flipped = vec![0u8; 15];
        for y in 0..3 {
            for x in 0..5 {
                flipped[y * 5 + (4 - x)] = sym_src[y * 5 + x];
            }
        }
        let a = resize_gray8_bilinear(&sym_src, 5, 3, 13, 9).unwrap();
        let b = resize_gray8_bilinear(&flipped, 5, 3, 13, 9).unwrap();
        for y in 0..9 {
            for x in 0..13 {
                assert_eq!(a[y * 13 + x], b[y * 13 + (12 - x)], "({x},{y})");
            }
        }
    }

    #[test]
    fn boundary_1x1_and_max_dim_dimensions_are_exact() {
        // 1×1 → 5×3：すべての出力画素が入力単画素と完全一致
        let single = [173u8];
        let expanded = resize_gray8_bilinear(&single, 1, 1, 5, 3).unwrap();
        assert_eq!(expanded, vec![173u8; 15]);

        // 5×3 → 1×1：画素中心揃えにより中央画素 (x=2, y=1) が厳密に選ばれる
        let grid: Vec<u8> = (0u8..15).map(|i| i * 17).collect();
        let center = resize_gray8_bilinear(&grid, 5, 3, 1, 1).unwrap();
        assert_eq!(center, vec![grid[5 + 2]]);

        // 16384×1 → 1×1：MAX_DIM での縮小。nx = 16383, dx = 2 → x0 = 8191, x1 = 8192, wx = 1（half-up 平均）
        let mut wide = vec![0u8; MAX_DIM as usize];
        wide[8191] = 100;
        wide[8192] = 101;
        let shrunk = resize_gray8_bilinear(&wide, MAX_DIM, 1, 1, 1).unwrap();
        assert_eq!(shrunk, vec![101]);
    }
}
