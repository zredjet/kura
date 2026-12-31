//! M22 段 3 受け入れテスト（E74・E25・E24・後方互換）。
//!
//! - `DecodeOptions::layer` と `DecodeOptions::default()` 正規 JSON `{}`・既存平坦 PSD/Aseprite 1 ビット不変
//! - `PsdCodec`（`psd-kura-dec/1`）：圧縮 0/1/2/3（8bit & 16bit `Lr16`、PSD v1 & PSB v2）、外接矩形 `offset`
//!   （負座標・はみ出し・空矩形）、ユーザーマスク `-2`（`default_color` 0/255・`invert`・`disabled`・疎 `Tile::Zero`）、
//!   `luni` UTF-16BE 日本語名と制御文字／長文無害化、`lspf` ロック、`lsct`/`lsdk` 逆順グループツリー（深さ > 64 拒否）、
//!   全 20 合成モード＋非対応モード警告、未対応要素（`TySh`/`SoLd`/`vmsk`/`lfx2`/`levl`/`iOpa`）検出、ICC/DPI/EXIF
//! - `Decoder::{shapes_batch, decode_batch}` 1 パス一括と個別 `shape`/`decode` の 1 ビット完全一致・重複・空・キャンセル（E24）
//! - 100 レイヤー PSD での `EstimateSpec` 同一ファイル `file_len` 重複排除（1 回分計上・`estimate >= actual`）
//! - `AsepriteCodec` 1 コマレイヤー展開（RGBA/Gray/Indexed8 透明色・オフセット・`mul_un8`・グループ分離/通過・合成モード）と
//!   2 コマ以上の `Frames` 維持
//! - 異常・破損・展開爆弾 PSD のパニック 0 件耐性
//! - 複数 `Primary` スロットに対する `Edit::RemoveUnusedInputs`（最低 1 `Primary` 保護）と `Recipe::from_doc`

use std::collections::BTreeMap;
use std::io::Cursor;
use std::sync::atomic::{AtomicBool, Ordering};

use kura_engine::codec::aseprite::{self, AsepriteCodec, AsepriteTreeNode};
use kura_engine::codec::psd::{
    self, PsdCodec, PsdTreeNode, PsdUnsupportedKind, psd_blend_key_to_mode,
};
use kura_engine::codec::zlib;
use kura_engine::codec::{CodecSet, Decoder};
use kura_engine::digest::canonical_json;
use kura_engine::doc::{
    DecodeOptions, Expand, FormatChoice, Graph, InputId, InputRole, InputSlot, LayerChannel,
    LayerDecode, MAX_NODE_META_NAME_BYTES, MAX_NODE_META_NAME_CHARS, Node, NodeId, NodeMeta,
    OutputId, OutputSpec, PortRef, RULES, SCHEMA,
};
use kura_engine::geom::IPoint;
use kura_engine::ops::image::blank::BlankParams;
use kura_engine::ops::layer::blend::{BlendParams, LayerBlendMode, LayerComposite};
use kura_engine::recipe::Recipe;
use kura_engine::render::InputValue;
use kura_engine::render::estimate::{EstimateSpec, Source};
use kura_engine::session::{CommitMode, Edit, EditSession, HistoryLimits};
use kura_engine::value::{PixelFormat, Value};
use kura_engine::{Digest, Engine, EngineError, Limits, Monitor, NoMonitor, Shape};
use rand_chacha::rand_core::Rng;
use serde_json::json;

// ------------------------------------------------------------------ PSD テストビルダー

#[derive(Clone)]
struct TestMaskSpec {
    top: i32,
    left: i32,
    bottom: i32,
    right: i32,
    default_color: u8,
    flags: u8,
    compression: u16,
    /// 行詰めマスク画素（8bit なら 1B/px、16bit なら BE 2B/px）。
    samples: Vec<u8>,
}

#[derive(Clone)]
struct TestPsdLayer {
    top: i32,
    left: i32,
    bottom: i32,
    right: i32,
    blend_key: [u8; 4],
    opacity: u8,
    clipping: u8,
    flags: u8,
    pascal_name: Vec<u8>,
    luni_name: Option<String>,
    lspf: Option<u32>,
    /// `(type, optional_blend_key, use_lsdk)`
    divider: Option<(u32, Option<[u8; 4]>, bool)>,
    extra_blocks: Vec<([u8; 4], Vec<u8>)>,
    compression: u16,
    /// `(channel_id, raw_plane_bytes)`（16bit なら BE 2B/px）。
    channels: Vec<(i16, Vec<u8>)>,
    mask: Option<TestMaskSpec>,
}

impl TestPsdLayer {
    fn rgba8(
        name: &str,
        left: i32,
        top: i32,
        w: u32,
        h: u32,
        compression: u16,
        fill: impl Fn(u32, u32) -> [u8; 4],
    ) -> Self {
        let n = (w as usize) * (h as usize);
        let (mut r, mut g, mut b, mut a) = (
            Vec::with_capacity(n),
            Vec::with_capacity(n),
            Vec::with_capacity(n),
            Vec::with_capacity(n),
        );
        for y in 0..h {
            for x in 0..w {
                let px = fill(x, y);
                r.push(px[0]);
                g.push(px[1]);
                b.push(px[2]);
                a.push(px[3]);
            }
        }
        Self {
            top,
            left,
            bottom: top + h as i32,
            right: left + w as i32,
            blend_key: *b"norm",
            opacity: 255,
            clipping: 0,
            flags: 0,
            pascal_name: name.as_bytes().iter().copied().take(255).collect(),
            luni_name: Some(name.to_string()),
            lspf: None,
            divider: None,
            extra_blocks: Vec::new(),
            compression,
            channels: vec![(0, r), (1, g), (2, b), (-1, a)],
            mask: None,
        }
    }

    fn empty(name: &str) -> Self {
        Self {
            top: 0,
            left: 0,
            bottom: 0,
            right: 0,
            blend_key: *b"norm",
            opacity: 255,
            clipping: 0,
            flags: 0,
            pascal_name: b"empty".to_vec(),
            luni_name: Some(name.to_string()),
            lspf: None,
            divider: None,
            extra_blocks: Vec::new(),
            compression: 0,
            channels: vec![(0, vec![]), (1, vec![]), (2, vec![]), (-1, vec![])],
            mask: None,
        }
    }

    fn group_end(use_lsdk: bool) -> Self {
        let mut l = Self::empty("</Layer group>");
        l.flags = 0x02; // 不可視
        l.divider = Some((3, None, use_lsdk));
        l
    }

    fn group_start(name: &str, mode_key: [u8; 4], opacity: u8, use_lsdk: bool) -> Self {
        let mut l = Self::empty(name);
        l.opacity = opacity;
        l.divider = Some((1, Some(mode_key), use_lsdk));
        l
    }
}

fn pack_bits_row(row: &[u8]) -> Vec<u8> {
    let mut out = Vec::new();
    let mut i = 0;
    while i < row.len() {
        let chunk = (row.len() - i).min(128);
        out.push((chunk - 1) as u8);
        out.extend_from_slice(&row[i..i + chunk]);
        i += chunk;
    }
    out
}

fn predict_horizontal(plane: &[u8], w: usize, h: usize, depth: u16) -> Vec<u8> {
    let mut out = plane.to_vec();
    if w <= 1 || h == 0 {
        return out;
    }
    if depth == 16 {
        let row_bytes = w * 2;
        for y in 0..h {
            let src = &plane[y * row_bytes..(y + 1) * row_bytes];
            let dst = &mut out[y * row_bytes..(y + 1) * row_bytes];
            let mut prev = u16::from_be_bytes([src[0], src[1]]);
            for x in 1..w {
                let i = x * 2;
                let cur = u16::from_be_bytes([src[i], src[i + 1]]);
                let delta = cur.wrapping_sub(prev);
                let b = delta.to_be_bytes();
                dst[i] = b[0];
                dst[i + 1] = b[1];
                prev = cur;
            }
        }
    } else {
        for y in 0..h {
            let src = &plane[y * w..(y + 1) * w];
            let dst = &mut out[y * w..(y + 1) * w];
            for x in 1..w {
                dst[x] = src[x].wrapping_sub(src[x - 1]);
            }
        }
    }
    out
}

fn encode_psd_channel(
    plane: &[u8],
    w: u32,
    h: u32,
    depth: u16,
    compression: u16,
    psb: bool,
) -> Vec<u8> {
    let mut out = Vec::new();
    out.extend_from_slice(&compression.to_be_bytes());
    if w == 0 || h == 0 {
        return out;
    }
    let row_bytes = (w as usize) * if depth == 16 { 2 } else { 1 };
    match compression {
        0 => out.extend_from_slice(plane),
        1 => {
            let mut rows = Vec::with_capacity(h as usize);
            for y in 0..h as usize {
                rows.push(pack_bits_row(&plane[y * row_bytes..(y + 1) * row_bytes]));
            }
            for r in &rows {
                if psb {
                    out.extend_from_slice(&(r.len() as u32).to_be_bytes());
                } else {
                    out.extend_from_slice(&(r.len() as u16).to_be_bytes());
                }
            }
            for r in &rows {
                out.extend_from_slice(r);
            }
        }
        2 => {
            let z = zlib::deflate_zlib(plane, zlib::Level::Balanced);
            out.extend_from_slice(&z);
        }
        3 => {
            let pred = predict_horizontal(plane, w as usize, h as usize, depth);
            let z = zlib::deflate_zlib(&pred, zlib::Level::Balanced);
            out.extend_from_slice(&z);
        }
        _ => {
            assert!(compression <= 3, "unsupported test compression");
        }
    }
    out
}

struct PsdBuilder {
    psb: bool,
    w: u32,
    h: u32,
    depth: u16,
    mode: u16,
    use_lr16: bool,
    icc: Option<Vec<u8>>,
    dpi: Option<(u32, u32)>,
    exif: Option<Vec<u8>>,
    layers: Vec<TestPsdLayer>,
}

