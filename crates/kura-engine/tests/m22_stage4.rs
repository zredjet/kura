//! M22 段 4（E75）：純 Rust レイヤー付き PSD 書き出しエンコーダ `psd-kura-enc/1` の受け入れテスト
//! （docs/editing.md §22.5・§17 E75）。

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::collections::BTreeMap;
use std::io::Cursor;
use std::sync::Arc;

use kura_engine::codec::CodecSet;
use kura_engine::codec::psd::{self, PsdTreeNode};
use kura_engine::codec::psd_write::{
    ENC_ID, MAX_PSD_DIM, PsdCanvasSpec, PsdEncoder, PsdLayerMeta, PsdWriteGroup, PsdWriteLayer,
    PsdWriteMask, PsdWriteNode, PsdWriteSpec, encode_psd_bytes, mode_to_psd_blend_key,
};
use kura_engine::doc::{
    DecodeOptions, Expand, Graph, InputId, InputRole, InputSlot, LayerChannel, LayerDecode, Node,
    NodeId, OutputId, OutputSpec, PortRef, RULES, SCHEMA,
};
use kura_engine::geom::IPoint;
use kura_engine::imaging::color::{ColorSpace, standard_icc};
use kura_engine::monitor::CancelFlag;
use kura_engine::ops::image::blank::BlankParams;
use kura_engine::ops::layer::blend::{BlendParams, LayerBlendMode, LayerComposite};
use kura_engine::render::{Engine, InputValue};
use kura_engine::value::{Image, ImageMeta, PixelFormat, Raster, RasterBuilder, Value};
use kura_engine::{Digest, EngineError, Limits, NoMonitor, Shape};

/// 最小限の正常な TIFF/EXIF ペイロード（Orientation = 1）。
fn sample_exif_tiff() -> Vec<u8> {
    let mut b = Vec::new();
    b.extend_from_slice(b"MM"); // big-endian TIFF
    b.extend_from_slice(&42u16.to_be_bytes());
    b.extend_from_slice(&8u32.to_be_bytes()); // IFD0 offset
    b.extend_from_slice(&1u16.to_be_bytes()); // 1 entry
    b.extend_from_slice(&0x0112u16.to_be_bytes()); // Orientation
    b.extend_from_slice(&3u16.to_be_bytes()); // SHORT
    b.extend_from_slice(&1u32.to_be_bytes()); // count = 1
    b.extend_from_slice(&1u16.to_be_bytes()); // value = 1
    b.extend_from_slice(&0u16.to_be_bytes()); // pad
    b.extend_from_slice(&0u32.to_be_bytes()); // next IFD = 0
    b
}

/// 8bit RGBA ラスタを矩形塗り＋透明余白つきで作る。
fn make_rgba8_patch(w: u32, h: u32, rx: u32, ry: u32, rw: u32, rh: u32, px: [u8; 4]) -> Raster {
    let mut b = RasterBuilder::new(w, h, PixelFormat::Rgba8, None).unwrap();
    let mut row = vec![0u8; w as usize * 4];
    for y in 0..h {
        row.fill(0);
        if y >= ry && y < ry + rh {
            for x in rx..(rx + rw).min(w) {
                let off = x as usize * 4;
                row[off] = px[0].wrapping_add((x * 7) as u8);
                row[off + 1] = px[1].wrapping_add((y * 11) as u8);
                row[off + 2] = px[2];
                row[off + 3] = px[3];
            }
        }
        b.push_row(&row).unwrap();
    }
    b.finish().unwrap()
}

/// 16bit RGBA ラスタを矩形塗り＋透明余白つきで作る。
fn make_rgba16_patch(w: u32, h: u32, rx: u32, ry: u32, rw: u32, rh: u32, px: [u16; 4]) -> Raster {
    let mut b = RasterBuilder::new(w, h, PixelFormat::Rgba16, None).unwrap();
    let mut row = vec![0u8; w as usize * 8];
    for y in 0..h {
        row.fill(0);
        if y >= ry && y < ry + rh {
            for x in rx..(rx + rw).min(w) {
                let off = x as usize * 8;
                let vals = [
                    px[0].wrapping_add((x as u16) * 257),
                    px[1].wrapping_add((y as u16) * 513),
                    px[2],
                    px[3],
                ];
                for (c, v) in vals.into_iter().enumerate() {
                    row[off + c * 2..off + c * 2 + 2].copy_from_slice(&v.to_le_bytes());
                }
            }
        }
        b.push_row(&row).unwrap();
    }
    b.finish().unwrap()
}

/// 8bit マスク（外周 `bg`・内側矩形 `fg`）を作る。
#[allow(clippy::too_many_arguments)]
fn make_mask8(w: u32, h: u32, rx: u32, ry: u32, rw: u32, rh: u32, bg: u8, fg: u8) -> Raster {
    let mut b = RasterBuilder::new(w, h, PixelFormat::Gray8, None).unwrap();
    let mut row = vec![bg; w as usize];
    for y in 0..h {
        row.fill(bg);
        if y >= ry && y < ry + rh {
            for x in rx..(rx + rw).min(w) {
                row[x as usize] = fg;
            }
        }
        b.push_row(&row).unwrap();
    }
    b.finish().unwrap()
}

/// 16bit マスク（外周 `bg`・内側矩形 `fg`）を作る。
#[allow(clippy::too_many_arguments)]
fn make_mask16(w: u32, h: u32, rx: u32, ry: u32, rw: u32, rh: u32, bg: u16, fg: u16) -> Raster {
    let mut b = RasterBuilder::new(w, h, PixelFormat::Gray16, None).unwrap();
    let mut row = vec![0u8; w as usize * 2];
    for y in 0..h {
        for x in 0..w {
            let v = if y >= ry && y < ry + rh && x >= rx && x < rx + rw {
                fg
            } else {
                bg
            };
            row[x as usize * 2..x as usize * 2 + 2].copy_from_slice(&v.to_le_bytes());
        }
        b.push_row(&row).unwrap();
    }
    b.finish().unwrap()
}

