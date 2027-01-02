//! M22 段 1 受け入れテスト（E72。docs/editing.md §17・§22.1・§22.2・ADR-264）：
//!
//! 1. `layer.blend` v2：全 20 合成モード（整数 15 種 `Numeric::Exact`＋`softLight` と HSL 4 種 `Numeric::Float`）
//!    × 3 種 `composite`（`over`/`atop`/`mix`）× 8/16bit・Gray・Indexed8・マスク・オフセット・`Tile::Zero` の
//!    独立画素参照実装との完全一致、E18（範囲描画）・E32（1/3/16 スレッド決定性）
//! 2. 監査 C1：`ClipColor` IEEE 754 `0.0/0.0 = NaN` 防止 2 段ガードの 8bit 全数＋16bit 全数グレー＆コーナー検証
//! 3. 監査 C2/C3：`composite = "atop"` の `base == Tile::Zero` 短絡、`composite = "mix"` の `mode`/`offset` 制限・
//!    `top == Tile::Zero` 非素通し短絡・不透明維持条件と小さい `top` アルファ昇格＋`Engine::delta` 健全性（E31）・
//!    端タイル異サイズ `ShareTile` 非パニック・同サイズゼロコピー共有
//! 4. `Op::migrate(1)`：v1 正常移行と v2 専用引数（`composite`・非 `"normal"` `mode`）の `UnknownVersion` 拒否、
//!    v1 ゴールデン 6 行互換とセッション自動昇格
//! 5. スキーマ `4 → 5`・非描画 `NodeMeta`（監査 C5）：空正規化・文字数／バイト数／制御文字拒否（`BadGraph`）・
//!    `Edit::SetNodeMeta` による `Plan::shares_node` 維持・`Engine::delta == Area::Empty`・`verify_hits: true` 再描画 0 回・
//!    Undo/Redo・`doc_parts` 往復
//! 6. `Edit::SetMultiParams`：複数ノード×複数キーの原子的更新・`Preview`/`Step`/`Merge`（順序非依存・元戻し消滅）・
//!    重複 `(node, key)`／欠損ノード／不正値での無汚染ロールバック・`noop`

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::collections::BTreeMap;
use std::sync::Arc;

use kura_engine::digest::Digest;
use kura_engine::doc::{
    DecodeOptions, Expand, FormatChoice, Graph, InputId, InputRole, InputSlot, LayerRole, Node,
    NodeId, NodeMeta, OutputId, OutputSpec, PortRef, RULES, SCHEMA,
};
use kura_engine::error::{EngineError, IssueCode};
use kura_engine::geom::{IPoint, IRect};
use kura_engine::op::Numeric;
use kura_engine::ops::layer::blend::{BlendParams, LayerBlendMode, LayerComposite};
use kura_engine::render::area::AreaRequest;
use kura_engine::render::cache::{FingerprintedInput, NodeCache, RenderOptions};
use kura_engine::render::region::Area;
use kura_engine::render::{Engine, InputValue};
use kura_engine::session::{CommitMode, Edit, EditSession, HistoryLimits, NodeParamUpdate};
use kura_engine::shape::{Dim, Shape};
use kura_engine::testgen::InputGen;
use kura_engine::value::{Image, ImageMeta, PixelFormat, Raster, Value};
use kura_engine::{NoMonitor, doc_parts};
use serde_json::json;

// =========================================================================
// 独立参照実装（docs/editing.md §22.1 の凍結式を 1 画素ずつ素朴に評価）
// =========================================================================

fn ref_round_div(n: u128, d: u128) -> u128 {
    (2 * n + d) / (2 * d)
}

fn ref_opacity_u16(opacity: f64) -> u128 {
    (((opacity * 65_535.0 + 0.5) as u64).min(65_535)) as u128
}

fn ref_blend_channel_int(mode: LayerBlendMode, b: u128, s: u128, max: u128) -> u128 {
    match mode {
        LayerBlendMode::Normal => s,
        LayerBlendMode::Darken => b.min(s),
        LayerBlendMode::Multiply => ref_round_div(b * s, max),
        LayerBlendMode::ColorBurn => {
            if b == max {
                max
            } else if s == 0 {
                0
            } else {
                max - max.min(ref_round_div((max - b) * max, s))
            }
        }
        LayerBlendMode::LinearBurn => (b + s).saturating_sub(max),
        LayerBlendMode::Lighten => b.max(s),
        LayerBlendMode::Screen => b + s - ref_round_div(b * s, max),
        LayerBlendMode::ColorDodge => {
            if b == 0 {
                0
            } else if s == max {
                max
            } else {
                max.min(ref_round_div(b * max, max - s))
            }
        }
        LayerBlendMode::LinearDodge => max.min(b + s),
        LayerBlendMode::HardLight => {
            if 2 * s <= max {
                ref_round_div(b * (2 * s), max)
            } else {
                let s2 = 2 * s - max;
                b + s2 - ref_round_div(b * s2, max)
            }
        }
        LayerBlendMode::Overlay => ref_blend_channel_int(LayerBlendMode::HardLight, s, b, max),
        LayerBlendMode::Difference => b.abs_diff(s),
        LayerBlendMode::Exclusion => b + s - ref_round_div(2 * b * s, max),
        LayerBlendMode::Subtract => b.saturating_sub(s),
        LayerBlendMode::Divide => {
            if b == 0 {
                0
            } else if s == 0 {
                max
            } else {
                max.min(ref_round_div(b * max, s))
            }
        }
        LayerBlendMode::SoftLight
        | LayerBlendMode::Hue
        | LayerBlendMode::Saturation
        | LayerBlendMode::Color
        | LayerBlendMode::Luminosity => unreachable!("float mode"),
    }
}

fn ref_lum(c: [f64; 3]) -> f64 {
    0.3 * c[0] + 0.59 * c[1] + 0.11 * c[2]
}

fn ref_min(a: f64, b: f64) -> f64 {
    if a < b { a } else { b }
}

fn ref_max(a: f64, b: f64) -> f64 {
    if a > b { a } else { b }
}

fn ref_sat(c: [f64; 3]) -> f64 {
    ref_max(ref_max(c[0], c[1]), c[2]) - ref_min(ref_min(c[0], c[1]), c[2])
}

fn ref_clip_color(mut c: [f64; 3]) -> [f64; 3] {
    let l = ref_lum(c);
    let n = ref_min(ref_min(c[0], c[1]), c[2]);
    if n < 0.0 {
        if l <= 0.0 || l <= n {
            return [0.0, 0.0, 0.0];
        }
        for ch in &mut c {
            *ch = l + ((*ch - l) * l) / (l - n);
        }
    }
    let x = ref_max(ref_max(c[0], c[1]), c[2]);
    if x > 1.0 {
        if l >= 1.0 || x <= l {
            return [1.0, 1.0, 1.0];
        }
        for ch in &mut c {
            *ch = l + ((*ch - l) * (1.0 - l)) / (x - l);
        }
    }
    [
        c[0].clamp(0.0, 1.0),
        c[1].clamp(0.0, 1.0),
        c[2].clamp(0.0, 1.0),
    ]
}

fn ref_set_lum(c: [f64; 3], target_l: f64) -> [f64; 3] {
    let d = target_l - ref_lum(c);
    ref_clip_color([c[0] + d, c[1] + d, c[2] + d])
}

fn ref_set_sat(c: [f64; 3], s: f64) -> [f64; 3] {
    let mut order = [0usize, 1, 2];
    order.sort_by(|&a, &b| c[a].total_cmp(&c[b]).then(a.cmp(&b)));
    let [lo, mid, hi] = order;
    let mut out = [0.0; 3];
    if c[hi] > c[lo] {
        out[mid] = ((c[mid] - c[lo]) * s) / (c[hi] - c[lo]);
        out[hi] = s;
    }
    out
}

fn ref_blend_rgb(mode: LayerBlendMode, b: [u128; 3], s: [u128; 3], max: u128) -> [u128; 3] {
    if !mode.is_float() {
        return [
            ref_blend_channel_int(mode, b[0], s[0], max),
            ref_blend_channel_int(mode, b[1], s[1], max),
            ref_blend_channel_int(mode, b[2], s[2], max),
        ];
    }
    let mf = max as f64;
    let bf = [b[0] as f64 / mf, b[1] as f64 / mf, b[2] as f64 / mf];
    let sf = [s[0] as f64 / mf, s[1] as f64 / mf, s[2] as f64 / mf];
    let out_f = match mode {
        LayerBlendMode::SoftLight => {
            let mut r = [0.0; 3];
            for i in 0..3 {
                r[i] = if sf[i] <= 0.5 {
                    bf[i] - (1.0 - 2.0 * sf[i]) * bf[i] * (1.0 - bf[i])
                } else {
                    let d = if bf[i] <= 0.25 {
                        ((16.0 * bf[i] - 12.0) * bf[i] + 4.0) * bf[i]
                    } else {
                        bf[i].sqrt()
                    };
                    bf[i] + (2.0 * sf[i] - 1.0) * (d - bf[i])
                };
            }
            r
        }
        LayerBlendMode::Hue => ref_set_lum(ref_set_sat(sf, ref_sat(bf)), ref_lum(bf)),
        LayerBlendMode::Saturation => ref_set_lum(ref_set_sat(bf, ref_sat(sf)), ref_lum(bf)),
        LayerBlendMode::Color => ref_set_lum(sf, ref_lum(bf)),
        LayerBlendMode::Luminosity => ref_set_lum(bf, ref_lum(sf)),
        _ => unreachable!(),
    };
    [
        ((out_f[0].clamp(0.0, 1.0) * mf + 0.5) as u128).min(max),
        ((out_f[1].clamp(0.0, 1.0) * mf + 0.5) as u128).min(max),
        ((out_f[2].clamp(0.0, 1.0) * mf + 0.5) as u128).min(max),
    ]
}

