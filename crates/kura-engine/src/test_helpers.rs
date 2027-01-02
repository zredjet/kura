//! `kura-engine` 内の `#[cfg(test)]` ユニットテスト専用の最小補助（本番ビルドには含まれない。ADR-297）。

use std::collections::BTreeMap;

use rand_chacha::rand_core::Rng;

use crate::determinism;
use crate::digest::{Digest, Hasher};
use crate::doc::{
    DecodeOptions, Expand, FormatChoice, Graph, InputId, InputRole, InputSlot, Node, NodeId,
    OutputId, OutputSpec, PortRef, RULES, SCHEMA,
};
use crate::error::EngineError;
use crate::geom::IPoint;
use crate::monitor::{Monitor, NoMonitor};
use crate::render::region::{Area, Tiles, frames_of, map_rasters_region, tiles_in};
use crate::render::{Engine, InputValue};
use crate::testgen::InputGen;
use crate::value::{Raster, TILE, Value};

/// 例の入力の作り方から、元のハッシュの代わりのダイジェストを作る（シードに使う）。
pub(crate) fn source_of(gens: &[InputGen]) -> Result<Digest, EngineError> {
    let bytes = crate::digest::canonical(&gens)?;
    Ok(Hasher::new("kura-testgen-v1")
        .bytes_with_len(&bytes)
        .finish())
}

/// 入力 1 つの文書に操作 1 つ（シード 0）をつないだもの。
pub(crate) fn single_node_graph(
    op: &str,
    v: u16,
    params: serde_json::Value,
) -> Result<Graph, EngineError> {
    let mut g = Graph::new_single();
    g.push_linear(op, v, params, 0)?;
    Ok(g)
}

/// 入力 `input_count` 個（0〜N）の文書に操作 1 つ（シード 0）をつないだもの。
pub(crate) fn multi_node_graph(
    op: &str,
    v: u16,
    params: serde_json::Value,
    input_count: usize,
) -> Result<Graph, EngineError> {
    if input_count == 1 {
        return single_node_graph(op, v, params);
    }
    let inputs: Vec<InputSlot> = (0..input_count)
        .map(|i| InputSlot {
            id: InputId(i as u16),
            role: if i == 0 {
                InputRole::Primary
            } else {
                InputRole::Fixed {
                    hash: Digest::default(),
                }
            },
            decode: DecodeOptions::default(),
        })
        .collect();
    let node_inputs: Vec<PortRef> = (0..input_count)
        .map(|i| PortRef::Input {
            id: InputId(i as u16),
        })
        .collect();
    let id = NodeId(1);
    Ok(Graph {
        schema: SCHEMA,
        rules: RULES,
        inputs,
        nodes: vec![Node {
            id,
            op: op.to_string(),
            v,
            params,
            inputs: node_inputs,
            seed: 0,
            enabled: true,
            meta: None,
        }],
        outputs: vec![OutputSpec {
            id: OutputId(0),
            from: PortRef::Node { id },
            format: FormatChoice::Keep,
            quantize: None,
            expand: Expand::One,
        }],
        next_id: 2,
        working_color_space: None,
    })
}

/// 0〜N 個の入力値を文書に適用して、描いた結果をすべて返す。
pub(crate) fn render_multi_full(
    engine: &Engine,
    graph: &Graph,
    values: &[Value],
    source: Digest,
    mon: &dyn Monitor,
) -> Result<crate::render::Rendered, EngineError> {
    let shapes: BTreeMap<InputId, crate::shape::Shape> = values
        .iter()
        .enumerate()
        .map(|(i, v)| (InputId(i as u16), v.shape()))
        .collect();
    let plan = engine.compile(graph, &shapes)?;
    let inputs: BTreeMap<InputId, InputValue> = values
        .iter()
        .enumerate()
        .map(|(i, v)| {
            (
                InputId(i as u16),
                InputValue {
                    value: v.clone(),
                    source: if i == 0 { source } else { Digest::default() },
                },
            )
        })
        .collect();
    engine.render(&plan, &inputs, mon)
}

/// 0〜N 個の入力値を文書に適用して、出力 0 の値を返す。
pub(crate) fn render_multi_with(
    engine: &Engine,
    graph: &Graph,
    values: &[Value],
    source: Digest,
    mon: &dyn Monitor,
) -> Result<Value, EngineError> {
    let mut rendered = render_multi_full(engine, graph, values, source, mon)?;
    if rendered.outputs.is_empty() {
        return Err(EngineError::Internal("出力がありません".into()));
    }
    Ok(rendered.outputs.swap_remove(0).value)
}

/// 文書を値に適用して、描いた結果をすべて返す。
pub(crate) fn render_full(
    engine: &Engine,
    graph: &Graph,
    input: Value,
    source: Digest,
    mon: &dyn Monitor,
) -> Result<crate::render::Rendered, EngineError> {
    render_multi_full(engine, graph, &[input], source, mon)
}

