//! 決定的な合成テストフォント生成器（M25 段 1。docs/editing.md §25.1・§17 E86）。
//!
//! OS フォント・外部ファイルに一切依存せず、純 Rust で有効な TrueType SFNT（`head` / `hhea` /
//! `maxp` / `OS/2` / `hmtx` / `vhea` / `vmtx` / `cmap` format 4・12・14 / `name` / `post` /
//! `loca` / `glyf` / `GSUB(liga, vert, vrt2)` / `GPOS(kern)` / 任意 `fvar`+`gvar`）・
//! 2 face TTC・WOFF 1.0（自作 `codec::zlib` 圧縮）および非対応検査用 `sbix` ビットマップ専用 TTF を
//! 1 バイトまで決定的に生成する。

use std::collections::BTreeMap;
use std::sync::Arc;

use serde::{Deserialize, Serialize};

use crate::codec::zlib::{Level, deflate_zlib};
use crate::error::EngineError;
use crate::value::{FontData, FontFormat, Value};

/// 合成テストフォントのプリセット（`InputGen::Font`・`FileGen::Font` 共用）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum FontPreset {
    /// 標準単一 TTF（ASCII・ひらがな・カタカナ・漢字・補助面 U+2000B・IVS・ヘブライ／アラビア RTL・
    /// `GSUB(liga, vert, vrt2)`・`GPOS(kern)` 内蔵）。
    Standard,
    /// 可変フォント TTF（`Standard` に `fvar` `wght` 100..=900・`gvar` 輪郭変位を付加）。
    Variable,
    /// 補助フォールバック専用 TTF（`Standard` に含まれないギリシャ文字 `αβγ` と記号 `★♠` のみ収録）。
    FallbackExtra,
    /// 2 face TTC（face 0 = 標準ウェイト・face 1 = 太字ウェイト）。
    Ttc2Face,
    /// WOFF 1.0（`Standard` を自作 `codec::zlib` でテーブル圧縮してラップ）。
    Woff1,
}

/// プリセットに対応するファイル形式 ID（`ttf` / `ttc` / `woff`）。
pub fn preset_format(preset: FontPreset) -> &'static str {
    match preset {
        FontPreset::Standard | FontPreset::Variable | FontPreset::FallbackExtra => "ttf",
        FontPreset::Ttc2Face => "ttc",
        FontPreset::Woff1 => "woff",
    }
}

/// プリセットの生フォントファイルバイト列を決定的に生成する。
pub fn preset_bytes(preset: FontPreset) -> Vec<u8> {
    match preset {
        FontPreset::Standard => build_standard_ttf(0, false, "KuraTest", "Regular", 400),
        FontPreset::Variable => build_standard_ttf(0, true, "KuraTestVar", "Regular", 400),
        FontPreset::FallbackExtra => build_fallback_ttf(),
        FontPreset::Ttc2Face => {
            let f0 = build_standard_ttf(0, false, "KuraTestTTC", "Regular", 400);
            let f1 = build_standard_ttf(60, false, "KuraTestTTC", "Bold", 700);
            build_ttc(&[f0, f1])
        }
        FontPreset::Woff1 => {
            let sfnt = build_standard_ttf(0, false, "KuraTest", "Regular", 400);
            wrap_woff1(&sfnt, true)
        }
    }
}

/// プリセットからデコード済み [`Value::Font`] を生成する（`InputGen::Font` 用）。
pub fn generate_font_value(preset: FontPreset) -> Result<Value, EngineError> {
    match preset {
        FontPreset::Woff1 => {
            let bytes = preset_bytes(FontPreset::Woff1);
            let mut cur = std::io::Cursor::new(&bytes);
            let codec = crate::codec::font::FontCodec;
            crate::codec::Decoder::decode(
                &codec,
                &mut cur,
                "woff",
                &crate::doc::DecodeOptions::default(),
                &crate::limits::Limits::default(),
                &crate::monitor::NoMonitor,
            )
        }
        FontPreset::Ttc2Face => {
            let bytes = preset_bytes(FontPreset::Ttc2Face);
            let data = FontData::new(Arc::from(bytes), 2, FontFormat::Ttc)?;
            Ok(Value::Font(Arc::new(data)))
        }
        FontPreset::Standard | FontPreset::Variable | FontPreset::FallbackExtra => {
            let bytes = preset_bytes(preset);
            let data = FontData::new(Arc::from(bytes), 1, FontFormat::Ttf)?;
            Ok(Value::Font(Arc::new(data)))
        }
    }
}

/// 非対応検査用：ベクタ輪郭（`glyf`/`CFF `/`CFF2`）を一切持たず `sbix` のみを持つ TTF を生成する。
pub fn build_sbix_only_ttf() -> Vec<u8> {
    let mut tables: Vec<([u8; 4], Vec<u8>)> = Vec::new();
    let num_glyphs = 2u16;
    tables.push((*b"head", build_head(-50, -200, 1000, 800)));
    tables.push((*b"hhea", build_hhea(800, -200, 1000, num_glyphs)));
    tables.push((*b"maxp", build_maxp(num_glyphs, 8, 2)));
    tables.push((*b"OS/2", build_os2(400)));
    tables.push((*b"hmtx", build_hmtx(&[(600, 50), (600, 50)])));
    tables.push((*b"cmap", build_cmap(&[(b'A' as u32, 1)], &[])));
    tables.push((*b"name", build_name("KuraSbix", "Regular", false)));
    tables.push((*b"post", build_post()));
    // 最小 sbix テーブルヘッダ（version=1, flags=1, numStrikes=0）
    let mut sbix = Vec::new();
    push_u16(&mut sbix, 1);
    push_u16(&mut sbix, 1);
    push_u32(&mut sbix, 0);
    tables.push((*b"sbix", sbix));
    assemble_sfnt([0x00, 0x01, 0x00, 0x00], tables)
}

/// 1 グリフの定義。
struct GlyphSpec {
    advance_w: u16,
    lsb: i16,
    advance_h: u16,
    tsb: i16,
    /// 各輪郭の (x, y) 点列（空なら空白グリフ）。
    contours: Vec<Vec<(i16, i16)>>,
    /// `gvar` 用：各点の X 変位（`wght = 900` ピーク時）。
    gvar_dx: Vec<i16>,
}

fn rect_contour(x0: i16, y0: i16, x1: i16, y1: i16, cw: bool) -> Vec<(i16, i16)> {
    if cw {
        vec![(x0, y0), (x0, y1), (x1, y1), (x1, y0)]
    } else {
        vec![(x0, y0), (x1, y0), (x1, y1), (x0, y1)]
    }
}