fn raster_from_bytes(w: u32, h: u32, fmt: PixelFormat, bytes: &[u8]) -> Raster {
    Raster::from_rows(w, h, fmt, None, bytes).unwrap()
}

fn raster_to_bytes(r: &Raster) -> Vec<u8> {
    r.to_rows().unwrap()
}

fn ref_read_pixel(r: &Raster, x: u32, y: u32, out_16: bool) -> [u128; 4] {
    let px = r.pixel(x, y).unwrap();
    let u16le = |i: usize| u128::from(u16::from_le_bytes([px[i * 2], px[i * 2 + 1]]));
    let mut c = match r.format() {
        PixelFormat::Gray8 => [u128::from(px[0]), u128::from(px[0]), u128::from(px[0]), 255],
        PixelFormat::GrayA8 => [
            u128::from(px[0]),
            u128::from(px[0]),
            u128::from(px[0]),
            u128::from(px[1]),
        ],
        PixelFormat::Rgb8 => [u128::from(px[0]), u128::from(px[1]), u128::from(px[2]), 255],
        PixelFormat::Rgba8 => [
            u128::from(px[0]),
            u128::from(px[1]),
            u128::from(px[2]),
            u128::from(px[3]),
        ],
        PixelFormat::Gray16 => [u16le(0), u16le(0), u16le(0), 65_535],
        PixelFormat::GrayA16 => [u16le(0), u16le(0), u16le(0), u16le(1)],
        PixelFormat::Rgb16 => [u16le(0), u16le(1), u16le(2), 65_535],
        PixelFormat::Rgba16 => [u16le(0), u16le(1), u16le(2), u16le(3)],
        PixelFormat::Indexed8 => {
            let entry = r.palette().unwrap().colors[usize::from(px[0])];
            [
                u128::from(entry[0]),
                u128::from(entry[1]),
                u128::from(entry[2]),
                u128::from(entry[3]),
            ]
        }
    };
    let in_16 = matches!(
        r.format(),
        PixelFormat::Gray16 | PixelFormat::GrayA16 | PixelFormat::Rgb16 | PixelFormat::Rgba16
    );
    if out_16 && !in_16 {
        for ch in &mut c {
            *ch *= 257;
        }
    }
    c
}

fn ref_blend_image(base: &Raster, top: &Raster, mask: Option<&Raster>, p: &BlendParams) -> Raster {
    let bw = base.width();
    let bh = base.height();
    let tw = top.width();
    let th = top.height();
    let is_16 = matches!(
        base.format(),
        PixelFormat::Gray16 | PixelFormat::GrayA16 | PixelFormat::Rgb16 | PixelFormat::Rgba16
    ) || matches!(
        top.format(),
        PixelFormat::Gray16 | PixelFormat::GrayA16 | PixelFormat::Rgb16 | PixelFormat::Rgba16
    );
    let is_color = !matches!(
        base.format(),
        PixelFormat::Gray8 | PixelFormat::GrayA8 | PixelFormat::Gray16 | PixelFormat::GrayA16
    ) || !matches!(
        top.format(),
        PixelFormat::Gray8 | PixelFormat::GrayA8 | PixelFormat::Gray16 | PixelFormat::GrayA16
    );
    let base_alpha = base.format().has_alpha() || base.format() == PixelFormat::Indexed8;
    let top_alpha = top.format().has_alpha() || top.format() == PixelFormat::Indexed8;
    let has_alpha = match p.composite {
        LayerComposite::Over | LayerComposite::Atop => base_alpha,
        LayerComposite::Mix => base_alpha || top_alpha || tw < bw || th < bh,
    };
    let out_fmt = match (is_16, is_color, has_alpha) {
        (false, false, false) => PixelFormat::Gray8,
        (false, false, true) => PixelFormat::GrayA8,
        (false, true, false) => PixelFormat::Rgb8,
        (false, true, true) => PixelFormat::Rgba8,
        (true, false, false) => PixelFormat::Gray16,
        (true, false, true) => PixelFormat::GrayA16,
        (true, true, false) => PixelFormat::Rgb16,
        (true, true, true) => PixelFormat::Rgba16,
    };
    let max = if is_16 { 65_535u128 } else { 255u128 };
    const D: u128 = 65_535;
    let o = ref_opacity_u16(p.opacity);
    let bpp = out_fmt.bytes_per_pixel();
    let mut out = vec![0u8; (bw * bh) as usize * bpp];
    let mask_bytes = mask.map(raster_to_bytes);

    for y in 0..bh {
        for x in 0..bw {
            let b_px = ref_read_pixel(base, x, y, is_16);
            let m_val = match (mask, &mask_bytes) {
                (Some(mr), Some(mb)) if x < mr.width() && y < mr.height() => {
                    let idx = (y * mr.width() + x) as usize;
                    match mr.format() {
                        PixelFormat::Gray8 => u128::from(mb[idx]) * 257,
                        PixelFormat::Gray16 => {
                            u128::from(u16::from_le_bytes([mb[idx * 2], mb[idx * 2 + 1]]))
                        }
                        _ => 0,
                    }
                }
                (Some(_), _) => 0,
                (None, _) => D,
            };
            let tx = i64::from(x) - p.offset.x;
            let ty = i64::from(y) - p.offset.y;
            let t_px = if tx >= 0 && ty >= 0 && tx < i64::from(tw) && ty < i64::from(th) {
                ref_read_pixel(top, tx as u32, ty as u32, is_16)
            } else {
                [0, 0, 0, 0]
            };
            let res = match p.composite {
                LayerComposite::Over => {
                    let a_s = ref_round_div(t_px[3] * o * m_val, D * D);
                    if a_s == 0 {
                        b_px
                    } else if b_px[3] == 0 {
                        [t_px[0], t_px[1], t_px[2], a_s]
                    } else {
                        let bl = ref_blend_rgb(
                            p.mode,
                            [b_px[0], b_px[1], b_px[2]],
                            [t_px[0], t_px[1], t_px[2]],
                            max,
                        );
                        if b_px[3] == max {
                            if a_s == max {
                                [bl[0], bl[1], bl[2], max]
                            } else {
                                let inv = max - a_s;
                                [
                                    ref_round_div(bl[0] * a_s + b_px[0] * inv, max),
                                    ref_round_div(bl[1] * a_s + b_px[1] * inv, max),
                                    ref_round_div(bl[2] * a_s + b_px[2] * inv, max),
                                    max,
                                ]
                            }
                        } else {
                            let w_src = a_s * (max - b_px[3]);
                            let w_both = a_s * b_px[3];
                            let w_base = b_px[3] * (max - a_s);
                            let w_out = w_src + w_both + w_base;
                            let a_out = ref_round_div(w_out, max);
                            [
                                ref_round_div(
                                    t_px[0] * w_src + bl[0] * w_both + b_px[0] * w_base,
                                    w_out,
                                ),
                                ref_round_div(
                                    t_px[1] * w_src + bl[1] * w_both + b_px[1] * w_base,
                                    w_out,
                                ),
                                ref_round_div(
                                    t_px[2] * w_src + bl[2] * w_both + b_px[2] * w_base,
                                    w_out,
                                ),
                                a_out,
                            ]
                        }
                    }
                }
                LayerComposite::Atop => {
                    let a_s = ref_round_div(t_px[3] * o * m_val, D * D);
                    if a_s == 0 {
                        b_px
                    } else if b_px[3] == 0 {
                        [0, 0, 0, 0]
                    } else {
                        let bl = ref_blend_rgb(
                            p.mode,
                            [b_px[0], b_px[1], b_px[2]],
                            [t_px[0], t_px[1], t_px[2]],
                            max,
                        );
                        if a_s == max {
                            [bl[0], bl[1], bl[2], b_px[3]]
                        } else {
                            let inv = max - a_s;
                            [
                                ref_round_div(b_px[0] * inv + bl[0] * a_s, max),
                                ref_round_div(b_px[1] * inv + bl[1] * a_s, max),
                                ref_round_div(b_px[2] * inv + bl[2] * a_s, max),
                                b_px[3],
                            ]
                        }
                    }
                }
                LayerComposite::Mix => {
                    let tp = ref_round_div(o * m_val, D);
                    if tp == 0 {
                        b_px
                    } else if tp == D {
                        t_px
                    } else {
                        let s0 = D - tp;
                        let s1 = tp;
                        let wb = b_px[3] * s0;
                        let wt = t_px[3] * s1;
                        let w_out = wb + wt;
                        let a_out = ref_round_div(w_out, D);
                        if a_out == 0 || w_out == 0 {
                            [0, 0, 0, 0]
                        } else {
                            [
                                ref_round_div(b_px[0] * wb + t_px[0] * wt, w_out),
                                ref_round_div(b_px[1] * wb + t_px[1] * wt, w_out),
                                ref_round_div(b_px[2] * wb + t_px[2] * wt, w_out),
                                a_out,
                            ]
                        }
                    }
                }
            };
            let off = ((y * bw + x) as usize) * bpp;
            match out_fmt {
                PixelFormat::Gray8 => out[off] = res[0] as u8,
                PixelFormat::GrayA8 => {
                    out[off] = res[0] as u8;
                    out[off + 1] = res[3] as u8;
                }
                PixelFormat::Rgb8 => {
                    out[off] = res[0] as u8;
                    out[off + 1] = res[1] as u8;
                    out[off + 2] = res[2] as u8;
                }
                PixelFormat::Rgba8 => {
                    out[off] = res[0] as u8;
                    out[off + 1] = res[1] as u8;
                    out[off + 2] = res[2] as u8;
                    out[off + 3] = res[3] as u8;
                }
                PixelFormat::Gray16 => {
                    out[off..off + 2].copy_from_slice(&(res[0] as u16).to_le_bytes());
                }
                PixelFormat::GrayA16 => {
                    out[off..off + 2].copy_from_slice(&(res[0] as u16).to_le_bytes());
                    out[off + 2..off + 4].copy_from_slice(&(res[3] as u16).to_le_bytes());
                }
                PixelFormat::Rgb16 => {
                    out[off..off + 2].copy_from_slice(&(res[0] as u16).to_le_bytes());
                    out[off + 2..off + 4].copy_from_slice(&(res[1] as u16).to_le_bytes());
                    out[off + 4..off + 6].copy_from_slice(&(res[2] as u16).to_le_bytes());
                }
                PixelFormat::Rgba16 => {
                    out[off..off + 2].copy_from_slice(&(res[0] as u16).to_le_bytes());
                    out[off + 2..off + 4].copy_from_slice(&(res[1] as u16).to_le_bytes());
                    out[off + 4..off + 6].copy_from_slice(&(res[2] as u16).to_le_bytes());
                    out[off + 6..off + 8].copy_from_slice(&(res[3] as u16).to_le_bytes());
                }
                PixelFormat::Indexed8 => unreachable!(),
            }
        }
    }
    raster_from_bytes(bw, bh, out_fmt, &out)
}