/// `PsdWriteNode` ツリーをそのまま Kura の `Engine` グラフへ組んで正解の合成済み `Image` を描く。
fn render_write_tree(
    w: u32,
    h: u32,
    blank_fmt: PixelFormat,
    nodes: &[PsdWriteNode],
    meta: ImageMeta,
) -> Image {
    let engine = Engine::new().unwrap();
    let mut g_nodes: Vec<Node> = Vec::new();
    let mut g_inputs: Vec<InputSlot> = Vec::new();
    let mut values: BTreeMap<InputId, InputValue> = BTreeMap::new();
    let mut shapes: BTreeMap<InputId, Shape> = BTreeMap::new();
    let mut next_id = 1u32;

    let mut add_input = |r: Raster| -> PortRef {
        let id = InputId(g_inputs.len() as u16);
        let val = Value::Image(Arc::new(Image {
            px: r,
            meta: ImageMeta::default(),
        }));
        shapes.insert(id, val.shape());
        values.insert(
            id,
            InputValue {
                value: val,
                source: Digest([id.0 as u8; 32]),
            },
        );
        g_inputs.push(InputSlot {
            id,
            role: InputRole::Primary,
            decode: DecodeOptions::default(),
        });
        PortRef::Input { id }
    };

    let mut push_blank = |g_nodes: &mut Vec<Node>, next_id: &mut u32| -> PortRef {
        let id = NodeId(*next_id);
        *next_id += 1;
        g_nodes.push(Node {
            id,
            op: "image.blank".into(),
            v: 1,
            params: serde_json::to_value(BlankParams {
                width: w,
                height: h,
                format: blank_fmt,
                color: [0, 0, 0, 0],
            })
            .unwrap(),
            inputs: Vec::new(),
            seed: u64::from(id.0),
            enabled: true,
            meta: None,
        });
        PortRef::Node { id }
    };

    let mut push_blend = |g_nodes: &mut Vec<Node>,
                          next_id: &mut u32,
                          base: PortRef,
                          top: PortRef,
                          mask: Option<PortRef>,
                          params: BlendParams,
                          enabled: bool|
     -> PortRef {
        let id = NodeId(*next_id);
        *next_id += 1;
        let mut ins = vec![base, top];
        if let Some(m) = mask {
            ins.push(m);
        }
        g_nodes.push(Node {
            id,
            op: "layer.blend".into(),
            v: 2,
            params: serde_json::to_value(params).unwrap(),
            inputs: ins,
            seed: u64::from(id.0),
            enabled,
            meta: None,
        });
        PortRef::Node { id }
    };

    #[allow(clippy::too_many_arguments, clippy::type_complexity)]
    fn emit_slice(
        slice: &[PsdWriteNode],
        mut cur: PortRef,
        composite: LayerComposite,
        g_nodes: &mut Vec<Node>,
        next_id: &mut u32,
        add_input: &mut dyn FnMut(Raster) -> PortRef,
        push_blank: &mut dyn FnMut(&mut Vec<Node>, &mut u32) -> PortRef,
        push_blend: &mut dyn FnMut(
            &mut Vec<Node>,
            &mut u32,
            PortRef,
            PortRef,
            Option<PortRef>,
            BlendParams,
            bool,
        ) -> PortRef,
    ) -> PortRef {
        let is_clip = |n: &PsdWriteNode| match n {
            PsdWriteNode::Layer(l) => l.clipping,
            PsdWriteNode::Group(g) => g.clipping,
        };
        let is_pass = |n: &PsdWriteNode| {
            matches!(
                n,
                PsdWriteNode::Group(PsdWriteGroup {
                    pass_through: true,
                    ..
                })
            )
        };
        let mask_port = |m: Option<&PsdWriteMask>, add: &mut dyn FnMut(Raster) -> PortRef| {
            m.filter(|m| !m.disabled).map(|m| {
                if !m.invert {
                    add(m.raster.clone())
                } else {
                    // 反転マスク（raw を反転して評価）
                    let r = &m.raster;
                    let fmt = r.format();
                    let inv = Raster::from_tile_fn(
                        r.width(),
                        r.height(),
                        fmt,
                        None,
                        &NoMonitor,
                        |rect, out| {
                            let tx = (rect.x as u32) / 256;
                            let ty = (rect.y as u32) / 256;
                            let src = r.tile(tx, ty);
                            if fmt == PixelFormat::Gray16 {
                                for (d, s) in out
                                    .as_chunks_mut::<2>()
                                    .0
                                    .iter_mut()
                                    .zip(src.as_chunks::<2>().0.iter())
                                {
                                    let v = 65_535u16 - u16::from_le_bytes(*s);
                                    *d = v.to_le_bytes();
                                }
                            } else {
                                for (d, &s) in out.iter_mut().zip(src.iter()) {
                                    *d = 255u8 - s;
                                }
                            }
                            Ok(())
                        },
                    )
                    .unwrap();
                    add(inv)
                }
            })
        };

        let mut i = 0;
        while i < slice.len() {
            let mut clip_end = i + 1;
            if composite == LayerComposite::Over && !is_pass(&slice[i]) {
                while clip_end < slice.len()
                    && is_clip(&slice[clip_end])
                    && !is_pass(&slice[clip_end])
                {
                    clip_end += 1;
                }
            }
            if clip_end > i + 1 {
                let (top_port, l0_off, mode, opacity, visible, m) = match &slice[i] {
                    PsdWriteNode::Layer(l) => {
                        let tp = match &l.raster {
                            Some(r) => add_input(r.clone()),
                            None => push_blank(g_nodes, next_id),
                        };
                        (
                            tp,
                            IPoint {
                                x: i64::from(l.offset.0),
                                y: i64::from(l.offset.1),
                            },
                            l.blend_mode,
                            l.opacity,
                            l.visible,
                            mask_port(l.mask.as_ref(), add_input),
                        )
                    }
                    PsdWriteNode::Group(g) => {
                        let gb = push_blank(g_nodes, next_id);
                        let gt = emit_slice(
                            &g.children,
                            gb,
                            LayerComposite::Over,
                            g_nodes,
                            next_id,
                            add_input,
                            push_blank,
                            push_blend,
                        );
                        (
                            gt,
                            IPoint { x: 0, y: 0 },
                            g.blend_mode,
                            g.opacity,
                            g.visible,
                            mask_port(g.mask.as_ref(), add_input),
                        )
                    }
                };
                let b0 = push_blank(g_nodes, next_id);
                let l0_place = push_blend(
                    g_nodes,
                    next_id,
                    b0,
                    top_port,
                    None,
                    BlendParams {
                        mode: LayerBlendMode::Normal,
                        opacity: 1.0,
                        offset: l0_off,
                        composite: LayerComposite::Over,
                    },
                    true,
                );
                let clip_tail = emit_slice(
                    &slice[i + 1..clip_end],
                    l0_place,
                    LayerComposite::Atop,
                    g_nodes,
                    next_id,
                    add_input,
                    push_blank,
                    push_blend,
                );
                cur = push_blend(
                    g_nodes,
                    next_id,
                    cur,
                    clip_tail,
                    m,
                    BlendParams {
                        mode,
                        opacity: f64::from(opacity) / 255.0,
                        offset: IPoint { x: 0, y: 0 },
                        composite: LayerComposite::Over,
                    },
                    visible,
                );
                i = clip_end;
                continue;
            }

            match &slice[i] {
                PsdWriteNode::Layer(l) => {
                    let tp = match &l.raster {
                        Some(r) => add_input(r.clone()),
                        None => push_blank(g_nodes, next_id),
                    };
                    let m = mask_port(l.mask.as_ref(), add_input);
                    cur = push_blend(
                        g_nodes,
                        next_id,
                        cur,
                        tp,
                        m,
                        BlendParams {
                            mode: l.blend_mode,
                            opacity: f64::from(l.opacity) / 255.0,
                            offset: IPoint {
                                x: i64::from(l.offset.0),
                                y: i64::from(l.offset.1),
                            },
                            composite,
                        },
                        l.visible,
                    );
                }
                PsdWriteNode::Group(g) if g.pass_through => {
                    let gt = emit_slice(
                        &g.children,
                        cur,
                        LayerComposite::Over,
                        g_nodes,
                        next_id,
                        add_input,
                        push_blank,
                        push_blend,
                    );
                    let m = mask_port(g.mask.as_ref(), add_input);
                    cur = push_blend(
                        g_nodes,
                        next_id,
                        cur,
                        gt,
                        m,
                        BlendParams {
                            mode: LayerBlendMode::Normal,
                            opacity: f64::from(g.opacity) / 255.0,
                            offset: IPoint { x: 0, y: 0 },
                            composite: LayerComposite::Mix,
                        },
                        g.visible,
                    );
                }
                PsdWriteNode::Group(g) => {
                    let gb = push_blank(g_nodes, next_id);
                    let gt = emit_slice(
                        &g.children,
                        gb,
                        LayerComposite::Over,
                        g_nodes,
                        next_id,
                        add_input,
                        push_blank,
                        push_blend,
                    );
                    let m = mask_port(g.mask.as_ref(), add_input);
                    cur = push_blend(
                        g_nodes,
                        next_id,
                        cur,
                        gt,
                        m,
                        BlendParams {
                            mode: g.blend_mode,
                            opacity: f64::from(g.opacity) / 255.0,
                            offset: IPoint { x: 0, y: 0 },
                            composite,
                        },
                        g.visible,
                    );
                }
            }
            i += 1;
        }
        cur
    }

    let root = push_blank(&mut g_nodes, &mut next_id);
    let tail = emit_slice(
        nodes,
        root,
        LayerComposite::Over,
        &mut g_nodes,
        &mut next_id,
        &mut add_input,
        &mut push_blank,
        &mut push_blend,
    );

    let mut graph = Graph {
        schema: SCHEMA,
        rules: RULES,
        inputs: g_inputs,
        nodes: g_nodes,
        outputs: vec![OutputSpec {
            id: OutputId(0),
            from: tail,
            format: kura_engine::doc::FormatChoice::Keep,
            quantize: None,
            expand: Expand::default(),
        }],
        next_id,
        working_color_space: None,
    };
    graph.sort_dfs().unwrap();
    let plan = engine.compile(&graph, &shapes).unwrap();
    let res = engine.render(&plan, &values, &NoMonitor).unwrap();
    let Value::Image(img) = res.outputs.into_iter().next().unwrap().value else {
        panic!("expected image");
    };
    Image {
        px: img.px.clone(),
        meta,
    }
}

