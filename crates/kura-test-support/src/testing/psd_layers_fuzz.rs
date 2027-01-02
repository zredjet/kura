//! ファズの対象 `psd_layers`（M22 段 7。`fuzz/` の cargo-fuzz と `tests/fuzz_smoke.rs` の `psd_layers`）：
//!
//! 2 種類の入力形式を 1 つのターゲットで網羅検査する：
//! 1. **構造化エンコード往復入力（先頭 4 バイトが `KPSD`）**：
//!    バイト列から小サイズ（1〜24 px）の 8/16 ビット RGB/Gray・グループ（分離／通過・入れ子）・クリッピング・
//!    ユーザーマスク `-2`（反転・無効・`default_color` 0/255・全ゼロ）・全 20 合成モード・日本語／制御文字名・
//!    Display P3 ICC `1039`／DPI `1005`／EXIF `1058` を持つ [`PsdWriteSpec`] を組み立て、`psd-kura-enc/1`
//!    （[`encode_psd_bytes`]）で 2 回書き出して R2 決定性（1 バイト完全一致）を確認し、続けて `psd-kura-dec/1`
//!    （`inspect_layers`・`shapes_batch`・`decode_batch`・個別 `shape`/`decode`・平坦デコード）で読み戻して
//!    構造・1 パス一致・往復整合を検証する。
//! 2. **生 PSD / PSB バイト列（`8BPS` および変異ゴミバイト列）**：
//!    PSD v1 / PSB v2・Raw(0)/PackBits(1)/ZIP(2)/ZIP+予測(3)・8/16bit `Lr16`・極端／負座標外接矩形・
//!    20B/28B/36B/38B マスク `-2`/`-3`・深い／不均衡 `lsct`/`lsdk`（>64 段拒否）・不正 UTF-16BE `luni`・
//!    クリッピング・未対応要素に対して、panic・OOM・`EngineError::Internal` が起きないこと、および
//!    `inspect_layers` が成功したファイルで `shapes_batch`/`decode_batch` と個別 `shape`/`decode` が
//!    1 ビット完全一致することを検証する。

use std::io::Cursor;
use std::sync::Arc;

use rand_chacha::rand_core::Rng;

use kura_engine::codec::psd::{self, MAX_PSD_GROUP_DEPTH, PsdTreeNode};
use kura_engine::codec::psd_write::{
    PsdWriteGroup, PsdWriteLayer, PsdWriteMask, PsdWriteNode, PsdWriteSpec, encode_psd_bytes,
};
use kura_engine::codec::{CodecSet, zlib};
use kura_engine::determinism;
use kura_engine::doc::{DecodeOptions, LayerChannel, LayerDecode};
use kura_engine::error::EngineError;
use kura_engine::imaging::color::{ColorSpace, standard_icc};
use kura_engine::limits::Limits;
use kura_engine::monitor::NoMonitor;
use kura_engine::ops::layer::blend::LayerBlendMode;
use kura_engine::value::{Image, ImageMeta, PixelFormat, Raster};

/// 構造化 `psd-kura-enc/1 → psd-kura-dec/1` 往復入力のマジック。
pub const KPSD_MAGIC: &[u8; 4] = b"KPSD";

/// ファズ用上限（巨大な幅・高さや膨張爆弾による OOM を確実に `Limit` で止める）。
fn psd_fuzz_limits() -> Limits {
    Limits {
        max_dim: 256,
        max_pixels: 256 * 256,
        max_value_bytes: 16 << 20,
        max_meta_bytes: 256 << 10,
        max_nodes: 256,
        ..Limits::default()
    }
}

/// 1 回のファズ結果。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PsdFuzzOutcome {
    /// 構造化往復または有効 PSD レイヤー解析・1 パス照合を完走した。
    Parsed,
    /// 不正・上限超過 PSD として安全に拒否された（panic/Internal なし）。
    Refused,
}

fn collect_tree_opts(
    root: &[PsdTreeNode],
    out: &mut Vec<DecodeOptions>,
) -> Result<(), EngineError> {
    let mut stack: Vec<(&PsdTreeNode, usize)> = root.iter().rev().map(|n| (n, 0)).collect();
    while let Some((n, depth)) = stack.pop() {
        if depth > MAX_PSD_GROUP_DEPTH {
            return Err(EngineError::Internal(format!(
                "inspect_layers が深さ上限 {MAX_PSD_GROUP_DEPTH} を超えるツリーを返しました（depth={depth}）"
            )));
        }
        match n {
            PsdTreeNode::Layer(l) => {
                if out.len() < 16 {
                    out.push(DecodeOptions {
                        layer: Some(LayerDecode {
                            index: l.index,
                            channel: LayerChannel::Color,
                        }),
                    });
                }
                if l.mask.is_some() && out.len() < 16 {
                    out.push(DecodeOptions {
                        layer: Some(LayerDecode {
                            index: l.index,
                            channel: LayerChannel::Mask,
                        }),
                    });
                }
            }
            PsdTreeNode::Group(g) => {
                let next_depth = depth + 1;
                if next_depth > MAX_PSD_GROUP_DEPTH {
                    return Err(EngineError::Internal(format!(
                        "inspect_layers が深さ上限 {MAX_PSD_GROUP_DEPTH} を超えるツリーを返しました（depth={next_depth}）"
                    )));
                }
                if g.mask.is_some() && out.len() < 16 {
                    out.push(DecodeOptions {
                        layer: Some(LayerDecode {
                            index: g.index,
                            channel: LayerChannel::Mask,
                        }),
                    });
                }
                for child in g.children.iter().rev() {
                    stack.push((child, next_depth));
                }
            }
        }
    }
    Ok(())
}