/// コードポイント種別とシードに応じた決定的な幾何グリフを作る（文字ごとに形が異なる）。
fn make_geometric_glyph(seed: u32, advance_w: u16, bold_expand: i16) -> GlyphSpec {
    let adv = i16::try_from(advance_w).unwrap_or(600);
    let margin = (adv / 8).clamp(30, 100);
    let x0 = margin.saturating_sub(bold_expand / 2).max(10);
    let x1 = (adv - margin).saturating_add(bold_expand / 2).min(adv - 10);
    let mid_x = (x0 + x1) / 2;
    let stem = ((x1 - x0) / 4 + bold_expand / 2).clamp(40, (x1 - x0) / 2);

    // シードの下位ビットで上部・中央・下部のバー配置を変え、文字ごとに異なる視覚形状を持たせる
    let top_y = 680 - ((seed & 3) as i16) * 35;
    let bot_y = 40 + (((seed >> 2) & 3) as i16) * 30;
    let bar_y = 280 + (((seed >> 4) & 3) as i16) * 50;
    let variant = (seed >> 6) & 3;

    let contours = match variant {
        0 => {
            // 左縦棒＋上横棒（Γ / F / L 系の非対称形）
            vec![
                rect_contour(x0, bot_y, x0 + stem, top_y, true),
                rect_contour(x0 + stem, top_y - stem, x1, top_y, true),
            ]
        }
        1 => {
            // 右縦棒＋中央横棒
            vec![
                rect_contour(x1 - stem, bot_y, x1, top_y, true),
                rect_contour(x0, bar_y, x1 - stem, bar_y + stem, true),
            ]
        }
        2 => {
            // 中央縦棒＋下横棒（逆 T 形）
            let cx0 = mid_x - stem / 2;
            let cx1 = cx0 + stem;
            vec![
                rect_contour(cx0, bot_y + stem, cx1, top_y, true),
                rect_contour(x0, bot_y, x1, bot_y + stem, true),
            ]
        }
        _ => {
            // 外枠＋内側小抜き（API / O 系）
            let inner_pad = stem.max(60);
            if x1 - x0 > inner_pad * 2 + 20 && top_y - bot_y > inner_pad * 2 + 20 {
                vec![
                    rect_contour(x0, bot_y, x1, top_y, true),
                    rect_contour(
                        x0 + inner_pad,
                        bot_y + inner_pad,
                        x1 - inner_pad,
                        top_y - inner_pad,
                        false,
                    ),
                ]
            } else {
                vec![rect_contour(x0, bot_y, x1, top_y, true)]
            }
        }
    };

    // `gvar` の `wght=900` ピーク変位：右側の点を +55、左側の点を -55 に広げる
    let mut gvar_dx = Vec::new();
    for c in &contours {
        for &(px, _) in c {
            if px >= mid_x {
                gvar_dx.push(55);
            } else {
                gvar_dx.push(-55);
            }
        }
    }
    GlyphSpec {
        advance_w,
        lsb: x0,
        advance_h: 1000,
        tsb: 100,
        contours,
        gvar_dx,
    }
}

fn make_notdef(bold_expand: i16) -> GlyphSpec {
    let x0 = (60 - bold_expand / 4).max(20);
    let x1 = 540 + bold_expand / 4;
    let contours = vec![
        rect_contour(x0, 0, x1, 700, true),
        rect_contour(x0 + 70, 70, x1 - 70, 630, false),
    ];
    let gvar_dx = vec![-40, -40, 40, 40, -20, 20, 20, -20];
    GlyphSpec {
        advance_w: 600,
        lsb: x0,
        advance_h: 1000,
        tsb: 100,
        contours,
        gvar_dx,
    }
}

fn make_space(advance_w: u16) -> GlyphSpec {
    GlyphSpec {
        advance_w,
        lsb: 0,
        advance_h: 1000,
        tsb: 0,
        contours: Vec::new(),
        gvar_dx: Vec::new(),
    }
}

fn build_standard_ttf(
    bold_expand: i16,
    variable: bool,
    family: &str,
    subfamily: &str,
    weight_class: u16,
) -> Vec<u8> {
    let mut glyphs: Vec<GlyphSpec> = Vec::new();
    let mut cmap_map: BTreeMap<u32, u16> = BTreeMap::new();

    // GID 0: .notdef
    glyphs.push(make_notdef(bold_expand));

    // 収録文字リスト
    let mut chars: Vec<char> = Vec::new();
    // ASCII 印字可能文字（0x20..=0x7E）
    for cp in 0x20u32..=0x7Eu32 {
        if let Some(c) = char::from_u32(cp) {
            chars.push(c);
        }
    }
    // ひらがな・カタカナ・約物・漢字・ヘブライ・アラビア・補助面漢字
    const EXTRA: &str = concat!(
        "　、。，．・：；？！（「『【〔〈《）」』】〕〉》ー",
        "ぁぃぅぇぉっゃゅょゎ",
        "あいうえおかきくけこさしすせそたちつてとなにぬねのはひふへほまみむめもやゆよらりるれろわをん",
        "がぎぐげござじずぜぞだぢづでどばびぶべぼぱぴぷぺぽ",
        "ァィゥェォッャュョヮ",
        "アイウエオカキクケコサシスセソタチツテトナニヌネノハヒフヘホマミムメモヤユヨラリルレロワヲン",
        "文字図形縦横日本語辺境界影光彩標準太字試作見本表現組版描画",
        "אבגדהוזח",
        "ابتثجحخد",
        "\u{2000B}",
    );
    for c in EXTRA.chars() {
        if !cmap_map.contains_key(&(c as u32)) {
            chars.push(c);
        }
    }

    for c in chars {
        let cp = c as u32;
        if cmap_map.contains_key(&cp) {
            continue;
        }
        let gid = glyphs.len() as u16;
        cmap_map.insert(cp, gid);
        let spec = if c == ' ' {
            make_space(300)
        } else if c == '\u{3000}' {
            make_space(1000)
        } else {
            let adv = match c {
                'i' | 'l' | '!' | '.' | ',' | ':' | ';' | '|' => 350,
                'W' | 'M' => 820,
                _ if cp < 0x80 => 580,
                c if (0x0590..=0x06FF).contains(&(c as u32)) => 600,
                _ => 1000,
            };
            let seed = cp.wrapping_mul(2654435761) >> 16;
            make_geometric_glyph(seed, adv, bold_expand)
        };
        glyphs.push(spec);
    }

    // 特殊 GSUB 置換先グリフ（cmap に直接載せず、合字・縦書き・IVS で到達する）
    let fi_lig_gid = glyphs.len() as u16;
    glyphs.push({
        // `fi` 合字：特徴的な二重縦棒＋連結アーチ（advance 740）
        let x0 = 60;
        let x1 = 680 + bold_expand / 2;
        let contours = vec![
            rect_contour(x0, 40, x0 + 140, 720, true),
            rect_contour(x1 - 140, 40, x1, 720, true),
            rect_contour(x0 + 140, 580, x1 - 140, 720, true),
        ];
        let gvar_dx = vec![-40, -40, 20, 20, -20, -20, 40, 40, -20, -20, 20, 20];
        GlyphSpec {
            advance_w: 740,
            lsb: x0,
            advance_h: 1000,
            tsb: 100,
            contours,
            gvar_dx,
        }
    });

    // 縦書き専用置換グリフ（`vert` / `vrt2`）：「 」 ー 、 。
    let vert_sources = ['「', '」', 'ー', '、', '。'];
    let mut vert_pairs: Vec<(u16, u16)> = Vec::new();
    for (idx, ch) in vert_sources.iter().enumerate() {
        if let Some(&src_gid) = cmap_map.get(&(*ch as u32)) {
            let dst_gid = glyphs.len() as u16;
            // 縦書き用であることが画素レベルで明確に判別できる縦長バー形状
            let x0 = 400 - (idx as i16) * 20;
            let x1 = 600 + (idx as i16) * 20;
            let contours = vec![
                rect_contour(x0, 80, x1, 740, true),
                rect_contour(x0 - 80, 620, x1 + 80, 740, true),
            ];
            let gvar_dx = vec![-45, -45, 45, 45, -45, -45, 45, 45];
            glyphs.push(GlyphSpec {
                advance_w: 1000,
                lsb: x0 - 80,
                advance_h: 1000,
                tsb: 80,
                contours,
                gvar_dx,
            });
            vert_pairs.push((src_gid, dst_gid));
        }
    }

    // IVS（異体字セレクタ）置換先グリフ：(U+8FBA '辺', U+E0101)
    let ivs_gid = glyphs.len() as u16;
    glyphs.push({
        let contours = vec![
            rect_contour(120, 60, 880, 220, true),
            rect_contour(120, 520, 880, 680, true),
            rect_contour(420, 220, 580, 520, true),
        ];
        let gvar_dx = vec![-50, -50, 50, 50, -50, -50, 50, 50, -30, -30, 30, 30];
        GlyphSpec {
            advance_w: 1000,
            lsb: 120,
            advance_h: 1000,
            tsb: 100,
            contours,
            gvar_dx,
        }
    });

    let cmap_entries: Vec<(u32, u16)> = cmap_map.iter().map(|(&k, &v)| (k, v)).collect();
    let uvs_entries: Vec<(u32, u32, u16)> = vec![(0xE0101, '辺' as u32, ivs_gid)];

    let f_gid = cmap_map.get(&(b'f' as u32)).copied().unwrap_or(1);
    let i_gid = cmap_map.get(&(b'i' as u32)).copied().unwrap_or(2);
    let a_gid = cmap_map.get(&(b'A' as u32)).copied().unwrap_or(1);
    let v_gid = cmap_map.get(&(b'V' as u32)).copied().unwrap_or(2);

    build_sfnt_from_glyphs(
        &glyphs,
        &cmap_entries,
        &uvs_entries,
        Some((f_gid, i_gid, fi_lig_gid)),
        &vert_pairs,
        Some((a_gid, v_gid, -120)),
        variable,
        family,
        subfamily,
        weight_class,
    )
}

