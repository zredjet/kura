//! 描画の規則を TS と共有するテストベクタ（docs/editing.md §10・§23.2、E21・E76）。
//!
//! - `tests/vectors/paint/strokes.json`：点の列 → 詰めた文字列・経路（ピクセルパーフェクト）・ブラシを押した画素（画像の中だけ）。
//! - `tests/vectors/paint/over.json`：色を重ねる式（`imaging::composite::over`）の入出力。
//! - `tests/vectors/paint/points-invalid.json`：読めない点の列（Rust も TS も受け付けない）。
//! - `tests/vectors/paint/points-valid.json`：読める点の列の境界（±2^31 の端など。Rust と TS で同じ点に読む）。
//! - `tests/vectors/paint/fixed-points-valid.json`：`1/256 px` 固定小数点の読める点列境界（M23 段 1）。
//! - `tests/vectors/paint/fixed-points-invalid.json`：`1/256 px` 固定小数点の読めない点列（M23 段 1）。
//! - `tests/vectors/paint/soft-dabs.json`：柔らかいブラシのダブ間隔・折れ線配置（余り引き継ぎ含む）・smoothstep カバレッジ（M23 段 1）。
//! - `tests/vectors/paint/soft-strokes.json`：柔らかいブラシ（全 15 整数合成モード・流量累積・不透明度・タイル境界）・柔らかい消しゴムの RGBA8 1 ビット出力（M23 段 1）。
//! - `tests/vectors/paint/gradients.json`：凍結 64×64 ブルーノイズ表・線形／円形／角度の位置算出・多点乗算済み補間・RGBA8 1 ビット出力（M23 段 2）。
//! - フロントは `src/lib/paint.test.ts` が同じファイルを読んで、`src/lib/paint.ts` の結果と照合する。
//! - ベクタは消す・変えるのを認めない（規則を変えるなら操作のバージョンを上げ、新しいファイルを足す）。足りなければ
//!   `KURA_BLESS=1 cargo test -p kura-engine --test suite paint_vectors::` で書く。

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::fmt::Write as _;
use std::path::PathBuf;

use kura_engine::geom::{FIXED_COORD_LIMIT, IPoint, IRect};
use kura_engine::imaging::composite::over;
use kura_engine::paint::gradient::{apply_gradient, gradient_t, sample_stops_16};
use kura_engine::paint::soft_brush::{apply_soft_stroke, dab_coverage, dab_step, for_each_dab};
use kura_engine::paint::stroke::{path, stroke_mask};
use kura_engine::paint::{
    BLUE_NOISE_64, Brush, BrushShape, FixedPointList, GradientKind, GradientStop, PaintColor,
    PointList, SoftBlendMode, SoftBrush, SoftTool,
};
use kura_engine::value::{PixelFormat, Raster};
use serde_json::{Value as Json, json};

fn dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/vectors/paint")
}

fn pts(v: &[(i64, i64)]) -> Vec<IPoint> {
    v.iter().map(|(x, y)| IPoint { x: *x, y: *y }).collect()
}

fn xy(v: &[IPoint]) -> Json {
    Json::Array(v.iter().map(|p| json!([p.x, p.y])).collect())
}

fn stroke_case(
    name: &str,
    w: u32,
    h: u32,
    shape: BrushShape,
    size: u8,
    pixel_perfect: bool,
    points: &[(i64, i64)],
) -> Json {
    let points = pts(points);
    let brush = Brush { shape, size };
    let mut pixels = Vec::new();
    if let Some(m) = stroke_mask(
        &points,
        brush,
        pixel_perfect,
        IRect::new(0, 0, w, h),
        &kura_engine::NoMonitor,
    )
    .unwrap()
    {
        m.for_each(|x, y| {
            pixels.push(IPoint { x, y });
            Ok(())
        })
        .unwrap();
    }
    json!({
        "name": name,
        "width": w,
        "height": h,
        "brush": brush,
        "pixelPerfect": pixel_perfect,
        "points": xy(&points),
        "packed": PointList(points.clone()).pack(),
        "path": xy(&path(&points, pixel_perfect)),
        "pixels": xy(&pixels),
    })
}