/// 読み戻した `PsdLayerDocument` から `decode_batch` で全層・マスクを復号して Kura 再合成する。
fn recomposite_from_psd(psd_bytes: &[u8]) -> (psd::PsdLayerDocument, Image) {
    let limits = Limits::default();
    let doc = psd::inspect_layers(&mut Cursor::new(psd_bytes), &limits)
        .unwrap()
        .expect("レイヤー付き PSD として解析できる");
    let codecs = CodecSet::pinned();

    let mut reqs: Vec<DecodeOptions> = Vec::new();
    fn collect_reqs(nodes: &[PsdTreeNode], out: &mut Vec<DecodeOptions>) {
        for n in nodes {
            match n {
                PsdTreeNode::Layer(l) => {
                    if l.width > 0 && l.height > 0 {
                        out.push(DecodeOptions {
                            layer: Some(LayerDecode {
                                index: l.index,
                                channel: LayerChannel::Color,
                            }),
                        });
                    }
                    if let Some(m) = l.mask
                        && !m.disabled
                    {
                        out.push(DecodeOptions {
                            layer: Some(LayerDecode {
                                index: l.index,
                                channel: LayerChannel::Mask,
                            }),
                        });
                    }
                }
                PsdTreeNode::Group(g) => {
                    if let Some(m) = g.mask
                        && !m.disabled
                    {
                        out.push(DecodeOptions {
                            layer: Some(LayerDecode {
                                index: g.index,
                                channel: LayerChannel::Mask,
                            }),
                        });
                    }
                    collect_reqs(&g.children, out);
                }
            }
        }
    }
    collect_reqs(&doc.nodes, &mut reqs);

    let decoded = codecs
        .decode_batch(
            &mut Cursor::new(psd_bytes),
            "psd",
            &reqs,
            &limits,
            &NoMonitor,
        )
        .unwrap();
    let mut map: BTreeMap<(u32, bool), Raster> = BTreeMap::new();
    for (req, (val, _)) in reqs.iter().zip(decoded) {
        let ld = req.layer.unwrap();
        let Value::Image(img) = val else {
            panic!("image");
        };
        map.insert((ld.index, ld.channel == LayerChannel::Mask), img.px.clone());
    }

    fn to_write_nodes(
        nodes: &[PsdTreeNode],
        map: &BTreeMap<(u32, bool), Raster>,
    ) -> Vec<PsdWriteNode> {
        nodes
            .iter()
            .map(|n| match n {
                PsdTreeNode::Layer(l) => PsdWriteNode::Layer(PsdWriteLayer {
                    name: l.name.clone(),
                    offset: l.offset,
                    raster: map.get(&(l.index, false)).cloned(),
                    blend_mode: l.blend_mode,
                    opacity: l.opacity,
                    visible: l.visible,
                    locked: l.locked,
                    clipping: l.clipping,
                    mask: l.mask.filter(|m| !m.disabled).map(|_| {
                        // decode_mask 済み（反転適用済み）なので invert = false で接続
                        PsdWriteMask::active(map.get(&(l.index, true)).unwrap().clone())
                    }),
                }),
                PsdTreeNode::Group(g) => PsdWriteNode::Group(PsdWriteGroup {
                    name: g.name.clone(),
                    pass_through: g.pass_through,
                    blend_mode: g.blend_mode,
                    opacity: g.opacity,
                    visible: g.visible,
                    locked: g.locked,
                    clipping: g.clipping,
                    mask: g
                        .mask
                        .filter(|m| !m.disabled)
                        .map(|_| PsdWriteMask::active(map.get(&(g.index, true)).unwrap().clone())),
                    children: to_write_nodes(&g.children, map),
                }),
            })
            .collect()
    }

    let blank_fmt = match (doc.grayscale, doc.depth == 16) {
        (true, false) => PixelFormat::GrayA8,
        (true, true) => PixelFormat::GrayA16,
        (false, false) => PixelFormat::Rgba8,
        (false, true) => PixelFormat::Rgba16,
    };
    let wnodes = to_write_nodes(&doc.nodes, &map);
    let recomp = render_write_tree(doc.width, doc.height, blank_fmt, &wnodes, doc.meta.clone());
    (doc, recomp)
}