impl PsdBuilder {
    fn build(&self) -> Vec<u8> {
        let mut out = Vec::new();
        let color_ch: u16 = if self.mode == 3 { 3 } else { 1 };
        let total_ch = color_ch + 1;
        // 1. Header
        out.extend_from_slice(b"8BPS");
        out.extend_from_slice(&(if self.psb { 2u16 } else { 1u16 }).to_be_bytes());
        out.extend_from_slice(&[0u8; 6]);
        out.extend_from_slice(&total_ch.to_be_bytes());
        out.extend_from_slice(&self.h.to_be_bytes());
        out.extend_from_slice(&self.w.to_be_bytes());
        out.extend_from_slice(&self.depth.to_be_bytes());
        out.extend_from_slice(&self.mode.to_be_bytes());

        // 2. Color Mode Data
        out.extend_from_slice(&0u32.to_be_bytes());

        // 3. Image Resources
        let mut res = Vec::new();
        if let Some((dx, dy)) = self.dpi {
            let mut d = Vec::new();
            d.extend_from_slice(&(dx << 16).to_be_bytes());
            d.extend_from_slice(&1u16.to_be_bytes());
            d.extend_from_slice(&1u16.to_be_bytes());
            d.extend_from_slice(&(dy << 16).to_be_bytes());
            d.extend_from_slice(&1u16.to_be_bytes());
            d.extend_from_slice(&1u16.to_be_bytes());
            push_resource(&mut res, 1005, &d);
        }
        if let Some(icc) = &self.icc {
            push_resource(&mut res, 1039, icc);
        }
        if let Some(exif) = &self.exif {
            push_resource(&mut res, 1058, exif);
        }
        out.extend_from_slice(&(res.len() as u32).to_be_bytes());
        out.extend_from_slice(&res);

        // 4. Layer Info 本体を作成
        let mut table = Vec::new();
        table.extend_from_slice(&(-(self.layers.len() as i16)).to_be_bytes());
        let mut encoded_channels: Vec<Vec<u8>> = Vec::new();
        for l in &self.layers {
            let lw = (l.right - l.left) as u32;
            let lh = (l.bottom - l.top) as u32;
            let mut layer_chs: Vec<(i16, Vec<u8>)> = Vec::new();
            for (cid, raw) in &l.channels {
                layer_chs.push((
                    *cid,
                    encode_psd_channel(raw, lw, lh, self.depth, l.compression, self.psb),
                ));
            }
            if let Some(m) = &l.mask {
                let mw = (m.right - m.left) as u32;
                let mh = (m.bottom - m.top) as u32;
                layer_chs.push((
                    -2,
                    encode_psd_channel(&m.samples, mw, mh, self.depth, m.compression, self.psb),
                ));
            }
            table.extend_from_slice(&l.top.to_be_bytes());
            table.extend_from_slice(&l.left.to_be_bytes());
            table.extend_from_slice(&l.bottom.to_be_bytes());
            table.extend_from_slice(&l.right.to_be_bytes());
            table.extend_from_slice(&(layer_chs.len() as u16).to_be_bytes());
            for (cid, data) in &layer_chs {
                table.extend_from_slice(&cid.to_be_bytes());
                if self.psb {
                    table.extend_from_slice(&(data.len() as u64).to_be_bytes());
                } else {
                    table.extend_from_slice(&(data.len() as u32).to_be_bytes());
                }
            }
            table.extend_from_slice(b"8BIM");
            table.extend_from_slice(&l.blend_key);
            table.push(l.opacity);
            table.push(l.clipping);
            table.push(l.flags);
            table.push(0);

            // Extra data
            let mut extra = Vec::new();
            if let Some(m) = &l.mask {
                extra.extend_from_slice(&20u32.to_be_bytes());
                extra.extend_from_slice(&m.top.to_be_bytes());
                extra.extend_from_slice(&m.left.to_be_bytes());
                extra.extend_from_slice(&m.bottom.to_be_bytes());
                extra.extend_from_slice(&m.right.to_be_bytes());
                extra.push(m.default_color);
                extra.push(m.flags);
                extra.extend_from_slice(&[0u8; 2]);
            } else {
                extra.extend_from_slice(&0u32.to_be_bytes());
            }
            // Blending ranges
            extra.extend_from_slice(&0u32.to_be_bytes());
            // Pascal name (padded to 4 bytes)
            let plen = l.pascal_name.len().min(255);
            extra.push(plen as u8);
            extra.extend_from_slice(&l.pascal_name[..plen]);
            let pad = (1 + plen).next_multiple_of(4) - (1 + plen);
            extra.extend(std::iter::repeat_n(0u8, pad));

            // Additional Layer Information inside record
            if let Some(u) = &l.luni_name {
                let units: Vec<u16> = u.encode_utf16().collect();
                let mut d = Vec::with_capacity(4 + units.len() * 2);
                d.extend_from_slice(&(units.len() as u32).to_be_bytes());
                for c in units {
                    d.extend_from_slice(&c.to_be_bytes());
                }
                push_addl(&mut extra, b"luni", &d, false);
            }
            if let Some(bits) = l.lspf {
                push_addl(&mut extra, b"lspf", &bits.to_be_bytes(), false);
            }
            if let Some((dtype, mode_ovr, use_lsdk)) = l.divider {
                let mut d = Vec::new();
                d.extend_from_slice(&dtype.to_be_bytes());
                if let Some(mk) = mode_ovr {
                    d.extend_from_slice(b"8BIM");
                    d.extend_from_slice(&mk);
                }
                let key = if use_lsdk { b"lsdk" } else { b"lsct" };
                push_addl(&mut extra, key, &d, false);
            }
            for (k, d) in &l.extra_blocks {
                let wide = self.psb && matches!(k, b"lnk2" | b"lnk3");
                push_addl(&mut extra, k, d, wide);
            }
            table.extend_from_slice(&(extra.len() as u32).to_be_bytes());
            table.extend_from_slice(&extra);

            for (_, data) in layer_chs {
                encoded_channels.push(data);
            }
        }
        for data in encoded_channels {
            table.extend_from_slice(&data);
        }
        if !table.len().is_multiple_of(2) {
            table.push(0);
        }

        // Layer and Mask Information Section
        let mut lm = Vec::new();
        if self.use_lr16 {
            // Layer Info length = 0
            if self.psb {
                lm.extend_from_slice(&0u64.to_be_bytes());
            } else {
                lm.extend_from_slice(&0u32.to_be_bytes());
            }
            // Global Layer Mask Info length = 0
            lm.extend_from_slice(&0u32.to_be_bytes());
            // Additional Layer Info `Lr16`
            push_addl(&mut lm, b"Lr16", &table, self.psb);
        } else {
            if self.psb {
                lm.extend_from_slice(&(table.len() as u64).to_be_bytes());
            } else {
                lm.extend_from_slice(&(table.len() as u32).to_be_bytes());
            }
            lm.extend_from_slice(&table);
            // Global Layer Mask Info length = 0
            lm.extend_from_slice(&0u32.to_be_bytes());
        }
        if self.psb {
            out.extend_from_slice(&(lm.len() as u64).to_be_bytes());
        } else {
            out.extend_from_slice(&(lm.len() as u32).to_be_bytes());
        }
        out.extend_from_slice(&lm);

        // 5. Image Data（最小の Raw 合成済み画像）
        out.extend_from_slice(&0u16.to_be_bytes());
        let bpc = if self.depth == 16 { 2 } else { 1 };
        let plane_len = (self.w as usize) * (self.h as usize) * bpc;
        out.extend(std::iter::repeat_n(0u8, plane_len * usize::from(total_ch)));
        out
    }
}

fn push_resource(out: &mut Vec<u8>, id: u16, data: &[u8]) {
    out.extend_from_slice(b"8BIM");
    out.extend_from_slice(&id.to_be_bytes());
    out.extend_from_slice(&[0u8, 0u8]); // 空 Pascal 名 (2B)
    out.extend_from_slice(&(data.len() as u32).to_be_bytes());
    out.extend_from_slice(data);
    if !data.len().is_multiple_of(2) {
        out.push(0);
    }
}

fn push_addl(out: &mut Vec<u8>, key: &[u8; 4], data: &[u8], wide: bool) {
    out.extend_from_slice(b"8BIM");
    out.extend_from_slice(key);
    if wide {
        out.extend_from_slice(&(data.len() as u64).to_be_bytes());
    } else {
        out.extend_from_slice(&(data.len() as u32).to_be_bytes());
    }
    out.extend_from_slice(data);
    let padded = data.len().next_multiple_of(4);
    out.extend(std::iter::repeat_n(0u8, padded - data.len()));
}

// ------------------------------------------------------------------ Aseprite テストビルダー

struct AseChunk {
    kind: u16,
    body: Vec<u8>,
}

fn ase_layer_chunk(
    flags: u16,
    kind: u16,
    level: u16,
    blend: u16,
    opacity: u8,
    name: &str,
) -> AseChunk {
    let mut b = Vec::new();
    b.extend_from_slice(&flags.to_le_bytes());
    b.extend_from_slice(&kind.to_le_bytes());
    b.extend_from_slice(&level.to_le_bytes());
    b.extend_from_slice(&[0u8; 4]);
    b.extend_from_slice(&blend.to_le_bytes());
    b.push(opacity);
    b.extend_from_slice(&[0u8; 3]);
    b.extend_from_slice(&(name.len() as u16).to_le_bytes());
    b.extend_from_slice(name.as_bytes());
    AseChunk {
        kind: 0x2004,
        body: b,
    }
}

fn ase_cel_chunk(
    layer: u16,
    pos: (i16, i16),
    opacity: u8,
    z: i16,
    size: (u16, u16),
    pixels: &[u8],
) -> AseChunk {
    let mut b = Vec::new();
    b.extend_from_slice(&layer.to_le_bytes());
    b.extend_from_slice(&pos.0.to_le_bytes());
    b.extend_from_slice(&pos.1.to_le_bytes());
    b.push(opacity);
    b.extend_from_slice(&2u16.to_le_bytes()); // compressed image
    b.extend_from_slice(&z.to_le_bytes());
    b.extend_from_slice(&[0u8; 5]);
    b.extend_from_slice(&size.0.to_le_bytes());
    b.extend_from_slice(&size.1.to_le_bytes());
    b.extend_from_slice(&zlib::deflate_zlib(pixels, zlib::Level::Balanced));
    AseChunk {
        kind: 0x2005,
        body: b,
    }
}

fn ase_palette_chunk(colors: &[[u8; 4]]) -> AseChunk {
    let mut b = Vec::new();
    b.extend_from_slice(&(colors.len() as u32).to_le_bytes());
    b.extend_from_slice(&0u32.to_le_bytes());
    b.extend_from_slice(&((colors.len() as u32).saturating_sub(1)).to_le_bytes());
    b.extend_from_slice(&[0u8; 8]);
    for c in colors {
        b.extend_from_slice(&0u16.to_le_bytes());
        b.extend_from_slice(c);
    }
    AseChunk {
        kind: 0x2019,
        body: b,
    }
}

fn build_aseprite(
    w: u16,
    h: u16,
    depth_bits: u16,
    flags: u32,
    transparent: u8,
    frames: &[Vec<AseChunk>],
) -> Vec<u8> {
    let mut body = Vec::new();
    for chunks in frames {
        let mut fbody = Vec::new();
        for ch in chunks {
            let size = (6 + ch.body.len()) as u32;
            fbody.extend_from_slice(&size.to_le_bytes());
            fbody.extend_from_slice(&ch.kind.to_le_bytes());
            fbody.extend_from_slice(&ch.body);
        }
        let fsize = (16 + fbody.len()) as u32;
        body.extend_from_slice(&fsize.to_le_bytes());
        body.extend_from_slice(&0xF1FAu16.to_le_bytes());
        body.extend_from_slice(&(chunks.len() as u16).to_le_bytes());
        body.extend_from_slice(&100u16.to_le_bytes());
        body.extend_from_slice(&[0u8; 2]);
        body.extend_from_slice(&(chunks.len() as u32).to_le_bytes());
        body.extend_from_slice(&fbody);
    }
    let total_size = (128 + body.len()) as u32;
    let mut out = vec![0u8; 128];
    out[0..4].copy_from_slice(&total_size.to_le_bytes());
    out[4..6].copy_from_slice(&0xA5E0u16.to_le_bytes());
    out[6..8].copy_from_slice(&(frames.len() as u16).to_le_bytes());
    out[8..10].copy_from_slice(&w.to_le_bytes());
    out[10..12].copy_from_slice(&h.to_le_bytes());
    out[12..14].copy_from_slice(&depth_bits.to_le_bytes());
    out[14..18].copy_from_slice(&flags.to_le_bytes());
    out[28] = transparent;
    out.extend_from_slice(&body);
    out
}

// ------------------------------------------------------------------ E74 受け入れテスト