fn build_fallback_ttf() -> Vec<u8> {
    let mut glyphs: Vec<GlyphSpec> = vec![make_notdef(0)];
    let mut cmap_entries: Vec<(u32, u16)> = Vec::new();
    // Standard には含まれないギリシャ文字・記号
    for ch in ['α', 'β', 'γ', '★', '♠'] {
        let gid = glyphs.len() as u16;
        let cp = ch as u32;
        cmap_entries.push((cp, gid));
        let seed = (cp.wrapping_mul(2246822519) >> 16) ^ 0x55;
        glyphs.push(make_geometric_glyph(seed, 720, 20));
    }
    cmap_entries.sort_by_key(|&(cp, _)| cp);
    build_sfnt_from_glyphs(
        &glyphs,
        &cmap_entries,
        &[],
        None,
        &[],
        None,
        false,
        "KuraFallback",
        "Regular",
        400,
    )
}

#[allow(clippy::too_many_arguments)]
fn build_sfnt_from_glyphs(
    glyphs: &[GlyphSpec],
    cmap_entries: &[(u32, u16)],
    uvs_entries: &[(u32, u32, u16)],
    fi_lig: Option<(u16, u16, u16)>,
    vert_pairs: &[(u16, u16)],
    kern_pair: Option<(u16, u16, i16)>,
    variable: bool,
    family: &str,
    subfamily: &str,
    weight_class: u16,
) -> Vec<u8> {
    let num_glyphs = glyphs.len() as u16;
    let mut glyf = Vec::new();
    let mut loca = Vec::with_capacity((glyphs.len() + 1) * 4);
    let mut max_points = 0u16;
    let mut max_contours = 0u16;
    let (mut gx_min, mut gy_min, mut gx_max, mut gy_max) = (i16::MAX, i16::MAX, i16::MIN, i16::MIN);
    let mut max_adv_w = 0u16;
    let mut h_metrics = Vec::with_capacity(glyphs.len());
    let mut v_metrics = Vec::with_capacity(glyphs.len());

    for g in glyphs {
        push_u32(&mut loca, glyf.len() as u32);
        max_adv_w = max_adv_w.max(g.advance_w);
        h_metrics.push((g.advance_w, g.lsb));
        v_metrics.push((g.advance_h, g.tsb));
        if !g.contours.is_empty() {
            let (rec, pts, cnts, bbox) = encode_simple_glyph(&g.contours);
            max_points = max_points.max(pts);
            max_contours = max_contours.max(cnts);
            gx_min = gx_min.min(bbox.0);
            gy_min = gy_min.min(bbox.1);
            gx_max = gx_max.max(bbox.2);
            gy_max = gy_max.max(bbox.3);
            glyf.extend_from_slice(&rec);
            while !glyf.len().is_multiple_of(4) {
                glyf.push(0);
            }
        }
    }
    push_u32(&mut loca, glyf.len() as u32);
    if gx_min > gx_max {
        (gx_min, gy_min, gx_max, gy_max) = (0, 0, 1000, 800);
    }

    let mut tables: Vec<([u8; 4], Vec<u8>)> = vec![
        (*b"head", build_head(gx_min, gy_min, gx_max, gy_max)),
        (*b"hhea", build_hhea(800, -200, max_adv_w, num_glyphs)),
        (*b"maxp", build_maxp(num_glyphs, max_points, max_contours)),
        (*b"OS/2", build_os2(weight_class)),
        (*b"hmtx", build_hmtx(&h_metrics)),
        (*b"vhea", build_vhea(num_glyphs)),
        (*b"vmtx", build_vmtx(&v_metrics)),
        (*b"cmap", build_cmap(cmap_entries, uvs_entries)),
        (*b"name", build_name(family, subfamily, variable)),
        (*b"post", build_post()),
        (*b"loca", loca),
        (*b"glyf", glyf),
    ];

    if fi_lig.is_some() || !vert_pairs.is_empty() {
        tables.push((*b"GSUB", build_gsub(fi_lig, vert_pairs)));
    }
    if let Some((first, second, x_adv)) = kern_pair {
        tables.push((*b"GPOS", build_gpos_kern(first, second, x_adv)));
    }
    if variable {
        tables.push((*b"fvar", build_fvar()));
        tables.push((*b"gvar", build_gvar(glyphs)));
    }

    assemble_sfnt([0x00, 0x01, 0x00, 0x00], tables)
}

fn encode_simple_glyph(contours: &[Vec<(i16, i16)>]) -> (Vec<u8>, u16, u16, (i16, i16, i16, i16)) {
    let mut x_min = i16::MAX;
    let mut y_min = i16::MAX;
    let mut x_max = i16::MIN;
    let mut y_max = i16::MIN;
    let mut total_pts = 0usize;
    for c in contours {
        for &(x, y) in c {
            x_min = x_min.min(x);
            y_min = y_min.min(y);
            x_max = x_max.max(x);
            y_max = y_max.max(y);
            total_pts += 1;
        }
    }
    let mut out = Vec::new();
    push_i16(&mut out, contours.len() as i16);
    push_i16(&mut out, x_min);
    push_i16(&mut out, y_min);
    push_i16(&mut out, x_max);
    push_i16(&mut out, y_max);

    let mut end_idx = 0u16;
    for c in contours {
        end_idx = end_idx.saturating_add(c.len() as u16);
        push_u16(&mut out, end_idx - 1);
    }
    // instructionLength = 0
    push_u16(&mut out, 0);
    // flags: すべて on-curve・16-bit 符号付き差分
    out.extend(std::iter::repeat_n(0x01u8, total_pts));
    let mut prev_x = 0i16;
    for c in contours {
        for &(x, _) in c {
            push_i16(&mut out, x.wrapping_sub(prev_x));
            prev_x = x;
        }
    }
    let mut prev_y = 0i16;
    for c in contours {
        for &(_, y) in c {
            push_i16(&mut out, y.wrapping_sub(prev_y));
            prev_y = y;
        }
    }
    (
        out,
        total_pts as u16,
        contours.len() as u16,
        (x_min, y_min, x_max, y_max),
    )
}