/// 文書を値に適用して、出力 0 の値を返す。
pub(crate) fn render_with(
    engine: &Engine,
    graph: &Graph,
    input: Value,
    source: Digest,
    mon: &dyn Monitor,
) -> Result<Value, EngineError> {
    render_multi_with(engine, graph, &[input], source, mon)
}

/// 操作 1 つを値に適用する（既定のエンジン、元のハッシュは 0）。
pub(crate) fn render_value(
    op: &str,
    v: u16,
    params: serde_json::Value,
    input: Value,
) -> Result<Value, EngineError> {
    let engine = Engine::new()?;
    render_with(
        &engine,
        &single_node_graph(op, v, params)?,
        input,
        Digest::default(),
        &NoMonitor,
    )
}

/// 入力の作り方（0〜N 個）から値を作って、操作 1 つを適用する。
pub(crate) fn render_single(
    op: &str,
    v: u16,
    params: serde_json::Value,
    inputs: &[InputGen],
) -> Result<Value, EngineError> {
    let values: Vec<Value> = inputs
        .iter()
        .map(InputGen::generate)
        .collect::<Result<_, _>>()?;
    let engine = Engine::new()?;
    render_multi_with(
        &engine,
        &multi_node_graph(op, v, params, values.len())?,
        &values,
        source_of(inputs)?,
        &NoMonitor,
    )
}

thread_local! {
    static PANIC_AT: std::cell::RefCell<Option<String>> = const { std::cell::RefCell::new(None) };
    static IN_CATCH: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

static HOOK: std::sync::Once = std::sync::Once::new();
static OWN_PANICS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

fn is_own(at: &str) -> bool {
    at.contains("kura-engine/src") || at.starts_with("src/")
}

/// テスト用：自前コードの panic は `Err(場所)`、第三者クレートの panic は `Ok(Err(Decode))` にする。
pub(crate) fn catch_own_panic<T>(
    f: impl FnOnce() -> Result<T, EngineError>,
) -> Result<Result<T, EngineError>, String> {
    HOOK.call_once(|| {
        let previous = std::panic::take_hook();
        std::panic::set_hook(Box::new(move |info| {
            let at = info
                .location()
                .map(|l| format!("{}:{}", l.file(), l.line()));
            if at.as_deref().is_some_and(is_own) {
                OWN_PANICS.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            }
            if IN_CATCH.with(std::cell::Cell::get) {
                PANIC_AT.with(|p| *p.borrow_mut() = at);
            } else {
                previous(info);
            }
        }));
    });
    let own_before = OWN_PANICS.load(std::sync::atomic::Ordering::SeqCst);
    IN_CATCH.with(|c| c.set(true));
    PANIC_AT.with(|p| *p.borrow_mut() = None);
    let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(f));
    IN_CATCH.with(|c| c.set(false));
    let own_elsewhere = OWN_PANICS.load(std::sync::atomic::Ordering::SeqCst) != own_before;
    match r {
        Ok(v) => Ok(v),
        Err(_) => {
            let at = PANIC_AT.with(|p| p.borrow_mut().take()).unwrap_or_default();
            if is_own(&at) {
                Err(at)
            } else if own_elsewhere {
                Err(format!("作業スレッドの自前のコード（{at}）"))
            } else {
                Ok(Err(EngineError::Decode {
                    codec: "third-party".into(),
                    message: format!("第三者のクレートの panic（{at}）"),
                }))
            }
        }
    }
}

/// 値 `v` の、範囲 `keep` に重なるタイルだけを有効にした値を作る。
pub(crate) fn only_tiles(v: &Value, keep: &Area) -> Result<Value, EngineError> {
    if matches!(v, Value::Audio(_) | Value::Font(_) | Value::Lut(_)) || keep.is_all() {
        return Ok(v.clone());
    }
    let need = tiles_in(v, keep, TILE);
    map_rasters_region(v, &need, None, |_, px, pick, _| {
        let mut drop = Tiles::all(px.width(), px.height(), TILE);
        drop.subtract(pick)?;
        Ok(px.invalidate(&drop))
    })
}

fn first_outside(a: &Raster, b: &Raster, inside: impl Fn(i64, i64) -> bool) -> Option<(i64, i64)> {
    let bpp = a.bpp();
    for ty in 0..a.tiles_y() {
        for tx in 0..a.tiles_x() {
            if a.shares_tile(b, tx, ty) {
                continue;
            }
            let rect = a.tile_rect(tx, ty);
            let (ta, tb) = (a.tile(tx, ty), b.tile(tx, ty));
            for (k, (p, q)) in ta.chunks_exact(bpp).zip(tb.chunks_exact(bpp)).enumerate() {
                if p != q {
                    let x = rect.x + (k as i64 % i64::from(rect.w));
                    let y = rect.y + (k as i64 / i64::from(rect.w));
                    if !inside(x, y) {
                        return Some((x, y));
                    }
                }
            }
        }
    }
    None
}