fn strokes() -> Json {
    use BrushShape::{Circle, Square};
    let cases = vec![
        stroke_case("dot", 5, 5, Square, 1, false, &[(2, 2)]),
        stroke_case(
            "octants",
            21,
            21,
            Square,
            1,
            false,
            &[
                (10, 10),
                (20, 13),
                (13, 20),
                (10, 10),
                (7, 20),
                (0, 13),
                (10, 10),
                (0, 7),
                (7, 0),
                (10, 10),
                (13, 0),
                (20, 7),
            ],
        ),
        stroke_case(
            "reverse-direction",
            12,
            6,
            Square,
            1,
            false,
            &[(11, 5), (0, 0)],
        ),
        stroke_case(
            "pixel-perfect-stairs",
            10,
            10,
            Square,
            1,
            true,
            &[
                (0, 0),
                (1, 0),
                (1, 1),
                (2, 1),
                (2, 2),
                (3, 2),
                (3, 3),
                (6, 3),
                (6, 6),
            ],
        ),
        stroke_case(
            "pixel-perfect-curve",
            16,
            16,
            Square,
            1,
            true,
            &[(1, 1), (4, 2), (7, 4), (9, 7), (10, 10), (10, 14)],
        ),
        stroke_case(
            "duplicate-points",
            8,
            8,
            Square,
            1,
            true,
            &[(1, 1), (1, 1), (4, 1), (4, 1), (4, 5)],
        ),
        stroke_case("circle-sizes", 40, 12, Circle, 3, false, &[(3, 5), (36, 5)]),
        stroke_case("circle-4", 12, 12, Circle, 4, false, &[(5, 5)]),
        stroke_case("circle-5", 12, 12, Circle, 5, false, &[(5, 5)]),
        stroke_case("circle-8", 14, 14, Circle, 8, false, &[(6, 6)]),
        stroke_case(
            "square-2-diagonal",
            10,
            10,
            Square,
            2,
            false,
            &[(0, 0), (8, 6)],
        ),
        stroke_case(
            "clipped-at-edges",
            6,
            4,
            Circle,
            5,
            false,
            &[(-3, -2), (8, 5)],
        ),
        stroke_case("outside", 6, 4, Square, 3, false, &[(20, 20), (30, 25)]),
        stroke_case(
            "negative-and-far",
            32,
            32,
            Square,
            1,
            false,
            &[(-100, 3), (40, 3), (5, -7), (5, 200)],
        ),
    ];
    json!({ "version": 1, "cases": cases })
}

fn over_cases() -> Json {
    let mut cases = Vec::new();
    let rgba = [
        ([10, 20, 30, 255], [200, 100, 50, 128]),
        ([10, 20, 30, 0], [200, 100, 50, 128]),
        ([255, 255, 255, 200], [0, 0, 0, 1]),
        ([0, 0, 0, 255], [255, 255, 255, 254]),
        ([90, 80, 70, 60], [50, 40, 30, 20]),
        ([1, 2, 3, 4], [5, 6, 7, 0]),
        ([1, 2, 3, 4], [5, 6, 7, 255]),
    ];
    for (dst, src) in rgba {
        let mut out = dst;
        over(PixelFormat::Rgba8, &mut out, &src).unwrap();
        cases.push(json!({ "fmt": "rgba8", "dst": dst, "src": src, "out": out }));
    }
    for (dst, src) in [([100u8, 255u8], [200u8, 64u8]), ([7, 9], [250, 3])] {
        let mut out = dst;
        over(PixelFormat::GrayA8, &mut out, &src).unwrap();
        cases.push(json!({ "fmt": "grayA8", "dst": dst, "src": src, "out": out }));
    }
    json!({ "version": 1, "cases": cases })
}

/// 読めない点の列（Rust も TS も受け付けない）。
fn invalid_points() -> Json {
    let b64 = |bytes: &[u8]| {
        const A: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";
        let mut out = String::new();
        for c in bytes.chunks(3) {
            let v = (u32::from(c[0]) << 16)
                | (u32::from(*c.get(1).unwrap_or(&0)) << 8)
                | u32::from(*c.get(2).unwrap_or(&0));
            for i in 0..=c.len() {
                out.push(char::from(A[((v >> (18 - 6 * i)) & 0x3f) as usize]));
            }
        }
        out
    };
    let mut long = vec![0x80u8; 200];
    long.extend_from_slice(&[0, 0]);
    let cases = vec![
        ("length-mod-4-is-1", "A".to_string()),
        ("leftover-bits", "AAB".to_string()),
        ("truncated-varint", "gA".to_string()),
        ("bad-character", "A*A".to_string()),
        ("padding", "AA==".to_string()),
        ("odd-number-of-values", b64(&[0])),
        ("non-canonical-zero", b64(&[0x80, 0x00, 0x00])),
        ("varint-longer-than-10-bytes", b64(&long)),
        ("x-out-of-range", PointList(pts(&[(1 << 32, 0)])).pack()),
        (
            "y-out-of-range",
            PointList(pts(&[(0, -(1 << 31) - 1)])).pack(),
        ),
        (
            "delta-leaves-range",
            PointList(pts(&[(1 << 31, 0), ((1 << 31) + 1, 0)])).pack(),
        ),
    ];
    for (name, text) in &cases {
        assert!(
            PointList::unpack(text).is_err(),
            "Rust が読んでしまう: {name}"
        );
    }
    json!({
        "version": 1,
        "cases": cases.iter().map(|(name, text)| json!({ "name": name, "packed": text })).collect::<Vec<_>>(),
    })
}