fn build_head(x_min: i16, y_min: i16, x_max: i16, y_max: i16) -> Vec<u8> {
    let mut b = Vec::with_capacity(54);
    push_u32(&mut b, 0x0001_0000); // majorVersion=1, minorVersion=0
    push_u32(&mut b, 0x0001_0000); // fontRevision
    push_u32(&mut b, 0); // checkSumAdjustment (後で埋める)
    push_u32(&mut b, 0x5F0F_3CF5); // magicNumber
    push_u16(&mut b, 0x000B); // flags
    push_u16(&mut b, 1000); // unitsPerEm
    push_u64(&mut b, 0); // created (決定的固定 0)
    push_u64(&mut b, 0); // modified (決定的固定 0)
    push_i16(&mut b, x_min);
    push_i16(&mut b, y_min);
    push_i16(&mut b, x_max);
    push_i16(&mut b, y_max);
    push_u16(&mut b, 0); // macStyle
    push_u16(&mut b, 8); // lowestRecPPEM
    push_i16(&mut b, 2); // fontDirectionHint
    push_i16(&mut b, 1); // indexToLocFormat = long (32-bit)
    push_i16(&mut b, 0); // glyphDataFormat
    b
}

fn build_hhea(asc: i16, desc: i16, max_adv: u16, num_h_metrics: u16) -> Vec<u8> {
    let mut b = Vec::with_capacity(36);
    push_u32(&mut b, 0x0001_0000);
    push_i16(&mut b, asc);
    push_i16(&mut b, desc);
    push_i16(&mut b, 0); // lineGap
    push_u16(&mut b, max_adv);
    push_i16(&mut b, 0); // minLeftSideBearing
    push_i16(&mut b, 0); // minRightSideBearing
    push_i16(&mut b, max_adv as i16); // xMaxExtent
    push_i16(&mut b, 1); // caretSlopeRise
    push_i16(&mut b, 0); // caretSlopeRun
    push_i16(&mut b, 0); // caretOffset
    for _ in 0..4 {
        push_i16(&mut b, 0); // reserved
    }
    push_i16(&mut b, 0); // metricDataFormat
    push_u16(&mut b, num_h_metrics);
    b
}

fn build_vhea(num_v_metrics: u16) -> Vec<u8> {
    let mut b = Vec::with_capacity(36);
    push_u32(&mut b, 0x0001_1000); // version 1.1
    push_i16(&mut b, 500); // vertTypoAscender
    push_i16(&mut b, -500); // vertTypoDescender
    push_i16(&mut b, 0); // vertTypoLineGap
    push_u16(&mut b, 1000); // advanceHeightMax
    push_i16(&mut b, 0); // minTopSideBearing
    push_i16(&mut b, 0); // minBottomSideBearing
    push_i16(&mut b, 1000); // yMaxExtent
    push_i16(&mut b, 0); // caretSlopeRise
    push_i16(&mut b, 1); // caretSlopeRun
    push_i16(&mut b, 0); // caretOffset
    for _ in 0..4 {
        push_i16(&mut b, 0);
    }
    push_i16(&mut b, 0); // metricDataFormat
    push_u16(&mut b, num_v_metrics);
    b
}

fn build_maxp(num_glyphs: u16, max_points: u16, max_contours: u16) -> Vec<u8> {
    let mut b = Vec::with_capacity(32);
    push_u32(&mut b, 0x0001_0000);
    push_u16(&mut b, num_glyphs);
    push_u16(&mut b, max_points);
    push_u16(&mut b, max_contours);
    push_u16(&mut b, 0); // maxCompositePoints
    push_u16(&mut b, 0); // maxCompositeContours
    push_u16(&mut b, 1); // maxZones
    push_u16(&mut b, 0); // maxTwilightPoints
    push_u16(&mut b, 0); // maxStorage
    push_u16(&mut b, 0); // maxFunctionDefs
    push_u16(&mut b, 0); // maxInstructionDefs
    push_u16(&mut b, 0); // maxStackElements
    push_u16(&mut b, 0); // maxSizeOfInstructions
    push_u16(&mut b, 0); // maxComponentElements
    push_u16(&mut b, 0); // maxComponentDepth
    b
}

fn build_os2(weight_class: u16) -> Vec<u8> {
    let mut b = Vec::with_capacity(96);
    push_u16(&mut b, 4); // version 4
    push_i16(&mut b, 600); // xAvgCharWidth
    push_u16(&mut b, weight_class);
    push_u16(&mut b, 5); // usWidthClass (Normal)
    push_u16(&mut b, 0); // fsType
    push_i16(&mut b, 650); // ySubscriptXSize
    push_i16(&mut b, 600); // ySubscriptYSize
    push_i16(&mut b, 0); // ySubscriptXOffset
    push_i16(&mut b, 75); // ySubscriptYOffset
    push_i16(&mut b, 650); // ySuperscriptXSize
    push_i16(&mut b, 600); // ySuperscriptYSize
    push_i16(&mut b, 0); // ySuperscriptXOffset
    push_i16(&mut b, 350); // ySuperscriptYOffset
    push_i16(&mut b, 50); // yStrikeoutSize
    push_i16(&mut b, 260); // yStrikeoutPosition
    push_i16(&mut b, 0); // sFamilyClass
    b.extend_from_slice(&[0u8; 10]); // panose
    for _ in 0..4 {
        push_u32(&mut b, 0); // ulUnicodeRange1..4
    }
    b.extend_from_slice(b"KURA"); // achVendID
    push_u16(&mut b, 0x0040); // fsSelection (REGULAR)
    push_u16(&mut b, 0x0020); // usFirstCharIndex
    push_u16(&mut b, 0xFFFF); // usLastCharIndex
    push_i16(&mut b, 800); // sTypoAscender
    push_i16(&mut b, -200); // sTypoDescender
    push_i16(&mut b, 0); // sTypoLineGap
    push_u16(&mut b, 800); // usWinAscent
    push_u16(&mut b, 200); // usWinDescent
    push_u32(&mut b, 1); // ulCodePageRange1
    push_u32(&mut b, 0); // ulCodePageRange2
    push_i16(&mut b, 500); // sxHeight
    push_i16(&mut b, 700); // sCapHeight
    push_u16(&mut b, 0); // usDefaultChar
    push_u16(&mut b, 0x0020); // usBreakChar
    push_u16(&mut b, 2); // usMaxContext
    b
}

fn build_hmtx(metrics: &[(u16, i16)]) -> Vec<u8> {
    let mut b = Vec::with_capacity(metrics.len() * 4);
    for &(adv, lsb) in metrics {
        push_u16(&mut b, adv);
        push_i16(&mut b, lsb);
    }
    b
}

fn build_vmtx(metrics: &[(u16, i16)]) -> Vec<u8> {
    let mut b = Vec::with_capacity(metrics.len() * 4);
    for &(adv, tsb) in metrics {
        push_u16(&mut b, adv);
        push_i16(&mut b, tsb);
    }
    b
}