/// 前後の値 `a`・`b` の差が範囲 `area` に入るかを確認する。
pub(crate) fn check_contains(a: &Value, b: &Value, area: &Area) -> Result<(), String> {
    let whole = |v: &Value| {
        let frames = frames_of(v);
        !frames.is_empty()
            && frames
                .iter()
                .all(|(f, _, _)| area.frame_rects(*f).is_some_and(|r| r.is_whole()))
    };
    if area.is_all() || (whole(a) && whole(b)) {
        return Ok(());
    }
    match (a, b) {
        (Value::Audio(_), _) | (_, Value::Audio(_)) => Err("値の種類が変わりました".into()),
        _ => {
            let (fa, fb) = (frames_of(a), frames_of(b));
            if fa.len() != fb.len() {
                return Err("フレームの数が変わったのに範囲が全体ではありません".into());
            }
            for ((_, p, po), (f, q, qo)) in fa.into_iter().zip(fb) {
                if po != qo
                    || p.width() != q.width()
                    || p.height() != q.height()
                    || p.format() != q.format()
                    || p.palette() != q.palette()
                {
                    return Err(format!(
                        "フレーム {f} の形・形式・パレット・位置が変わったのに範囲が全体ではありません"
                    ));
                }
                if let Some((x, y)) =
                    first_outside(p, q, |x, y| area.contains_pixel(f, qo.x + x, qo.y + y))
                {
                    return Err(format!(
                        "フレーム {f} の画素 ({}, {}) が範囲の外で変わりました",
                        qo.x + x,
                        qo.y + y
                    ));
                }
            }
            Ok(())
        }
    }
}

/// ランダムウォークのブラシ点列。
pub(crate) fn walk_stroke(seed: u64, points: usize, w: u32, h: u32, step: u32) -> Vec<IPoint> {
    let mut r = determinism::rng_stream(seed, 0x5354);
    let (w, h) = (i64::from(w.max(1)), i64::from(h.max(1)));
    let span = u64::from(step) * 2 + 1;
    let mut at = IPoint {
        x: i64::from(r.next_u32()) % w,
        y: i64::from(r.next_u32()) % h,
    };
    let mut out = Vec::with_capacity(points);
    for i in 0..points {
        if i > 0 {
            let dx = (u64::from(r.next_u32()) % span) as i64 - i64::from(step);
            let dy = (u64::from(r.next_u32()) % span) as i64 - i64::from(step);
            at = IPoint {
                x: (at.x + dx).clamp(0, w - 1),
                y: (at.y + dy).clamp(0, h - 1),
            };
        }
        out.push(at);
    }
    out
}