/// 読める点の列の境界（座標の端 ±2^31・端から端への差・大きな値の続き）。Rust と TS で同じ点に読む。
fn valid_points() -> Json {
    let l = 1i64 << 31;
    let cases: Vec<(&str, Vec<(i64, i64)>)> = vec![
        ("corners", vec![(l, -l), (-l, l), (l, l), (-l, -l)]),
        ("zero-and-one", vec![(0, 0), (1, -1), (-1, 1)]),
        (
            "varint-edges",
            vec![(63, -64), (64, -65), (8191, -8192), (8192, -8193)],
        ),
        (
            "large-steps",
            vec![(123_456_789, -987_654_321), (-2_000_000_000, 2_000_000_000)],
        ),
    ];
    for (name, v) in &cases {
        let list = PointList(pts(v));
        assert_eq!(PointList::unpack(&list.pack()).unwrap(), list, "{name}");
    }
    json!({
        "version": 1,
        "cases": cases.iter().map(|(name, v)| json!({
            "name": name,
            "points": xy(&pts(v)),
            "packed": PointList(pts(v)).pack(),
        })).collect::<Vec<_>>(),
    })
}

/// `1/256 px` 固定小数点の読める点列の境界（±2^31·256 の端・端から端への差 ±2^40・サブピクセル）。
fn fixed_valid_points() -> Json {
    let l = FIXED_COORD_LIMIT;
    let cases: Vec<(&str, Vec<(i64, i64)>)> = vec![
        ("empty", vec![]),
        ("corners", vec![(l, -l), (-l, l), (l, l), (-l, -l)]),
        (
            "subpixel-basics",
            vec![(0, 0), (1, -1), (128, 256), (-128, -256), (255, -255)],
        ),
        (
            "varint-edges",
            vec![
                (63, -64),
                (64, -65),
                (8191, -8192),
                (8192, -8193),
                (1_048_575, -1_048_576),
            ],
        ),
        (
            "large-fixed-steps",
            vec![
                (123_456_789_123, -456_789_123_456),
                (-500_000_000_000, 500_000_000_000),
            ],
        ),
    ];
    for (name, v) in &cases {
        let list = FixedPointList(pts(v));
        assert_eq!(
            FixedPointList::unpack(&list.pack()).unwrap(),
            list,
            "{name}"
        );
    }
    json!({
        "version": 1,
        "cases": cases.iter().map(|(name, v)| json!({
            "name": name,
            "points": xy(&pts(v)),
            "packed": FixedPointList(pts(v)).pack(),
        })).collect::<Vec<_>>(),
    })
}

/// `1/256 px` 固定小数点の読めない点列（Rust も TS も受け付けない）。
fn fixed_invalid_points() -> Json {
    let b64 = |bytes: &[u8]| {
        const A: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";
        let mut out = String::new();
        for c in bytes.chunks(3) {
            let v = (u32::from(c[0]) << 16)
                | (u32::from(*c.get(1).unwrap_or(&0)) << 8)
                | u32::from(*c.get(2).unwrap_or(&0));
            for i in 0..=c.len() {
                out.push(char::from(A[((v >> (18 - 6 * i)) & 0x3f) as usize]));
            }
        }
        out
    };
    let l = FIXED_COORD_LIMIT;
    let mut long = vec![0x80u8; 200];
    long.extend_from_slice(&[0, 0]);
    let cases = vec![
        ("length-mod-4-is-1", "A".to_string()),
        ("leftover-bits", "AAB".to_string()),
        ("truncated-varint", "gA".to_string()),
        ("bad-character", "A*A".to_string()),
        ("padding", "AA==".to_string()),
        ("odd-number-of-values", b64(&[0])),
        ("non-canonical-zero", b64(&[0x80, 0x00, 0x00])),
        ("varint-longer-than-10-bytes", b64(&long)),
        ("x-above-limit", FixedPointList(pts(&[(l + 1, 0)])).pack()),
        ("y-below-limit", FixedPointList(pts(&[(0, -l - 1)])).pack()),
        (
            "delta-leaves-limit",
            FixedPointList(pts(&[(l, 0), (l + 1, 0)])).pack(),
        ),
    ];
    for (name, text) in &cases {
        assert!(
            FixedPointList::unpack(text).is_err(),
            "Rust が読んでしまう: {name}"
        );
    }
    json!({
        "version": 1,
        "cases": cases.iter().map(|(name, text)| json!({ "name": name, "packed": text })).collect::<Vec<_>>(),
    })
}