/// 生 PSD / PSB バイト列を `inspect_layers`・1 パス `shapes_batch`/`decode_batch`・個別 `shape`/`decode`・
/// 境界インデックスプローブへ流し、パニック・`Internal`・1 パスとの 1 ビット不一致を検知する。
fn verify_raw_psd(bytes: &[u8], expect_valid: bool) -> Result<PsdFuzzOutcome, EngineError> {
    let limits = psd_fuzz_limits();
    let codecs = CodecSet::pinned();

    let inspected = match psd::inspect_layers(&mut Cursor::new(bytes), &limits) {
        Ok(doc) => doc,
        Err(e @ EngineError::Internal(_)) => return Err(e),
        Err(e) => {
            if expect_valid {
                return Err(EngineError::Internal(format!(
                    "構造化エンコード PSD の inspect_layers が失敗しました: {e}"
                )));
            }
            // 不正ファイルでも単発・バッチ読み出しがパニック／Internal を起こさないことを追加確認
            probe_no_internal(&codecs, bytes, &limits)?;
            return Ok(PsdFuzzOutcome::Refused);
        }
    };

    let mut opts = vec![DecodeOptions::default()];
    if let Some(doc) = &inspected {
        collect_tree_opts(&doc.nodes, &mut opts)?;
    }

    // 1 パス shapes_batch vs 個別 shape
    let batch_shapes = match codecs.shapes_batch(&mut Cursor::new(bytes), "psd", &opts, &limits) {
        Ok((s, _)) => Some(s),
        Err(e @ EngineError::Internal(_)) => return Err(e),
        Err(e) => {
            if expect_valid {
                return Err(EngineError::Internal(format!(
                    "構造化エンコード PSD の shapes_batch が失敗しました: {e}"
                )));
            }
            None
        }
    };
    if let Some(ref bs) = batch_shapes {
        if bs.len() != opts.len() {
            return Err(EngineError::Internal(format!(
                "shapes_batch の長さが不一致: {} vs {}",
                bs.len(),
                opts.len()
            )));
        }
        for (o, s_batch) in opts.iter().zip(bs.iter()) {
            let (s_ind, _) = codecs
                .shape(&mut Cursor::new(bytes), "psd", o, &limits)
                .map_err(|e| {
                    EngineError::Internal(format!(
                        "shapes_batch が成功したのに個別 shape ({o:?}) が失敗しました: {e}"
                    ))
                })?;
            if &s_ind != s_batch {
                return Err(EngineError::Internal(format!(
                    "shapes_batch と個別 shape ({o:?}) が不一致: {s_batch:?} != {s_ind:?}"
                )));
            }
        }
    }

    // 1 パス decode_batch vs 個別 decode（1 ビット完全一致・形一致）
    let batch_vals =
        match codecs.decode_batch(&mut Cursor::new(bytes), "psd", &opts, &limits, &NoMonitor) {
            Ok(v) => Some(v),
            Err(e @ EngineError::Internal(_)) => return Err(e),
            Err(e) => {
                if expect_valid {
                    return Err(EngineError::Internal(format!(
                        "構造化エンコード PSD の decode_batch が失敗しました: {e}"
                    )));
                }
                None
            }
        };
    if let Some(ref bv) = batch_vals {
        if bv.len() != opts.len() {
            return Err(EngineError::Internal(format!(
                "decode_batch の長さが不一致: {} vs {}",
                bv.len(),
                opts.len()
            )));
        }
        for (idx, (o, (v_batch, st_batch))) in opts.iter().zip(bv.iter()).enumerate() {
            let (v_ind, st_ind) = codecs
                .decode(&mut Cursor::new(bytes), "psd", o, &limits, &NoMonitor)
                .map_err(|e| {
                    EngineError::Internal(format!(
                        "decode_batch が成功したのに個別 decode ({o:?}) が失敗しました: {e}"
                    ))
                })?;
            let d_batch = v_batch.digest()?;
            let d_ind = v_ind.digest()?;
            if d_batch != d_ind || st_batch != &st_ind {
                return Err(EngineError::Internal(format!(
                    "decode_batch と個別 decode ({o:?}) が 1 ビット不一致"
                )));
            }
            if let Some(ref bs) = batch_shapes
                && !bs[idx].admits(&v_batch.shape())
            {
                return Err(EngineError::Internal(format!(
                    "shapes_batch[{idx}] {:?} と実値形 {:?} が不一致",
                    bs[idx],
                    v_batch.shape()
                )));
            }
        }
    }

    // 範囲外インデックス・マスクなしレイヤーへのマスク要求でもパニック／Internal を起こさない
    probe_no_internal(&codecs, bytes, &limits)?;

    if inspected.is_some() || batch_vals.is_some() {
        Ok(PsdFuzzOutcome::Parsed)
    } else {
        Ok(PsdFuzzOutcome::Refused)
    }
}