#[test]
fn e74_1_decode_options_canonical_json_and_non_layer_codec_gate() {
    // DecodeOptions::default() の正規 JSON が `{}` のまま不変
    let def = DecodeOptions::default();
    let bytes = canonical_json(&serde_json::to_value(&def).unwrap()).unwrap();
    assert_eq!(bytes, b"{}");

    // LayerDecode ラウンドトリップ
    let opts = DecodeOptions {
        layer: Some(LayerDecode {
            index: 3,
            channel: LayerChannel::Mask,
        }),
    };
    let val = serde_json::to_value(&opts).unwrap();
    assert_eq!(val, json!({ "layer": { "index": 3, "channel": "mask" } }));
    let back: DecodeOptions = serde_json::from_value(val).unwrap();
    assert_eq!(back, opts);

    // レイヤー非対応形式（PNG）へ DecodeOptions::layer を渡すと通知なしに無視せず Unsupported
    let codecs = CodecSet::pinned();
    let img = Value::Image(std::sync::Arc::new(kura_engine::value::Image {
        px: kura_engine::value::Raster::filled(4, 4, PixelFormat::Rgba8, None, &[10, 20, 30, 255])
            .unwrap(),
        meta: Default::default(),
    }));
    let (png_bytes, _) = codecs
        .encode_bytes(&img, "png", &json!({}), &NoMonitor)
        .unwrap();
    let err = codecs
        .decode(
            &mut Cursor::new(&png_bytes),
            "png",
            &DecodeOptions {
                layer: Some(LayerDecode {
                    index: 0,
                    channel: LayerChannel::Color,
                }),
            },
            &Limits::default(),
            &NoMonitor,
        )
        .unwrap_err();
    assert!(matches!(err, EngineError::Unsupported(_)), "{err:?}");

    // 既存平坦 PSD フィクスチャの decode が 1 ビット不変で通る
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("fixtures");
    for name in [
        "psd-rgb8.psd",
        "psd-rgba8.psd",
        "psd-gray8.psd",
        "psd-rgb16.psd",
    ] {
        let p = root.join(name);
        let (v1, s1) = codecs
            .decode_path(
                &p,
                "psd",
                &DecodeOptions::default(),
                &Limits::default(),
                &NoMonitor,
            )
            .unwrap();
        let batch = codecs
            .decode_path_batch(
                &p,
                "psd",
                &[DecodeOptions::default()],
                &Limits::default(),
                &NoMonitor,
            )
            .unwrap();
        assert_eq!(batch.len(), 1);
        assert_eq!(s1.value_digest, batch[0].1.value_digest);
        assert_eq!(v1.shape(), batch[0].0.shape());
    }
}

#[test]
fn e74_2_psd_compressions_8_16_psb_lr16_and_metadata() {
    let codecs = CodecSet::pinned();
    let limits = Limits::default();
    let icc = kura_engine::imaging::color::standard_icc(
        kura_engine::imaging::color::ColorSpace::DisplayP3,
    )
    .to_vec();

    // 8bit PSD v1：圧縮 0 (Raw), 1 (RLE), 2 (ZIP), 3 (ZIP+pred) の 4 レイヤー
    let mut layers8 = Vec::new();
    for comp in 0..=3u16 {
        let base_c = (comp as u8) * 40 + 10;
        layers8.push(TestPsdLayer::rgba8(
            &format!("層-{comp}"),
            comp as i32 * 2,
            comp as i32,
            9,
            7,
            comp,
            move |x, y| {
                [
                    base_c.wrapping_add((x * 17 + y * 5) as u8),
                    base_c.wrapping_add((x * 3 + y * 29) as u8),
                    base_c.wrapping_add(((x * 11) ^ (y * 13)) as u8),
                    200u8.wrapping_add((x + y) as u8),
                ]
            },
        ));
    }
    let psd8 = PsdBuilder {
        psb: false,
        w: 24,
        h: 16,
        depth: 8,
        mode: 3,
        use_lr16: false,
        icc: Some(icc.clone()),
        dpi: Some((300, 300)),
        exif: None,
        layers: layers8.clone(),
    }
    .build();

    let doc8 = psd::inspect_layers(&mut Cursor::new(&psd8), &limits)
        .unwrap()
        .expect("8bit PSD はレイヤー展開される");
    assert_eq!((doc8.width, doc8.height, doc8.depth), (24, 16, 8));
    assert_eq!(doc8.meta.dpi, Some((300, 300)));
    assert_eq!(
        doc8.meta.icc.as_deref().map(Vec::as_slice),
        Some(icc.as_slice())
    );
    assert_eq!(doc8.nodes.len(), 4);

    let opts_all: Vec<DecodeOptions> = (0..4u32)
        .map(|i| DecodeOptions {
            layer: Some(LayerDecode {
                index: i,
                channel: LayerChannel::Color,
            }),
        })
        .collect();
    let batch8 = codecs
        .decode_batch(
            &mut Cursor::new(&psd8),
            "psd",
            &opts_all,
            &limits,
            &NoMonitor,
        )
        .unwrap();
    for (idx, opt) in opts_all.iter().enumerate() {
        let (single_v, single_s) = codecs
            .decode(&mut Cursor::new(&psd8), "psd", opt, &limits, &NoMonitor)
            .unwrap();
        assert_eq!(single_s.value_digest, batch8[idx].1.value_digest);
        let Value::Image(img) = single_v else {
            panic!("expected image");
        };
        assert_eq!(img.px.format(), PixelFormat::Rgba8);
        assert_eq!((img.px.width(), img.px.height()), (9, 7));
        assert_eq!(img.meta.dpi, Some((300, 300)));
        assert_eq!(
            img.meta.icc.as_deref().map(Vec::as_slice),
            Some(icc.as_slice())
        );
        let base_c = (idx as u8) * 40 + 10;
        for y in 0..7u32 {
            for x in 0..9u32 {
                let got = img.px.pixel(x, y).unwrap();
                let want = [
                    base_c.wrapping_add((x * 17 + y * 5) as u8),
                    base_c.wrapping_add((x * 3 + y * 29) as u8),
                    base_c.wrapping_add(((x * 11) ^ (y * 13)) as u8),
                    200u8.wrapping_add((x + y) as u8),
                ];
                assert_eq!(got, &want, "comp={idx} ({x},{y})");
            }
        }
    }

    // 16bit PSB v2（Lr16 追加ブロック・64bit 長・圧縮 0/1/2/3・Gray16/RGB16）
    for (psb, mode) in [(false, 3u16), (true, 3u16), (true, 1u16)] {
        let ch_ids: &[i16] = if mode == 3 { &[0, 1, 2, -1] } else { &[0, -1] };
        let mut layers16 = Vec::new();
        for comp in 0..=3u16 {
            let (w, h) = (7u32, 5u32);
            let mut chs = Vec::new();
            for (ci, &cid) in ch_ids.iter().enumerate() {
                let mut plane = Vec::with_capacity((w * h * 2) as usize);
                for y in 0..h {
                    for x in 0..w {
                        let s = (comp * 7000)
                            .wrapping_add((ci as u16) * 13_000)
                            .wrapping_add((x as u16) * 1023)
                            .wrapping_add((y as u16) * 4099);
                        plane.extend_from_slice(&s.to_be_bytes());
                    }
                }
                chs.push((cid, plane));
            }
            layers16.push(TestPsdLayer {
                top: 1,
                left: 2,
                bottom: 1 + h as i32,
                right: 2 + w as i32,
                blend_key: *b"norm",
                opacity: 255,
                clipping: 0,
                flags: 0,
                pascal_name: format!("l16-{comp}").into_bytes(),
                luni_name: Some(format!("16ビット層-{comp}")),
                lspf: None,
                divider: None,
                extra_blocks: Vec::new(),
                compression: comp,
                channels: chs,
                mask: None,
            });
        }
        let bytes16 = PsdBuilder {
            psb,
            w: 16,
            h: 12,
            depth: 16,
            mode,
            use_lr16: true,
            icc: None,
            dpi: None,
            exif: None,
            layers: layers16,
        }
        .build();
        let doc16 = psd::inspect_layers(&mut Cursor::new(&bytes16), &limits)
            .unwrap()
            .expect("Lr16 PSD/PSB が読める");
        assert_eq!(doc16.depth, 16);
        assert_eq!(doc16.grayscale, mode == 1);
        assert_eq!(doc16.nodes.len(), 4);

        let batch16 = codecs
            .decode_batch(
                &mut Cursor::new(&bytes16),
                "psd",
                &opts_all,
                &limits,
                &NoMonitor,
            )
            .unwrap();
        for (comp, opt) in opts_all.iter().enumerate() {
            let (sv, ss) = codecs
                .decode(&mut Cursor::new(&bytes16), "psd", opt, &limits, &NoMonitor)
                .unwrap();
            assert_eq!(ss.value_digest, batch16[comp].1.value_digest);
            let Value::Image(img) = sv else {
                panic!("expected image");
            };
            let want_fmt = if mode == 3 {
                PixelFormat::Rgba16
            } else {
                PixelFormat::GrayA16
            };
            assert_eq!(img.px.format(), want_fmt);
            for y in 0..5u32 {
                for x in 0..7u32 {
                    let px = img.px.pixel(x, y).unwrap();
                    for ci in 0..ch_ids.len() {
                        let got = u16::from_le_bytes([px[ci * 2], px[ci * 2 + 1]]);
                        let want = ((comp as u16) * 7000)
                            .wrapping_add((ci as u16) * 13_000)
                            .wrapping_add((x as u16) * 1023)
                            .wrapping_add((y as u16) * 4099);
                        assert_eq!(
                            got, want,
                            "psb={psb} mode={mode} comp={comp} ({x},{y}) c={ci}"
                        );
                    }
                }
            }
        }
    }
}