/// 柔らかいブラシのダブ間隔・折れ線ダブ配置・smoothstep カバレッジ（M23 段 1）。
fn soft_dabs_cases() -> Json {
    use BrushShape::{Circle, Square};
    struct DabSpec {
        name: &'static str,
        brush: SoftBrush,
        coords: Vec<(i64, i64)>,
        carry_rem: u32,
        skip_first: bool,
    }
    let dab_specs = vec![
        DabSpec {
            name: "single-point",
            brush: SoftBrush {
                shape: Circle,
                size: 16,
                hardness: 80,
                spacing: 15,
            },
            coords: vec![(128, 128)],
            carry_rem: 0,
            skip_first: false,
        },
        DabSpec {
            name: "min-step-64",
            brush: SoftBrush {
                shape: Circle,
                size: 1,
                hardness: 100,
                spacing: 1,
            },
            coords: vec![(0, 0), (200, 0)],
            carry_rem: 0,
            skip_first: false,
        },
        DabSpec {
            name: "diagonal-half-even-ties",
            brush: SoftBrush {
                shape: Circle,
                size: 2,
                hardness: 50,
                spacing: 50,
            },
            coords: vec![(0, 0), (512, 256), (1024, -256), (-512, -768)],
            carry_rem: 0,
            skip_first: false,
        },
        DabSpec {
            name: "duplicate-and-substep-carry",
            brush: SoftBrush {
                shape: Square,
                size: 10,
                hardness: 60,
                spacing: 25,
            },
            coords: vec![(100, 200), (100, 200), (250, 250), (400, 300), (2000, 1200)],
            carry_rem: 0,
            skip_first: false,
        },
        DabSpec {
            name: "continuation-chunk",
            brush: SoftBrush {
                shape: Circle,
                size: 10,
                hardness: 60,
                spacing: 25,
            },
            coords: vec![(400, 300), (2000, 1200), (1500, 2600)],
            carry_rem: 317,
            skip_first: true,
        },
        DabSpec {
            name: "large-fixed-coords-bigint",
            brush: SoftBrush {
                shape: Circle,
                size: 512,
                hardness: 50,
                spacing: 500,
            },
            coords: vec![
                (-FIXED_COORD_LIMIT, 0),
                (-FIXED_COORD_LIMIT + 3_000_000, 4_000_000),
            ],
            carry_rem: 0,
            skip_first: false,
        },
    ];

    let mut dab_cases = Vec::new();
    for DabSpec {
        name,
        brush,
        coords,
        carry_rem,
        skip_first,
    } in dab_specs
    {
        let p = pts(&coords);
        let step = dab_step(brush);
        let mut dabs = Vec::new();
        let rem = for_each_dab(
            &p,
            step,
            carry_rem,
            skip_first,
            &kura_engine::NoMonitor,
            |d| {
                dabs.push(d);
                Ok(())
            },
        )
        .unwrap();
        dab_cases.push(json!({
            "name": name,
            "brush": brush,
            "points": xy(&p),
            "carryRem": carry_rem,
            "skipFirst": skip_first,
            "step": step,
            "dabs": xy(&dabs),
            "rem": rem,
        }));
    }

    let mut coverage_cases = Vec::new();
    for &(shape, size, hardness) in &[
        (Circle, 1u16, 0u8),
        (Circle, 1, 100),
        (Circle, 2, 50),
        (Circle, 16, 0),
        (Circle, 16, 50),
        (Circle, 16, 99),
        (Circle, 16, 100),
        (Square, 16, 50),
        (Square, 33, 100),
        (Circle, 512, 0),
        (Circle, 512, 80),
        (Circle, 512, 100),
    ] {
        let brush = SoftBrush {
            shape,
            size,
            hardness,
            spacing: 25,
        };
        let (r_in, r_out, span) = brush.radii();
        let probes: &[(u64, u64)] = &[
            (0, 0),
            (r_in, 0),
            (r_in.saturating_add(1), 0),
            (r_in + span / 4, 0),
            (r_in + span / 2, 0),
            (r_in + (span * 3) / 4, 0),
            (r_out - 1, 0),
            (r_out, 0),
            (r_in / 2, r_in / 2),
            ((r_in + span / 2) * 7 / 10, (r_in + span / 2) * 7 / 10),
        ];
        for (i, &(dx, dy)) in probes.iter().enumerate() {
            let cov = dab_coverage(shape, dx, dy, r_in, r_out, span);
            coverage_cases.push(json!({
                "name": format!("{shape:?}-{size}-h{hardness}-{i}"),
                "brush": brush,
                "dx": dx,
                "dy": dy,
                "cov": cov,
            }));
        }
    }

    json!({
        "version": 1,
        "dabCases": dab_cases,
        "coverageCases": coverage_cases,
    })
}