fn build_post() -> Vec<u8> {
    let mut b = Vec::with_capacity(32);
    push_u32(&mut b, 0x0003_0000); // version 3.0 (グリフ名なし)
    push_u32(&mut b, 0); // italicAngle
    push_i16(&mut b, -100); // underlinePosition
    push_i16(&mut b, 50); // underlineThickness
    push_u32(&mut b, 0); // isFixedPitch
    for _ in 0..4 {
        push_u32(&mut b, 0);
    }
    b
}

fn build_name(family: &str, subfamily: &str, with_weight_axis: bool) -> Vec<u8> {
    let full = format!("{family} {subfamily}");
    let ps = format!("{family}-{subfamily}");
    let mut records: Vec<(u16, String)> = vec![
        (1, family.to_string()),
        (2, subfamily.to_string()),
        (4, full),
        (6, ps),
    ];
    if with_weight_axis {
        records.push((256, "Weight".to_string()));
    }
    let mut strings = Vec::new();
    let mut meta = Vec::new();
    for (name_id, text) in &records {
        let off = strings.len() as u16;
        for u in text.encode_utf16() {
            push_u16(&mut strings, u);
        }
        let len = (strings.len() as u16) - off;
        meta.push((*name_id, len, off));
    }
    let count = meta.len() as u16;
    let storage_off = 6u16 + count * 12;
    let mut b = Vec::new();
    push_u16(&mut b, 0); // format 0
    push_u16(&mut b, count);
    push_u16(&mut b, storage_off);
    for (name_id, len, off) in meta {
        push_u16(&mut b, 3); // Windows
        push_u16(&mut b, 1); // Unicode BMP
        push_u16(&mut b, 0x0409); // en-US
        push_u16(&mut b, name_id);
        push_u16(&mut b, len);
        push_u16(&mut b, off);
    }
    b.extend_from_slice(&strings);
    b
}

fn build_cmap(entries: &[(u32, u16)], uvs: &[(u32, u32, u16)]) -> Vec<u8> {
    let mut subtables: Vec<(u16, u16, Vec<u8>)> = Vec::new();
    if !uvs.is_empty() {
        subtables.push((0, 5, build_cmap_format14(uvs)));
    }
    subtables.push((3, 1, build_cmap_format4(entries)));
    subtables.push((3, 10, build_cmap_format12(entries)));
    subtables.sort_by_key(|&(p, e, _)| (p, e));

    let num = subtables.len() as u16;
    let header_len = 4u32 + u32::from(num) * 8;
    let mut offsets = Vec::with_capacity(subtables.len());
    let mut cur = header_len;
    for (_, _, data) in &subtables {
        offsets.push(cur);
        cur += data.len() as u32;
    }
    let mut b = Vec::new();
    push_u16(&mut b, 0); // version
    push_u16(&mut b, num);
    for ((plat, enc, _), off) in subtables.iter().zip(&offsets) {
        push_u16(&mut b, *plat);
        push_u16(&mut b, *enc);
        push_u32(&mut b, *off);
    }
    for (_, _, data) in subtables {
        b.extend_from_slice(&data);
    }
    b
}

fn build_cmap_format4(entries: &[(u32, u16)]) -> Vec<u8> {
    let mut bmp: Vec<(u16, u16)> = entries
        .iter()
        .filter(|&&(cp, _)| cp <= 0xFFFE)
        .map(|&(cp, gid)| (cp as u16, gid))
        .collect();
    bmp.sort_by_key(|&(cp, _)| cp);

    // 連続する (cp, gid) の区間へまとめる
    let mut segs: Vec<(u16, u16, i16)> = Vec::new();
    for (cp, gid) in bmp {
        let delta = gid.wrapping_sub(cp) as i16;
        if let Some(last) = segs.last_mut()
            && cp == last.1 + 1
            && delta == last.2
        {
            last.1 = cp;
            continue;
        }
        segs.push((cp, cp, delta));
    }
    // 番兵 0xFFFF
    segs.push((0xFFFF, 0xFFFF, 1));

    let seg_count = segs.len() as u16;
    let seg_count_x2 = seg_count * 2;
    let entry_selector = (15u32.saturating_sub(seg_count.leading_zeros())) as u16;
    let search_range = (1u16 << entry_selector) * 2;
    let range_shift = seg_count_x2.saturating_sub(search_range);
    let length = 16u16 + seg_count * 8;

    let mut b = Vec::with_capacity(usize::from(length));
    push_u16(&mut b, 4); // format
    push_u16(&mut b, length);
    push_u16(&mut b, 0); // language
    push_u16(&mut b, seg_count_x2);
    push_u16(&mut b, search_range);
    push_u16(&mut b, entry_selector);
    push_u16(&mut b, range_shift);
    for &(_, end, _) in &segs {
        push_u16(&mut b, end);
    }
    push_u16(&mut b, 0); // reservedPad
    for &(start, _, _) in &segs {
        push_u16(&mut b, start);
    }
    for &(_, _, delta) in &segs {
        push_i16(&mut b, delta);
    }
    for _ in &segs {
        push_u16(&mut b, 0); // idRangeOffset
    }
    b
}

fn build_cmap_format12(entries: &[(u32, u16)]) -> Vec<u8> {
    let mut sorted: Vec<(u32, u32)> = entries.iter().map(|&(cp, g)| (cp, u32::from(g))).collect();
    sorted.sort_by_key(|&(cp, _)| cp);
    let mut groups: Vec<(u32, u32, u32)> = Vec::new();
    for (cp, gid) in sorted {
        if let Some(last) = groups.last_mut()
            && cp == last.1 + 1
            && gid == last.2 + (cp - last.0)
        {
            last.1 = cp;
            continue;
        }
        groups.push((cp, cp, gid));
    }
    let length = 16u32 + (groups.len() as u32) * 12;
    let mut b = Vec::with_capacity(length as usize);
    push_u16(&mut b, 12); // format
    push_u16(&mut b, 0); // reserved
    push_u32(&mut b, length);
    push_u32(&mut b, 0); // language
    push_u32(&mut b, groups.len() as u32);
    for (start, end, start_gid) in groups {
        push_u32(&mut b, start);
        push_u32(&mut b, end);
        push_u32(&mut b, start_gid);
    }
    b
}

fn build_cmap_format14(uvs: &[(u32, u32, u16)]) -> Vec<u8> {
    // varSelector ごとに (unicodeValue, glyphID) を集める
    let mut by_vs: BTreeMap<u32, Vec<(u32, u16)>> = BTreeMap::new();
    for &(vs, cp, gid) in uvs {
        by_vs.entry(vs).or_default().push((cp, gid));
    }
    for list in by_vs.values_mut() {
        list.sort_by_key(|&(cp, _)| cp);
    }
    let header_len = 10u32 + (by_vs.len() as u32) * 11;
    let mut tables = Vec::new();
    let mut records = Vec::new();
    for (vs, list) in by_vs {
        let non_default_off = header_len + tables.len() as u32;
        push_u32(&mut tables, list.len() as u32);
        for (cp, gid) in list {
            push_u24(&mut tables, cp);
            push_u16(&mut tables, gid);
        }
        records.push((vs, non_default_off));
    }
    let total_len = header_len + tables.len() as u32;
    let mut b = Vec::with_capacity(total_len as usize);
    push_u16(&mut b, 14);
    push_u32(&mut b, total_len);
    push_u32(&mut b, records.len() as u32);
    for (vs, off) in records {
        push_u24(&mut b, vs);
        push_u32(&mut b, 0); // defaultUVSOffset = 0
        push_u32(&mut b, off);
    }
    b.extend_from_slice(&tables);
    b
}