fn probe_no_internal(codecs: &CodecSet, bytes: &[u8], limits: &Limits) -> Result<(), EngineError> {
    let probes = [
        DecodeOptions::default(),
        DecodeOptions {
            layer: Some(LayerDecode {
                index: 0,
                channel: LayerChannel::Color,
            }),
        },
        DecodeOptions {
            layer: Some(LayerDecode {
                index: 0,
                channel: LayerChannel::Mask,
            }),
        },
        DecodeOptions {
            layer: Some(LayerDecode {
                index: u32::MAX,
                channel: LayerChannel::Color,
            }),
        },
    ];
    for o in &probes {
        if let Err(e @ EngineError::Internal(_)) =
            codecs.shape(&mut Cursor::new(bytes), "psd", o, limits)
        {
            return Err(e);
        }
        if let Err(e @ EngineError::Internal(_)) =
            codecs.decode(&mut Cursor::new(bytes), "psd", o, limits, &NoMonitor)
        {
            return Err(e);
        }
    }
    Ok(())
}

fn make_raster(
    w: u32,
    h: u32,
    fmt: PixelFormat,
    pattern: u8,
    seed: u64,
) -> Result<Raster, EngineError> {
    if pattern % 4 == 1 {
        return Raster::zeroed(w, h, fmt, None);
    }
    let bpp = fmt.bytes_per_pixel();
    let mut raw = vec![0u8; (w as usize) * (h as usize) * bpp];
    let mut rng = determinism::rng_stream(seed, u64::from(pattern) + 77);
    match pattern % 4 {
        0 => {
            for b in &mut raw {
                *b = (rng.next_u32() & 0xFF) as u8;
            }
        }
        2 => {
            raw.fill(255);
        }
        _ => {
            // 端を透明・中央を不透明＋半透明にしてトリム境界と RLE ランの両方を踏む
            for y in 0..h {
                for x in 0..w {
                    let inside = x > 0 && x + 1 < w && y > 0 && y + 1 < h;
                    if !inside && w >= 3 && h >= 3 {
                        continue;
                    }
                    let off = ((y * w + x) as usize) * bpp;
                    for b in 0..bpp {
                        raw[off + b] = ((x * 31 + y * 53 + b as u32 * 17) & 0xFF) as u8;
                    }
                    if fmt.has_alpha() {
                        if matches!(fmt, PixelFormat::Rgba16 | PixelFormat::GrayA16) {
                            let a: u16 = if (x + y) % 2 == 0 { 65535 } else { 32768 };
                            raw[off + bpp - 2..off + bpp].copy_from_slice(&a.to_le_bytes());
                        } else {
                            raw[off + bpp - 1] = if (x + y) % 2 == 0 { 255 } else { 128 };
                        }
                    }
                }
            }
        }
    }
    Raster::from_rows(w, h, fmt, None, &raw)
}

fn make_write_mask(
    w: u32,
    h: u32,
    is_16: bool,
    code: u8,
    seed: u64,
) -> Result<Option<PsdWriteMask>, EngineError> {
    if code.is_multiple_of(3) {
        return Ok(None);
    }
    let fmt = if is_16 {
        PixelFormat::Gray16
    } else {
        PixelFormat::Gray8
    };
    let raster = make_raster(w, h, fmt, code >> 2, seed)?;
    Ok(Some(PsdWriteMask {
        raster,
        disabled: (code & 0x10) != 0,
        invert: (code & 0x20) != 0,
        position_relative: (code & 0x40) != 0,
    }))
}

fn sample_layer_name(code: u8) -> String {
    match code % 8 {
        0 => "背景".into(),
        1 => "レイヤー🎨日本語".into(),
        2 => String::new(),
        3 => "Layer_ASCII_123".into(),
        4 => "タブ\t改行\n制御\0文字".into(),
        5 => "あ".repeat(140), // 128 文字超のサニタイズ確認
        6 => "乗算オーバーレイ".into(),
        _ => "Clip&Group".into(),
    }
}