fn hex_encode(bytes: &[u8]) -> String {
    let mut s = String::with_capacity(bytes.len() * 2);
    for &b in bytes {
        let _ = write!(s, "{b:02x}");
    }
    s
}

/// 端画素（純透明・汚れ RGB 透明・黒・白・半透明・α=1/254）を含む決定的な RGBA8 キャンバスを作る。
fn synthetic_rgba8(w: u32, h: u32) -> Vec<u8> {
    let mut buf = vec![0u8; w as usize * h as usize * 4];
    for y in 0..h {
        for x in 0..w {
            let off = (y * w + x) as usize * 4;
            let px: [u8; 4] = if y == 0 {
                match x % 8 {
                    0 => [0, 0, 0, 0],
                    1 => [100, 200, 50, 0],
                    2 => [0, 0, 0, 255],
                    3 => [255, 255, 255, 255],
                    4 => [128, 64, 192, 128],
                    5 => [200, 30, 150, 1],
                    6 => [40, 210, 90, 254],
                    _ => [255, 0, 128, 255],
                }
            } else {
                let a = [0u8, 64, 128, 200, 255][((x + y * 3) as usize) % 5];
                [
                    ((x * 37 + y * 73) % 256) as u8,
                    ((x * 59 + y * 19 + 11) % 256) as u8,
                    ((x * 13 + y * 97 + 29) % 256) as u8,
                    a,
                ]
            };
            buf[off..off + 4].copy_from_slice(&px);
        }
    }
    buf
}

struct SoftStrokeSpec<'a> {
    name: &'a str,
    w: u32,
    h: u32,
    tool: SoftTool,
    color: Option<[u8; 4]>,
    blend: SoftBlendMode,
    brush: SoftBrush,
    flow: u8,
    opacity: u8,
    points: &'a [(i64, i64)],
}

fn soft_stroke_case(spec: SoftStrokeSpec<'_>) -> Json {
    let SoftStrokeSpec {
        name,
        w,
        h,
        tool,
        color,
        blend,
        brush,
        flow,
        opacity,
        points,
    } = spec;
    let before = synthetic_rgba8(w, h);
    let mut raster = Raster::from_rows(w, h, PixelFormat::Rgba8, None, &before).unwrap();
    let p = pts(points);
    apply_soft_stroke(
        &mut raster,
        IPoint { x: 0, y: 0 },
        tool,
        color.map(PaintColor::Rgba),
        blend,
        brush,
        flow,
        opacity,
        &p,
        &kura_engine::NoMonitor,
    )
    .unwrap();
    let mut after = vec![0u8; before.len()];
    raster
        .read_rect(IRect::new(0, 0, w, h), &mut after)
        .unwrap();
    json!({
        "name": name,
        "width": w,
        "height": h,
        "tool": tool,
        "color": color,
        "blend": blend,
        "brush": brush,
        "flow": flow,
        "opacity": opacity,
        "points": xy(&p),
        "beforeHex": hex_encode(&before),
        "afterHex": hex_encode(&after),
    })
}