fn build_gsub(fi_lig: Option<(u16, u16, u16)>, vert_pairs: &[(u16, u16)]) -> Vec<u8> {
    let mut features: Vec<([u8; 4], u16)> = Vec::new();
    let mut lookups: Vec<Vec<u8>> = Vec::new();

    if let Some((f_gid, i_gid, lig_gid)) = fi_lig {
        let idx = lookups.len() as u16;
        lookups.push(build_gsub_lookup4_ligature(f_gid, i_gid, lig_gid));
        features.push((*b"liga", idx));
    }
    if !vert_pairs.is_empty() {
        let idx = lookups.len() as u16;
        lookups.push(build_gsub_lookup1_single(vert_pairs));
        features.push((*b"vert", idx));
        features.push((*b"vrt2", idx));
    }
    features.sort_by_key(|&(tag, _)| tag);

    // ScriptList: DFLT -> DefaultLangSys (全 feature)
    let mut script_list = Vec::new();
    push_u16(&mut script_list, 1); // scriptCount
    script_list.extend_from_slice(b"DFLT");
    push_u16(&mut script_list, 8); // scriptOffset
    // Script table at offset 8:
    push_u16(&mut script_list, 4); // defaultLangSysOffset (relative to Script table)
    push_u16(&mut script_list, 0); // langSysCount
    // LangSys table:
    push_u16(&mut script_list, 0); // lookupOrder
    push_u16(&mut script_list, 0xFFFF); // requiredFeatureIndex
    push_u16(&mut script_list, features.len() as u16);
    for i in 0..features.len() {
        push_u16(&mut script_list, i as u16);
    }

    // FeatureList
    let mut feat_list = Vec::new();
    push_u16(&mut feat_list, features.len() as u16);
    let feat_tables_start = 2u16 + (features.len() as u16) * 6;
    for (i, (tag, _)) in features.iter().enumerate() {
        feat_list.extend_from_slice(tag);
        push_u16(&mut feat_list, feat_tables_start + (i as u16) * 6);
    }
    for &(_, lookup_idx) in &features {
        push_u16(&mut feat_list, 0); // featureParamsOffset
        push_u16(&mut feat_list, 1); // lookupIndexCount
        push_u16(&mut feat_list, lookup_idx);
    }

    // LookupList
    let mut lookup_list = Vec::new();
    push_u16(&mut lookup_list, lookups.len() as u16);
    let mut cur_off = 2u16 + (lookups.len() as u16) * 2;
    for lk in &lookups {
        push_u16(&mut lookup_list, cur_off);
        cur_off += lk.len() as u16;
    }
    for lk in lookups {
        lookup_list.extend_from_slice(&lk);
    }

    // GSUB header (10 B)
    let script_off = 10u16;
    let feat_off = script_off + script_list.len() as u16;
    let lookup_off = feat_off + feat_list.len() as u16;
    let mut b = Vec::new();
    push_u32(&mut b, 0x0001_0000);
    push_u16(&mut b, script_off);
    push_u16(&mut b, feat_off);
    push_u16(&mut b, lookup_off);
    b.extend_from_slice(&script_list);
    b.extend_from_slice(&feat_list);
    b.extend_from_slice(&lookup_list);
    b
}

/// GSUB Lookup Type 4（Ligature Substitution：`first + second -> lig`）。
fn build_gsub_lookup4_ligature(first: u16, second: u16, lig: u16) -> Vec<u8> {
    // Subtable:
    //   format = 1 (2 B)
    //   coverageOffset = 8 (2 B)
    //   ligatureSetCount = 1 (2 B)
    //   ligatureSetOffset[0] = 14 (2 B)
    //   Coverage Format 1 at 8 (6 B): format=1, glyphCount=1, glyphArray=[first]
    //   LigatureSet at 14 (4 B): ligatureCount=1, ligatureOffset[0]=4
    //   Ligature at 18 (6 B): ligatureGlyph=lig, componentCount=2, componentGlyphIDs=[second]
    let mut sub = Vec::new();
    push_u16(&mut sub, 1); // format
    push_u16(&mut sub, 8); // coverageOffset
    push_u16(&mut sub, 1); // ligatureSetCount
    push_u16(&mut sub, 14); // ligatureSetOffset
    // Coverage Format 1
    push_u16(&mut sub, 1);
    push_u16(&mut sub, 1);
    push_u16(&mut sub, first);
    // LigatureSet
    push_u16(&mut sub, 1);
    push_u16(&mut sub, 4);
    // Ligature
    push_u16(&mut sub, lig);
    push_u16(&mut sub, 2);
    push_u16(&mut sub, second);

    let mut lk = Vec::new();
    push_u16(&mut lk, 4); // lookupType = Ligature
    push_u16(&mut lk, 0); // lookupFlag
    push_u16(&mut lk, 1); // subTableCount
    push_u16(&mut lk, 8); // subtableOffset[0]
    lk.extend_from_slice(&sub);
    lk
}

/// GSUB Lookup Type 1 Format 2（Single Substitution：複数グリフの 1:1 置換）。
fn build_gsub_lookup1_single(pairs: &[(u16, u16)]) -> Vec<u8> {
    let mut sorted = pairs.to_vec();
    sorted.sort_by_key(|&(src, _)| src);
    let n = sorted.len() as u16;
    let cov_off = 6u16 + n * 2;
    let mut sub = Vec::new();
    push_u16(&mut sub, 2); // format 2
    push_u16(&mut sub, cov_off);
    push_u16(&mut sub, n);
    for &(_, dst) in &sorted {
        push_u16(&mut sub, dst);
    }
    // Coverage Format 1
    push_u16(&mut sub, 1);
    push_u16(&mut sub, n);
    for &(src, _) in &sorted {
        push_u16(&mut sub, src);
    }

    let mut lk = Vec::new();
    push_u16(&mut lk, 1); // lookupType = Single
    push_u16(&mut lk, 0); // lookupFlag
    push_u16(&mut lk, 1); // subTableCount
    push_u16(&mut lk, 8); // subtableOffset[0]
    lk.extend_from_slice(&sub);
    lk
}