#[test]
fn e74_3_psd_bounds_masks_names_groups_clipping_modes_and_warnings() {
    let codecs = CodecSet::pinned();
    let limits = Limits::default();

    // 1. 全 20 合成モードキーの網羅確認
    let all_keys: &[(&[u8; 4], LayerBlendMode)] = &[
        (b"norm", LayerBlendMode::Normal),
        (b"dark", LayerBlendMode::Darken),
        (b"mul ", LayerBlendMode::Multiply),
        (b"idiv", LayerBlendMode::ColorBurn),
        (b"lbrn", LayerBlendMode::LinearBurn),
        (b"lite", LayerBlendMode::Lighten),
        (b"scrn", LayerBlendMode::Screen),
        (b"div ", LayerBlendMode::ColorDodge),
        (b"lddg", LayerBlendMode::LinearDodge),
        (b"over", LayerBlendMode::Overlay),
        (b"sLit", LayerBlendMode::SoftLight),
        (b"hLit", LayerBlendMode::HardLight),
        (b"diff", LayerBlendMode::Difference),
        (b"smud", LayerBlendMode::Exclusion),
        (b"fsub", LayerBlendMode::Subtract),
        (b"fdiv", LayerBlendMode::Divide),
        (b"hue ", LayerBlendMode::Hue),
        (b"sat ", LayerBlendMode::Saturation),
        (b"colr", LayerBlendMode::Color),
        (b"lum ", LayerBlendMode::Luminosity),
    ];
    assert_eq!(all_keys.len(), 20);
    for (k, want) in all_keys {
        assert_eq!(psd_blend_key_to_mode(k), Some(*want));
    }
    assert_eq!(psd_blend_key_to_mode(b"diss"), None);

    // 2. 負座標・はみ出し・空矩形・マスク（default=0 疎 Tile::Zero / default=255 / invert / disabled / relative）・
    //    日本語 luni ＋制御文字長文無害化・lspf ロック・lsct/lsdk ネスト・未対応要素警告
    let mut base = TestPsdLayer::rgba8("背景レイヤー🎨", -5, -3, 12, 10, 3, |_, _| {
        [100, 150, 200, 255]
    });
    base.lspf = Some(0x8000_0007); // ロック
    base.mask = Some(TestMaskSpec {
        top: 2,
        left: 3,
        bottom: 6,
        right: 7,
        default_color: 0,
        flags: 0x01, // position_relative（キャンバス絶対座標 3..7, 2..6 のまま）
        compression: 3,
        samples: vec![200u8; 4 * 4],
    });

    let mut clipped = TestPsdLayer::rgba8("クリップ乗算", 4, 2, 10, 10, 2, |_, _| {
        [50, 60, 70, 255]
    });
    clipped.clipping = 1;
    clipped.blend_key = *b"mul ";
    clipped.opacity = 128;
    clipped.mask = Some(TestMaskSpec {
        top: 0,
        left: 0,
        bottom: 4,
        right: 4,
        default_color: 255,
        flags: 0x04, // invert: 外周 255→0、矩形内 200→55
        compression: 1,
        samples: vec![200u8; 4 * 4],
    });

    let mut empty_warn = TestPsdLayer::empty(&format!("制御\x00\x07文字{}", "あ".repeat(140)));
    empty_warn.blend_key = *b"diss"; // 非対応合成モード
    empty_warn.extra_blocks.push((*b"TySh", vec![1, 2, 3, 4]));
    empty_warn.extra_blocks.push((*b"lfx2", vec![1, 2, 3, 4]));
    empty_warn.extra_blocks.push((*b"iOpa", vec![128]));
    empty_warn.mask = Some(TestMaskSpec {
        top: 0,
        left: 0,
        bottom: 2,
        right: 2,
        default_color: 0,
        flags: 0x02, // disabled
        compression: 0,
        samples: vec![255u8; 4],
    });

    let mut inner_child =
        TestPsdLayer::rgba8("子レイヤー", 0, 0, 4, 4, 0, |_, _| [10, 20, 30, 255]);
    inner_child.flags = 0x02; // 非表示 (flags & 2 != 0)
    inner_child.extra_blocks.push((*b"SoLd", vec![0; 8]));

    // PSD 逆順：outer_end(pass) → inner_end(iso) → inner_child → inner_start(scrn) → outer_start(pass)
    let psd = PsdBuilder {
        psb: false,
        w: 600, // 疎マスク Tile::Zero 検証のため 256px タイル境界を超えるサイズ
        h: 300,
        depth: 8,
        mode: 3,
        use_lr16: false,
        icc: None,
        dpi: None,
        exif: None,
        layers: vec![
            base,
            clipped,
            empty_warn,
            TestPsdLayer::group_end(false),
            TestPsdLayer::group_end(true), // lsdk にも対応
            inner_child,
            TestPsdLayer::group_start("分離グループ", *b"scrn", 200, true),
            TestPsdLayer::group_start("通過グループ", *b"pass", 180, false),
        ],
    }
    .build();

    let doc = psd::inspect_layers(&mut Cursor::new(&psd), &limits)
        .unwrap()
        .unwrap();
    assert_eq!(doc.nodes.len(), 4); // base, clipped, empty_warn, outer_group

    // base 確認
    let PsdTreeNode::Layer(ref l0) = doc.nodes[0] else {
        panic!("expected layer 0");
    };
    assert_eq!(l0.name, "背景レイヤー🎨");
    assert_eq!(l0.offset, (-5, -3));
    assert!(l0.locked);
    assert!(l0.visible);
    assert!(l0.mask.unwrap().position_relative);

    // clipped 確認
    let PsdTreeNode::Layer(ref l1) = doc.nodes[1] else {
        panic!("expected layer 1");
    };
    assert!(l1.clipping);
    assert_eq!(l1.blend_mode, LayerBlendMode::Multiply);
    assert_eq!(l1.opacity, 128);
    assert!(l1.mask.unwrap().invert);

    // empty_warn 確認（制御文字除去＋128文字上限で NodeMeta::normalize が必ず通る）
    let PsdTreeNode::Layer(ref l2) = doc.nodes[2] else {
        panic!("expected layer 2");
    };
    assert_eq!((l2.width, l2.height), (0, 0));
    assert_eq!(l2.blend_mode, LayerBlendMode::Normal); // diss フォールバック
    assert!(l2.name.chars().count() <= MAX_NODE_META_NAME_CHARS);
    assert!(l2.name.len() <= MAX_NODE_META_NAME_BYTES);
    assert!(!l2.name.chars().any(char::is_control));
    assert!(
        NodeMeta::normalize(
            Some(NodeMeta {
                name: Some(l2.name.clone()),
                locked: false,
                role: None,
            }),
            NodeId(1),
        )
        .is_ok()
    );
    assert!(l2.mask.unwrap().disabled);

    // ネストグループ確認
    let PsdTreeNode::Group(ref g_out) = doc.nodes[3] else {
        panic!("expected outer group");
    };
    assert_eq!(g_out.name, "通過グループ");
    assert!(g_out.pass_through);
    assert_eq!(g_out.opacity, 180);
    assert_eq!(g_out.children.len(), 1);
    let PsdTreeNode::Group(ref g_in) = g_out.children[0] else {
        panic!("expected inner group");
    };
    assert_eq!(g_in.name, "分離グループ");
    assert!(!g_in.pass_through);
    assert_eq!(g_in.blend_mode, LayerBlendMode::Screen);
    assert_eq!(g_in.opacity, 200);
    assert_eq!(g_in.children.len(), 1);
    let PsdTreeNode::Layer(ref lc) = g_in.children[0] else {
        panic!("expected child layer");
    };
    assert!(!lc.visible, "PSD flags & 2 != 0 は非表示");

    // 警告種別確認
    let kinds: Vec<PsdUnsupportedKind> = doc.warnings.iter().map(|w| w.kind).collect();
    assert!(kinds.contains(&PsdUnsupportedKind::BlendMode));
    assert!(kinds.contains(&PsdUnsupportedKind::TextLayer));
    assert!(kinds.contains(&PsdUnsupportedKind::LayerEffects));
    assert!(kinds.contains(&PsdUnsupportedKind::SmartObject));
    assert!(kinds.contains(&PsdUnsupportedKind::OtherAttribute));

    // マスク 0（default_color = 0, rect (3..7, 2..6)）：外周タイルは Tile::Zero（ヒープ 0 B）
    let (v_m0, _) = codecs
        .decode(
            &mut Cursor::new(&psd),
            "psd",
            &DecodeOptions {
                layer: Some(LayerDecode {
                    index: 0,
                    channel: LayerChannel::Mask,
                }),
            },
            &limits,
            &NoMonitor,
        )
        .unwrap();
    let Value::Image(m0) = v_m0 else {
        panic!("expected mask image");
    };
    assert_eq!(
        (m0.px.width(), m0.px.height(), m0.px.format()),
        (600, 300, PixelFormat::Gray8)
    );
    assert_eq!(m0.px.pixel(4, 3), Some(&[200u8][..]));
    assert_eq!(m0.px.pixel(0, 0), Some(&[0u8][..]));
    assert!(
        m0.px.is_zero_tile(1, 0),
        "マスク矩形外のタイル (1,0) は Tile::Zero"
    );
    assert!(
        m0.px.is_zero_tile(2, 1),
        "マスク矩形外のタイル (2,1) は Tile::Zero"
    );

    // マスク 1（default_color = 255, invert = true → 外周 0 疎タイル・矩形内 255-200 = 55）
    let (v_m1, _) = codecs
        .decode(
            &mut Cursor::new(&psd),
            "psd",
            &DecodeOptions {
                layer: Some(LayerDecode {
                    index: 1,
                    channel: LayerChannel::Mask,
                }),
            },
            &limits,
            &NoMonitor,
        )
        .unwrap();
    let Value::Image(m1) = v_m1 else {
        panic!("expected mask image");
    };
    assert_eq!(m1.px.pixel(1, 1), Some(&[55u8][..]));
    assert_eq!(m1.px.pixel(10, 10), Some(&[0u8][..]));
    assert!(m1.px.is_zero_tile(1, 0));

    // 空レイヤー 2 の Color デコード → キャンバス寸法の疎 Tile::Zero（ヒープ 0 B）
    let (v_empty, _) = codecs
        .decode(
            &mut Cursor::new(&psd),
            "psd",
            &DecodeOptions {
                layer: Some(LayerDecode {
                    index: 2,
                    channel: LayerChannel::Color,
                }),
            },
            &limits,
            &NoMonitor,
        )
        .unwrap();
    let Value::Image(em) = v_empty else {
        panic!("expected image");
    };
    assert_eq!((em.px.width(), em.px.height()), (600, 300));
    assert!(em.px.is_zero_tile(0, 0));
    assert!(em.px.is_zero_tile(2, 1));

    // 深さ 65 段のグループ入れ子は Limit で安全拒否
    let mut deep_layers = Vec::new();
    for _ in 0..65 {
        deep_layers.push(TestPsdLayer::group_end(false));
    }
    for i in 0..65 {
        deep_layers.push(TestPsdLayer::group_start(
            &format!("g{i}"),
            *b"norm",
            255,
            false,
        ));
    }
    let deep_psd = PsdBuilder {
        psb: false,
        w: 4,
        h: 4,
        depth: 8,
        mode: 3,
        use_lr16: false,
        icc: None,
        dpi: None,
        exif: None,
        layers: deep_layers,
    }
    .build();
    let err = psd::inspect_layers(&mut Cursor::new(&deep_psd), &limits).unwrap_err();
    assert!(matches!(err, EngineError::Limit(_)), "{err:?}");
}

struct CancelMonitor(AtomicBool);
impl Monitor for CancelMonitor {
    fn canceled(&self) -> bool {
        self.0.load(Ordering::Relaxed)
    }
}

#[test]
fn e74_4_batch_parity_cancel_and_100_layer_file_len_dedup() {
    let codecs = CodecSet::pinned();
    let limits = Limits::default();

    // 100 レイヤー PSD を合成
    let layers: Vec<TestPsdLayer> = (0..100u32)
        .map(|i| {
            TestPsdLayer::rgba8(
                &format!("L{i}"),
                (i % 4) as i32,
                (i / 25) as i32,
                8,
                6,
                if i % 2 == 0 { 1 } else { 2 },
                move |x, y| {
                    [
                        ((i * 7 + x * 3) % 256) as u8,
                        ((i * 11 + y * 5) % 256) as u8,
                        ((i * 13) % 256) as u8,
                        255,
                    ]
                },
            )
        })
        .collect();
    let psd100 = PsdBuilder {
        psb: false,
        w: 16,
        h: 16,
        depth: 8,
        mode: 3,
        use_lr16: false,
        icc: None,
        dpi: None,
        exif: None,
        layers,
    }
    .build();

    // 空スライス・重複入り・平坦混在のバッチ一致
    let empty_shapes = codecs
        .shapes_batch(&mut Cursor::new(&psd100), "psd", &[], &limits)
        .unwrap();
    assert!(empty_shapes.0.is_empty());
    let empty_vals = codecs
        .decode_batch(&mut Cursor::new(&psd100), "psd", &[], &limits, &NoMonitor)
        .unwrap();
    assert!(empty_vals.is_empty());

    let mut reqs: Vec<DecodeOptions> = (0..100u32)
        .map(|i| DecodeOptions {
            layer: Some(LayerDecode {
                index: i,
                channel: LayerChannel::Color,
            }),
        })
        .collect();
    reqs.push(DecodeOptions::default()); // 平坦混在
    reqs.push(reqs[0].clone()); // 重複

    let (batch_shapes, dec_id) = codecs
        .shapes_batch(&mut Cursor::new(&psd100), "psd", &reqs, &limits)
        .unwrap();
    assert_eq!(dec_id, "psd-kura-dec/1");
    assert_eq!(batch_shapes.len(), reqs.len());

    let batch_vals = codecs
        .decode_batch(&mut Cursor::new(&psd100), "psd", &reqs, &limits, &NoMonitor)
        .unwrap();
    assert_eq!(batch_vals.len(), reqs.len());
    // 代表レイヤー + 平坦 + 重複で個別 decode と 1 ビット完全一致
    for &idx in &[0usize, 17, 50, 99, 100, 101] {
        let (sv, ss) = codecs
            .decode(
                &mut Cursor::new(&psd100),
                "psd",
                &reqs[idx],
                &limits,
                &NoMonitor,
            )
            .unwrap();
        assert_eq!(batch_vals[idx].1.value_digest, ss.value_digest);
        assert_eq!(batch_vals[idx].0.shape(), sv.shape());
    }
    // 重複要素は同一ダイジェスト
    assert_eq!(batch_vals[0].1.value_digest, batch_vals[101].1.value_digest);

    // キャンセル（E24）
    let mon = CancelMonitor(AtomicBool::new(true));
    let canceled = codecs
        .decode_batch(&mut Cursor::new(&psd100), "psd", &reqs[..5], &limits, &mon)
        .unwrap_err();
    assert!(matches!(canceled, EngineError::Canceled), "{canceled:?}");

    // 100 レイヤー PSD の EstimateSpec で file_len が 1 回分のみ計上される（100 倍に膨張しない）
    let engine = Engine::new().unwrap();
    let mut inputs = Vec::with_capacity(100);
    let mut shapes = BTreeMap::new();
    for i in 0..100u16 {
        let id = InputId(i);
        inputs.push(InputSlot {
            id,
            role: InputRole::Primary,
            decode: DecodeOptions {
                layer: Some(LayerDecode {
                    index: u32::from(i),
                    channel: LayerChannel::Color,
                }),
            },
        });
        shapes.insert(id, batch_shapes[usize::from(i)]);
    }
    let g = Graph {
        schema: SCHEMA,
        rules: RULES,
        inputs,
        nodes: Vec::new(),
        outputs: vec![OutputSpec {
            id: OutputId(0),
            from: PortRef::Input { id: InputId(0) },
            format: FormatChoice::Keep,
            quantize: None,
            expand: Expand::One,
        }],
        next_id: 1,
        working_color_space: None,
    };
    let plan = engine.compile(&g, &shapes).unwrap();
    let src = Source::Decoder {
        decoder: &PsdCodec,
        format: "psd",
    };
    let mut spec_a = EstimateSpec::new(1);
    let mut spec_b = EstimateSpec::new(1);
    let len_a = 10_000_000u64;
    let delta = 50_000_000u64;
    for i in 0..100u16 {
        let id = InputId(i);
        spec_a = spec_a.input(id, src).input_len(id, len_a);
        spec_b = spec_b.input(id, src).input_len(id, len_a + delta);
    }
    let est_a = engine.estimate(&plan, &spec_a, None).unwrap();
    let est_b = engine.estimate(&plan, &spec_b, None).unwrap();
    // file_len が 100 倍ではなくちょうど 1 回分（+delta）だけ増えること！
    assert_eq!(
        est_b.carried_decode - est_a.carried_decode,
        delta,
        "100 Primary スロットで file_len は 1 回分のみ計上されるべき"
    );
    assert_eq!(est_b.peak - est_a.peak, delta);
    // 実メモリ下限（全 100 値合計 + ファイル長）を上回る（E25）
    let actual_values: u64 = shapes.values().map(Shape::value_bytes).sum();
    assert!(est_a.peak >= actual_values + len_a);

    // 明示 file_group で別物理ファイル（例：アンカー vs 元ファイル）は別々に計上される
    let mut spec_two = EstimateSpec::new(1);
    for i in 0..100u16 {
        let id = InputId(i);
        let group = if i == 0 { 0 } else { 1 };
        spec_two = spec_two
            .input(id, src)
            .input_len(id, len_a)
            .input_file_group(id, group);
    }
    let est_two = engine.estimate(&plan, &spec_two, None).unwrap();
    assert_eq!(est_two.carried_decode - est_a.carried_decode, len_a);
}