/// 柔らかいブラシ（全 15 整数合成モード・流量・不透明度・サイズ 1・タイル跨ぎ）・柔らかい消しゴムの RGBA8 1 ビットベクタ。
fn soft_strokes_cases() -> Json {
    use BrushShape::{Circle, Square};
    let mut cases = vec![
        soft_stroke_case(SoftStrokeSpec {
            name: "brush-circle-soft-50",
            w: 10,
            h: 10,
            tool: SoftTool::Brush,
            color: Some([240, 80, 40, 255]),
            blend: SoftBlendMode::Normal,
            brush: SoftBrush {
                shape: Circle,
                size: 7,
                hardness: 50,
                spacing: 20,
            },
            flow: 60,
            opacity: 80,
            points: &[(256, 256), (2048, 1792)],
        }),
        soft_stroke_case(SoftStrokeSpec {
            name: "brush-square-hard-100-semitransparent-color",
            w: 10,
            h: 10,
            tool: SoftTool::Brush,
            color: Some([10, 200, 240, 180]),
            blend: SoftBlendMode::Normal,
            brush: SoftBrush {
                shape: Square,
                size: 5,
                hardness: 100,
                spacing: 30,
            },
            flow: 100,
            opacity: 100,
            points: &[(512, 128), (1920, 1920)],
        }),
        soft_stroke_case(SoftStrokeSpec {
            name: "brush-size1-subpixel",
            w: 8,
            h: 8,
            tool: SoftTool::Brush,
            color: Some([255, 255, 0, 255]),
            blend: SoftBlendMode::Normal,
            brush: SoftBrush {
                shape: Circle,
                size: 1,
                hardness: 100,
                spacing: 100,
            },
            flow: 100,
            opacity: 100,
            points: &[(128, 128), (1408, 768), (1920, 1920)],
        }),
        soft_stroke_case(SoftStrokeSpec {
            name: "brush-low-flow-buildup",
            w: 10,
            h: 10,
            tool: SoftTool::Brush,
            color: Some([255, 100, 50, 255]),
            blend: SoftBlendMode::Normal,
            brush: SoftBrush {
                shape: Circle,
                size: 6,
                hardness: 0,
                spacing: 10,
            },
            flow: 1,
            opacity: 95,
            points: &[(512, 512), (1792, 1792), (512, 512), (1792, 512)],
        }),
        soft_stroke_case(SoftStrokeSpec {
            name: "eraser-full-zero-norm",
            w: 10,
            h: 10,
            tool: SoftTool::Eraser,
            color: None,
            blend: SoftBlendMode::Normal,
            brush: SoftBrush {
                shape: Circle,
                size: 6,
                hardness: 50,
                spacing: 15,
            },
            flow: 100,
            opacity: 100,
            points: &[(256, 128), (1792, 128), (1792, 1536)],
        }),
        soft_stroke_case(SoftStrokeSpec {
            name: "eraser-low-opacity",
            w: 10,
            h: 10,
            tool: SoftTool::Eraser,
            color: None,
            blend: SoftBlendMode::Normal,
            brush: SoftBrush {
                shape: Square,
                size: 5,
                hardness: 80,
                spacing: 25,
            },
            flow: 50,
            opacity: 40,
            points: &[(384, 384), (2048, 1792)],
        }),
        soft_stroke_case(SoftStrokeSpec {
            name: "brush-clipped-and-tile-boundary",
            w: 264,
            h: 8,
            tool: SoftTool::Brush,
            color: Some([50, 180, 240, 220]),
            blend: SoftBlendMode::Overlay,
            brush: SoftBrush {
                shape: Circle,
                size: 6,
                hardness: 60,
                spacing: 25,
            },
            flow: 70,
            opacity: 85,
            points: &[(-512, 768), (65_536, 768), (264 * 256 + 512, 1280)],
        }),
    ];

    // 全 14 非通常整数合成モード（黒・白・半透明・透明端を総当たり）
    for &mode in SoftBlendMode::ALL {
        if mode == SoftBlendMode::Normal {
            continue;
        }
        let name = format!("blend-{mode:?}").to_lowercase();
        cases.push(soft_stroke_case(SoftStrokeSpec {
            name: &name,
            w: 8,
            h: 6,
            tool: SoftTool::Brush,
            color: Some([0, 128, 255, 200]),
            blend: mode,
            brush: SoftBrush {
                shape: Circle,
                size: 6,
                hardness: 50,
                spacing: 25,
            },
            flow: 80,
            opacity: 85,
            points: &[(128, 128), (1792, 128), (1792, 1152), (128, 1152)],
        }));
    }

    json!({ "version": 1, "cases": cases })
}