/// 末尾合成済み画像（白マット付き）の平坦デコード精度（E75）を検証する：
/// - 不透明（`a == M`）と完全透明（`a == 0`）は 1 ビット一致
/// - 半透明（`0 < a < M`）は白背景合成 RGB 誤差 `<= 1 LSB`
fn assert_flat_matte_matches(expected: &Raster, actual: &Raster) {
    assert_eq!(expected.width(), actual.width());
    assert_eq!(expected.height(), actual.height());
    assert_eq!(expected.format(), actual.format());
    let fmt = expected.format();
    let is16 = matches!(
        fmt,
        PixelFormat::Gray16 | PixelFormat::GrayA16 | PixelFormat::Rgb16 | PixelFormat::Rgba16
    );
    let max: u32 = if is16 { 65_535 } else { 255 };
    let bpp = fmt.bytes_per_pixel();
    let chs = if is16 { bpp / 2 } else { bpp };
    let has_alpha = fmt.has_alpha();

    let white_comp = |s: u32, a: u32| -> u32 {
        let n = u64::from(s) * u64::from(a);
        let d = u64::from(max);
        ((2 * n + d) / (2 * d)) as u32 + (max - a)
    };

    for ty in 0..expected.tiles_y() {
        for tx in 0..expected.tiles_x() {
            let ea = expected.tile(tx, ty);
            let aa = actual.tile(tx, ty);
            for (epx, apx) in ea.chunks_exact(bpp).zip(aa.chunks_exact(bpp)) {
                let read = |px: &[u8], c: usize| -> u32 {
                    if is16 {
                        u32::from(u16::from_le_bytes([px[c * 2], px[c * 2 + 1]]))
                    } else {
                        u32::from(px[c])
                    }
                };
                if !has_alpha {
                    assert_eq!(epx, apx, "不透明形式は全画素 1 ビット一致");
                    continue;
                }
                let a_exp = read(epx, chs - 1);
                let a_act = read(apx, chs - 1);
                assert_eq!(a_exp, a_act, "アルファは全画素 1 ビット一致");
                if a_exp == max {
                    assert_eq!(epx, apx, "不透明画素 (a == M) は 1 ビット一致");
                } else if a_exp == 0 {
                    for c in 0..chs - 1 {
                        assert_eq!(read(apx, c), 0, "完全透明画素は [0, 0, 0, 0]");
                    }
                } else {
                    for c in 0..chs - 1 {
                        let ce = white_comp(read(epx, c), a_exp);
                        let ca = white_comp(read(apx, c), a_act);
                        assert!(
                            ce.abs_diff(ca) <= 1,
                            "半透明白マット合成誤差 <= 1 LSB (c={c}, a={a_exp}, exp={ce}, act={ca})"
                        );
                    }
                }
            }
        }
    }
}