fn img_val(px: Raster) -> Value {
    Value::Image(Arc::new(Image {
        px,
        meta: ImageMeta::default(),
    }))
}

fn blend_graph(p: &BlendParams, has_mask: bool, v: u16) -> Graph {
    let mut inputs = vec![
        InputSlot {
            id: InputId(0),
            role: InputRole::Primary,
            decode: DecodeOptions::default(),
        },
        InputSlot {
            id: InputId(1),
            role: InputRole::Fixed {
                hash: Digest([1; 32]),
            },
            decode: DecodeOptions::default(),
        },
    ];
    let mut node_inputs = vec![
        PortRef::Input { id: InputId(0) },
        PortRef::Input { id: InputId(1) },
    ];
    if has_mask {
        inputs.push(InputSlot {
            id: InputId(2),
            role: InputRole::Fixed {
                hash: Digest([2; 32]),
            },
            decode: DecodeOptions::default(),
        });
        node_inputs.push(PortRef::Input { id: InputId(2) });
    }
    Graph {
        schema: SCHEMA,
        rules: RULES,
        inputs,
        nodes: vec![Node {
            id: NodeId(1),
            op: "layer.blend".into(),
            v,
            params: serde_json::to_value(p).unwrap(),
            inputs: node_inputs,
            seed: 0,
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
    }
}

fn run_blend(
    engine: &Engine,
    base: Raster,
    top: Raster,
    mask: Option<Raster>,
    p: &BlendParams,
) -> Raster {
    let g = blend_graph(p, mask.is_some(), 2);
    let mut shapes = BTreeMap::new();
    let mut vals = BTreeMap::new();
    let bv = img_val(base);
    let tv = img_val(top);
    shapes.insert(InputId(0), bv.shape());
    shapes.insert(InputId(1), tv.shape());
    vals.insert(
        InputId(0),
        InputValue {
            value: bv,
            source: Digest([10; 32]),
        },
    );
    vals.insert(
        InputId(1),
        InputValue {
            value: tv,
            source: Digest([11; 32]),
        },
    );
    if let Some(m) = mask {
        let mv = img_val(m);
        shapes.insert(InputId(2), mv.shape());
        vals.insert(
            InputId(2),
            InputValue {
                value: mv,
                source: Digest([12; 32]),
            },
        );
    }
    let plan = engine.compile(&g, &shapes).unwrap();
    let rendered = engine.render(&plan, &vals, &NoMonitor).unwrap();
    match &rendered.outputs[0].value {
        Value::Image(im) => im.px.clone(),
        other => panic!("画像以外: {other:?}"),
    }
}

fn gen_noise(w: u32, h: u32, fmt: PixelFormat, seed: u64) -> Raster {
    match (InputGen::Noise { w, h, fmt, seed }).generate().unwrap() {
        Value::Image(im) => im.px.clone(),
        _ => unreachable!(),
    }
}

// =========================================================================
// E72-1：全 20 合成モード × 3 種 composite × 全形式・境界の参照一致＆決定性
// =========================================================================

#[test]
fn e72_1_all_20_modes_match_reference_and_determinism() {
    let engine = Engine::new().unwrap();
    assert_eq!(LayerBlendMode::ALL.len(), 20);

    // 8bit RGBA（0/0・端値・半透明を含む）＋ 16bit RGBA ＋ Gray8/Gray16 ＋ Indexed8
    let base_rgba8 = gen_noise(32, 24, PixelFormat::Rgba8, 701);
    let top_rgba8 = gen_noise(24, 20, PixelFormat::Rgba8, 702);
    let mask_gray8 = gen_noise(28, 22, PixelFormat::Gray8, 703);

    // 0/0・M/0・0/M・半透明境界ピクセルを手組みした 8bit & 16bit テスト画像
    let mut corner8_b = Vec::new();
    let mut corner8_t = Vec::new();
    let vals8 = [0u8, 1, 127, 128, 179, 254, 255];
    for &bv in &vals8 {
        for &tv in &vals8 {
            corner8_b.extend_from_slice(&[bv, 255 - bv, bv / 2, if bv == 0 { 0 } else { bv }]);
            corner8_t.extend_from_slice(&[tv, tv / 2, 255 - tv, if tv == 0 { 255 } else { tv }]);
        }
    }
    let c8_b = raster_from_bytes(7, 7, PixelFormat::Rgba8, &corner8_b);
    let c8_t = raster_from_bytes(7, 7, PixelFormat::Rgba8, &corner8_t);

    let mut corner16_b = Vec::new();
    let mut corner16_t = Vec::new();
    let vals16 = [0u16, 1, 32_767, 32_768, 45_999, 65_534, 65_535];
    for &bv in &vals16 {
        for &tv in &vals16 {
            for v in [bv, 65_535 - bv, bv / 2, if bv == 0 { 0 } else { bv }] {
                corner16_b.extend_from_slice(&v.to_le_bytes());
            }
            for v in [tv, tv / 2, 65_535 - tv, if tv == 0 { 65_535 } else { tv }] {
                corner16_t.extend_from_slice(&v.to_le_bytes());
            }
        }
    }
    let c16_b = raster_from_bytes(7, 7, PixelFormat::Rgba16, &corner16_b);
    let c16_t = raster_from_bytes(7, 7, PixelFormat::Rgba16, &corner16_t);

    let gray8_b = gen_noise(16, 12, PixelFormat::Gray8, 704);
    let gray16_t = gen_noise(16, 12, PixelFormat::Gray16, 705);

    let blend_op = engine
        .registry()
        .all()
        .into_iter()
        .find(|o| o.id() == "layer.blend" && o.version() == 2)
        .unwrap();

    for &mode in LayerBlendMode::ALL {
        for composite in [LayerComposite::Over, LayerComposite::Atop] {
            // 1. コーナー 8bit（0/0 境界含む）
            let p_c8 = BlendParams {
                mode,
                opacity: 0.73,
                offset: IPoint { x: 0, y: 0 },
                composite,
            };
            let got = run_blend(&engine, c8_b.clone(), c8_t.clone(), None, &p_c8);
            let want = ref_blend_image(&c8_b, &c8_t, None, &p_c8);
            assert_eq!(
                raster_to_bytes(&got),
                raster_to_bytes(&want),
                "8bit コーナー不一致: {mode:?} {composite:?}"
            );

            // 2. コーナー 16bit（0/0 境界＋u64 非オーバーフロー含む）
            let p_c16 = BlendParams {
                mode,
                opacity: 1.0,
                offset: IPoint { x: 0, y: 0 },
                composite,
            };
            let got16 = run_blend(&engine, c16_b.clone(), c16_t.clone(), None, &p_c16);
            let want16 = ref_blend_image(&c16_b, &c16_t, None, &p_c16);
            assert_eq!(
                raster_to_bytes(&got16),
                raster_to_bytes(&want16),
                "16bit コーナー不一致: {mode:?} {composite:?}"
            );

            // 3. オフセット＋マスク＋半透明
            let p_off = BlendParams {
                mode,
                opacity: 0.65,
                offset: IPoint { x: -5, y: 7 },
                composite,
            };
            let got_off = run_blend(
                &engine,
                base_rgba8.clone(),
                top_rgba8.clone(),
                Some(mask_gray8.clone()),
                &p_off,
            );
            let want_off = ref_blend_image(&base_rgba8, &top_rgba8, Some(&mask_gray8), &p_off);
            assert_eq!(
                raster_to_bytes(&got_off),
                raster_to_bytes(&want_off),
                "offset+mask 不一致: {mode:?} {composite:?}"
            );

            // 4. Gray8 + Gray16 → Gray16（HSL 4 種含めグレー出力維持）
            let p_gray = BlendParams {
                mode,
                opacity: 0.8,
                offset: IPoint { x: 2, y: -1 },
                composite,
            };
            let got_g = run_blend(&engine, gray8_b.clone(), gray16_t.clone(), None, &p_gray);
            let want_g = ref_blend_image(&gray8_b, &gray16_t, None, &p_gray);
            assert_eq!(got_g.format(), PixelFormat::Gray16);
            assert_eq!(
                raster_to_bytes(&got_g),
                raster_to_bytes(&want_g),
                "Gray8+Gray16 不一致: {mode:?} {composite:?}"
            );
        }

        // numeric_for の検証
        let num = blend_op
            .numeric(&json!({ "mode": mode, "opacity": 0.5, "composite": "over" }))
            .unwrap();
        assert_eq!(
            num,
            if mode.is_float() {
                Numeric::Float
            } else {
                Numeric::Exact
            },
            "numeric_for({mode:?})"
        );
        // opacity == 0 は浮動小数モードでも Numeric::Exact
        assert_eq!(
            blend_op
                .numeric(&json!({ "mode": mode, "opacity": 0.0, "composite": "over" }))
                .unwrap(),
            Numeric::Exact
        );
    }

    // タイル跨ぎ（300×280）で apply == apply_region（E18）かつ 1/3/16 スレッド一致（E32）
    let big_b = gen_noise(300, 280, PixelFormat::Rgba8, 710);
    let big_t = gen_noise(300, 280, PixelFormat::Rgba8, 711);
    let pool1 = rayon::ThreadPoolBuilder::new()
        .num_threads(1)
        .build()
        .unwrap();
    let pool3 = rayon::ThreadPoolBuilder::new()
        .num_threads(3)
        .build()
        .unwrap();
    let pool16 = rayon::ThreadPoolBuilder::new()
        .num_threads(16)
        .build()
        .unwrap();
    for (mode, composite) in [
        (LayerBlendMode::Multiply, LayerComposite::Over),
        (LayerBlendMode::SoftLight, LayerComposite::Over),
        (LayerBlendMode::Luminosity, LayerComposite::Atop),
        (LayerBlendMode::Normal, LayerComposite::Mix),
    ] {
        let p = BlendParams {
            mode,
            opacity: 0.7,
            offset: IPoint { x: 0, y: 0 },
            composite,
        };
        let r1 = pool1.install(|| run_blend(&engine, big_b.clone(), big_t.clone(), None, &p));
        let r3 = pool3.install(|| run_blend(&engine, big_b.clone(), big_t.clone(), None, &p));
        let r16 = pool16.install(|| run_blend(&engine, big_b.clone(), big_t.clone(), None, &p));
        assert_eq!(
            raster_to_bytes(&r1),
            raster_to_bytes(&r3),
            "1 vs 3: {mode:?} {composite:?}"
        );
        assert_eq!(
            raster_to_bytes(&r1),
            raster_to_bytes(&r16),
            "1 vs 16: {mode:?} {composite:?}"
        );
        // 範囲描画（右下タイルのみ）と全描画のビット一致
        let g = blend_graph(&p, false, 2);
        let bv = img_val(big_b.clone());
        let tv = img_val(big_t.clone());
        let shapes = BTreeMap::from([(InputId(0), bv.shape()), (InputId(1), tv.shape())]);
        let plan = engine.compile(&g, &shapes).unwrap();
        let mut cache = NodeCache::new(64 << 20);
        let f_inputs = BTreeMap::from([
            (
                InputId(0),
                FingerprintedInput::new(bv, Digest([1; 32])).unwrap(),
            ),
            (
                InputId(1),
                FingerprintedInput::new(tv, Digest([2; 32])).unwrap(),
            ),
        ]);
        let rect = IRect::new(256, 256, 44, 24);
        let req = AreaRequest {
            output: OutputId(0),
            area: Area::rect(0, rect),
        };
        let partial = pool3.install(|| {
            engine
                .render_area(&plan, &f_inputs, &mut cache, &req, None, &NoMonitor)
                .unwrap()
        });
        assert_eq!(partial.stats.fallbacks, 0);
        let mut full_buf = vec![0u8; (rect.w * rect.h * 4) as usize];
        let mut part_buf = vec![0u8; (rect.w * rect.h * 4) as usize];
        r1.read_rect(rect, &mut full_buf).unwrap();
        partial.value.read_rect(0, rect, &mut part_buf).unwrap();
        assert_eq!(part_buf, full_buf, "E18 tile(1,1) {mode:?} {composite:?}");
    }
}

// =========================================================================
// E72-2（監査 C1）：ClipColor IEEE 754 `0.0/0.0 = NaN` 防止の全数検証
// =========================================================================

#[test]
fn e72_2_clip_color_nan_guard_exhaustive_gray_8bit_and_16bit() {
    let engine = Engine::new().unwrap();

    // 1. 8bit 全 256 階調の無彩色グレー (v, v, v)（179 を含む）× 目標輝度 0・255
    let mut g8_bytes = Vec::with_capacity(256 * 4);
    let mut black8 = vec![0u8; 256 * 4];
    let mut white8 = vec![255u8; 256 * 4];
    for v in 0..=255u8 {
        g8_bytes.extend_from_slice(&[v, v, v, 255]);
        black8[(v as usize) * 4 + 3] = 255;
        white8[(v as usize) * 4 + 3] = 255;
    }
    let gray8 = raster_from_bytes(256, 1, PixelFormat::Rgba8, &g8_bytes);
    let blk8 = raster_from_bytes(256, 1, PixelFormat::Rgba8, &black8);
    let wht8 = raster_from_bytes(256, 1, PixelFormat::Rgba8, &white8);

    // 実際に 8bit 階調の中で IEEE 754 Lum(v,v,v) > v と < v の両方向が起きることを明示確認
    let u8_over = (0..=255u8)
        .filter(|&v| {
            let vf = f64::from(v) / 255.0;
            0.3 * vf + 0.59 * vf + 0.11 * vf > vf
        })
        .count();
    let u8_under = (0..=255u8)
        .filter(|&v| {
            let vf = f64::from(v) / 255.0;
            0.3 * vf + 0.59 * vf + 0.11 * vf < vf
        })
        .count();
    assert!(
        u8_over > 0 && u8_under > 0,
        "8bit で IEEE 754 Lum(v,v,v) > v ({u8_over}) と < v ({u8_under}) の両方が起きること"
    );

    for mode in [
        LayerBlendMode::Hue,
        LayerBlendMode::Saturation,
        LayerBlendMode::Color,
        LayerBlendMode::Luminosity,
    ] {
        let p = BlendParams {
            mode,
            opacity: 1.0,
            offset: IPoint { x: 0, y: 0 },
            composite: LayerComposite::Over,
        };
        let to_black = run_blend(&engine, gray8.clone(), blk8.clone(), None, &p);
        let to_white = run_blend(&engine, gray8.clone(), wht8.clone(), None, &p);
        let ref_black = ref_blend_image(&gray8, &blk8, None, &p);
        let ref_white = ref_blend_image(&gray8, &wht8, None, &p);
        assert_eq!(
            raster_to_bytes(&to_black),
            raster_to_bytes(&ref_black),
            "8bit black {mode:?}"
        );
        assert_eq!(
            raster_to_bytes(&to_white),
            raster_to_bytes(&ref_white),
            "8bit white {mode:?}"
        );
        if mode == LayerBlendMode::Luminosity {
            // 全画素が純黒 [0,0,0,255]・純白 [255,255,255,255]（白の純黒化 NaN バグ 0 件）
            assert_eq!(raster_to_bytes(&to_black), black8);
            assert_eq!(raster_to_bytes(&to_white), white8);
        }
    }

    // 2. 16bit 全 65,536 階調の無彩色グレー (v, v, v) を 256×256 1 枚に敷き詰めて全数検証
    let mut g16 = Vec::with_capacity(65_536 * 8);
    let mut b16 = Vec::with_capacity(65_536 * 8);
    let mut w16 = Vec::with_capacity(65_536 * 8);
    let mut u16_over_lum_count = 0usize;
    for v in 0..=65_535u16 {
        let vf = f64::from(v) / 65_535.0;
        if 0.3 * vf + 0.59 * vf + 0.11 * vf > vf {
            u16_over_lum_count += 1;
        }
        let vb = v.to_le_bytes();
        let mb = 65_535u16.to_le_bytes();
        g16.extend_from_slice(&[vb[0], vb[1], vb[0], vb[1], vb[0], vb[1], mb[0], mb[1]]);
        b16.extend_from_slice(&[0, 0, 0, 0, 0, 0, mb[0], mb[1]]);
        w16.extend_from_slice(&[mb[0], mb[1], mb[0], mb[1], mb[0], mb[1], mb[0], mb[1]]);
    }
    assert!(
        u16_over_lum_count > 0,
        "16bit で IEEE 754 Lum(v,v,v) > v となる階調を実際に検証していること"
    );
    let gray16 = raster_from_bytes(256, 256, PixelFormat::Rgba16, &g16);
    let blk16 = raster_from_bytes(256, 256, PixelFormat::Rgba16, &b16);
    let wht16 = raster_from_bytes(256, 256, PixelFormat::Rgba16, &w16);
    let p_lum = BlendParams {
        mode: LayerBlendMode::Luminosity,
        opacity: 1.0,
        offset: IPoint { x: 0, y: 0 },
        composite: LayerComposite::Over,
    };
    let out_b16 = run_blend(&engine, gray16.clone(), blk16.clone(), None, &p_lum);
    let out_w16 = run_blend(&engine, gray16.clone(), wht16.clone(), None, &p_lum);
    assert_eq!(
        raster_to_bytes(&out_b16),
        b16,
        "16bit 全 65536 階調 → 純黒 NaN なし"
    );
    assert_eq!(
        raster_to_bytes(&out_w16),
        w16,
        "16bit 全 65536 階調 → 純白 NaN なし"
    );

    // 3. 高彩度コーナー × 極端輝度（Color モードで base 輝度 0 / 65535）
    let p_col = BlendParams {
        mode: LayerBlendMode::Color,
        opacity: 1.0,
        offset: IPoint { x: 0, y: 0 },
        composite: LayerComposite::Over,
    };
    let sat_corners = [
        [255u8, 0, 0, 255],
        [0, 255, 0, 255],
        [0, 0, 255, 255],
        [255, 255, 0, 255],
        [0, 255, 255, 255],
        [255, 0, 255, 255],
        [255, 255, 255, 255],
        [0, 0, 0, 255],
    ];
    let mut sb = Vec::new();
    let mut tb = Vec::new();
    let mut tw = Vec::new();
    for c in sat_corners {
        sb.extend_from_slice(&c);
        tb.extend_from_slice(&[0, 0, 0, 255]);
        tw.extend_from_slice(&[255, 255, 255, 255]);
    }
    let sat_r = raster_from_bytes(8, 1, PixelFormat::Rgba8, &sb);
    let blk_r = raster_from_bytes(8, 1, PixelFormat::Rgba8, &tb);
    let wht_r = raster_from_bytes(8, 1, PixelFormat::Rgba8, &tw);
    assert_eq!(
        raster_to_bytes(&run_blend(
            &engine,
            blk_r.clone(),
            sat_r.clone(),
            None,
            &p_col
        )),
        tb
    );
    assert_eq!(
        raster_to_bytes(&run_blend(
            &engine,
            wht_r.clone(),
            sat_r.clone(),
            None,
            &p_col
        )),
        tw
    );
}

// =========================================================================
// E72-3（監査 C2/C3）：composite = "atop" / "mix" の全不変条件
// =========================================================================

#[test]
fn e72_3_composite_atop_and_mix_invariants() {
    let engine = Engine::new().unwrap();

    // --- (A) atop: base Tile::Zero O(1) 短絡、α_b == 0 → [0,0,0,0]、top Tile::Zero 共有 ---
    let zero_base = Raster::zeroed(300, 300, PixelFormat::Rgba8, None).unwrap();
    let solid_top = raster_from_bytes(300, 300, PixelFormat::Rgba8, &vec![200u8; 300 * 300 * 4]);
    let p_atop = BlendParams {
        mode: LayerBlendMode::Multiply,
        opacity: 0.9,
        offset: IPoint { x: 0, y: 0 },
        composite: LayerComposite::Atop,
    };
    let out_atop = run_blend(&engine, zero_base.clone(), solid_top.clone(), None, &p_atop);
    assert!(out_atop.is_zero_tile(0, 0));
    assert!(out_atop.is_zero_tile(1, 1));
    assert_eq!(raster_to_bytes(&out_atop), vec![0u8; 300 * 300 * 4]);

    // α_b == 0 でも非ゼロ RGB を持つ Straight Alpha base に a_s > 0 を atop → [0,0,0,0]
    let straight_zero_alpha = raster_from_bytes(
        2,
        2,
        PixelFormat::Rgba8,
        &[
            50, 60, 70, 0, 100, 110, 120, 200, 10, 20, 30, 0, 200, 150, 100, 255,
        ],
    );
    let opaque_top2 = raster_from_bytes(2, 2, PixelFormat::Rgba8, &[128u8; 16]);
    let out_atop2 = run_blend(
        &engine,
        straight_zero_alpha.clone(),
        opaque_top2.clone(),
        None,
        &p_atop,
    );
    let want_atop2 = ref_blend_image(&straight_zero_alpha, &opaque_top2, None, &p_atop);
    let out_atop2_bytes = raster_to_bytes(&out_atop2);
    assert_eq!(out_atop2_bytes, raster_to_bytes(&want_atop2));
    assert_eq!(&out_atop2_bytes[0..4], &[0, 0, 0, 0]);
    assert_eq!(&out_atop2_bytes[8..12], &[0, 0, 0, 0]);

    // --- (B) mix: mode != normal / offset != (0, 0) を BadParams で拒否 ---
    let shapes_same = BTreeMap::from([
        (
            InputId(0),
            Shape::Image {
                w: Dim::Exact(100),
                h: Dim::Exact(100),
                fmt: PixelFormat::Rgba8,
            },
        ),
        (
            InputId(1),
            Shape::Image {
                w: Dim::Exact(100),
                h: Dim::Exact(100),
                fmt: PixelFormat::Rgba8,
            },
        ),
    ]);
    for bad in [
        BlendParams {
            mode: LayerBlendMode::Multiply,
            opacity: 1.0,
            offset: IPoint { x: 0, y: 0 },
            composite: LayerComposite::Mix,
        },
        BlendParams {
            mode: LayerBlendMode::Normal,
            opacity: 1.0,
            offset: IPoint { x: 1, y: 0 },
            composite: LayerComposite::Mix,
        },
    ] {
        let g = blend_graph(&bad, false, 2);
        let issues = engine.compile(&g, &shapes_same).err().expect("must reject");
        assert!(
            issues.0.iter().any(|i| i.code == IssueCode::BadParams),
            "mix 不正引数拒否: {bad:?} => {issues:?}"
        );
    }

    // --- (C) mix: top == Tile::Zero（グループ内消去）で base 素通し禁止 ---
    let filled_base = raster_from_bytes(300, 300, PixelFormat::Rgba8, &vec![220u8; 300 * 300 * 4]);
    let erased_top = Raster::zeroed(300, 300, PixelFormat::Rgba8, None).unwrap();

    // t_p == 1.0（マスクなし）→ 出力全体が Tile::Zero 共有
    let p_mix_full = BlendParams {
        mode: LayerBlendMode::Normal,
        opacity: 1.0,
        offset: IPoint { x: 0, y: 0 },
        composite: LayerComposite::Mix,
    };
    let out_erased = run_blend(
        &engine,
        filled_base.clone(),
        erased_top.clone(),
        None,
        &p_mix_full,
    );
    assert!(
        out_erased.is_zero_tile(0, 0),
        "mix t=1 で erased top が素通しされず Tile::Zero"
    );
    assert!(out_erased.is_zero_tile(1, 1));
    assert_eq!(raster_to_bytes(&out_erased), vec![0u8; 300 * 300 * 4]);

    // t_p == 0.5 → base の α が半減し RGB は黒フリンジなしで維持
    let p_mix_half = BlendParams {
        mode: LayerBlendMode::Normal,
        opacity: 0.5,
        offset: IPoint { x: 0, y: 0 },
        composite: LayerComposite::Mix,
    };
    let out_half = run_blend(
        &engine,
        filled_base.clone(),
        erased_top.clone(),
        None,
        &p_mix_half,
    );
    let want_half = ref_blend_image(&filled_base, &erased_top, None, &p_mix_half);
    let out_half_bytes = raster_to_bytes(&out_half);
    assert_eq!(out_half_bytes, raster_to_bytes(&want_half));
    // RGB は元の 220 を維持（黒フリンジゼロ）、α は 220 * 0.5 = 110
    assert_eq!(&out_half_bytes[0..4], &[220, 220, 220, 110]);

    // --- (D) mix: 不透明形式維持条件（同寸以上のみ維持、小さい top はアルファ昇格＋E31 delta 健全） ---
    let rgb_100 = raster_from_bytes(100, 100, PixelFormat::Rgb8, &vec![180u8; 100 * 100 * 3]);
    let rgb_100_top = raster_from_bytes(100, 100, PixelFormat::Rgb8, &vec![90u8; 100 * 100 * 3]);
    let rgb_50_top = raster_from_bytes(50, 50, PixelFormat::Rgb8, &vec![90u8; 50 * 50 * 3]);

    let out_same_opaque = run_blend(
        &engine,
        rgb_100.clone(),
        rgb_100_top.clone(),
        None,
        &p_mix_half,
    );
    assert_eq!(
        out_same_opaque.format(),
        PixelFormat::Rgb8,
        "同寸不透明同士の mix は Rgb8 維持"
    );
    let out_small_top = run_blend(
        &engine,
        rgb_100.clone(),
        rgb_50_top.clone(),
        None,
        &p_mix_half,
    );
    assert_eq!(
        out_small_top.format(),
        PixelFormat::Rgba8,
        "小さい不透明 top の mix は Rgba8 へ昇格"
    );
    let want_small_top = ref_blend_image(&rgb_100, &rgb_50_top, None, &p_mix_half);
    let out_small_bytes = raster_to_bytes(&out_small_top);
    assert_eq!(out_small_bytes, raster_to_bytes(&want_small_top));
    // top の外側 (75, 75) のアルファが減衰していること（o = 32768, D - t_p = 32767 → round(255 * 32767 / 65535) = 127）
    let px75_off = (75 * 100 + 75) * 4;
    assert_eq!(
        &out_small_bytes[px75_off..px75_off + 4],
        &[180, 180, 180, 127]
    );

    // E31 delta：opacity 0.0 → 0.5 で [50, 100) の範囲も取りこぼさない
    let p_mix_zero = BlendParams {
        mode: LayerBlendMode::Normal,
        opacity: 0.0,
        offset: IPoint { x: 0, y: 0 },
        composite: LayerComposite::Mix,
    };
    let g_zero = blend_graph(&p_mix_zero, false, 2);
    let g_half = blend_graph(&p_mix_half, false, 2);
    let f_in_small = BTreeMap::from([
        (
            InputId(0),
            FingerprintedInput::new(img_val(rgb_100.clone()), Digest([20; 32])).unwrap(),
        ),
        (
            InputId(1),
            FingerprintedInput::new(img_val(rgb_50_top.clone()), Digest([21; 32])).unwrap(),
        ),
    ]);
    let s_small = BTreeMap::from([
        (InputId(0), f_in_small[&InputId(0)].value.shape()),
        (InputId(1), f_in_small[&InputId(1)].value.shape()),
    ]);
    let plan_zero = engine.compile(&g_zero, &s_small).unwrap();
    let plan_half = engine.compile(&g_half, &s_small).unwrap();
    let delta = engine
        .delta(&plan_zero, &f_in_small, &plan_half, &f_in_small)
        .unwrap();
    let out_area = &delta.outputs[0].1;
    // base(100×100) 全体（[50, 100) を含む）を覆っていること
    let want_cover = Area::rect(0, IRect::new(0, 0, 100, 100));
    match out_area {
        Area::All => {}
        Area::Pixels(map) => {
            let rects = map.get(&0).expect("フレーム 0 の変更領域");
            let covered = rects.is_whole()
                || rects
                    .rects()
                    .iter()
                    .any(|r| r.x <= 50 && r.y <= 50 && r.right() >= 100 && r.bottom() >= 100);
            assert!(
                covered,
                "mix delta が top 外 [50,100) を取りこぼした: {out_area:?} vs {want_cover:?}"
            );
        }
        other => panic!("mix opacity 0→0.5 で不正な delta になった: {other:?}"),
    }

    // --- (E) mix: 端タイル異サイズ（base=300×300, top=260×260）で ShareTile パニックなし ---
    let base_300 = gen_noise(300, 300, PixelFormat::Rgba8, 720);
    let top_260 = gen_noise(260, 260, PixelFormat::Rgba8, 721);
    let out_edge = run_blend(
        &engine,
        base_300.clone(),
        top_260.clone(),
        None,
        &p_mix_full,
    );
    let want_edge = ref_blend_image(&base_300, &top_260, None, &p_mix_full);
    assert_eq!(raster_to_bytes(&out_edge), raster_to_bytes(&want_edge));
    // タイル (0, 0) は両方 256×256 なのでゼロコピー共有されていること
    assert!(out_edge.shares_tile(&top_260, 0, 0));

    // 同寸 300×300 なら端タイル (1, 1) もゼロコピー共有
    let top_300 = gen_noise(300, 300, PixelFormat::Rgba8, 722);
    let out_same300 = run_blend(
        &engine,
        base_300.clone(),
        top_300.clone(),
        None,
        &p_mix_full,
    );
    assert!(out_same300.shares_tile(&top_300, 0, 0));
    assert!(out_same300.shares_tile(&top_300, 1, 1));
    assert_eq!(raster_to_bytes(&out_same300), raster_to_bytes(&top_300));

    // --- (F) mix: 不透明同士 + 曖昧な Dim::AtMost は infer で BadInput 拒否（check_node_shape Internal 防止） ---
    let shapes_ambig = BTreeMap::from([
        (
            InputId(0),
            Shape::Image {
                w: Dim::Exact(100),
                h: Dim::Exact(100),
                fmt: PixelFormat::Rgb8,
            },
        ),
        (
            InputId(1),
            Shape::Image {
                w: Dim::AtMost(100),
                h: Dim::AtMost(100),
                fmt: PixelFormat::Rgb8,
            },
        ),
    ]);
    let g_mix = blend_graph(&p_mix_half, false, 2);
    let ambig_issues = engine
        .compile(&g_mix, &shapes_ambig)
        .err()
        .expect("must reject");
    assert!(
        ambig_issues.0.iter().any(|i| i.code == IssueCode::BadInput),
        "曖昧な AtMost 不透明同士は BadInput で安全拒否: {ambig_issues:?}"
    );
    // アルファ付き AtMost は問題なく Rgba8 推論通過
    let shapes_alpha_atmost = BTreeMap::from([
        (
            InputId(0),
            Shape::Image {
                w: Dim::Exact(100),
                h: Dim::Exact(100),
                fmt: PixelFormat::Rgb8,
            },
        ),
        (
            InputId(1),
            Shape::Image {
                w: Dim::AtMost(100),
                h: Dim::AtMost(100),
                fmt: PixelFormat::Rgba8,
            },
        ),
    ]);
    let ok_plan = engine.compile(&g_mix, &shapes_alpha_atmost).unwrap();
    let ok_out = ok_plan
        .output_shapes()
        .into_iter()
        .find(|(id, _)| *id == OutputId(0))
        .map(|(_, s)| s);
    assert_eq!(
        ok_out,
        Some(Shape::Image {
            w: Dim::Exact(100),
            h: Dim::Exact(100),
            fmt: PixelFormat::Rgba8,
        })
    );

    // --- (G) 監査 C1 回帰：不透明形式（Rgb8/Gray8/Rgb16）の Tile::Zero（不透明黒）が
    //         composite = "mix" のアルファ付き出力昇格時に透明 [0,0,0,0] へ化けないこと ---
    let zero_mask = Raster::zeroed(64, 64, PixelFormat::Gray8, None).unwrap();
    let p_mix_masked = BlendParams {
        mode: LayerBlendMode::Normal,
        opacity: 0.8,
        offset: IPoint { x: 0, y: 0 },
        composite: LayerComposite::Mix,
    };
    for (opaque_fmt, alpha_fmt, expect_alpha_nonzero) in [
        (PixelFormat::Rgb8, PixelFormat::Rgba8, true),
        (PixelFormat::Gray8, PixelFormat::GrayA8, true),
        (PixelFormat::Rgb16, PixelFormat::Rgba16, true),
    ] {
        let opaque_zero = Raster::zeroed(64, 64, opaque_fmt, None).unwrap();
        assert!(opaque_zero.is_zero_tile(0, 0));
        let alpha_noise = gen_noise(64, 64, alpha_fmt, 725);
        let small_opaque = gen_noise(32, 32, opaque_fmt, 726);

        // ① t_p == 0（opacity = 0.0）：base が不透明黒 Tile::Zero、top がアルファ付き（または小サイズ）
        for (label, top_r) in [
            ("alpha-top", &alpha_noise),
            ("small-opaque-top", &small_opaque),
        ] {
            let got = run_blend(
                &engine,
                opaque_zero.clone(),
                top_r.clone(),
                None,
                &p_mix_zero,
            );
            let want = ref_blend_image(&opaque_zero, top_r, None, &p_mix_zero);
            assert!(got.format().has_alpha(), "{opaque_fmt:?} {label}");
            assert_eq!(
                got.is_zero_tile(0, 0),
                !expect_alpha_nonzero,
                "t_p==0 で不透明黒 base が透明 Tile::Zero へ化けないこと: {opaque_fmt:?} {label}"
            );
            assert_eq!(
                raster_to_bytes(&got),
                raster_to_bytes(&want),
                "t_p==0 不透明黒参照一致: {opaque_fmt:?} {label}"
            );
        }

        // ② t_p == 0（mask = Tile::Zero）：base が不透明黒 Tile::Zero、top がアルファ付き
        let got_m0 = run_blend(
            &engine,
            opaque_zero.clone(),
            alpha_noise.clone(),
            Some(zero_mask.clone()),
            &p_mix_masked,
        );
        let want_m0 = ref_blend_image(&opaque_zero, &alpha_noise, Some(&zero_mask), &p_mix_masked);
        assert!(!got_m0.is_zero_tile(0, 0));
        assert_eq!(
            raster_to_bytes(&got_m0),
            raster_to_bytes(&want_m0),
            "mask==Zero で不透明黒 base が透明へ化けないこと: {opaque_fmt:?}"
        );

        // ③ t_p == D（opacity = 1.0・マスクなし）：base がアルファ付き、top が不透明黒 Tile::Zero
        let got_full = run_blend(
            &engine,
            alpha_noise.clone(),
            opaque_zero.clone(),
            None,
            &p_mix_full,
        );
        let want_full = ref_blend_image(&alpha_noise, &opaque_zero, None, &p_mix_full);
        assert!(got_full.format().has_alpha());
        assert!(
            !got_full.is_zero_tile(0, 0),
            "t_p==D で不透明黒 top が透明 Tile::Zero へ化けないこと: {opaque_fmt:?}"
        );
        assert_eq!(
            raster_to_bytes(&got_full),
            raster_to_bytes(&want_full),
            "t_p==D 不透明黒参照一致: {opaque_fmt:?}"
        );
    }
}

// =========================================================================
// E72-4：layer.blend v1 → v2 `Op::migrate(1)` 互換と不正 v1 拒否
// =========================================================================

#[test]
fn e72_4_migrate_v1_to_v2_and_reject_invalid_v1() {
    let engine = Engine::new().unwrap();

    // 1. 正当な v1 引数は移行通過し、v2 composite="over" と 1 ビット完全一致
    let v1_json = json!({
        "mode": "normal",
        "opacity": 0.6,
        "offset": { "x": 3, "y": -2 },
    });
    let base = gen_noise(24, 20, PixelFormat::Rgba8, 730);
    let top = gen_noise(16, 14, PixelFormat::Rgba8, 731);

    let mut g_v1 = blend_graph(
        &BlendParams {
            mode: LayerBlendMode::Normal,
            opacity: 0.6,
            offset: IPoint { x: 3, y: -2 },
            composite: LayerComposite::Over,
        },
        false,
        1,
    );
    g_v1.nodes[0].params = v1_json;

    let bv = img_val(base.clone());
    let tv = img_val(top.clone());
    let shapes = BTreeMap::from([(InputId(0), bv.shape()), (InputId(1), tv.shape())]);
    let vals = BTreeMap::from([
        (
            InputId(0),
            InputValue {
                value: bv,
                source: Digest([30; 32]),
            },
        ),
        (
            InputId(1),
            InputValue {
                value: tv,
                source: Digest([31; 32]),
            },
        ),
    ]);
    let p_v1 = engine.compile(&g_v1, &shapes).unwrap();
    let r_v1 = engine.render(&p_v1, &vals, &NoMonitor).unwrap();
    let r_v2 = run_blend(
        &engine,
        base,
        top,
        None,
        &BlendParams {
            mode: LayerBlendMode::Normal,
            opacity: 0.6,
            offset: IPoint { x: 3, y: -2 },
            composite: LayerComposite::Over,
        },
    );
    let Value::Image(im_v1) = &r_v1.outputs[0].value else {
        unreachable!();
    };
    assert_eq!(raster_to_bytes(&im_v1.px), raster_to_bytes(&r_v2));

    // 2. 不正 v1（composite 混入・非 normal mode・非オブジェクト）は UnknownVersion 拒否
    for bad_v1 in [
        json!({ "mode": "normal", "opacity": 1.0, "composite": "over" }),
        json!({ "mode": "multiply", "opacity": 1.0 }),
        json!({ "composite": "atop" }),
        json!(123),
    ] {
        let err = engine
            .registry()
            .resolve("layer.blend", 1, &bad_v1)
            .err()
            .expect("must reject invalid v1");
        assert_eq!(
            err.code,
            IssueCode::UnknownVersion,
            "v1 不正引数 {bad_v1} は UnknownVersion: {err:?}"
        );
    }

    // 3. EditSession で v1 ノードを引数編集すると v2 へ昇格する
    let mut sess =
        EditSession::open(&engine, &g_v1, Digest([32; 32]), HistoryLimits::default()).unwrap();
    sess.commit(
        &engine,
        Edit::SetParam {
            node: NodeId(1),
            key: "mode".into(),
            value: json!("multiply"),
        },
        CommitMode::Step,
    )
    .unwrap();
    let n = sess.head().node(NodeId(1)).unwrap();
    assert_eq!(n.v, 2);
    assert_eq!(n.params.to_value()["mode"], json!("multiply"));
    assert_eq!(n.params.to_value()["composite"], json!("over"));
}

// =========================================================================
// E72-5（監査 C5）：スキーマ 4→5・非描画 NodeMeta・delta == Area::Empty・0 ミス
// =========================================================================

#[test]
fn e72_5_schema5_node_meta_non_rendering_and_validation() {
    let engine = Engine::new().unwrap();
    const { assert!(SCHEMA >= 5) };

    // 1. スキーマ 4 JSON がスキーマ 5 へロスレス移行（meta: None）
    let schema4_json = json!({
        "schema": 4,
        "rules": 1,
        "inputs": [{ "id": 0, "role": { "type": "primary" }, "decode": {} }],
        "nodes": [{
            "id": 1,
            "op": "adjust.exposure",
            "v": 1,
            "params": { "ev": 0.5 },
            "inputs": [{ "from": "input", "id": 0 }],
            "seed": "0",
            "enabled": true
        }],
        "outputs": [{
            "id": 0,
            "from": { "from": "node", "id": 1 },
            "format": { "type": "keep" },
            "expand": { "type": "one" }
        }],
        "nextId": 2
    });
    let g = engine
        .load(&serde_json::to_vec(&schema4_json).unwrap())
        .unwrap();
    assert_eq!(g.schema, SCHEMA);
    assert_eq!(g.nodes[0].meta, None);

    // 2. 空正規化：meta: {} や meta: { name: "", locked: false } は None へ正規化
    let mut empty_meta_json = serde_json::to_value(&g).unwrap();
    empty_meta_json["nodes"][0]["meta"] = json!({ "name": "", "locked": false });
    let loaded_empty = engine
        .load(&serde_json::to_vec(&empty_meta_json).unwrap())
        .unwrap();
    assert_eq!(loaded_empty.nodes[0].meta, None);
    assert_eq!(
        loaded_empty.to_canonical_json().unwrap(),
        g.to_canonical_json().unwrap(),
        "空 NodeMeta 正規化後は meta なし JSON と 1 バイトまで一致"
    );

    // 3. 文字数・バイト数・制御文字の上限検証（doc::load / check_structure / SetNodeMeta すべて）
    let ok_128_jp: String = "あ".repeat(128); // 128 文字, 384 バイト <= 512
    let ok_128_emoji: String = "🎨".repeat(128); // 128 文字, 512 バイト == 512
    let bad_129_ascii: String = "a".repeat(129); // 129 文字 > 128
    let bad_ctrl_nl = "レイヤー\n1".to_string();
    let bad_ctrl_nul = "レイヤー\0".to_string();
    let bad_ctrl_c1 = "レイヤー\u{0085}".to_string();

    for ok_name in [&ok_128_jp, &ok_128_emoji] {
        let mut ok_j = serde_json::to_value(&g).unwrap();
        ok_j["nodes"][0]["meta"] = json!({ "name": ok_name, "locked": true, "role": "adjustment" });
        let loaded = engine.load(&serde_json::to_vec(&ok_j).unwrap()).unwrap();
        assert_eq!(
            loaded.nodes[0]
                .meta
                .as_ref()
                .and_then(|m| m.name.as_deref()),
            Some(ok_name.as_str())
        );
        // doc_parts 往復
        let parts = doc_parts::split(&loaded).unwrap();
        let map: BTreeMap<_, _> = parts
            .parts
            .iter()
            .map(|p| (p.digest, (p.kind, p.body.clone())))
            .collect();
        let joined = doc_parts::join(&parts.root, &map).unwrap();
        assert_eq!(joined, loaded.to_canonical_json().unwrap());
    }

    for bad_name in [&bad_129_ascii, &bad_ctrl_nl, &bad_ctrl_nul, &bad_ctrl_c1] {
        let mut bad_j = serde_json::to_value(&g).unwrap();
        bad_j["nodes"][0]["meta"] = json!({ "name": bad_name });
        match engine.load(&serde_json::to_vec(&bad_j).unwrap()) {
            Err(EngineError::Invalid(issues)) => {
                assert!(
                    issues.0.iter().any(|i| i.code == IssueCode::BadGraph),
                    "不正 name `{bad_name:?}` は BadGraph: {issues:?}"
                );
            }
            other => panic!("不正 name `{bad_name:?}` が通った: {other:?}"),
        }
    }

    // 4. Edit::SetNodeMeta：Plan::shares_node 維持・Engine::delta == Area::Empty・render_cached 0 ミス
    let img = InputGen::Noise {
        w: 128,
        h: 96,
        fmt: PixelFormat::Rgba8,
        seed: 740,
    }
    .generate()
    .unwrap();
    let shapes = BTreeMap::from([(InputId(0), img.shape())]);
    let f_inputs = BTreeMap::from([(
        InputId(0),
        FingerprintedInput::new(img, Digest([40; 32])).unwrap(),
    )]);

    let mut sess =
        EditSession::open(&engine, &g, Digest([41; 32]), HistoryLimits::default()).unwrap();
    let plan0 = engine.compile_snapshot(sess.head(), &shapes, None).unwrap();
    let mut cache = NodeCache::new(64 << 20);
    let _first = engine
        .render_cached(
            &plan0,
            &f_inputs,
            &mut cache,
            &RenderOptions {
                verify_hits: true,
                ..RenderOptions::default()
            },
            &NoMonitor,
        )
        .unwrap();
    let misses_before = cache.stats().misses;

    // 空 meta の設定は既に None なので noop
    let noop_c = sess
        .commit(
            &engine,
            Edit::SetNodeMeta {
                node: NodeId(1),
                meta: Some(NodeMeta {
                    name: Some(String::new()),
                    locked: false,
                    role: None,
                }),
            },
            CommitMode::Step,
        )
        .unwrap();
    assert!(noop_c.noop);
    assert!(!sess.is_dirty());

    // 不正名（制御文字）は BadGraph 拒否・状態無汚染
    let bad_c = sess.commit(
        &engine,
        Edit::SetNodeMeta {
            node: NodeId(1),
            meta: Some(NodeMeta {
                name: Some("bad\tname".into()),
                locked: false,
                role: None,
            }),
        },
        CommitMode::Step,
    );
    assert!(matches!(
        bad_c,
        Err(EngineError::Invalid(ref is)) if is.0.iter().any(|i| i.code == IssueCode::BadGraph)
    ));
    assert!(!sess.is_dirty());

    // 正常な SetNodeMeta：rev・dirty・Undo/Redo に乗るが描画計画・キャッシュ・delta は完全無変化
    let c1 = sess
        .commit(
            &engine,
            Edit::SetNodeMeta {
                node: NodeId(1),
                meta: Some(NodeMeta {
                    name: Some("露出調整".into()),
                    locked: true,
                    role: Some(LayerRole::Adjustment),
                }),
            },
            CommitMode::Step,
        )
        .unwrap();
    assert!(!c1.noop);
    assert!(sess.is_dirty());
    assert_eq!(
        sess.head().node(NodeId(1)).unwrap().meta,
        Some(&NodeMeta {
            name: Some("露出調整".into()),
            locked: true,
            role: Some(LayerRole::Adjustment),
        })
    );
    assert_eq!(
        sess.head().encoded_len(),
        sess.head().to_canonical_json().unwrap().len(),
        "SetNodeMeta 後も encoded_len が正規 JSON 長と一致"
    );

    let plan1 = engine
        .compile_snapshot(sess.head(), &shapes, Some(&plan0))
        .unwrap();
    assert!(
        plan1.shares_node(&plan0, NodeId(1)),
        "SetNodeMeta 後も PlannedNode が Arc 共有される"
    );
    let delta = engine.delta(&plan0, &f_inputs, &plan1, &f_inputs).unwrap();
    assert_eq!(
        delta.outputs,
        vec![(OutputId(0), Area::Empty)],
        "SetNodeMeta の Engine::delta は厳密に Area::Empty"
    );
    assert_eq!(delta.nodes.get(&NodeId(1)), Some(&Area::Empty));

    let second = engine
        .render_cached(
            &plan1,
            &f_inputs,
            &mut cache,
            &RenderOptions {
                verify_hits: true,
                ..RenderOptions::default()
            },
            &NoMonitor,
        )
        .unwrap();
    assert_eq!(
        cache.stats().misses,
        misses_before,
        "SetNodeMeta 後の再描画ミスは 0 回（100% キャッシュヒット）"
    );
    assert!(second.changed.per_output[0].1.is_empty());

    // Undo / Redo
    sess.undo().unwrap();
    assert_eq!(sess.head().node(NodeId(1)).unwrap().meta, None);
    assert!(!sess.is_dirty());
    sess.redo().unwrap();
    assert_eq!(
        sess.head()
            .node(NodeId(1))
            .unwrap()
            .meta
            .and_then(|m| m.name.as_deref()),
        Some("露出調整")
    );
}

// =========================================================================
// E72-6：Edit::SetMultiParams の原子性・Preview・Merge・ロールバック・Undo
// =========================================================================

#[test]
fn e72_6_edit_set_multi_params_atomic_preview_merge_and_rollback() {
    let engine = Engine::new().unwrap();
    let mut g = Graph::new_single();
    let resize_id = g
        .push_linear(
            "image.resize",
            1,
            json!({
                "width": { "px": 100 },
                "height": { "px": 100 },
                "filter": "bilinear"
            }),
            1,
        )
        .unwrap();
    let exp_id = g
        .push_linear("adjust.exposure", 1, json!({ "ev": 0.0 }), 2)
        .unwrap();

    let mut sess =
        EditSession::open(&engine, &g, Digest([50; 32]), HistoryLimits::default()).unwrap();

    // 1. 空 updates は noop
    let empty_c = sess
        .commit(
            &engine,
            Edit::SetMultiParams {
                updates: Vec::new(),
            },
            CommitMode::Step,
        )
        .unwrap();
    assert!(empty_c.noop);

    // 2. 複数ノード＋同一ノード 2 キーを 1 操作で更新（他のキー filter は維持）
    let c1 = sess
        .commit(
            &engine,
            Edit::SetMultiParams {
                updates: vec![
                    NodeParamUpdate {
                        node: resize_id,
                        key: "width".into(),
                        value: json!({ "px": 200 }),
                    },
                    NodeParamUpdate {
                        node: resize_id,
                        key: "height".into(),
                        value: json!({ "px": 150 }),
                    },
                    NodeParamUpdate {
                        node: exp_id,
                        key: "ev".into(),
                        value: json!(1.25),
                    },
                ],
            },
            CommitMode::Step,
        )
        .unwrap();
    assert!(!c1.noop);
    let r_p = sess.head().node(resize_id).unwrap().params.to_value();
    let e_p = sess.head().node(exp_id).unwrap().params.to_value();
    assert_eq!(r_p["width"], json!({ "px": 200 }));
    assert_eq!(r_p["height"], json!({ "px": 150 }));
    assert_eq!(r_p["filter"], json!("bilinear"));
    assert_eq!(e_p["ev"], json!(1.25));
    assert_eq!(
        sess.head().encoded_len(),
        sess.head().to_canonical_json().unwrap().len()
    );

    // 同一値再送は noop
    let same_c = sess
        .commit(
            &engine,
            Edit::SetMultiParams {
                updates: vec![
                    NodeParamUpdate {
                        node: resize_id,
                        key: "width".into(),
                        value: json!({ "px": 200 }),
                    },
                    NodeParamUpdate {
                        node: exp_id,
                        key: "ev".into(),
                        value: json!(1.25),
                    },
                ],
            },
            CommitMode::Step,
        )
        .unwrap();
    assert!(same_c.noop);

    // 1 回の Undo で全ノードが同時に戻る
    sess.undo().unwrap();
    assert_eq!(
        sess.head().node(resize_id).unwrap().params.to_value()["width"],
        json!({ "px": 100 })
    );
    assert_eq!(
        sess.head().node(exp_id).unwrap().params.to_value()["ev"],
        json!(0)
    );

    // 3. Merge：同一 (node, key) 集合（順不同）は 1 操作に合体し、元の値へ戻せば編集操作が消える
    let m1 = sess
        .commit(
            &engine,
            Edit::SetMultiParams {
                updates: vec![
                    NodeParamUpdate {
                        node: resize_id,
                        key: "width".into(),
                        value: json!({ "px": 120 }),
                    },
                    NodeParamUpdate {
                        node: exp_id,
                        key: "ev".into(),
                        value: json!(0.5),
                    },
                ],
            },
            CommitMode::Merge,
        )
        .unwrap();
    assert!(!m1.merged);
    let m2 = sess
        .commit(
            &engine,
            Edit::SetMultiParams {
                updates: vec![
                    NodeParamUpdate {
                        node: exp_id,
                        key: "ev".into(),
                        value: json!(0.75),
                    },
                    NodeParamUpdate {
                        node: resize_id,
                        key: "width".into(),
                        value: json!({ "px": 140 }),
                    },
                ],
            },
            CommitMode::Merge,
        )
        .unwrap();
    assert!(m2.merged, "順序違いの同一 (node, key) 集合も Merge 合体");
    // 元の値へ戻すと編集操作が消えて clean に戻る
    let m3 = sess
        .commit(
            &engine,
            Edit::SetMultiParams {
                updates: vec![
                    NodeParamUpdate {
                        node: resize_id,
                        key: "width".into(),
                        value: json!({ "px": 100 }),
                    },
                    NodeParamUpdate {
                        node: exp_id,
                        key: "ev".into(),
                        value: json!(0),
                    },
                ],
            },
            CommitMode::Merge,
        )
        .unwrap();
    assert!(m3.merged);
    assert!(!sess.is_dirty());
    assert!(!sess.can_undo());

    // 4. Preview → Cancel & Preview → CommitPreview
    let prev_rev = sess
        .preview(
            &engine,
            Edit::SetMultiParams {
                updates: vec![
                    NodeParamUpdate {
                        node: resize_id,
                        key: "width".into(),
                        value: json!({ "px": 180 }),
                    },
                    NodeParamUpdate {
                        node: exp_id,
                        key: "ev".into(),
                        value: json!(0.2),
                    },
                ],
            },
        )
        .unwrap();
    assert!(sess.is_provisional());
    assert_eq!(sess.rev(), prev_rev);
    sess.cancel_preview().unwrap();
    assert!(!sess.is_provisional());
    assert_eq!(
        sess.head().node(resize_id).unwrap().params.to_value()["width"],
        json!({ "px": 100 })
    );

    sess.preview(
        &engine,
        Edit::SetMultiParams {
            updates: vec![
                NodeParamUpdate {
                    node: resize_id,
                    key: "width".into(),
                    value: json!({ "px": 160 }),
                },
                NodeParamUpdate {
                    node: exp_id,
                    key: "ev".into(),
                    value: json!(0.4),
                },
            ],
        },
    )
    .unwrap();
    let committed = sess.commit_preview(CommitMode::Step).unwrap();
    assert!(!committed.noop);
    assert_eq!(
        sess.head().node(resize_id).unwrap().params.to_value()["width"],
        json!({ "px": 160 })
    );

    // 5. 原子的エラー拒否（重複 (node, key)・存在しないノード）：状態無汚染
    let before_json = sess.head().to_canonical_json().unwrap();
    let before_rev = sess.rev();

    let dup_err = sess.commit(
        &engine,
        Edit::SetMultiParams {
            updates: vec![
                NodeParamUpdate {
                    node: resize_id,
                    key: "width".into(),
                    value: json!({ "px": 300 }),
                },
                NodeParamUpdate {
                    node: resize_id,
                    key: "width".into(),
                    value: json!({ "px": 400 }),
                },
            ],
        },
        CommitMode::Step,
    );
    assert!(matches!(
        dup_err,
        Err(EngineError::Invalid(ref is)) if is.0.iter().any(|i| i.code == IssueCode::BadParams)
    ));
    assert_eq!(sess.head().to_canonical_json().unwrap(), before_json);
    assert_eq!(sess.rev(), before_rev);

    let missing_err = sess.commit(
        &engine,
        Edit::SetMultiParams {
            updates: vec![
                NodeParamUpdate {
                    node: resize_id,
                    key: "width".into(),
                    value: json!({ "px": 300 }),
                },
                NodeParamUpdate {
                    node: NodeId(999),
                    key: "ev".into(),
                    value: json!(1.0),
                },
            ],
        },
        CommitMode::Step,
    );
    assert!(matches!(
        missing_err,
        Err(EngineError::Invalid(ref is)) if is.0.iter().any(|i| i.code == IssueCode::BadGraph)
    ));
    assert_eq!(sess.head().to_canonical_json().unwrap(), before_json);
    assert_eq!(sess.rev(), before_rev);
}