/// `KPSD` 構造化入力から `psd-kura-enc/1 → R2 決定性 → psd-kura-dec/1` 往復を検証する。
fn verify_kpsd_roundtrip(body: &[u8]) -> Result<PsdFuzzOutcome, EngineError> {
    let g = |i: usize| body.get(i).copied().unwrap_or(0);
    let w = (u32::from(g(0)) % 20) + 1;
    let h = (u32::from(g(1)) % 20) + 1;
    let is_16 = (g(2) & 1) != 0;
    let grayscale = (g(2) & 2) != 0;
    let merged_alpha = (g(2) & 4) != 0;
    let use_p3 = (g(2) & 8) != 0;
    let use_dpi = (g(2) & 16) != 0;
    let use_exif = (g(2) & 32) != 0;

    let merged_fmt = match (grayscale, is_16, merged_alpha) {
        (true, false, false) => PixelFormat::Gray8,
        (true, false, true) => PixelFormat::GrayA8,
        (true, true, false) => PixelFormat::Gray16,
        (true, true, true) => PixelFormat::GrayA16,
        (false, false, false) => PixelFormat::Rgb8,
        (false, false, true) => PixelFormat::Rgba8,
        (false, true, false) => PixelFormat::Rgb16,
        (false, true, true) => PixelFormat::Rgba16,
    };
    let layer_fmt = match (grayscale, is_16) {
        (true, false) => PixelFormat::GrayA8,
        (true, true) => PixelFormat::GrayA16,
        (false, false) => PixelFormat::Rgba8,
        (false, true) => PixelFormat::Rgba16,
    };

    let merged_px = make_raster(w, h, merged_fmt, g(3), u64::from(g(4)) + 1)?;
    let meta = ImageMeta {
        icc: if use_p3 {
            Some(standard_icc(ColorSpace::DisplayP3))
        } else if (g(2) & 64) != 0 {
            Some(standard_icc(ColorSpace::Srgb))
        } else {
            None
        },
        dpi: use_dpi.then_some((144, 144)),
        exif: use_exif.then(|| Arc::new(b"II*\x00\x08\x00\x00\x00\x00\x00\x00\x00".to_vec())),
        ..ImageMeta::default()
    };
    let merged = Image {
        px: merged_px,
        meta,
    };

    let count = (usize::from(g(5)) % 4) + 1;
    let mut nodes = Vec::new();
    for i in 0..count {
        let base_off = 6 + i * 6;
        let kind = g(base_off);
        let mode = LayerBlendMode::ALL[usize::from(g(base_off + 1)) % LayerBlendMode::ALL.len()];
        let opacity = g(base_off + 2);
        let flags = g(base_off + 3);
        let mask_code = g(base_off + 4);
        let name_code = g(base_off + 5);
        let ox = i32::from(kind as i8) / 8;
        let oy = i32::from(flags as i8) / 8;
        let lw = if (flags & 1) != 0 { (w / 2).max(1) } else { w };
        let lh = if (flags & 2) != 0 { (h / 2).max(1) } else { h };
        let empty = (flags & 4) != 0;

        if kind % 4 == 3 && i > 0 {
            // グループ（空グループ・通常 1 子・グループ内クリッピング子・2 段ネストを網羅）
            let variant = (kind >> 2) % 4;
            let base_seed = u64::from(g(4)) + 100 + i as u64;
            let children = match variant {
                0 => Vec::new(), // 空グループ（子 0 枚）
                1 => {
                    let child_px = make_raster(lw, lh, layer_fmt, kind.wrapping_add(1), base_seed)?;
                    vec![PsdWriteNode::Layer(PsdWriteLayer {
                        name: sample_layer_name(name_code.wrapping_add(1)),
                        offset: (ox, oy),
                        raster: if empty { None } else { Some(child_px) },
                        blend_mode: mode,
                        opacity,
                        visible: (flags & 8) == 0,
                        locked: (flags & 16) != 0,
                        clipping: false,
                        mask: make_write_mask(w, h, is_16, mask_code, base_seed + 100)?,
                    })]
                }
                2 => {
                    // グループ内クリッピング（基底子＋clipping=true の子）
                    let base_px = make_raster(lw, lh, layer_fmt, kind.wrapping_add(1), base_seed)?;
                    let clip_px =
                        make_raster(lw, lh, layer_fmt, kind.wrapping_add(2), base_seed + 17)?;
                    vec![
                        PsdWriteNode::Layer(PsdWriteLayer {
                            name: sample_layer_name(name_code.wrapping_add(1)),
                            offset: (ox, oy),
                            raster: Some(base_px),
                            blend_mode: mode,
                            opacity,
                            visible: true,
                            locked: false,
                            clipping: false,
                            mask: make_write_mask(w, h, is_16, mask_code, base_seed + 100)?,
                        }),
                        PsdWriteNode::Layer(PsdWriteLayer {
                            name: sample_layer_name(name_code.wrapping_add(2)),
                            offset: (ox + 1, oy + 1),
                            raster: if empty { None } else { Some(clip_px) },
                            blend_mode: LayerBlendMode::ALL[usize::from(
                                g(base_off + 1).wrapping_add(7),
                            ) % LayerBlendMode::ALL.len()],
                            opacity: opacity.max(64),
                            visible: (flags & 8) == 0,
                            locked: (flags & 16) != 0,
                            clipping: true,
                            mask: None,
                        }),
                    ]
                }
                _ => {
                    // 2 段ネストグループ（内グループは空または 1 子）
                    let inner_children = if empty {
                        Vec::new()
                    } else {
                        let inner_px =
                            make_raster(lw, lh, layer_fmt, kind.wrapping_add(3), base_seed + 31)?;
                        vec![PsdWriteNode::Layer(PsdWriteLayer {
                            name: sample_layer_name(name_code.wrapping_add(3)),
                            offset: (ox, oy),
                            raster: Some(inner_px),
                            blend_mode: mode,
                            opacity,
                            visible: (flags & 8) == 0,
                            locked: false,
                            clipping: false,
                            mask: make_write_mask(w, h, is_16, mask_code, base_seed + 150)?,
                        })]
                    };
                    vec![PsdWriteNode::Group(PsdWriteGroup {
                        name: sample_layer_name(name_code.wrapping_add(2)),
                        pass_through: (flags & 16) != 0,
                        blend_mode: mode,
                        opacity,
                        visible: true,
                        locked: false,
                        clipping: false,
                        mask: None,
                        children: inner_children,
                    })]
                }
            };
            nodes.push(PsdWriteNode::Group(PsdWriteGroup {
                name: sample_layer_name(name_code),
                pass_through: (flags & 32) != 0,
                blend_mode: mode,
                opacity,
                visible: (flags & 64) == 0,
                locked: (flags & 128) != 0,
                clipping: false,
                mask: make_write_mask(
                    w,
                    h,
                    is_16,
                    mask_code.wrapping_add(1),
                    u64::from(g(4)) + 300 + i as u64,
                )?,
                children,
            }));
        } else {
            let px = if empty {
                None
            } else {
                Some(make_raster(
                    lw,
                    lh,
                    layer_fmt,
                    kind,
                    u64::from(g(4)) + 50 + i as u64,
                )?)
            };
            nodes.push(PsdWriteNode::Layer(PsdWriteLayer {
                name: sample_layer_name(name_code),
                offset: (ox, oy),
                raster: px,
                blend_mode: mode,
                opacity,
                visible: (flags & 8) == 0,
                locked: (flags & 16) != 0,
                clipping: i > 0 && (flags & 32) != 0,
                mask: make_write_mask(w, h, is_16, mask_code, u64::from(g(4)) + 400 + i as u64)?,
            }));
        }
    }

    let spec = PsdWriteSpec {
        merged: &merged,
        nodes: &nodes,
    };
    let encoded1 = encode_psd_bytes(&spec, &NoMonitor)?;
    let encoded2 = encode_psd_bytes(&spec, &NoMonitor)?;
    if encoded1 != encoded2 {
        return Err(EngineError::Internal(
            "psd-kura-enc/1 が同一入力で異なるバイト列を出力しました（R2 決定性違反）".into(),
        ));
    }

    // 読み戻し・1 パス一致・キャンバス属性一致を検証
    let limits = psd_fuzz_limits();
    let doc = psd::inspect_layers(&mut Cursor::new(&encoded1), &limits)?
        .ok_or_else(|| EngineError::Internal("書き出した PSD からレイヤーが読めません".into()))?;
    let want_depth = if is_16 { 16 } else { 8 };
    if (doc.width, doc.height, doc.depth, doc.grayscale) != (w, h, want_depth, grayscale) {
        return Err(EngineError::Internal(format!(
            "書き出し PSD のヘッダが不一致: got=({},{},{},{}) want=({w},{h},{want_depth},{grayscale})",
            doc.width, doc.height, doc.depth, doc.grayscale
        )));
    }
    if doc.nodes.len() != nodes.len() {
        return Err(EngineError::Internal(format!(
            "書き出し PSD のトップレベル層数が不一致: {} vs {}",
            doc.nodes.len(),
            nodes.len()
        )));
    }

    verify_raw_psd(&encoded1, true)
}