#[test]
fn e75_1_roundtrip_8bit_all_20_modes_groups_clipping_masks_trim_unicode_meta() {
    let (w, h) = (48u32, 36u32);
    let p3_icc = standard_icc(ColorSpace::DisplayP3).clone();
    let meta = ImageMeta {
        icc: Some(p3_icc.clone()),
        dpi: Some((300, 300)),
        exif: Some(Arc::new(sample_exif_tiff())),
        ..ImageMeta::default()
    };

    let all_modes = [
        LayerBlendMode::Normal,
        LayerBlendMode::Darken,
        LayerBlendMode::Multiply,
        LayerBlendMode::ColorBurn,
        LayerBlendMode::LinearBurn,
        LayerBlendMode::Lighten,
        LayerBlendMode::Screen,
        LayerBlendMode::ColorDodge,
        LayerBlendMode::LinearDodge,
        LayerBlendMode::Overlay,
        LayerBlendMode::SoftLight,
        LayerBlendMode::HardLight,
        LayerBlendMode::Difference,
        LayerBlendMode::Exclusion,
        LayerBlendMode::Subtract,
        LayerBlendMode::Divide,
        LayerBlendMode::Hue,
        LayerBlendMode::Saturation,
        LayerBlendMode::Color,
        LayerBlendMode::Luminosity,
    ];

    let mut nodes: Vec<PsdWriteNode> = Vec::new();

    // 1. 不透明黒 Rgb8 背景（Tile::Zero でもトリム消滅しないこと！）
    let black_bg = Raster::zeroed(24, 18, PixelFormat::Rgb8, None).unwrap();
    nodes.push(PsdWriteNode::Layer(PsdWriteLayer {
        name: "あいう".into(), // 奇数 UTF-16 コード単位 (3)
        offset: (2, 2),
        raster: Some(black_bg),
        blend_mode: LayerBlendMode::Normal,
        opacity: 255,
        visible: true,
        locked: true,
        clipping: false,
        mask: None,
    }));

    // 2. 負オフセット＋キャンバス外はみ出し＋トリム確認＋反転 default_color=255 マスク＋絵文字名
    let overhang = make_rgba8_patch(30, 24, 4, 3, 20, 16, [220, 90, 40, 210]);
    let inv_mask = make_mask8(w, h, 8, 6, 12, 10, 255, 40);
    nodes.push(PsdWriteNode::Layer(PsdWriteLayer {
        name: "空と雲 🌤️".into(),
        offset: (-6, -4),
        raster: Some(overhang),
        blend_mode: LayerBlendMode::Normal,
        opacity: 204,
        visible: true,
        locked: false,
        clipping: false,
        mask: Some(PsdWriteMask::active(inv_mask)),
    }));

    // 3. 完全透明な空レイヤー＋無効マスク（disabled = true）＋偶数 UTF-16 名
    let transparent = Raster::zeroed(w, h, PixelFormat::Rgba8, None).unwrap();
    nodes.push(PsdWriteNode::Layer(PsdWriteLayer {
        name: "あいうえ".into(), // 偶数 UTF-16 コード単位 (4)
        offset: (0, 0),
        raster: Some(transparent),
        blend_mode: LayerBlendMode::Multiply,
        opacity: 128,
        visible: true,
        locked: false,
        clipping: false,
        mask: Some(PsdWriteMask {
            raster: make_mask8(w, h, 4, 4, 10, 10, 0, 255),
            disabled: true,
            invert: false,
            position_relative: false,
        }),
    }));

    // 4. クリッピング基底＋クリップ子 2 枚（全 20 合成モードの一部含む）
    nodes.push(PsdWriteNode::Layer(PsdWriteLayer {
        name: "クリップ土台".into(),
        offset: (6, 4),
        raster: Some(make_rgba8_patch(28, 22, 2, 2, 22, 18, [80, 180, 230, 255])),
        blend_mode: LayerBlendMode::Normal,
        opacity: 255,
        visible: true,
        locked: false,
        clipping: false,
        mask: Some(PsdWriteMask::active(make_mask8(w, h, 8, 6, 20, 14, 0, 220))),
    }));
    nodes.push(PsdWriteNode::Layer(PsdWriteLayer {
        name: "クリップ子1".into(),
        offset: (4, 2),
        raster: Some(make_rgba8_patch(30, 24, 0, 0, 30, 24, [240, 120, 60, 180])),
        blend_mode: LayerBlendMode::Overlay,
        opacity: 180,
        visible: true,
        locked: false,
        clipping: true,
        mask: None,
    }));
    nodes.push(PsdWriteNode::Layer(PsdWriteLayer {
        name: "クリップ子2（非表示）".into(),
        offset: (0, 0),
        raster: Some(make_rgba8_patch(w, h, 0, 0, w, h, [255, 0, 255, 255])),
        blend_mode: LayerBlendMode::Difference,
        opacity: 255,
        visible: false,
        locked: false,
        clipping: true,
        mask: None,
    }));

    // 5. 多段ネストグループ：通過グループ > 分離グループ（グループマスク付き）> 全 20 モード層
    let mut mode_children = Vec::new();
    for (idx, &m) in all_modes.iter().enumerate() {
        let rx = ((idx as u32) * 2) % 30;
        let ry = ((idx as u32) * 3) % 20;
        mode_children.push(PsdWriteNode::Layer(PsdWriteLayer {
            name: format!("モード-{idx:02}"),
            offset: (rx as i32, ry as i32),
            raster: Some(make_rgba8_patch(
                14,
                12,
                1,
                1,
                10,
                8,
                [
                    40u8.wrapping_add(idx as u8 * 9),
                    110u8.wrapping_add(idx as u8 * 7),
                    200u8.wrapping_sub(idx as u8 * 5),
                    190,
                ],
            )),
            blend_mode: m,
            opacity: 150 + (idx as u8 * 5),
            visible: true,
            locked: idx % 5 == 0,
            clipping: false,
            mask: None,
        }));
    }
    let iso_group = PsdWriteNode::Group(PsdWriteGroup {
        name: "分離グループ".into(),
        pass_through: false,
        blend_mode: LayerBlendMode::Screen,
        opacity: 220,
        visible: true,
        locked: false,
        clipping: false,
        mask: Some(PsdWriteMask::active(make_mask8(w, h, 2, 2, 40, 30, 0, 255))),
        children: mode_children,
    });
    // 全面 RevealAll / HideAll の 2B 空矩形マスク検証用グループ
    let inner_reveal = PsdWriteNode::Layer(PsdWriteLayer {
        name: "全面白マスク層".into(),
        offset: (10, 8),
        raster: Some(make_rgba8_patch(16, 12, 0, 0, 16, 12, [90, 210, 130, 160])),
        blend_mode: LayerBlendMode::SoftLight,
        opacity: 200,
        visible: true,
        locked: false,
        clipping: false,
        mask: Some(PsdWriteMask::active(
            Raster::filled(w, h, PixelFormat::Gray8, None, &[255]).unwrap(),
        )),
    });
    let pass_group = PsdWriteNode::Group(PsdWriteGroup {
        name: "通過グループ🎨".into(),
        pass_through: true,
        blend_mode: LayerBlendMode::Normal,
        opacity: 204,
        visible: true,
        locked: true,
        clipping: false,
        mask: Some(PsdWriteMask::active(
            Raster::zeroed(w, h, PixelFormat::Gray8, None).unwrap(),
        )),
        children: vec![iso_group, inner_reveal],
    });
    nodes.push(pass_group);

    // 6. グループを土台にしたクリッピング
    nodes.push(PsdWriteNode::Group(PsdWriteGroup {
        name: "クリップ基底グループ".into(),
        pass_through: false,
        blend_mode: LayerBlendMode::Normal,
        opacity: 230,
        visible: true,
        locked: false,
        clipping: false,
        mask: None,
        children: vec![PsdWriteNode::Layer(PsdWriteLayer {
            name: "基底内画素".into(),
            offset: (18, 12),
            raster: Some(make_rgba8_patch(18, 16, 0, 0, 18, 16, [50, 100, 240, 240])),
            blend_mode: LayerBlendMode::Normal,
            opacity: 255,
            visible: true,
            locked: false,
            clipping: false,
            mask: None,
        })],
    }));
    nodes.push(PsdWriteNode::Layer(PsdWriteLayer {
        name: "グループへクリップ".into(),
        offset: (16, 10),
        raster: Some(make_rgba8_patch(22, 18, 0, 0, 22, 18, [255, 220, 40, 170])),
        blend_mode: LayerBlendMode::HardLight,
        opacity: 200,
        visible: true,
        locked: false,
        clipping: true,
        mask: None,
    }));

    let merged = render_write_tree(w, h, PixelFormat::Rgba8, &nodes, meta);
    let psd_bytes = encode_psd_bytes(
        &PsdWriteSpec {
            merged: &merged,
            nodes: &nodes,
        },
        &NoMonitor,
    )
    .unwrap();

    // 読み戻し・構造・メタデータ検証
    let (doc, recomp) = recomposite_from_psd(&psd_bytes);
    assert_eq!(
        (doc.width, doc.height, doc.depth, doc.grayscale),
        (w, h, 8, false)
    );
    assert!(
        doc.warnings.is_empty(),
        "自前出力で未対応警告は 0 件: {:?}",
        doc.warnings
    );
    assert_eq!(doc.meta.dpi, Some((300, 300)));
    assert_eq!(
        doc.meta.icc.as_deref().map(Vec::as_slice),
        Some(p3_icc.as_slice())
    );
    assert!(doc.meta.exif.is_some());

    // 先頭 3 層の名前・ロック・トリム・空矩形・無効マスク確認
    let PsdTreeNode::Layer(l0) = &doc.nodes[0] else {
        panic!("expected layer 0");
    };
    assert_eq!(l0.name, "あいう");
    assert!(l0.locked);
    assert_eq!((l0.offset, l0.width, l0.height), ((2, 2), 24, 18));

    let PsdTreeNode::Layer(l1) = &doc.nodes[1] else {
        panic!("expected layer 1");
    };
    assert_eq!(l1.name, "空と雲 🌤️");
    // offset (-6, -4) + patch (4, 3) => trimmed offset (-2, -1), size 20×16
    assert_eq!((l1.offset, l1.width, l1.height), ((-2, -1), 20, 16));
    assert_eq!(l1.mask.unwrap().default_color, 255);

    let PsdTreeNode::Layer(l2) = &doc.nodes[2] else {
        panic!("expected layer 2");
    };
    assert_eq!(l2.name, "あいうえ");
    assert_eq!((l2.width, l2.height), (0, 0));
    assert!(l2.mask.unwrap().disabled);

    // 通過グループ・入れ子分離グループ・全 20 モード確認
    let PsdTreeNode::Group(pg) = &doc.nodes[6] else {
        panic!("expected pass-through group");
    };
    assert_eq!(pg.name, "通過グループ🎨");
    assert!(pg.pass_through);
    assert!(pg.locked);
    assert_eq!(pg.opacity, 204);
    assert_eq!(pg.mask.unwrap().default_color, 0);
    let PsdTreeNode::Group(ig) = &pg.children[0] else {
        panic!("expected isolated group");
    };
    assert_eq!(ig.name, "分離グループ");
    assert!(!ig.pass_through);
    assert_eq!(ig.blend_mode, LayerBlendMode::Screen);
    assert_eq!(ig.children.len(), 20);
    for (idx, (&want_mode, child)) in all_modes.iter().zip(&ig.children).enumerate() {
        let PsdTreeNode::Layer(ml) = child else {
            panic!("expected mode layer");
        };
        assert_eq!(ml.blend_mode, want_mode, "mode {idx}");
        assert_eq!(ml.locked, idx % 5 == 0);
        let _ = mode_to_psd_blend_key(want_mode);
    }

    // Kura 再合成が元と 1 ビット完全一致！
    assert_eq!(
        Value::Image(Arc::new(recomp)).digest().unwrap(),
        Value::Image(Arc::new(merged.clone())).digest().unwrap(),
        "8bit レイヤー PSD 往復再合成が 1 ビット完全一致すること"
    );

    // 末尾合成済み画像（DecodeOptions::default() 平坦デコード）の精度検証
    let (flat_val, _) = CodecSet::pinned()
        .decode(
            &mut Cursor::new(&psd_bytes),
            "psd",
            &DecodeOptions::default(),
            &Limits::default(),
            &NoMonitor,
        )
        .unwrap();
    let Value::Image(flat_img) = flat_val else {
        panic!("expected flat image");
    };
    assert_eq!(flat_img.meta.dpi, Some((300, 300)));
    assert_eq!(
        flat_img.meta.icc.as_deref().map(Vec::as_slice),
        Some(p3_icc.as_slice())
    );
    assert_flat_matte_matches(&merged.px, &flat_img.px);
}