#[test]
fn e74_5_aseprite_1frame_layers_match_flat_and_2frame_stays_frames() {
    let codecs = CodecSet::pinned();
    let limits = Limits::default();
    let engine = Engine::new().unwrap();

    // 1. 1 コマ RGBA Aseprite（分離グループ・セルオフセット・mul_un8・複数合成モード・非表示・参照層）
    let ase_rgba = build_aseprite(
        8,
        6,
        32,
        1 | 2, // layer opacity valid + groups composite separately
        0,
        &[vec![
            ase_layer_chunk(1 | 2, 0, 0, 0, 255, "背景"),
            ase_layer_chunk(1 | 2, 1, 0, 1, 200, "乗算グループ"), // Multiply (1)
            ase_layer_chunk(1 | 2, 0, 1, 0, 255, "子A"),
            ase_layer_chunk(1 | 4, 0, 1, 16, 180, "子B加算ロック"), // Addition (16) -> LinearDodge, lock
            ase_layer_chunk(0, 0, 0, 0, 255, "非表示層"),
            ase_layer_chunk(1 | 64, 0, 0, 0, 255, "参照層"),
            ase_cel_chunk(0, (0, 0), 255, 0, (8, 6), &[200, 160, 120, 255].repeat(48)),
            ase_cel_chunk(2, (1, 1), 255, 0, (4, 4), &[100, 200, 50, 255].repeat(16)),
            ase_cel_chunk(3, (2, 1), 200, 0, (3, 3), &[40, 80, 120, 255].repeat(9)),
        ]],
    );
    let doc = aseprite::inspect_layers(&mut Cursor::new(&ase_rgba), &limits)
        .unwrap()
        .expect("1 コマ Aseprite は展開される");
    assert_eq!((doc.width, doc.height), (8, 6));
    // 参照層は除外されるため Root は 背景・乗算グループ・非表示層 の 3 件
    assert_eq!(doc.nodes.len(), 3);
    let AsepriteTreeNode::Group(ref grp) = doc.nodes[1] else {
        panic!("expected group");
    };
    assert!(!grp.pass_through);
    assert_eq!(grp.blend_mode, LayerBlendMode::Multiply);
    assert_eq!(grp.opacity, 200);
    assert_eq!(grp.children.len(), 2);
    let AsepriteTreeNode::Layer(ref cb) = grp.children[1] else {
        panic!("expected child B");
    };
    assert_eq!(cb.blend_mode, LayerBlendMode::LinearDodge);
    assert!(cb.locked);
    assert_eq!(cb.offset, (2, 1));
    // mul_un8(180, 200) = (180*200 + 128 + ((180*200+128)>>8)) >> 8 = 141
    assert_eq!(cb.opacity, 141);

    // 1 パスバッチ読みと個別読みの 1 ビット一致
    let layer_opts = vec![
        DecodeOptions {
            layer: Some(LayerDecode {
                index: 0,
                channel: LayerChannel::Color,
            }),
        },
        DecodeOptions {
            layer: Some(LayerDecode {
                index: 2,
                channel: LayerChannel::Color,
            }),
        },
        DecodeOptions {
            layer: Some(LayerDecode {
                index: 3,
                channel: LayerChannel::Color,
            }),
        },
    ];
    let batch = codecs
        .decode_batch(
            &mut Cursor::new(&ase_rgba),
            "aseprite",
            &layer_opts,
            &limits,
            &NoMonitor,
        )
        .unwrap();
    for (i, opt) in layer_opts.iter().enumerate() {
        let (_, ss) = codecs
            .decode(
                &mut Cursor::new(&ase_rgba),
                "aseprite",
                opt,
                &limits,
                &NoMonitor,
            )
            .unwrap();
        assert_eq!(batch[i].1.value_digest, ss.value_digest);
    }

    // Mask チャンネルは Aseprite では Unsupported
    let mask_err = codecs
        .decode(
            &mut Cursor::new(&ase_rgba),
            "aseprite",
            &DecodeOptions {
                layer: Some(LayerDecode {
                    index: 0,
                    channel: LayerChannel::Mask,
                }),
            },
            &limits,
            &NoMonitor,
        )
        .unwrap_err();
    assert!(matches!(mask_err, EngineError::Unsupported(_)));

    // 2. Indexed8（透明色インデックスあり）1 コマ Aseprite：展開合成結果が平坦デコードと画素一致
    let palette = vec![[255, 0, 255, 255], [220, 40, 20, 255], [30, 180, 240, 255]];
    let ase_idx = build_aseprite(
        4,
        4,
        8,
        1, // pass-through groups
        0, // transparent index = 0
        &[vec![
            ase_palette_chunk(&palette),
            ase_layer_chunk(1 | 2, 0, 0, 0, 255, "下層"),
            ase_layer_chunk(1 | 2, 0, 0, 0, 255, "上層"),
            // 下層：0（透明）と 1（赤）
            ase_cel_chunk(
                0,
                (0, 0),
                255,
                0,
                (4, 4),
                &[0, 1, 1, 0, 1, 0, 0, 1, 0, 0, 1, 1, 1, 1, 0, 0],
            ),
            // 上層：(1, 1) に 2×2（0=透明, 2=青）
            ase_cel_chunk(1, (1, 1), 255, 0, (2, 2), &[2, 0, 0, 2]),
        ]],
    );
    let (flat_v, _) = codecs
        .decode(
            &mut Cursor::new(&ase_idx),
            "aseprite",
            &DecodeOptions::default(),
            &limits,
            &NoMonitor,
        )
        .unwrap();
    let idx_opts = vec![
        DecodeOptions {
            layer: Some(LayerDecode {
                index: 0,
                channel: LayerChannel::Color,
            }),
        },
        DecodeOptions {
            layer: Some(LayerDecode {
                index: 1,
                channel: LayerChannel::Color,
            }),
        },
    ];
    let idx_layers = codecs
        .decode_batch(
            &mut Cursor::new(&ase_idx),
            "aseprite",
            &idx_opts,
            &limits,
            &NoMonitor,
        )
        .unwrap();
    // Kura の layer.blend v2 で 2 層を合成して平坦デコードと画素比較
    let g = Graph {
        schema: SCHEMA,
        rules: RULES,
        inputs: vec![
            InputSlot {
                id: InputId(0),
                role: InputRole::Primary,
                decode: idx_opts[0].clone(),
            },
            InputSlot {
                id: InputId(1),
                role: InputRole::Primary,
                decode: idx_opts[1].clone(),
            },
        ],
        nodes: vec![
            Node {
                id: NodeId(1),
                op: "image.blank".into(),
                v: 1,
                params: serde_json::to_value(BlankParams {
                    width: 4,
                    height: 4,
                    format: PixelFormat::Rgba8,
                    color: [0, 0, 0, 0],
                })
                .unwrap(),
                inputs: vec![],
                seed: 1,
                enabled: true,
                meta: None,
            },
            Node {
                id: NodeId(2),
                op: "layer.blend".into(),
                v: 2,
                params: serde_json::to_value(BlendParams {
                    mode: LayerBlendMode::Normal,
                    opacity: 1.0,
                    offset: IPoint { x: 0, y: 0 },
                    composite: LayerComposite::Over,
                })
                .unwrap(),
                inputs: vec![
                    PortRef::Node { id: NodeId(1) },
                    PortRef::Input { id: InputId(0) },
                ],
                seed: 2,
                enabled: true,
                meta: None,
            },
            Node {
                id: NodeId(3),
                op: "layer.blend".into(),
                v: 2,
                params: serde_json::to_value(BlendParams {
                    mode: LayerBlendMode::Normal,
                    opacity: 1.0,
                    offset: IPoint { x: 1, y: 1 },
                    composite: LayerComposite::Over,
                })
                .unwrap(),
                inputs: vec![
                    PortRef::Node { id: NodeId(2) },
                    PortRef::Input { id: InputId(1) },
                ],
                seed: 3,
                enabled: true,
                meta: None,
            },
        ],
        outputs: vec![OutputSpec {
            id: OutputId(0),
            from: PortRef::Node { id: NodeId(3) },
            format: FormatChoice::Keep,
            quantize: None,
            expand: Expand::One,
        }],
        next_id: 4,
        working_color_space: None,
    };
    let sh = BTreeMap::from([
        (InputId(0), idx_layers[0].0.shape()),
        (InputId(1), idx_layers[1].0.shape()),
    ]);
    let plan = engine.compile(&g, &sh).unwrap();
    let r_in = BTreeMap::from([
        (
            InputId(0),
            InputValue {
                value: idx_layers[0].0.clone(),
                source: Digest([1; 32]),
            },
        ),
        (
            InputId(1),
            InputValue {
                value: idx_layers[1].0.clone(),
                source: Digest([1; 32]),
            },
        ),
    ]);
    let rendered = engine.render(&plan, &r_in, &NoMonitor).unwrap();
    let Value::Image(comp_img) = &rendered.outputs[0].value else {
        panic!("expected image");
    };
    let Value::Image(flat_img) = flat_v else {
        panic!("expected flat image");
    };
    let flat_pal = flat_img.px.palette().unwrap();
    for y in 0..4u32 {
        for x in 0..4u32 {
            let idx_b = flat_img.px.pixel(x, y).unwrap()[0];
            let flat_rgba = flat_pal.colors[usize::from(idx_b)];
            let comp_rgba = comp_img.px.pixel(x, y).unwrap();
            if flat_rgba[3] == 0 {
                assert_eq!(comp_rgba[3], 0, "透明一致 ({x},{y})");
            } else {
                assert_eq!(comp_rgba, &flat_rgba, "画素一致 ({x},{y})");
            }
        }
    }

    // 3. 2 コマ Aseprite：inspect_layers == None・平坦は Frames・layer 指定は Unsupported
    let ase_2f = build_aseprite(
        4,
        4,
        32,
        1,
        0,
        &[
            vec![
                ase_layer_chunk(1 | 2, 0, 0, 0, 255, "L0"),
                ase_cel_chunk(0, (0, 0), 255, 0, (4, 4), &[255, 0, 0, 255].repeat(16)),
            ],
            vec![ase_cel_chunk(
                0,
                (0, 0),
                255,
                0,
                (4, 4),
                &[0, 255, 0, 255].repeat(16),
            )],
        ],
    );
    assert!(
        aseprite::inspect_layers(&mut Cursor::new(&ase_2f), &limits)
            .unwrap()
            .is_none()
    );
    let (v_frames, _) = codecs
        .decode(
            &mut Cursor::new(&ase_2f),
            "aseprite",
            &DecodeOptions::default(),
            &limits,
            &NoMonitor,
        )
        .unwrap();
    assert!(matches!(v_frames, Value::Frames(_)));
    let err2f = AsepriteCodec
        .decode(
            &mut Cursor::new(&ase_2f),
            "aseprite",
            &DecodeOptions {
                layer: Some(LayerDecode {
                    index: 0,
                    channel: LayerChannel::Color,
                }),
            },
            &limits,
            &NoMonitor,
        )
        .unwrap_err();
    assert!(matches!(err2f, EngineError::Unsupported(_)));
}