/// 1 入力の検査本体（種検証テスト・`fuzz_psd_layers` の両方から呼ぶ）。
pub fn psd_layers_case(data: &[u8]) -> Result<PsdFuzzOutcome, EngineError> {
    if let Some(rest) = data.strip_prefix(KPSD_MAGIC) {
        verify_kpsd_roundtrip(rest)
    } else {
        verify_raw_psd(data, false)
    }
}

/// ファズの入口（`fuzz/fuzz_targets/psd_layers.rs` および `tests/fuzz_smoke.rs`）。
pub fn fuzz_psd_layers(data: &[u8]) -> Result<(), String> {
    let r = super::catch_own_panic(|| psd_layers_case(data));
    match r {
        Err(at) => Err(format!("psd_layers: 自前のコードの panic（{at}）")),
        Ok(Err(EngineError::Internal(m))) => Err(format!("psd_layers: {m}")),
        Ok(Err(e)) => Err(format!("psd_layers: 想定外エラー {e}")),
        Ok(Ok(_)) => Ok(()),
    }
}

// ------------------------------------------------------------------ 合成 PSD / PSB 種ビルダー

fn write_len(out: &mut Vec<u8>, psb: bool, len: u64) {
    if psb {
        out.extend_from_slice(&len.to_be_bytes());
    } else {
        out.extend_from_slice(&(len as u32).to_be_bytes());
    }
}

fn encode_plane_zip(plane: &[u8], w: u32, h: u32, depth: u16, with_pred: bool) -> Vec<u8> {
    let mut work = plane.to_vec();
    if with_pred && w > 0 && h > 0 {
        let row_bytes = (w as usize) * if depth == 16 { 2 } else { 1 };
        for row in work.chunks_exact_mut(row_bytes) {
            if depth == 8 {
                for x in (1..row.len()).rev() {
                    row[x] = row[x].wrapping_sub(row[x - 1]);
                }
            } else {
                let n = w as usize;
                for x in (1..n).rev() {
                    let cur = u16::from_be_bytes([row[x * 2], row[x * 2 + 1]]);
                    let prev = u16::from_be_bytes([row[(x - 1) * 2], row[(x - 1) * 2 + 1]]);
                    let diff = cur.wrapping_sub(prev).to_be_bytes();
                    row[x * 2] = diff[0];
                    row[x * 2 + 1] = diff[1];
                }
            }
        }
    }
    zlib::deflate_zlib(&work, zlib::Level::Fast)
}

struct SeedLayer {
    top: i32,
    left: i32,
    bottom: i32,
    right: i32,
    blend_key: [u8; 4],
    opacity: u8,
    clipping: u8,
    flags: u8,
    mask_extra: Vec<u8>,
    extra_blocks: Vec<([u8; 4], Vec<u8>)>,
    compression: u16,
    channels: Vec<(i16, Vec<u8>)>,
}