struct GradientCaseSpec<'a> {
    name: &'a str,
    w: u32,
    h: u32,
    offset: (i64, i64),
    kind: GradientKind,
    start: (i64, i64),
    end: (i64, i64),
    stops: Vec<GradientStop>,
    opacity: u8,
    blend: SoftBlendMode,
    dither: bool,
}

fn gradient_case(spec: GradientCaseSpec<'_>) -> Json {
    let GradientCaseSpec {
        name,
        w,
        h,
        offset,
        kind,
        start,
        end,
        stops,
        opacity,
        blend,
        dither,
    } = spec;
    let before = synthetic_rgba8(w, h);
    let mut raster = Raster::from_rows(w, h, PixelFormat::Rgba8, None, &before).unwrap();
    apply_gradient(
        &mut raster,
        IPoint {
            x: offset.0,
            y: offset.1,
        },
        kind,
        IPoint {
            x: start.0,
            y: start.1,
        },
        IPoint { x: end.0, y: end.1 },
        &stops,
        opacity,
        blend,
        dither,
        &kura_engine::NoMonitor,
    )
    .unwrap();
    let mut after = vec![0u8; before.len()];
    raster
        .read_rect(IRect::new(0, 0, w, h), &mut after)
        .unwrap();
    json!({
        "name": name,
        "width": w,
        "height": h,
        "offset": [offset.0, offset.1],
        "kind": kind,
        "start": [start.0, start.1],
        "end": [end.0, end.1],
        "stops": stops,
        "opacity": opacity,
        "blend": blend,
        "dither": dither,
        "beforeHex": hex_encode(&before),
        "afterHex": hex_encode(&after),
    })
}