#[test]
fn e74_6_malformed_psd_inputs_never_panic() {
    let codecs = CodecSet::pinned();
    let limits = Limits::default();
    let opt0 = DecodeOptions {
        layer: Some(LayerDecode {
            index: 0,
            channel: LayerChannel::Color,
        }),
    };
    let opt_mask = DecodeOptions {
        layer: Some(LayerDecode {
            index: 0,
            channel: LayerChannel::Mask,
        }),
    };

    // 正常な最小 ZIP PSD をシードに破損バリアントを多数作ってパニック 0 件を確認
    let good = PsdBuilder {
        psb: false,
        w: 8,
        h: 8,
        depth: 8,
        mode: 3,
        use_lr16: false,
        icc: None,
        dpi: None,
        exif: None,
        layers: vec![TestPsdLayer::rgba8("ok", 0, 0, 4, 4, 3, |_, _| {
            [1, 2, 3, 255]
        })],
    }
    .build();

    let mut cases: Vec<Vec<u8>> = vec![vec![], b"8BPS".to_vec(), b"NOT_PSD_DATA".to_vec()];
    // 先頭からあらゆる位置での切り詰め
    for cut in [1, 10, 26, 30, 38, 44, 60, 80, good.len().saturating_sub(5)] {
        if cut < good.len() {
            cases.push(good[..cut].to_vec());
        }
    }
    // 巨大寸法ヘッダ（w = 0x7FFF_FFFF）
    let mut huge_dim = good.clone();
    huge_dim[18..22].copy_from_slice(&0x7FFF_FFFFu32.to_be_bytes());
    cases.push(huge_dim);

    // ランダム変異（ChaCha8 決定的、256 ケース以上：単一反転・複数バイト置換・長欄極端値・切り詰め・ゴミ追記・PSB 化）
    let mut rng = kura_engine::determinism::rng(0x5053_4433_u64);
    for case_idx in 0..256usize {
        let mut mutated = good.clone();
        match case_idx % 6 {
            0 => {
                let idx = (rng.next_u32() as usize) % mutated.len();
                mutated[idx] ^= (rng.next_u32() as u8).max(1);
            }
            1 => {
                let flips = 2 + (rng.next_u32() as usize % 6);
                for _ in 0..flips {
                    let idx = (rng.next_u32() as usize) % mutated.len();
                    mutated[idx] = rng.next_u32() as u8;
                }
            }
            2 => {
                // 4 バイト長欄・座標を極端値（0xFFFF_FFFF / 0x7FFF_FFFF / 0）へ書き換え
                if mutated.len() >= 30 {
                    let off = 14 + (rng.next_u32() as usize % (mutated.len() - 18));
                    let v = match case_idx % 3 {
                        0 => 0xFFFF_FFFFu32,
                        1 => 0x7FFF_FFFFu32,
                        _ => 0u32,
                    };
                    mutated[off..off + 4].copy_from_slice(&v.to_be_bytes());
                }
            }
            3 => {
                // 任意位置で切り詰め
                let cut = (rng.next_u32() as usize) % mutated.len();
                mutated.truncate(cut);
            }
            4 => {
                // PSB バージョン化 + ランダム変異
                if mutated.len() >= 6 {
                    mutated[4..6].copy_from_slice(&2u16.to_be_bytes());
                    let idx = 6 + (rng.next_u32() as usize % (mutated.len() - 6));
                    mutated[idx] ^= 0x5A;
                }
            }
            _ => {
                // 末尾にゴミ追記 + 途中 1 バイト変異
                let idx = (rng.next_u32() as usize) % mutated.len();
                mutated[idx] = mutated[idx].wrapping_add(13);
                for _ in 0..8 {
                    mutated.push(rng.next_u32() as u8);
                }
            }
        }
        cases.push(mutated);
    }
    assert!(
        cases.len() >= 256,
        "異常 PSD テスト件数は 256 件以上（実際: {}）",
        cases.len()
    );

    for bytes in &cases {
        let _ = psd::inspect_layers(&mut Cursor::new(bytes), &limits);
        let _ = codecs.shape(&mut Cursor::new(bytes), "psd", &opt0, &limits);
        let _ = codecs.decode(&mut Cursor::new(bytes), "psd", &opt0, &limits, &NoMonitor);
        let _ = codecs.decode(
            &mut Cursor::new(bytes),
            "psd",
            &opt_mask,
            &limits,
            &NoMonitor,
        );
    }
}

#[test]
fn e74_7_multi_primary_remove_unused_inputs_and_recipe_from_doc() {
    let engine = Engine::new().unwrap();

    // 3 つの Primary スロット（InputId 0, 1, 2）を持つ文書
    let mk_slot = |id: u16| InputSlot {
        id: InputId(id),
        role: InputRole::Primary,
        decode: DecodeOptions {
            layer: Some(LayerDecode {
                index: u32::from(id),
                channel: LayerChannel::Color,
            }),
        },
    };
    let blank_p = serde_json::to_value(BlankParams {
        width: 8,
        height: 8,
        format: PixelFormat::Rgba8,
        color: [0, 0, 0, 0],
    })
    .unwrap();
    let blend_p = serde_json::to_value(BlendParams {
        mode: LayerBlendMode::Normal,
        opacity: 1.0,
        offset: IPoint { x: 0, y: 0 },
        composite: LayerComposite::Over,
    })
    .unwrap();
    let g = Graph {
        schema: SCHEMA,
        rules: RULES,
        inputs: vec![mk_slot(0), mk_slot(1), mk_slot(2)],
        nodes: vec![
            Node {
                id: NodeId(1),
                op: "image.blank".into(),
                v: 1,
                params: blank_p.clone(),
                inputs: vec![],
                seed: 1,
                enabled: true,
                meta: None,
            },
            Node {
                id: NodeId(2),
                op: "layer.blend".into(),
                v: 2,
                params: blend_p.clone(),
                inputs: vec![
                    PortRef::Node { id: NodeId(1) },
                    PortRef::Input { id: InputId(0) },
                ],
                seed: 2,
                enabled: true,
                meta: None,
            },
            Node {
                id: NodeId(3),
                op: "layer.blend".into(),
                v: 2,
                params: blend_p.clone(),
                inputs: vec![
                    PortRef::Node { id: NodeId(2) },
                    PortRef::Input { id: InputId(1) },
                ],
                seed: 3,
                enabled: true,
                meta: None,
            },
        ],
        outputs: vec![OutputSpec {
            id: OutputId(0),
            from: PortRef::Node { id: NodeId(3) },
            format: FormatChoice::Keep,
            quantize: None,
            expand: Expand::One,
        }],
        next_id: 4,
        working_color_space: None,
    };

    // 1. Recipe::from_doc は複数 Primary 到達文書を明確に拒否
    assert!(Recipe::from_doc("多層".into(), "".into(), &g, &|_| true, false, vec![]).is_err());

    // 2. Edit::RemoveUnusedInputs で未参照の InputId(2) だけが剪定される
    let mut s = EditSession::open(&engine, &g, Digest([0; 32]), HistoryLimits::default()).unwrap();
    s.commit(&engine, Edit::RemoveUnusedInputs {}, CommitMode::Step)
        .unwrap();
    let ids: Vec<InputId> = s.current().inputs().iter().map(|i| i.id).collect();
    assert_eq!(ids, vec![InputId(0), InputId(1)]);

    // 3. レイヤー 0（NodeId(2)）を消して RemoveUnusedInputs → InputId(0) が剪定され InputId(1) のみ残る
    s.commit(
        &engine,
        Edit::RemoveSubgraph {
            node: NodeId(2),
            replacement: Some(PortRef::Node { id: NodeId(1) }),
        },
        CommitMode::Step,
    )
    .unwrap();
    s.commit(&engine, Edit::RemoveUnusedInputs {}, CommitMode::Step)
        .unwrap();
    let ids2: Vec<InputId> = s.current().inputs().iter().map(|i| i.id).collect();
    assert_eq!(ids2, vec![InputId(1)]);

    // 単一 Primary でも decode.layer.is_some() は Recipe::from_doc が拒否
    assert!(
        Recipe::from_doc(
            "単層指定".into(),
            "".into(),
            &s.current().to_graph(),
            &|_| true,
            false,
            vec![],
        )
        .is_err()
    );

    // 4. 全元レイヤー（NodeId(3)）も消して RemoveUnusedInputs → Primary が 0 にならず先頭 1 件が保護される！
    s.commit(
        &engine,
        Edit::RemoveSubgraph {
            node: NodeId(3),
            replacement: Some(PortRef::Node { id: NodeId(1) }),
        },
        CommitMode::Step,
    )
    .unwrap();
    s.commit(&engine, Edit::RemoveUnusedInputs {}, CommitMode::Step)
        .unwrap();
    let ids3: Vec<InputId> = s.current().inputs().iter().map(|i| i.id).collect();
    assert_eq!(
        ids3,
        vec![InputId(1)],
        "Primary が全未参照でも最低 1 件は保護"
    );

    // 0 参照 Primary（image.blank のみ）文書は Recipe::from_doc で既定 InputId(0) へ正規化されて成功
    let r_blank = Recipe::from_doc(
        "白紙".into(),
        "".into(),
        &s.current().to_graph(),
        &|_| true,
        false,
        vec![],
    )
    .unwrap();
    assert_eq!(r_blank.graph.inputs.len(), 1);
    assert_eq!(r_blank.graph.inputs[0].id, InputId(0));
    assert_eq!(r_blank.graph.inputs[0].decode, DecodeOptions::default());

    // 5. Undo で InputId(0) が復活し、さらにもう 1 手戻すと初期の InputId(0, 1, 2) に戻る
    s.undo().unwrap();
    s.undo().unwrap();
    s.undo().unwrap();
    let ids_back: Vec<InputId> = s.current().inputs().iter().map(|i| i.id).collect();
    assert_eq!(ids_back, vec![InputId(0), InputId(1)]);
    s.undo().unwrap();
    let ids_init: Vec<InputId> = s.current().inputs().iter().map(|i| i.id).collect();
    assert_eq!(ids_init, vec![InputId(0), InputId(1), InputId(2)]);

    // 6. 未使用 InputId(0)（layer 指定）を剪定後、到達可能な単一既定 Primary が InputId(1) なら InputId(0) へ正規化してレシピ化成功
    let g_norm = Graph {
        schema: SCHEMA,
        rules: RULES,
        inputs: vec![
            mk_slot(0),
            InputSlot {
                id: InputId(1),
                role: InputRole::Primary,
                decode: DecodeOptions::default(),
            },
        ],
        nodes: vec![Node {
            id: NodeId(1),
            op: "image.flip".into(),
            v: 1,
            params: json!({ "axis": "horizontal" }),
            inputs: vec![PortRef::Input { id: InputId(1) }],
            seed: 1,
            enabled: true,
            meta: None,
        }],
        outputs: vec![OutputSpec {
            id: OutputId(0),
            from: PortRef::Node { id: NodeId(1) },
            format: FormatChoice::Keep,
            quantize: None,
            expand: Expand::One,
        }],
        next_id: 2,
        working_color_space: None,
    };
    let r_norm = Recipe::from_doc(
        "正規化".into(),
        "".into(),
        &g_norm,
        &|_| true,
        false,
        vec![],
    )
    .unwrap();
    assert_eq!(r_norm.graph.inputs.len(), 1);
    assert_eq!(r_norm.graph.inputs[0].id, InputId(0));
    assert_eq!(
        r_norm.graph.nodes[0].inputs,
        vec![PortRef::Input { id: InputId(0) }]
    );
}