#[test]
fn e75_2_roundtrip_16bit_lr16_mt16_rgba_rgb_and_grayscale() {
    let (w, h) = (32u32, 24u32);
    let p3_icc = standard_icc(ColorSpace::DisplayP3).clone();

    // (a) 16bit RGBA（Lr16 + Mt16、外側 Layer Info 長 = 0）
    let nodes16 = vec![
        PsdWriteNode::Layer(PsdWriteLayer {
            name: "16bit下地".into(),
            offset: (0, 0),
            raster: Some(make_rgba16_patch(
                w,
                h,
                2,
                2,
                26,
                18,
                [12000, 40000, 55000, 65535],
            )),
            blend_mode: LayerBlendMode::Normal,
            opacity: 255,
            visible: true,
            locked: false,
            clipping: false,
            mask: None,
        }),
        PsdWriteNode::Layer(PsdWriteLayer {
            name: "16bit乗算＋16bitマスク".into(),
            offset: (4, 3),
            raster: Some(make_rgba16_patch(
                24,
                18,
                1,
                1,
                20,
                14,
                [50000, 20000, 35000, 40000],
            )),
            blend_mode: LayerBlendMode::Multiply,
            opacity: 200,
            visible: true,
            locked: true,
            clipping: false,
            mask: Some(PsdWriteMask::active(make_mask16(
                w, h, 6, 4, 16, 12, 0, 52000,
            ))),
        }),
        PsdWriteNode::Layer(PsdWriteLayer {
            name: "8bitマスク自動昇格".into(),
            offset: (8, 6),
            raster: Some(make_rgba16_patch(
                16,
                12,
                0,
                0,
                16,
                12,
                [60000, 50000, 10000, 32768],
            )),
            blend_mode: LayerBlendMode::Screen,
            opacity: 180,
            visible: true,
            locked: false,
            clipping: false,
            mask: Some(PsdWriteMask::active(make_mask8(w, h, 8, 6, 12, 8, 255, 80))),
        }),
    ];
    let merged16 = render_write_tree(
        w,
        h,
        PixelFormat::Rgba16,
        &nodes16,
        ImageMeta {
            icc: Some(p3_icc.clone()),
            dpi: Some((144, 144)),
            ..ImageMeta::default()
        },
    );
    let psd16 = encode_psd_bytes(
        &PsdWriteSpec {
            merged: &merged16,
            nodes: &nodes16,
        },
        &NoMonitor,
    )
    .unwrap();

    // 16bit PSD バイナリ構造検証：`8BIMLr16` と `8BIMMt16` を含むこと
    assert!(psd16.windows(8).any(|w| w == b"8BIMLr16"));
    assert!(psd16.windows(8).any(|w| w == b"8BIMMt16"));

    let (doc16, recomp16) = recomposite_from_psd(&psd16);
    assert_eq!(
        (doc16.width, doc16.height, doc16.depth, doc16.grayscale),
        (w, h, 16, false)
    );
    assert!(doc16.warnings.is_empty());
    assert_eq!(doc16.meta.dpi, Some((144, 144)));
    assert_eq!(
        doc16.meta.icc.as_deref().map(Vec::as_slice),
        Some(p3_icc.as_slice())
    );
    assert_eq!(
        Value::Image(Arc::new(recomp16)).digest().unwrap(),
        Value::Image(Arc::new(merged16.clone())).digest().unwrap(),
        "16bit RGBA PSD 往復再合成が 1 ビット完全一致"
    );
    let (flat16, _) = CodecSet::pinned()
        .decode(
            &mut Cursor::new(&psd16),
            "psd",
            &DecodeOptions::default(),
            &Limits::default(),
            &NoMonitor,
        )
        .unwrap();
    let Value::Image(flat16_img) = flat16 else {
        panic!("image");
    };
    assert_eq!(flat16_img.px.format(), PixelFormat::Rgba16);
    assert_flat_matte_matches(&merged16.px, &flat16_img.px);

    // (b) 16bit 不透明 Rgb16（Mt16 なし、layer_count > 0、平坦デコードが Rgb16 1 ビット完全一致）
    let mut rgb16_b = RasterBuilder::new(16, 12, PixelFormat::Rgb16, None).unwrap();
    for y in 0..12u16 {
        let mut row = Vec::with_capacity(16 * 6);
        for x in 0..16u16 {
            row.extend_from_slice(&(x * 3000).to_le_bytes());
            row.extend_from_slice(&(y * 4000).to_le_bytes());
            row.extend_from_slice(&50_000u16.to_le_bytes());
        }
        rgb16_b.push_row(&row).unwrap();
    }
    let rgb16_img = Image {
        px: rgb16_b.finish().unwrap(),
        meta: ImageMeta::default(),
    };
    let psd_rgb16 = encode_psd_bytes(
        &PsdWriteSpec {
            merged: &rgb16_img,
            nodes: &[],
        },
        &NoMonitor,
    )
    .unwrap();
    assert!(psd_rgb16.windows(8).any(|w| w == b"8BIMLr16"));
    assert!(!psd_rgb16.windows(8).any(|w| w == b"8BIMMt16"));
    let (flat_rgb16, _) = CodecSet::pinned()
        .decode(
            &mut Cursor::new(&psd_rgb16),
            "psd",
            &DecodeOptions::default(),
            &Limits::default(),
            &NoMonitor,
        )
        .unwrap();
    let Value::Image(flat_rgb16_img) = flat_rgb16 else {
        panic!("image");
    };
    assert_eq!(flat_rgb16_img.px.format(), PixelFormat::Rgb16);
    assert_eq!(flat_rgb16_img.meta.dpi, Some((72, 72)));
    assert_flat_matte_matches(&rgb16_img.px, &flat_rgb16_img.px);

    // (c) 16bit GrayA16 往復
    let mut ga16_b = RasterBuilder::new(20, 16, PixelFormat::GrayA16, None).unwrap();
    for y in 0..16u16 {
        let mut row = Vec::with_capacity(20 * 4);
        for x in 0..20u16 {
            let (l, a): (u16, u16) = if (2..18).contains(&x) && (2..14).contains(&y) {
                (x * 2000 + y * 1000, if x < 10 { 65_535 } else { 32_768 })
            } else {
                (0, 0)
            };
            row.extend_from_slice(&l.to_le_bytes());
            row.extend_from_slice(&a.to_le_bytes());
        }
        ga16_b.push_row(&row).unwrap();
    }
    let ga16_nodes = vec![PsdWriteNode::Layer(PsdWriteLayer {
        name: "グレー16".into(),
        offset: (0, 0),
        raster: Some(ga16_b.finish().unwrap()),
        blend_mode: LayerBlendMode::Normal,
        opacity: 255,
        visible: true,
        locked: false,
        clipping: false,
        mask: None,
    })];
    let merged_ga16 = render_write_tree(
        20,
        16,
        PixelFormat::GrayA16,
        &ga16_nodes,
        ImageMeta {
            dpi: Some((72, 72)),
            ..ImageMeta::default()
        },
    );
    let psd_ga16 = encode_psd_bytes(
        &PsdWriteSpec {
            merged: &merged_ga16,
            nodes: &ga16_nodes,
        },
        &NoMonitor,
    )
    .unwrap();
    let (doc_ga16, recomp_ga16) = recomposite_from_psd(&psd_ga16);
    assert_eq!((doc_ga16.depth, doc_ga16.grayscale), (16, true));
    assert_eq!(
        Value::Image(Arc::new(recomp_ga16)).digest().unwrap(),
        Value::Image(Arc::new(merged_ga16.clone()))
            .digest()
            .unwrap()
    );
    let (flat_ga16, _) = CodecSet::pinned()
        .decode(
            &mut Cursor::new(&psd_ga16),
            "psd",
            &DecodeOptions::default(),
            &Limits::default(),
            &NoMonitor,
        )
        .unwrap();
    let Value::Image(flat_ga16_img) = flat_ga16 else {
        panic!("image");
    };
    assert_eq!(flat_ga16_img.px.format(), PixelFormat::GrayA16);
    assert_flat_matte_matches(&merged_ga16.px, &flat_ga16_img.px);
}