/// 凍結 64×64 ブルーノイズ表・位置パラメータ・多点ストップ補間・RGBA8 グラデーションの共有ベクタ（M23 段 2）。
fn gradient_cases() -> Json {
    let bn_flat: Vec<u8> = BLUE_NOISE_64.iter().flatten().copied().collect();

    let pos_specs = [
        (
            "linear-diagonal",
            GradientKind::Linear,
            (256i64, 512i64),
            (2560i64, 1792i64),
            vec![(0i64, 0i64), (1, 2), (5, 4), (10, 7), (12, 9)],
        ),
        (
            "linear-degenerate",
            GradientKind::Linear,
            (512, 512),
            (512, 512),
            vec![(0, 0), (2, 2), (5, 5)],
        ),
        (
            "linear-far-bigint",
            GradientKind::Linear,
            (-FIXED_COORD_LIMIT, 0),
            (FIXED_COORD_LIMIT, 0),
            vec![(-100, 0), (0, 0), (100, 0)],
        ),
        (
            "radial-basic",
            GradientKind::Radial,
            (10 * 256 + 128, 10 * 256 + 128),
            (20 * 256 + 128, 10 * 256 + 128),
            vec![(10, 10), (15, 10), (10, 17), (25, 10), (13, 14)],
        ),
        (
            "radial-degenerate",
            GradientKind::Radial,
            (1024, 1024),
            (1024, 1024),
            vec![(4, 4), (0, 0)],
        ),
        (
            "angular-basic",
            GradientKind::Angular,
            (10 * 256 + 128, 10 * 256 + 128),
            (20 * 256 + 128, 10 * 256 + 128),
            vec![(10, 10), (15, 10), (10, 15), (5, 10), (10, 5), (14, 13)],
        ),
    ];
    let mut position_cases = Vec::new();
    for (name, kind, start, end, coords) in pos_specs {
        let s = IPoint {
            x: start.0,
            y: start.1,
        };
        let e = IPoint { x: end.0, y: end.1 };
        let values: Vec<u16> = coords
            .iter()
            .map(|&(x, y)| gradient_t(kind, s, e, x, y))
            .collect();
        position_cases.push(json!({
            "name": name,
            "kind": kind,
            "start": [start.0, start.1],
            "end": [end.0, end.1],
            "coords": coords,
            "values": values,
        }));
    }

    let stop_list = vec![
        GradientStop {
            pos: 8_000,
            color: [240, 20, 40, 255],
        },
        GradientStop {
            pos: 30_000,
            color: [255, 220, 10, 128],
        },
        GradientStop {
            pos: 30_000,
            color: [20, 220, 140, 200],
        },
        GradientStop {
            pos: 30_000,
            color: [30, 80, 250, 255],
        },
        GradientStop {
            pos: 58_000,
            color: [0, 0, 0, 0],
        },
    ];
    let probe_ts: Vec<u16> = vec![
        0, 7_999, 8_000, 15_000, 29_999, 30_000, 30_001, 44_000, 57_999, 58_000, 65_535,
    ];
    let stop_outputs: Vec<[u16; 4]> = probe_ts
        .iter()
        .map(|&t| sample_stops_16(&stop_list, t))
        .collect();

    let cases = vec![
        gradient_case(GradientCaseSpec {
            name: "linear-dither-multistop-offset",
            w: 16,
            h: 12,
            offset: (7, 11),
            kind: GradientKind::Linear,
            start: (8 * 256, 12 * 256),
            end: (22 * 256, 21 * 256),
            stops: stop_list.clone(),
            opacity: 85,
            blend: SoftBlendMode::Normal,
            dither: true,
        }),
        gradient_case(GradientCaseSpec {
            name: "radial-nodither-multiply",
            w: 14,
            h: 12,
            offset: (0, 0),
            kind: GradientKind::Radial,
            start: (6 * 256 + 128, 6 * 256 + 128),
            end: (13 * 256 + 128, 6 * 256 + 128),
            stops: vec![
                GradientStop {
                    pos: 0,
                    color: [255, 100, 40, 255],
                },
                GradientStop {
                    pos: 65_535,
                    color: [0, 0, 0, 0],
                },
            ],
            opacity: 80,
            blend: SoftBlendMode::Multiply,
            dither: false,
        }),
        gradient_case(GradientCaseSpec {
            name: "linear-dither-overlay-opaque",
            w: 16,
            h: 10,
            offset: (-3, 5),
            kind: GradientKind::Linear,
            start: (-2 * 256, 6 * 256),
            end: (12 * 256, 14 * 256),
            stops: vec![
                GradientStop {
                    pos: 0,
                    color: [10, 40, 200, 255],
                },
                GradientStop {
                    pos: 65_535,
                    color: [240, 200, 30, 255],
                },
            ],
            opacity: 100,
            blend: SoftBlendMode::Overlay,
            dither: true,
        }),
        gradient_case(GradientCaseSpec {
            name: "angular-dither-screen",
            w: 12,
            h: 12,
            offset: (0, 0),
            kind: GradientKind::Angular,
            start: (6 * 256 + 128, 6 * 256 + 128),
            end: (11 * 256 + 128, 8 * 256 + 128),
            stops: vec![
                GradientStop {
                    pos: 0,
                    color: [255, 50, 50, 255],
                },
                GradientStop {
                    pos: 32_768,
                    color: [50, 255, 100, 180],
                },
                GradientStop {
                    pos: 65_535,
                    color: [60, 90, 255, 255],
                },
            ],
            opacity: 90,
            blend: SoftBlendMode::Screen,
            dither: true,
        }),
    ];

    json!({
        "version": 1,
        "blueNoise64Hex": hex_encode(&bn_flat),
        "positionCases": position_cases,
        "stopTest": {
            "stops": stop_list,
            "ts": probe_ts,
            "outputs": stop_outputs,
        },
        "cases": cases,
    })
}

#[test]
fn vectors_match_the_frozen_files() {
    #[allow(clippy::disallowed_methods)]
    let bless = std::env::var("KURA_BLESS").is_ok_and(|v| v == "1");
    let mut failures = Vec::new();
    for (file, want) in [
        ("strokes.json", strokes()),
        ("over.json", over_cases()),
        ("points-invalid.json", invalid_points()),
        ("points-valid.json", valid_points()),
        ("fixed-points-valid.json", fixed_valid_points()),
        ("fixed-points-invalid.json", fixed_invalid_points()),
        ("soft-dabs.json", soft_dabs_cases()),
        ("soft-strokes.json", soft_strokes_cases()),
        ("gradients.json", gradient_cases()),
    ] {
        let path = dir().join(file);
        match std::fs::read_to_string(&path) {
            Ok(text) => {
                let frozen: Json = serde_json::from_str(&text).unwrap();
                if frozen != want {
                    failures.push(format!(
                        "{file}：凍結したベクタと違う結果です（描画の規則を変えたなら、操作のバージョンを上げて新しいファイルを足す）"
                    ));
                }
            }
            Err(_) if bless => {
                std::fs::create_dir_all(dir()).unwrap();
                std::fs::write(&path, serde_json::to_string_pretty(&want).unwrap() + "\n").unwrap();
            }
            Err(_) => failures.push(format!("{file} がありません（KURA_BLESS=1 で書けます）")),
        }
    }
    assert!(failures.is_empty(), "{failures:#?}");
}