/// GPOS Lookup Type 2 Format 1（Pair Adjustment：`first + second` の X 送り幅補正）。
fn build_gpos_kern(first: u16, second: u16, x_adv_delta: i16) -> Vec<u8> {
    // Subtable (PairPos Format 1):
    //   posFormat = 1 (2 B)
    //   coverageOffset = 12 (2 B)
    //   valueFormat1 = 0x0004 (X_ADVANCE, 2 B)
    //   valueFormat2 = 0 (2 B)
    //   pairSetCount = 1 (2 B)
    //   pairSetOffset[0] = 18 (2 B)
    //   Coverage at 12 (6 B): format=1, count=1, glyph=[first]
    //   PairSet at 18 (6 B): pairValueCount=1, secondGlyph=second, value1.xAdvance=x_adv_delta
    let mut sub = Vec::new();
    push_u16(&mut sub, 1);
    push_u16(&mut sub, 12);
    push_u16(&mut sub, 0x0004);
    push_u16(&mut sub, 0);
    push_u16(&mut sub, 1);
    push_u16(&mut sub, 18);
    // Coverage
    push_u16(&mut sub, 1);
    push_u16(&mut sub, 1);
    push_u16(&mut sub, first);
    // PairSet
    push_u16(&mut sub, 1);
    push_u16(&mut sub, second);
    push_i16(&mut sub, x_adv_delta);

    let mut lk = Vec::new();
    push_u16(&mut lk, 2); // lookupType = PairPos
    push_u16(&mut lk, 0); // lookupFlag
    push_u16(&mut lk, 1); // subTableCount
    push_u16(&mut lk, 8); // subtableOffset[0]
    lk.extend_from_slice(&sub);

    // ScriptList (DFLT -> feature 0)
    let mut script_list = Vec::new();
    push_u16(&mut script_list, 1);
    script_list.extend_from_slice(b"DFLT");
    push_u16(&mut script_list, 8);
    push_u16(&mut script_list, 4);
    push_u16(&mut script_list, 0);
    push_u16(&mut script_list, 0);
    push_u16(&mut script_list, 0xFFFF);
    push_u16(&mut script_list, 1);
    push_u16(&mut script_list, 0);

    // FeatureList (kern -> lookup 0)
    let mut feat_list = Vec::new();
    push_u16(&mut feat_list, 1);
    feat_list.extend_from_slice(b"kern");
    push_u16(&mut feat_list, 8);
    push_u16(&mut feat_list, 0);
    push_u16(&mut feat_list, 1);
    push_u16(&mut feat_list, 0);

    // LookupList
    let mut lookup_list = Vec::new();
    push_u16(&mut lookup_list, 1);
    push_u16(&mut lookup_list, 4);
    lookup_list.extend_from_slice(&lk);

    let script_off = 10u16;
    let feat_off = script_off + script_list.len() as u16;
    let lookup_off = feat_off + feat_list.len() as u16;
    let mut b = Vec::new();
    push_u32(&mut b, 0x0001_0000);
    push_u16(&mut b, script_off);
    push_u16(&mut b, feat_off);
    push_u16(&mut b, lookup_off);
    b.extend_from_slice(&script_list);
    b.extend_from_slice(&feat_list);
    b.extend_from_slice(&lookup_list);
    b
}

/// `fvar` テーブル（1 軸：`wght` 100.0..=900.0、既定 400.0）。
fn build_fvar() -> Vec<u8> {
    let mut b = Vec::with_capacity(36);
    push_u16(&mut b, 1); // majorVersion
    push_u16(&mut b, 0); // minorVersion
    push_u16(&mut b, 16); // axesArrayOffset
    push_u16(&mut b, 2); // reserved
    push_u16(&mut b, 1); // axisCount
    push_u16(&mut b, 20); // axisSize
    push_u16(&mut b, 0); // instanceCount
    push_u16(&mut b, 0); // instanceSize
    // VariationAxisRecord
    b.extend_from_slice(b"wght");
    push_u32(&mut b, 100u32 << 16); // minValue = 100.0 (16.16 Fixed)
    push_u32(&mut b, 400u32 << 16); // defaultValue = 400.0
    push_u32(&mut b, 900u32 << 16); // maxValue = 900.0
    push_u16(&mut b, 0); // flags
    push_u16(&mut b, 256); // axisNameID ("Weight")
    b
}

/// `gvar` テーブル（各非空グリフの全輪郭点＋4 ファントム点に `wght` ピーク `+1.0` の X 変位を与える）。
fn build_gvar(glyphs: &[GlyphSpec]) -> Vec<u8> {
    let glyph_count = glyphs.len() as u16;
    let mut offsets: Vec<u32> = Vec::with_capacity(glyphs.len() + 1);
    let mut data = Vec::new();

    for g in glyphs {
        offsets.push(data.len() as u32);
        if g.contours.is_empty() || g.gvar_dx.is_empty() {
            continue;
        }
        // 総点数 = 実輪郭点数 + 4 ファントム点
        let n_pts = g.gvar_dx.len() + 4;
        // serializedData:
        //   pointNumbers = [0x00] (全点対象)
        //   X deltas: gvar_dx + [0, 0, 0, 0] (すべて 1 バイト i8 で収まる範囲)
        //   Y deltas: n_pts 個の 0（DELTAS_ARE_ZERO ランレングス）
        let mut ser = Vec::new();
        ser.push(0x00); // all points
        // X deltas（すべて -128..=127 に収まるので 1 バイト配列）
        let mut x_deltas: Vec<i8> = g
            .gvar_dx
            .iter()
            .map(|&d| d.clamp(-127, 127) as i8)
            .collect();
        x_deltas.extend_from_slice(&[0, 0, 0, 0]);
        // チャンク（最大 64 点ずつ）でパック
        for chunk in x_deltas.chunks(64) {
            ser.push((chunk.len() - 1) as u8);
            for &d in chunk {
                ser.push(d as u8);
            }
        }
        // Y deltas: すべて 0（DELTAS_ARE_ZERO = 0x80）
        let mut rem = n_pts;
        while rem > 0 {
            let run = rem.min(64);
            ser.push(0x80 | ((run - 1) as u8));
            rem -= run;
        }

        // GlyphVariationData header (4 B) + TupleVariationHeader (6 B)
        //   tupleVariationCount = 1 (bit 15 = 0: no shared points)
        //   dataOffset = 4 + 6 = 10
        push_u16(&mut data, 1); // tupleVariationCount = 1
        push_u16(&mut data, 10); // dataOffset
        // TupleVariationHeader:
        //   variationDataSize = ser.len()
        //   tupleIndex = 0x8000 (EMBEDDED_PEAK_TUPLE) | 0x2000 (PRIVATE_POINT_NUMBERS)
        //   peakTuple = [0x4000] (+1.0 in F2Dot14)
        push_u16(&mut data, ser.len() as u16);
        push_u16(&mut data, 0x8000 | 0x2000);
        push_i16(&mut data, 0x4000);
        data.extend_from_slice(&ser);
        if data.len() % 2 == 1 {
            data.push(0);
        }
    }
    offsets.push(data.len() as u32);

    let offsets_bytes = (offsets.len() as u32) * 4;
    let shared_tuples_off = 20u32 + offsets_bytes;
    let glyph_data_off = shared_tuples_off;

    let mut b = Vec::new();
    push_u16(&mut b, 1); // majorVersion
    push_u16(&mut b, 0); // minorVersion
    push_u16(&mut b, 1); // axisCount
    push_u16(&mut b, 0); // sharedTupleCount
    push_u32(&mut b, shared_tuples_off);
    push_u16(&mut b, glyph_count);
    push_u16(&mut b, 1); // flags: 32-bit offsets
    push_u32(&mut b, glyph_data_off);
    for off in offsets {
        push_u32(&mut b, off);
    }
    b.extend_from_slice(&data);
    b
}