type RawPsdLayerRec = ((i32, i32, i32, i32), Vec<(i16, Vec<u8>)>, u8, Vec<u8>);

/// 最小 PSD レイヤーレコードを手組みするヘルパ（36B マスク・不正 `luni`・`lsct` エッジケース検証用）。
fn build_raw_extra_psd(w: u32, h: u32, layer_records: &[RawPsdLayerRec]) -> Vec<u8> {
    let mut out = Vec::new();
    out.extend_from_slice(b"8BPS");
    out.extend_from_slice(&1u16.to_be_bytes());
    out.extend_from_slice(&[0u8; 6]);
    out.extend_from_slice(&4u16.to_be_bytes());
    out.extend_from_slice(&h.to_be_bytes());
    out.extend_from_slice(&w.to_be_bytes());
    out.extend_from_slice(&8u16.to_be_bytes());
    out.extend_from_slice(&3u16.to_be_bytes());
    out.extend_from_slice(&0u32.to_be_bytes()); // Color Mode
    out.extend_from_slice(&0u32.to_be_bytes()); // Image Resources

    let mut table = Vec::new();
    table.extend_from_slice(&(-(layer_records.len() as i16)).to_be_bytes());
    let mut all_ch = Vec::new();
    for ((top, left, bottom, right), chs, clipping, extra) in layer_records {
        table.extend_from_slice(&top.to_be_bytes());
        table.extend_from_slice(&left.to_be_bytes());
        table.extend_from_slice(&bottom.to_be_bytes());
        table.extend_from_slice(&right.to_be_bytes());
        table.extend_from_slice(&(chs.len() as u16).to_be_bytes());
        for (cid, data) in chs {
            table.extend_from_slice(&cid.to_be_bytes());
            table.extend_from_slice(&(data.len() as u32).to_be_bytes());
            all_ch.push(data.clone());
        }
        table.extend_from_slice(b"8BIM");
        table.extend_from_slice(b"norm");
        table.push(255); // opacity
        table.push(*clipping);
        table.push(0); // flags
        table.push(0); // filler
        table.extend_from_slice(&(extra.len() as u32).to_be_bytes());
        table.extend_from_slice(extra);
    }
    for d in all_ch {
        table.extend_from_slice(&d);
    }
    if !table.len().is_multiple_of(2) {
        table.push(0);
    }
    let mut lm = Vec::new();
    lm.extend_from_slice(&(table.len() as u32).to_be_bytes());
    lm.extend_from_slice(&table);
    lm.extend_from_slice(&0u32.to_be_bytes());
    out.extend_from_slice(&(lm.len() as u32).to_be_bytes());
    out.extend_from_slice(&lm);

    // 平坦 Image Data（Raw 4ch）
    out.extend_from_slice(&0u16.to_be_bytes());
    out.extend(std::iter::repeat_n(0u8, (w as usize) * (h as usize) * 4));
    out
}