fn build_synthetic_psd(
    psb: bool,
    w: u32,
    h: u32,
    depth: u16,
    layers: &[SeedLayer],
    use_lr16: bool,
) -> Vec<u8> {
    let mut out = Vec::new();
    out.extend_from_slice(b"8BPS");
    out.extend_from_slice(&(if psb { 2u16 } else { 1u16 }).to_be_bytes());
    out.extend_from_slice(&[0u8; 6]);
    out.extend_from_slice(&4u16.to_be_bytes()); // RGBA
    out.extend_from_slice(&h.to_be_bytes());
    out.extend_from_slice(&w.to_be_bytes());
    out.extend_from_slice(&depth.to_be_bytes());
    out.extend_from_slice(&3u16.to_be_bytes()); // RGB
    out.extend_from_slice(&0u32.to_be_bytes()); // Color Mode Data
    out.extend_from_slice(&0u32.to_be_bytes()); // Image Resources

    // Layer Info 本体
    let mut layer_info = Vec::new();
    layer_info.extend_from_slice(&(-(layers.len() as i16)).to_be_bytes());
    let mut encoded_chans: Vec<Vec<Vec<u8>>> = Vec::with_capacity(layers.len());
    for l in layers {
        let lw = l.right.saturating_sub(l.left).max(0) as u32;
        let lh = l.bottom.saturating_sub(l.top).max(0) as u32;
        let mut ch_datas = Vec::with_capacity(l.channels.len());
        layer_info.extend_from_slice(&l.top.to_be_bytes());
        layer_info.extend_from_slice(&l.left.to_be_bytes());
        layer_info.extend_from_slice(&l.bottom.to_be_bytes());
        layer_info.extend_from_slice(&l.right.to_be_bytes());
        layer_info.extend_from_slice(&(l.channels.len() as u16).to_be_bytes());
        for (cid, raw_plane) in &l.channels {
            let mut ch = Vec::new();
            ch.extend_from_slice(&l.compression.to_be_bytes());
            match l.compression {
                0 => ch.extend_from_slice(raw_plane),
                2 => ch.extend_from_slice(&encode_plane_zip(raw_plane, lw, lh, depth, false)),
                3 => ch.extend_from_slice(&encode_plane_zip(raw_plane, lw, lh, depth, true)),
                _ => ch.extend_from_slice(raw_plane),
            }
            layer_info.extend_from_slice(&cid.to_be_bytes());
            write_len(&mut layer_info, psb, ch.len() as u64);
            ch_datas.push(ch);
        }
        encoded_chans.push(ch_datas);

        layer_info.extend_from_slice(b"8BIM");
        layer_info.extend_from_slice(&l.blend_key);
        layer_info.push(l.opacity);
        layer_info.push(l.clipping);
        layer_info.push(l.flags);
        layer_info.push(0);

        let mut extra = Vec::new();
        extra.extend_from_slice(&(l.mask_extra.len() as u32).to_be_bytes());
        extra.extend_from_slice(&l.mask_extra);
        extra.extend_from_slice(&0u32.to_be_bytes()); // blending ranges
        extra.extend_from_slice(&[1, b'L', 0, 0]); // Pascal 名（4 バイト揃え）
        for (key, body) in &l.extra_blocks {
            extra.extend_from_slice(b"8BIM");
            extra.extend_from_slice(key);
            extra.extend_from_slice(&(body.len() as u32).to_be_bytes());
            extra.extend_from_slice(body);
            if body.len() % 2 == 1 {
                extra.push(0);
            }
        }
        layer_info.extend_from_slice(&(extra.len() as u32).to_be_bytes());
        layer_info.extend_from_slice(&extra);
    }
    for chs in encoded_chans {
        for ch in chs {
            layer_info.extend_from_slice(&ch);
        }
    }
    if layer_info.len() % 2 == 1 {
        layer_info.push(0);
    }

    // Layer and Mask Information
    let mut lm = Vec::new();
    if use_lr16 {
        write_len(&mut lm, psb, 0); // 外側 Layer Info 長 0
        lm.extend_from_slice(&0u32.to_be_bytes()); // Global Layer Mask Info
        lm.extend_from_slice(b"8BIMLr16");
        write_len(&mut lm, psb, layer_info.len() as u64);
        lm.extend_from_slice(&layer_info);
        if layer_info.len() % 4 != 0 {
            lm.resize(lm.len() + (4 - (layer_info.len() % 4)), 0);
        }
        lm.extend_from_slice(b"8BIMMt16");
        lm.extend_from_slice(&0u32.to_be_bytes());
    } else {
        write_len(&mut lm, psb, layer_info.len() as u64);
        lm.extend_from_slice(&layer_info);
        lm.extend_from_slice(&0u32.to_be_bytes()); // Global Layer Mask Info
    }
    write_len(&mut out, psb, lm.len() as u64);
    out.extend_from_slice(&lm);

    // Image Data（Raw 圧縮 0、4 チャンネル × w × h）
    out.extend_from_slice(&0u16.to_be_bytes());
    let plane_bytes = (w as usize) * (h as usize) * if depth == 16 { 2 } else { 1 };
    out.resize(out.len() + plane_bytes * 4, 0x80);
    out
}