/// 小さな TrueType フォント（SVG / フォント読込テスト用）。
pub(crate) fn tiny_ttf(family: &str, chars: &[char]) -> Vec<u8> {
    let be16 = |v: &mut Vec<u8>, x: u16| v.extend_from_slice(&x.to_be_bytes());
    let be32 = |v: &mut Vec<u8>, x: u32| v.extend_from_slice(&x.to_be_bytes());
    let mut codes: Vec<u16> = chars
        .iter()
        .filter_map(|c| u16::try_from(u32::from(*c)).ok())
        .collect();
    codes.sort();
    codes.dedup();
    let glyphs = codes.len() as u16 + 1;
    let mut glyf = Vec::new();
    let mut loca = vec![0u16, 0];
    let square = {
        let mut g = Vec::new();
        for x in [1i16, 100, 0, 700, 700] {
            be16(&mut g, x as u16);
        }
        be16(&mut g, 3);
        be16(&mut g, 0);
        g.extend_from_slice(&[1, 1, 1, 1]);
        for dx in [100i16, 0, 600, 0] {
            be16(&mut g, dx as u16);
        }
        for dy in [0i16, 700, 0, -700] {
            be16(&mut g, dy as u16);
        }
        g
    };
    for _ in &codes {
        glyf.extend_from_slice(&square);
        loca.push((glyf.len() / 2) as u16);
    }
    let mut loca_b = Vec::new();
    for o in &loca {
        be16(&mut loca_b, *o);
    }
    let mut head = Vec::new();
    be32(&mut head, 0x0001_0000);
    be32(&mut head, 0x0001_0000);
    be32(&mut head, 0);
    be32(&mut head, 0x5F0F_3CF5);
    be16(&mut head, 0x000B);
    be16(&mut head, 1000);
    head.extend_from_slice(&[0; 16]);
    for v in [0i16, 0, 1000, 1000] {
        be16(&mut head, v as u16);
    }
    for v in [0u16, 8, 2, 0, 0] {
        be16(&mut head, v);
    }
    let mut hhea = Vec::new();
    be32(&mut hhea, 0x0001_0000);
    for v in [800i16, -200, 0] {
        be16(&mut hhea, v as u16);
    }
    be16(&mut hhea, 1000);
    for v in [0i16, 0, 1000, 1, 0, 0, 0, 0, 0, 0, 0] {
        be16(&mut hhea, v as u16);
    }
    be16(&mut hhea, glyphs);
    let mut hmtx = Vec::new();
    for _ in 0..glyphs {
        be16(&mut hmtx, 1000);
        be16(&mut hmtx, 100);
    }
    let mut maxp = Vec::new();
    be32(&mut maxp, 0x0001_0000);
    be16(&mut maxp, glyphs);
    for v in [4u16, 1, 0, 0, 2, 0, 0, 0, 0, 0, 0, 0, 0] {
        be16(&mut maxp, v);
    }
    let seg = codes.len() as u16 + 1;
    let mut sub = Vec::new();
    let mut ends: Vec<u16> = codes.clone();
    ends.push(0xFFFF);
    let mut starts = codes.clone();
    starts.push(0xFFFF);
    let deltas: Vec<u16> = codes
        .iter()
        .enumerate()
        .map(|(i, c)| (i as u16 + 1).wrapping_sub(*c))
        .chain(std::iter::once(1))
        .collect();
    let mut pow = 1u16;
    let mut log = 0u16;
    while pow * 2 <= seg {
        pow *= 2;
        log += 1;
    }
    be16(&mut sub, 4);
    be16(&mut sub, 16 + 8 * seg);
    be16(&mut sub, 0);
    be16(&mut sub, seg * 2);
    be16(&mut sub, pow * 2);
    be16(&mut sub, log);
    be16(&mut sub, seg * 2 - pow * 2);
    for e in &ends {
        be16(&mut sub, *e);
    }
    be16(&mut sub, 0);
    for s in &starts {
        be16(&mut sub, *s);
    }
    for d in &deltas {
        be16(&mut sub, *d);
    }
    for _ in 0..seg {
        be16(&mut sub, 0);
    }
    let mut cmap = Vec::new();
    be16(&mut cmap, 0);
    be16(&mut cmap, 1);
    be16(&mut cmap, 3);
    be16(&mut cmap, 1);
    be32(&mut cmap, 12);
    cmap.extend_from_slice(&sub);
    let names = [
        (1u16, family.to_string()),
        (2, "Regular".to_string()),
        (4, format!("{family} Regular")),
        (6, format!("{family}-Regular")),
    ];
    let mut strings = Vec::new();
    let mut name = Vec::new();
    be16(&mut name, 0);
    be16(&mut name, names.len() as u16);
    be16(&mut name, 6 + 12 * names.len() as u16);
    for (id, text) in &names {
        let utf16: Vec<u8> = text.encode_utf16().flat_map(u16::to_be_bytes).collect();
        for v in [
            3u16,
            1,
            0x409,
            *id,
            utf16.len() as u16,
            strings.len() as u16,
        ] {
            be16(&mut name, v);
        }
        strings.extend_from_slice(&utf16);
    }
    name.extend_from_slice(&strings);
    let mut post = Vec::new();
    be32(&mut post, 0x0003_0000);
    be32(&mut post, 0);
    be16(&mut post, (-100i16) as u16);
    be16(&mut post, 50);
    post.extend_from_slice(&[0; 20]);
    let tables: [(&[u8; 4], Vec<u8>); 9] = [
        (b"cmap", cmap),
        (b"glyf", glyf),
        (b"head", head),
        (b"hhea", hhea),
        (b"hmtx", hmtx),
        (b"loca", loca_b),
        (b"maxp", maxp),
        (b"name", name),
        (b"post", post),
    ];
    let mut out = Vec::new();
    be32(&mut out, 0x0001_0000);
    be16(&mut out, tables.len() as u16);
    for v in [128u16, 3, 16] {
        be16(&mut out, v);
    }
    let mut offset = 12 + 16 * tables.len() as u32;
    let mut body = Vec::new();
    for (tag, data) in &tables {
        let checksum = data
            .chunks(4)
            .map(|c| {
                let mut w = [0u8; 4];
                w[..c.len()].copy_from_slice(c);
                u32::from_be_bytes(w)
            })
            .fold(0u32, u32::wrapping_add);
        out.extend_from_slice(*tag);
        be32(&mut out, checksum);
        be32(&mut out, offset);
        be32(&mut out, data.len() as u32);
        body.extend_from_slice(data);
        while body.len() % 4 != 0 {
            body.push(0);
        }
        offset = 12 + 16 * tables.len() as u32 + body.len() as u32;
    }
    out.extend_from_slice(&body);
    out
}