#[test]
fn e75_3_determinism_r2_limits_cancel_and_codec_set_separation() {
    assert_eq!(ENC_ID, "psd-kura-enc/1");

    // 1. 通常保存 CodecSet::pinned() の書き出し形式に "psd" を混ぜていないこと（役割分離厳守）
    let caps = CodecSet::pinned().capabilities();
    let psd_cap = caps.iter().find(|c| c.format == "psd").unwrap();
    assert!(
        psd_cap.write.is_empty(),
        "通常保存（CodecSet::encoders）に PSD エンコーダを混ぜない"
    );

    // 2. R2 決定性：2 回書き出して 1 バイトまで完全一致
    let nodes = vec![PsdWriteNode::Layer(PsdWriteLayer {
        name: "決定性テスト".into(),
        offset: (3, 5),
        raster: Some(make_rgba8_patch(16, 16, 1, 1, 10, 10, [100, 150, 200, 220])),
        blend_mode: LayerBlendMode::ColorDodge,
        opacity: 190,
        visible: true,
        locked: false,
        clipping: false,
        mask: Some(PsdWriteMask::active(make_mask8(
            24, 24, 4, 4, 12, 12, 0, 200,
        ))),
    })];
    let merged = render_write_tree(24, 24, PixelFormat::Rgba8, &nodes, ImageMeta::default());
    let spec = PsdWriteSpec {
        merged: &merged,
        nodes: &nodes,
    };
    let b1 = encode_psd_bytes(&spec, &NoMonitor).unwrap();
    let b2 = encode_psd_bytes(&spec, &NoMonitor).unwrap();
    assert_eq!(
        b1, b2,
        "同一入力から 1 バイトまで同一の PSD を出力する（R2）"
    );

    // 3. 30,001 px 上限拒否（パニックなし）
    let over = PsdEncoder::new(PsdCanvasSpec {
        width: MAX_PSD_DIM + 1,
        height: 16,
        depth: 8,
        grayscale: false,
        merged_has_alpha: true,
    });
    assert!(matches!(over, Err(EngineError::Unsupported(_))));

    // 4. 中止（E24）：CancelFlag が立っていれば即座に Canceled
    let cancel = CancelFlag::default();
    cancel.cancel();
    let err = encode_psd_bytes(&spec, &cancel).unwrap_err();
    assert!(matches!(err, EngineError::Canceled), "{err:?}");

    // 5. 空レイヤーでも PsdEncoder 逐次 API が正常動作し compressed_bytes が計上される
    let mut enc = PsdEncoder::new(PsdCanvasSpec::from_merged(&merged).unwrap()).unwrap();
    let added = enc
        .push_layer(
            &PsdLayerMeta {
                name: "空".into(),
                offset: (0, 0),
                blend_mode: LayerBlendMode::Normal,
                opacity: 255,
                visible: true,
                locked: false,
                clipping: false,
            },
            None,
            None,
            &NoMonitor,
        )
        .unwrap();
    assert!(added > 0);
    assert_eq!(enc.compressed_bytes(), added);
    assert_eq!(enc.record_count(), 1);
}