fn plain_layer(w: u32, h: u32, depth: u16, comp: u16) -> SeedLayer {
    let n = (w as usize) * (h as usize) * if depth == 16 { 2 } else { 1 };
    let plane =
        |seed: u8| -> Vec<u8> { (0..n).map(|i| seed.wrapping_add((i * 13) as u8)).collect() };
    SeedLayer {
        top: 0,
        left: 0,
        bottom: h as i32,
        right: w as i32,
        blend_key: *b"norm",
        opacity: 220,
        clipping: 0,
        flags: 0,
        mask_extra: Vec::new(),
        extra_blocks: Vec::new(),
        compression: comp,
        channels: vec![
            (0, plane(10)),
            (1, plane(80)),
            (2, plane(160)),
            (-1, vec![0xFF; n]),
        ],
    }
}

fn divider_layer(div_type: u32, key: Option<[u8; 4]>, use_lsdk: bool) -> SeedLayer {
    let mut body = Vec::new();
    body.extend_from_slice(&div_type.to_be_bytes());
    if let Some(k) = key {
        body.extend_from_slice(b"8BIM");
        body.extend_from_slice(&k);
    }
    SeedLayer {
        top: 0,
        left: 0,
        bottom: 0,
        right: 0,
        blend_key: *b"norm",
        opacity: 255,
        clipping: 0,
        flags: if div_type == 3 { 2 } else { 0 },
        mask_extra: Vec::new(),
        extra_blocks: vec![(if use_lsdk { *b"lsdk" } else { *b"lsct" }, body)],
        compression: 0,
        channels: vec![
            (0, Vec::new()),
            (1, Vec::new()),
            (2, Vec::new()),
            (-1, Vec::new()),
        ],
    }
}