/// テーブル集合から決定的 SFNT を組み立てる（タグ昇順・4 バイト境界ゼロパディング・`head` チェックサム補正）。
fn assemble_sfnt(flavor: [u8; 4], mut tables: Vec<([u8; 4], Vec<u8>)>) -> Vec<u8> {
    tables.sort_by_key(|(tag, _)| *tag);
    let num = tables.len() as u16;
    let entry_selector = (15u32.saturating_sub(num.leading_zeros())) as u16;
    let search_range = (1u16 << entry_selector) * 16;
    let range_shift = num * 16 - search_range;

    let mut out = Vec::new();
    out.extend_from_slice(&flavor);
    push_u16(&mut out, num);
    push_u16(&mut out, search_range);
    push_u16(&mut out, entry_selector);
    push_u16(&mut out, range_shift);

    let dir_start = out.len();
    out.resize(dir_start + usize::from(num) * 16, 0);

    let mut head_offset = None;
    for (i, (tag, data)) in tables.into_iter().enumerate() {
        let offset = out.len() as u32;
        if tag == *b"head" {
            head_offset = Some(offset as usize);
        }
        let orig_len = data.len() as u32;
        let checksum = sfnt_checksum(&data);
        out.extend_from_slice(&data);
        while !out.len().is_multiple_of(4) {
            out.push(0);
        }
        let rec = dir_start + i * 16;
        out[rec..rec + 4].copy_from_slice(&tag);
        out[rec + 4..rec + 8].copy_from_slice(&checksum.to_be_bytes());
        out[rec + 8..rec + 12].copy_from_slice(&offset.to_be_bytes());
        out[rec + 12..rec + 16].copy_from_slice(&orig_len.to_be_bytes());
    }

    if let Some(hoff) = head_offset
        && hoff + 12 <= out.len()
    {
        let total_sum = sfnt_checksum(&out);
        let adj = 0xB1B0_AFBAu32.wrapping_sub(total_sum);
        out[hoff + 8..hoff + 12].copy_from_slice(&adj.to_be_bytes());
    }
    out
}

/// 複数の独立 SFNT から決定的 TTC v1.0（`ttcf`）を組み立てる。
pub fn build_ttc(faces: &[Vec<u8>]) -> Vec<u8> {
    let n = faces.len() as u32;
    let header_len = 12usize + faces.len() * 4;
    let mut out = Vec::new();
    out.extend_from_slice(b"ttcf");
    push_u32(&mut out, 0x0001_0000);
    push_u32(&mut out, n);
    let offs_pos = out.len();
    out.resize(header_len, 0);

    for (i, sfnt) in faces.iter().enumerate() {
        while !out.len().is_multiple_of(4) {
            out.push(0);
        }
        let base = out.len() as u32;
        out[offs_pos + i * 4..offs_pos + (i + 1) * 4].copy_from_slice(&base.to_be_bytes());

        // SFNT をコピーし、各テーブルレコードの offset に `base` を加算する
        let mut copy = sfnt.clone();
        if copy.len() >= 12 {
            let num_tables = u16::from_be_bytes([copy[4], copy[5]]) as usize;
            for t in 0..num_tables {
                let rec = 12 + t * 16;
                if rec + 16 <= copy.len() {
                    let old_off = u32::from_be_bytes([
                        copy[rec + 8],
                        copy[rec + 9],
                        copy[rec + 10],
                        copy[rec + 11],
                    ]);
                    let new_off = old_off.wrapping_add(base);
                    copy[rec + 8..rec + 12].copy_from_slice(&new_off.to_be_bytes());
                }
            }
        }
        out.extend_from_slice(&copy);
    }
    out
}

/// 単一 SFNT を決定的 WOFF 1.0 へラップする（`compress == true` で自作 `codec::zlib` 圧縮）。
pub fn wrap_woff1(sfnt: &[u8], compress: bool) -> Vec<u8> {
    if sfnt.len() < 12 {
        return Vec::new();
    }
    let flavor = [sfnt[0], sfnt[1], sfnt[2], sfnt[3]];
    let num_tables = u16::from_be_bytes([sfnt[4], sfnt[5]]);
    let mut entries = Vec::with_capacity(usize::from(num_tables));
    for i in 0..usize::from(num_tables) {
        let rec = 12 + i * 16;
        let tag = [sfnt[rec], sfnt[rec + 1], sfnt[rec + 2], sfnt[rec + 3]];
        let checksum =
            u32::from_be_bytes([sfnt[rec + 4], sfnt[rec + 5], sfnt[rec + 6], sfnt[rec + 7]]);
        let offset =
            u32::from_be_bytes([sfnt[rec + 8], sfnt[rec + 9], sfnt[rec + 10], sfnt[rec + 11]])
                as usize;
        let orig_len = u32::from_be_bytes([
            sfnt[rec + 12],
            sfnt[rec + 13],
            sfnt[rec + 14],
            sfnt[rec + 15],
        ]) as usize;
        let raw = &sfnt[offset..offset + orig_len];
        let payload = if compress {
            let z = deflate_zlib(raw, Level::Balanced);
            if z.len() < raw.len() { z } else { raw.to_vec() }
        } else {
            raw.to_vec()
        };
        entries.push((tag, checksum, orig_len as u32, payload));
    }

    let dir_end = 44 + usize::from(num_tables) * 20;
    let mut out = vec![0u8; dir_end];
    for (i, (tag, checksum, orig_len, payload)) in entries.into_iter().enumerate() {
        while !out.len().is_multiple_of(4) {
            out.push(0);
        }
        let off = out.len() as u32;
        let comp_len = payload.len() as u32;
        out.extend_from_slice(&payload);
        let rec = 44 + i * 20;
        out[rec..rec + 4].copy_from_slice(&tag);
        out[rec + 4..rec + 8].copy_from_slice(&off.to_be_bytes());
        out[rec + 8..rec + 12].copy_from_slice(&comp_len.to_be_bytes());
        out[rec + 12..rec + 16].copy_from_slice(&orig_len.to_be_bytes());
        out[rec + 16..rec + 20].copy_from_slice(&checksum.to_be_bytes());
    }
    while !out.len().is_multiple_of(4) {
        out.push(0);
    }

    let woff_len = out.len() as u32;
    let total_sfnt_size = sfnt.len() as u32;
    out[0..4].copy_from_slice(b"wOFF");
    out[4..8].copy_from_slice(&flavor);
    out[8..12].copy_from_slice(&woff_len.to_be_bytes());
    out[12..14].copy_from_slice(&num_tables.to_be_bytes());
    out[14..16].copy_from_slice(&0u16.to_be_bytes());
    out[16..20].copy_from_slice(&total_sfnt_size.to_be_bytes());
    out[20..22].copy_from_slice(&1u16.to_be_bytes()); // majorVersion
    out[22..24].copy_from_slice(&0u16.to_be_bytes()); // minorVersion
    // meta/priv offsets = 0
    out
}

fn sfnt_checksum(data: &[u8]) -> u32 {
    let mut sum = 0u32;
    let (chunks, rem) = data.as_chunks::<4>();
    for &c in chunks {
        sum = sum.wrapping_add(u32::from_be_bytes(c));
    }
    if !rem.is_empty() {
        let mut last = [0u8; 4];
        last[..rem.len()].copy_from_slice(rem);
        sum = sum.wrapping_add(u32::from_be_bytes(last));
    }
    sum
}

fn push_u16(b: &mut Vec<u8>, v: u16) {
    b.extend_from_slice(&v.to_be_bytes());
}

fn push_i16(b: &mut Vec<u8>, v: i16) {
    b.extend_from_slice(&v.to_be_bytes());
}

fn push_u24(b: &mut Vec<u8>, v: u32) {
    let bytes = v.to_be_bytes();
    b.extend_from_slice(&bytes[1..4]);
}

fn push_u32(b: &mut Vec<u8>, v: u32) {
    b.extend_from_slice(&v.to_be_bytes());
}

fn push_u64(b: &mut Vec<u8>, v: u64) {
    b.extend_from_slice(&v.to_be_bytes());
}