#[test]
fn e74_8_psd_mask36_lsct_luni_aseprite_edges_and_spine_space_chain() {
    let codecs = CodecSet::pinned();
    let limits = Limits::default();

    // 1. M1：36 バイト以上 Layer Mask Data（-2 + -3 共存 + オフセット 36 の density/feather）
    let mut mask36 = Vec::new();
    // 0..16: (-2) rect = (top=1, left=2, bottom=5, right=6) -> 4x4
    mask36.extend_from_slice(&1i32.to_be_bytes());
    mask36.extend_from_slice(&2i32.to_be_bytes());
    mask36.extend_from_slice(&5i32.to_be_bytes());
    mask36.extend_from_slice(&6i32.to_be_bytes());
    mask36.push(0); // default_color
    mask36.push(0x10); // flags: has mask parameters
    // 18..36: real_flags + real_bg + real_rect = (0, 0, 8, 8)
    mask36.push(0);
    mask36.push(255);
    mask36.extend_from_slice(&0i32.to_be_bytes());
    mask36.extend_from_slice(&0i32.to_be_bytes());
    mask36.extend_from_slice(&8i32.to_be_bytes());
    mask36.extend_from_slice(&8i32.to_be_bytes());
    // 36..: param_flags = 0x01 | 0x02 (user density + user feather)
    mask36.push(0x03);
    mask36.push(128); // density < 255
    mask36.extend_from_slice(&4.5f64.to_be_bytes()); // feather > 0

    let mut extra36 = Vec::new();
    extra36.extend_from_slice(&(mask36.len() as u32).to_be_bytes());
    extra36.extend_from_slice(&mask36);
    extra36.extend_from_slice(&0u32.to_be_bytes()); // blending ranges
    extra36.extend_from_slice(&[0u8; 4]); // Pascal empty name
    // luni：孤立サロゲート 0xD800 + "画像" + 末尾 NUL パディング 0x0000（さらに奇数バイト長ブロック）
    let mut luni_odd = Vec::new();
    luni_odd.extend_from_slice(&3u32.to_be_bytes());
    luni_odd.extend_from_slice(&0xD800u16.to_be_bytes()); // 孤立サロゲート
    luni_odd.extend_from_slice(&('絵' as u16).to_be_bytes());
    luni_odd.extend_from_slice(&0x0000u16.to_be_bytes()); // 末尾 NUL
    luni_odd.push(0xAB); // 奇数バイト長（11B）
    push_addl(&mut extra36, b"luni", &luni_odd, false);

    let raw4x4 = |v: u8| {
        let mut d = Vec::with_capacity(2 + 16);
        d.extend_from_slice(&0u16.to_be_bytes());
        d.extend(std::iter::repeat_n(v, 16));
        d
    };
    let raw8x8 = |v: u8| {
        let mut d = Vec::with_capacity(2 + 64);
        d.extend_from_slice(&0u16.to_be_bytes());
        d.extend(std::iter::repeat_n(v, 64));
        d
    };
    let psd36 = build_raw_extra_psd(
        8,
        8,
        &[(
            (0, 0, 8, 8),
            vec![
                (0, raw8x8(200)),
                (1, raw8x8(100)),
                (2, raw8x8(50)),
                (-1, raw8x8(255)),
                (-2, raw4x4(210)),
                (-3, raw8x8(255)),
            ],
            0,
            extra36,
        )],
    );
    let doc36 = psd::inspect_layers(&mut Cursor::new(&psd36), &limits)
        .unwrap()
        .expect("36B マスク PSD が展開される");
    assert!(
        doc36
            .warnings
            .iter()
            .any(|w| w.kind == PsdUnsupportedKind::VectorMask),
        "Real User Mask -3 の VectorMask 警告が出ること: {:?}",
        doc36.warnings
    );
    assert!(
        doc36
            .warnings
            .iter()
            .any(|w| w.message.contains("濃度（Density）")),
        "オフセット 36 の density 警告が出ること: {:?}",
        doc36.warnings
    );
    assert!(
        doc36
            .warnings
            .iter()
            .any(|w| w.message.contains("ぼかし（Feather）")),
        "オフセット 36 の feather 警告が出ること: {:?}",
        doc36.warnings
    );
    let PsdTreeNode::Layer(ref l0) = doc36.nodes[0] else {
        panic!("expected layer");
    };
    assert!(
        l0.name.contains('絵') && !l0.name.contains('\0'),
        "孤立サロゲート・末尾 NUL・奇数長 luni が安全に無害化されること: {:?}",
        l0.name
    );
    let (m_val, _) = codecs
        .decode(
            &mut Cursor::new(&psd36),
            "psd",
            &DecodeOptions {
                layer: Some(LayerDecode {
                    index: 0,
                    channel: LayerChannel::Mask,
                }),
            },
            &limits,
            &NoMonitor,
        )
        .unwrap();
    let Value::Image(m_img) = m_val else {
        panic!("expected mask image");
    };
    assert_eq!(m_img.px.pixel(2, 1).unwrap(), &[210]);
    assert_eq!(m_img.px.pixel(0, 0).unwrap(), &[0]);

    // 不正 real_rect（real_bottom < real_top）の -3 共存 36B マスクは安全拒否される
    let mut bad_mask36 = mask36.clone();
    bad_mask36[20..24].copy_from_slice(&10i32.to_be_bytes()); // real_top = 10
    bad_mask36[28..32].copy_from_slice(&2i32.to_be_bytes()); // real_bottom = 2 < 10
    let mut bad_extra = Vec::new();
    bad_extra.extend_from_slice(&(bad_mask36.len() as u32).to_be_bytes());
    bad_extra.extend_from_slice(&bad_mask36);
    bad_extra.extend_from_slice(&0u32.to_be_bytes());
    bad_extra.extend_from_slice(&[0u8; 4]);
    let bad_psd36 = build_raw_extra_psd(
        8,
        8,
        &[(
            (0, 0, 4, 4),
            vec![
                (0, raw4x4(1)),
                (1, raw4x4(1)),
                (2, raw4x4(1)),
                (-1, raw4x4(255)),
                (-2, raw4x4(128)),
                (-3, raw4x4(255)),
            ],
            0,
            bad_extra,
        )],
    );
    assert!(
        psd::inspect_layers(&mut Cursor::new(&bad_psd36), &limits).is_err(),
        "-3 共存の不正な real_rect は安全に拒否される"
    );

    // R2-M4：-3 チャンネルなし＋flags=0x10＋params=0x0F（全 4 パラメータ、38B >= 36B）は
    // real_rect ではなくオフセット 18 からの mask_parameters として正常デコードされ、全 4 警告を返す
    let mut mask38_no_real = Vec::new();
    mask38_no_real.extend_from_slice(&1i32.to_be_bytes()); // top
    mask38_no_real.extend_from_slice(&2i32.to_be_bytes()); // left
    mask38_no_real.extend_from_slice(&5i32.to_be_bytes()); // bottom
    mask38_no_real.extend_from_slice(&6i32.to_be_bytes()); // right
    mask38_no_real.push(0); // default_color
    mask38_no_real.push(0x10); // flags: has mask parameters
    mask38_no_real.push(0x0F); // user density + user feather + vector density + vector feather
    mask38_no_real.push(128); // user density < 255
    mask38_no_real.extend_from_slice(&2.5f64.to_be_bytes()); // user feather > 0
    mask38_no_real.push(200); // vector density < 255
    mask38_no_real.extend_from_slice(&3.5f64.to_be_bytes()); // vector feather > 0
    mask38_no_real.push(0); // 1B padding -> 38B >= 36B
    assert_eq!(mask38_no_real.len(), 38);

    let mut extra38 = Vec::new();
    extra38.extend_from_slice(&(mask38_no_real.len() as u32).to_be_bytes());
    extra38.extend_from_slice(&mask38_no_real);
    extra38.extend_from_slice(&0u32.to_be_bytes());
    extra38.extend_from_slice(&[0u8; 4]);
    let psd38_no_real = build_raw_extra_psd(
        8,
        8,
        &[(
            (0, 0, 8, 8),
            vec![
                (0, raw8x8(100)),
                (1, raw8x8(150)),
                (2, raw8x8(200)),
                (-1, raw8x8(255)),
                (-2, raw4x4(180)),
            ],
            0,
            extra38,
        )],
    );
    let doc38 = psd::inspect_layers(&mut Cursor::new(&psd38_no_real), &limits)
        .unwrap()
        .expect("-3 なし 38B パラメータ付き PSD が正常展開される");
    for needle in [
        "レイヤーマスクの濃度（Density）",
        "レイヤーマスクのぼかし（Feather）",
        "ベクタマスクの濃度（Density）",
        "ベクタマスクのぼかし（Feather）",
    ] {
        assert!(
            doc38.warnings.iter().any(|w| w.message.contains(needle)),
            "警告 '{needle}' が含まれること: {:?}",
            doc38.warnings
        );
    }
    let (m38_val, _) = codecs
        .decode(
            &mut Cursor::new(&psd38_no_real),
            "psd",
            &DecodeOptions {
                layer: Some(LayerDecode {
                    index: 0,
                    channel: LayerChannel::Mask,
                }),
            },
            &limits,
            &NoMonitor,
        )
        .unwrap();
    let Value::Image(m38_img) = m38_val else {
        panic!("expected mask image");
    };
    assert_eq!(m38_img.px.pixel(2, 1).unwrap(), &[180]);

    // 2. m3：`lsct` 閉じタグ過剰（アンダーフロー）・未閉鎖終端・グループ境界跨ぎ clipping == 1
    let mut g_clip = TestPsdLayer::rgba8("境界跨ぎ子", 0, 0, 4, 4, 0, |_, _| [1, 2, 3, 255]);
    g_clip.clipping = 1;
    let psd_lsct_edge = PsdBuilder {
        psb: false,
        w: 8,
        h: 8,
        depth: 8,
        mode: 3,
        use_lr16: false,
        icc: None,
        dpi: None,
        exif: None,
        layers: vec![
            // 未閉鎖の開始グループ相当（直前に閉じがない孤立 start）
            TestPsdLayer::group_start("未閉鎖フォルダ", *b"norm", 255, false),
            g_clip,
            // 過剰な閉じタグ（アンダーフロー）
            TestPsdLayer::group_end(false),
            TestPsdLayer::group_end(false),
        ],
    }
    .build();
    let doc_edge = psd::inspect_layers(&mut Cursor::new(&psd_lsct_edge), &limits)
        .unwrap()
        .expect("異常 lsct でもパニックせずツリーを返す");
    assert!(!doc_edge.nodes.is_empty());

    // 3. m3 (Aseprite)：Indexed8 + Background レイヤー（透明色 index=0 を不透明赤で保持）＋ z_index ＋ 非表示親グループ
    let pal = vec![
        [255, 0, 0, 255], // index 0（透明色指定だが Background 層は不透明！）
        [0, 255, 0, 255], // index 1
        [0, 0, 255, 255], // index 2
    ];
    let ase_bg_z = build_aseprite(
        4,
        4,
        8, // Indexed8
        1, // layer_opacity valid
        0, // transparent_index = 0
        &[vec![
            ase_palette_chunk(&pal),
            // 背景レイヤー（flags: visible=1 | editable=2 | background=8）
            ase_layer_chunk(1 | 2 | 8, 0, 0, 0, 255, "背景BG"),
            // z_index 入れ替えテスト用 2 層（層 1 に z=+1 を付けて層 2 より前面へ）
            ase_layer_chunk(1 | 2, 0, 0, 0, 255, "下だが前面"),
            ase_layer_chunk(1 | 2, 0, 0, 0, 255, "上だが背面"),
            // 非表示親グループ（flags=2: visible=0）とその子（visible=1）
            ase_layer_chunk(2, 1, 0, 0, 255, "非表示グループ"),
            ase_layer_chunk(1 | 2, 0, 1, 0, 255, "グループ子"),
            ase_cel_chunk(0, (0, 0), 255, 0, (4, 4), &[0u8; 16]), // 全面 index 0
            ase_cel_chunk(1, (0, 0), 255, 1, (2, 2), &[1, 1, 1, 1]), // z=+1 → index 1（緑）が前面
            ase_cel_chunk(2, (0, 0), 255, 0, (2, 2), &[2, 2, 2, 2]), // z=0  → index 2（青）
            ase_cel_chunk(4, (2, 2), 255, 0, (2, 2), &[2, 2, 2, 2]),
        ]],
    );
    let (flat_bg, _) = codecs
        .decode(
            &mut Cursor::new(&ase_bg_z),
            "aseprite",
            &DecodeOptions::default(),
            &limits,
            &NoMonitor,
        )
        .unwrap();
    let doc_bg = aseprite::inspect_layers(&mut Cursor::new(&ase_bg_z), &limits)
        .unwrap()
        .expect("1 コマ Indexed8+BG Aseprite が展開される");
    // 背景レイヤーの index 0 は不透明赤 [255, 0, 0, 255]
    let (bg_val, _) = codecs
        .decode(
            &mut Cursor::new(&ase_bg_z),
            "aseprite",
            &DecodeOptions {
                layer: Some(LayerDecode {
                    index: 0,
                    channel: LayerChannel::Color,
                }),
            },
            &limits,
            &NoMonitor,
        )
        .unwrap();
    let Value::Image(bg_img) = bg_val else {
        panic!("expected image");
    };
    assert_eq!(bg_img.px.pixel(0, 0).unwrap(), &[255, 0, 0, 255]);
    // z_index=+1 の「下だが前面」(index 1) が「上だが背面」(index 2) より後ろ（上側）に並んでいる
    let top_order: Vec<u32> = doc_bg
        .nodes
        .iter()
        .map(|n| match n {
            AsepriteTreeNode::Layer(l) => l.index,
            AsepriteTreeNode::Group(g) => g.index,
        })
        .collect();
    assert_eq!(
        top_order,
        vec![0, 2, 1, 3],
        "z_index で層 1 が層 2 より前面へ並ぶ"
    );
    // 非表示親グループは visible == false
    let AsepriteTreeNode::Group(ref hidden_g) = doc_bg.nodes[3] else {
        panic!("expected group");
    };
    assert!(!hidden_g.visible);
    // 平坦合成でも (0, 0) は緑 [0, 255, 0, 255]、(3, 3) は不透明赤 [255, 0, 0, 255]
    let Value::Image(flat_bg_img) = flat_bg else {
        panic!("expected flat image");
    };
    let flat_px = |x: u32, y: u32| -> [u8; 4] {
        if flat_bg_img.px.format() == PixelFormat::Indexed8 {
            let idx = flat_bg_img.px.pixel(x, y).unwrap()[0] as usize;
            flat_bg_img.px.palette().unwrap().colors[idx]
        } else {
            let p = flat_bg_img.px.pixel(x, y).unwrap();
            [p[0], p[1], p[2], p[3]]
        }
    };
    assert_eq!(flat_px(0, 0), [0, 255, 0, 255]);
    assert_eq!(flat_px(3, 3), [255, 0, 0, 255]);

    // 4. M2：Aseprite 非圧縮セル（ct == 0）のチャンク境界切り詰め（data.1 < raw_bytes）を拒否
    let mut raw_cel_body = Vec::new();
    raw_cel_body.extend_from_slice(&0u16.to_le_bytes()); // layer 0
    raw_cel_body.extend_from_slice(&0i16.to_le_bytes()); // x
    raw_cel_body.extend_from_slice(&0i16.to_le_bytes()); // y
    raw_cel_body.push(255); // opacity
    raw_cel_body.extend_from_slice(&0u16.to_le_bytes()); // ct = 0 (raw image)
    raw_cel_body.extend_from_slice(&0i16.to_le_bytes()); // z
    raw_cel_body.extend_from_slice(&[0u8; 5]); // reserved
    raw_cel_body.extend_from_slice(&4u16.to_le_bytes()); // w = 4
    raw_cel_body.extend_from_slice(&4u16.to_le_bytes()); // h = 4 (needs 64B)
    raw_cel_body.extend_from_slice(&[1u8; 10]); // チャンク長不足（10B < 64B）
    // 後続チャンクに 200B のゴミを置き、チャンク境界チェックがなければ file.get() が通ってしまう罠を作る
    let trailing_pad = AseChunk {
        kind: 0x2020,
        body: vec![0xAA; 200],
    };
    let ase_trunc = build_aseprite(
        4,
        4,
        32,
        1,
        0,
        &[vec![
            ase_layer_chunk(1 | 2, 0, 0, 0, 255, "L0"),
            AseChunk {
                kind: 0x2005,
                body: raw_cel_body,
            },
            trailing_pad,
        ]],
    );
    assert!(
        codecs
            .decode(
                &mut Cursor::new(&ase_trunc),
                "aseprite",
                &DecodeOptions {
                    layer: Some(LayerDecode {
                        index: 0,
                        channel: LayerChannel::Color,
                    }),
                },
                &limits,
                &NoMonitor,
            )
            .is_err(),
        "非圧縮セルのチャンク境界越え読みは単層デコードで拒否される"
    );
    assert!(
        codecs
            .decode(
                &mut Cursor::new(&ase_trunc),
                "aseprite",
                &DecodeOptions::default(),
                &limits,
                &NoMonitor,
            )
            .is_err(),
        "非圧縮セルのチャンク境界越え読みは平坦デコードでも拒否される"
    );

    // 5. M3 & C1：AsepriteCodec::shape_work_bytes と Plan::spine_space_chain vs Plan::space_chain
    assert_eq!(AsepriteCodec.shape_work_bytes("aseprite", 123_456), 123_456);
    let engine = Engine::new().unwrap();
    let g_spine = Graph {
        schema: SCHEMA,
        rules: RULES,
        inputs: vec![InputSlot {
            id: InputId(0),
            role: InputRole::Primary,
            decode: DecodeOptions::default(),
        }],
        nodes: vec![
            Node {
                id: NodeId(1),
                op: "image.blank".into(),
                v: 1,
                params: serde_json::to_value(BlankParams {
                    width: 16,
                    height: 12,
                    format: PixelFormat::Rgba8,
                    color: [0, 0, 0, 0],
                })
                .unwrap(),
                inputs: vec![],
                seed: 1,
                enabled: true,
                meta: None,
            },
            Node {
                id: NodeId(2),
                op: "image.crop".into(),
                v: 1,
                params: json!({ "rect": { "x": 2, "y": 1, "w": 8, "h": 6 } }),
                inputs: vec![PortRef::Node { id: NodeId(1) }],
                seed: 2,
                enabled: true,
                meta: None,
            },
        ],
        outputs: vec![OutputSpec {
            id: OutputId(0),
            from: PortRef::Node { id: NodeId(2) },
            format: FormatChoice::Keep,
            quantize: None,
            expand: Expand::One,
        }],
        next_id: 3,
        working_color_space: None,
    };
    let plan = engine
        .compile(
            &g_spine,
            &BTreeMap::from([(
                InputId(0),
                Shape::Image {
                    w: kura_engine::Dim::Exact(16),
                    h: kura_engine::Dim::Exact(12),
                    fmt: PixelFormat::Rgba8,
                },
            )]),
        )
        .unwrap();
    assert!(
        plan.space_chain(OutputId(0)).is_none(),
        "既存 space_chain は 0 入力根で None の契約を保つ"
    );
    let spine = plan
        .spine_space_chain(OutputId(0))
        .expect("spine_space_chain は 0 入力 image.blank 起点のメインチェーン連鎖を返す");
    assert_eq!(spine.len(), 1);
    assert_eq!(spine[0].node, NodeId(2));
}