/// `psd_layers` ファズの初期種（PSD v1 / PSB v2・ZIP 2/3・16bit `Lr16`・20/28/36/38B マスク `-2`/`-3`・
/// 深さ > 64 拒否・不均衡 `lsct`/`lsdk`・不正 UTF-16BE `luni`・未対応ブロック・極端矩形・`KPSD` 往復種）。
pub fn psd_layers_seeds() -> Vec<Vec<u8>> {
    let mut seeds = Vec::new();

    // 1. PSD v1 8bit：Raw(0) / ZIP(2) / ZIP+予測(3) ＋ 負座標オフセット ＋ クリッピング ＋ 未対応ブロック
    let mut l0 = plain_layer(6, 5, 8, 2);
    l0.blend_key = *b"mul ";
    l0.extra_blocks.push((*b"TySh", vec![0; 8]));
    l0.extra_blocks.push((*b"lfx2", vec![0; 8]));
    let mut l1 = plain_layer(4, 4, 8, 3);
    l1.left = -2;
    l1.top = -1;
    l1.right = 2;
    l1.bottom = 3;
    l1.clipping = 1;
    l1.blend_key = *b"diss"; // 未対応モード警告
    l1.extra_blocks.push((*b"SoLd", vec![0; 8]));
    l1.extra_blocks.push((*b"vmsk", vec![0; 8]));
    l1.extra_blocks.push((*b"levl", vec![0; 8]));
    seeds.push(build_synthetic_psd(false, 8, 6, 8, &[l0, l1], false));

    // 2. PSD v1 16bit `Lr16` ZIP+予測(3)
    let l16 = plain_layer(6, 4, 16, 3);
    seeds.push(build_synthetic_psd(false, 6, 4, 16, &[l16], true));

    // 3. PSB v2（64 ビット長）＋ ZIP(2) ＋ 通過グループ `lsdk`
    let g_end = divider_layer(3, None, true);
    let g_child = plain_layer(5, 5, 8, 2);
    let g_start = divider_layer(1, Some(*b"pass"), true);
    seeds.push(build_synthetic_psd(
        true,
        6,
        6,
        8,
        &[g_end, g_child, g_start],
        false,
    ));

    // 4. マスクサイズ各種：20B / 28B（params 付き） / 36B（real mask -3 付き） / 38B（-3 なし全 4 パラメータ）
    let mut l_m20 = plain_layer(4, 4, 8, 0);
    let mut m20 = Vec::new();
    m20.extend_from_slice(&1i32.to_be_bytes()); // top
    m20.extend_from_slice(&1i32.to_be_bytes()); // left
    m20.extend_from_slice(&3i32.to_be_bytes()); // bottom
    m20.extend_from_slice(&3i32.to_be_bytes()); // right
    m20.push(255); // default_color
    m20.push(0x04); // invert
    m20.extend_from_slice(&[0, 0]);
    l_m20.mask_extra = m20;
    l_m20.channels.push((-2, vec![128; 4]));

    let mut l_m36 = plain_layer(4, 4, 8, 0);
    let mut m36 = Vec::new();
    // 20B 基本
    m36.extend_from_slice(&0i32.to_be_bytes());
    m36.extend_from_slice(&0i32.to_be_bytes());
    m36.extend_from_slice(&2i32.to_be_bytes());
    m36.extend_from_slice(&2i32.to_be_bytes());
    m36.push(0);
    m36.push(0x00);
    // 16B real mask (-3 あり)
    m36.push(0x04); // real_flags (invert)
    m36.push(0); // real_default_color
    m36.extend_from_slice(&0i32.to_be_bytes());
    m36.extend_from_slice(&0i32.to_be_bytes());
    m36.extend_from_slice(&3i32.to_be_bytes());
    m36.extend_from_slice(&3i32.to_be_bytes());
    l_m36.mask_extra = m36;
    l_m36.channels.push((-2, vec![200; 4]));
    l_m36.channels.push((-3, vec![100; 9]));

    let mut l_m38 = plain_layer(4, 4, 8, 0);
    let mut m38 = Vec::new();
    m38.extend_from_slice(&0i32.to_be_bytes());
    m38.extend_from_slice(&0i32.to_be_bytes());
    m38.extend_from_slice(&2i32.to_be_bytes());
    m38.extend_from_slice(&2i32.to_be_bytes());
    m38.push(0);
    m38.push(0x10); // bit 4: mask parameters present
    m38.push(0x0F); // 全 4 パラメータ（user density 1B + user feather 8B + vec density 1B + vec feather 8B）
    m38.push(200);
    m38.extend_from_slice(&2.5f64.to_be_bytes());
    m38.push(255);
    m38.extend_from_slice(&1.0f64.to_be_bytes());
    l_m38.mask_extra = m38;
    l_m38.channels.push((-2, vec![180; 4]));
    seeds.push(build_synthetic_psd(
        false,
        4,
        4,
        8,
        &[l_m20, l_m36, l_m38],
        false,
    ));

    // 5. 不正 UTF-16BE `luni`（不対サロゲート・奇数長・制御文字）＋不均衡 `lsct`
    let mut l_bad_luni = plain_layer(3, 3, 8, 0);
    let mut luni = Vec::new();
    luni.extend_from_slice(&3u32.to_be_bytes());
    luni.extend_from_slice(&0xD800u16.to_be_bytes()); // 不対サロゲート
    luni.extend_from_slice(&0x000Au16.to_be_bytes()); // \n 制御文字
    luni.extend_from_slice(&0x3042u16.to_be_bytes()); // 'あ'
    l_bad_luni.extra_blocks.push((*b"luni", luni));
    let dangling_close = divider_layer(3, None, false);
    seeds.push(build_synthetic_psd(
        false,
        4,
        4,
        8,
        &[l_bad_luni, dangling_close],
        false,
    ));

    // 6. 入れ子 66 段（MAX_PSD_GROUP_DEPTH=64 超過 → Limit 拒否境界）
    let mut deep = Vec::with_capacity(66 * 2 + 1);
    for _ in 0..66 {
        deep.push(divider_layer(3, None, false));
    }
    deep.push(plain_layer(2, 2, 8, 0));
    for _ in 0..66 {
        deep.push(divider_layer(1, Some(*b"norm"), false));
    }
    seeds.push(build_synthetic_psd(false, 2, 2, 8, &deep, false));

    // 7. 極端／逆転外接矩形（left > right・負極大）
    let mut l_extreme = plain_layer(0, 0, 8, 0);
    l_extreme.left = 100;
    l_extreme.right = 10;
    l_extreme.top = i32::MIN + 1;
    l_extreme.bottom = i32::MIN + 1;
    seeds.push(build_synthetic_psd(false, 4, 4, 8, &[l_extreme], false));

    // 8. `KPSD` 構造化エンコード→デコード往復種（8/16bit・RGB/Gray・グループ・クリップ・マスク・Display P3・EXIF・DPI）
    for cfg in [
        // 8bit RGBA + Display P3 + DPI + EXIF + 3 層（クリップ＋グループ＋マスク）
        vec![
            10, 8, 0x3C, 3, 1, 3, 0, 2, 220, 0x00, 1, 1, 1, 10, 180, 0x20, 2, 6, 3, 18, 200, 0x20,
            1, 4,
        ],
        // 16bit RGB (`Lr16`) + マスク（反転・default 255）+ グループ
        vec![
            8, 6, 0x0D, 0, 2, 2, 0, 17, 255, 0x00, 0x25, 0, 3, 19, 190, 0x00, 0x15, 7,
        ],
        // 8bit Grayscale + アルファなし + 空レイヤー含む
        vec![
            6, 6, 0x42, 2, 3, 2, 0, 9, 255, 0x04, 0, 2, 2, 14, 140, 0x08, 1, 5,
        ],
        // 16bit Grayscale (`Lr16` + `Mt16`) + アルファあり + 通過グループ（variant=1: 1 子）
        vec![
            7, 5, 0x17, 3, 4, 2, 1, 6, 200, 0x01, 2, 3, 7, 0, 230, 0x20, 1, 1,
        ],
        // 8bit RGBA + 空グループ（variant=0: kind=3）・グループ内クリッピング（variant=2: kind=11）・2 段ネスト（variant=3: kind=15）
        vec![
            8, 8, 0x0C, 3, 5, 4, // 基底画素レイヤー
            0, 0, 255, 0x00, 0, 0, // 空グループ (kind=3, (3>>2)%4=0)
            3, 2, 200, 0x20, 1,
            2, // グループ内クリッピング子 (kind=11, (11>>2)%4=2)
            11, 5, 220, 0x00, 2, 3, // 2 段ネストグループ (kind=15, (15>>2)%4=3)
            15, 11, 210, 0x30, 1, 4,
        ],
    ] {
        let mut s = KPSD_MAGIC.to_vec();
        s.extend_from_slice(&cfg);
        seeds.push(s);
    }

    seeds
}
