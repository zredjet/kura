//! `crates/kura-engine/src/codec/aseprite.rs` から移設したブラックボックス単体テスト（ADR-297）。
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use kura_engine::codec::Decoder;
use kura_engine::codec::aseprite::*;
use kura_engine::doc::DecodeOptions;
use kura_engine::error::EngineError;
use kura_engine::geom::{IPoint, IRect};
use kura_engine::imaging::blend::{self, BlendMode};
use kura_engine::limits::Limits;
use kura_engine::monitor::NoMonitor;
use kura_engine::value::{PixelFormat, Value};
use kura_test_support::testfiles::{AseCel, AseFrame, AseLayer, AseSlice, FileGen};
use std::io::Cursor;

fn layer(flags: u16, kind: u16, level: u16, blend: u16, opacity: u8) -> AseLayer {
    AseLayer {
        flags,
        kind,
        level,
        blend,
        opacity,
    }
}

fn cel(layer: u16, x: i16, y: i16, w: u16, h: u16) -> AseCel {
    AseCel {
        layer,
        x,
        y,
        opacity: 255,
        z: 0,
        kind: 2,
        w,
        h,
        link: 0,
        flip: false,
    }
}

fn sprite(depth: u16, flags: u32, layers: Vec<AseLayer>, frames: Vec<AseFrame>) -> FileGen {
    FileGen::Aseprite {
        w: 8,
        h: 6,
        depth,
        flags,
        transparent: 0,
        palette_len: 8,
        layers,
        frames,
        tileset: None,
        tags: vec![],
        slices: vec![],
        seed: 3,
        opaque_palette: true,
    }
}

fn decode(g: &FileGen) -> Result<Value, EngineError> {
    let bytes = g.bytes().unwrap();
    let shape = AsepriteCodec.shape(
        &mut Cursor::new(bytes.clone()),
        "aseprite",
        &DecodeOptions::default(),
        &Limits::default(),
    )?;
    let v = AsepriteCodec.decode(
        &mut Cursor::new(bytes),
        "aseprite",
        &DecodeOptions::default(),
        &Limits::default(),
        &NoMonitor,
    )?;
    assert!(shape.admits(&v.shape()), "{shape:?} {:?}", v.shape());
    Ok(v)
}

/// RGBA に広げる。完全に透明な画素の RGB は見えず合成にも効かないので 0 にそろえる。
fn rgba(v: &Value) -> Vec<u8> {
    let mut out = match v {
        Value::Image(i) => kura_engine::imaging::convert::to_rgba8_rows(&i.px).unwrap(),
        Value::Frames(f) => {
            kura_engine::imaging::convert::to_rgba8_rows(&f.frames()[0].px).unwrap()
        }
        Value::Audio(_) | Value::Font(_) | Value::Lut(_) => panic!(),
    };
    for p in out.as_chunks_mut::<4>().0.iter_mut() {
        if p[3] == 0 {
            p.fill(0);
        }
    }
    out
}

/// 見えないグループの子・参照層は描かない。グループを別に合成しない（フラグ 2 がない）ときは、グループの不透明度を使わない。
#[test]
fn hidden_groups_reference_layers_and_flattened_groups() {
    let frames = vec![AseFrame {
        duration: 50,
        cels: vec![cel(0, 0, 0, 8, 6), cel(2, 1, 1, 4, 4)],
    }];
    let only_bottom = decode(&sprite(
        32,
        1,
        vec![layer(1, 0, 0, 0, 255)],
        vec![AseFrame {
            duration: 50,
            cels: vec![cel(0, 0, 0, 8, 6)],
        }],
    ))
    .unwrap();
    // 見えないグループの子
    let hidden = decode(&sprite(
        32,
        1,
        vec![
            layer(1, 0, 0, 0, 255),
            layer(0, 1, 0, 0, 255),
            layer(1, 0, 1, 0, 255),
        ],
        frames.clone(),
    ))
    .unwrap();
    assert_eq!(rgba(&hidden), rgba(&only_bottom));
    // 参照層
    let reference = decode(&sprite(
        32,
        1,
        vec![
            layer(1, 0, 0, 0, 255),
            layer(1, 1, 0, 0, 255),
            layer(1 | 64, 0, 1, 0, 255),
        ],
        frames.clone(),
    ))
    .unwrap();
    assert_eq!(rgba(&reference), rgba(&only_bottom));
    // グループの不透明度 0 は、フラグ 2 がなければ使わない（子はそのまま描かれる）
    let flat = decode(&sprite(
        32,
        1,
        vec![
            layer(1, 0, 0, 0, 255),
            layer(1, 1, 0, 0, 0),
            layer(1, 0, 1, 0, 255),
        ],
        frames.clone(),
    ))
    .unwrap();
    let no_group = decode(&sprite(
        32,
        1,
        vec![
            layer(1, 0, 0, 0, 255),
            layer(1, 0, 0, 0, 255),
            layer(1, 0, 0, 0, 255),
        ],
        frames.clone(),
    ))
    .unwrap();
    assert_eq!(rgba(&flat), rgba(&no_group));
    // フラグ 2 があれば、不透明度 0 のグループは見えない
    let separate = decode(&sprite(
        32,
        1 | 2,
        vec![
            layer(1, 0, 0, 0, 255),
            layer(1, 1, 0, 0, 0),
            layer(1, 0, 1, 0, 255),
        ],
        frames,
    ))
    .unwrap();
    assert_eq!(rgba(&separate), rgba(&only_bottom));
}

/// z-index：同じ親の中で、位置 + z の順に描く（下の層を上に出す）。
#[test]
fn z_index_reorders_within_the_parent() {
    // 層 0 のセルに z = 2 を適用すると、層 1 の上に描かれる：層ごとに読んだ画素を手動で重ねた結果と同じ
    let make = |z: i16, visible: [u16; 2]| {
        let mut bottom = cel(0, 0, 0, 8, 6);
        bottom.z = z;
        bottom.opacity = 255;
        let mut top = cel(1, 0, 0, 8, 6);
        top.opacity = 255;
        sprite(
            32,
            1,
            vec![
                layer(visible[0], 0, 0, 0, 255),
                layer(visible[1], 0, 0, 0, 255),
            ],
            vec![AseFrame {
                duration: 1,
                cels: vec![bottom, top],
            }],
        )
    };
    let i0 = rgba(&decode(&make(0, [1, 0])).unwrap());
    let i1 = rgba(&decode(&make(0, [0, 1])).unwrap());
    let over = |under: &[u8], top: &[u8]| -> Vec<u8> {
        let v: Vec<u8> = under
            .as_chunks::<4>()
            .0
            .iter()
            .zip(top.as_chunks::<4>().0.iter())
            .flat_map(|(u, t)| {
                blend::normal([u[0], u[1], u[2], u[3]], [t[0], t[1], t[2], t[3]], 255)
            })
            .collect();
        visible_only(v)
    };
    assert_eq!(rgba(&decode(&make(0, [1, 1])).unwrap()), over(&i0, &i1));
    assert_eq!(rgba(&decode(&make(2, [1, 1])).unwrap()), over(&i1, &i0));
    // z が負なら下へ：層 1 に z = -2 を適用すると層 0 の下
    let mut g = make(0, [1, 1]);
    if let FileGen::Aseprite { frames, .. } = &mut g {
        frames[0].cels[1].z = -2;
    }
    assert_eq!(rgba(&decode(&g).unwrap()), over(&i1, &i0));
}

fn visible_only(mut v: Vec<u8>) -> Vec<u8> {
    for p in v.as_chunks_mut::<4>().0.iter_mut() {
        if p[3] == 0 {
            p.fill(0);
        }
    }
    v
}

/// グループを別に合成する：子を透明な領域に重ねてから、グループのブレンドと不透明度で下に重ねた手計算と同じ。
/// フラグ 1 がなければ層の不透明度は使わない（255 の層と同じ）。
#[test]
fn separate_groups_and_layer_opacity_flag() {
    let cels = |opacity: u8| AseFrame {
        duration: 1,
        cels: vec![
            AseCel {
                opacity,
                ..cel(0, 0, 0, 8, 6)
            },
            AseCel {
                opacity,
                ..cel(2, 1, 1, 6, 4)
            },
            AseCel {
                opacity,
                ..cel(3, -1, 2, 7, 4)
            },
        ],
    };
    // 層：0 下地・1 グループ（スクリーン、150）・2 子（通常）・3 子（乗算）
    let layers = |v: [u16; 4], g_blend: u16, g_op: u8| {
        vec![
            layer(v[0], 0, 0, 0, 255),
            layer(v[1], 1, 0, g_blend, g_op),
            layer(v[2], 0, 1, 0, 255),
            layer(v[3], 0, 1, 1, 255),
        ]
    };
    let alone =
        |v: [u16; 4]| rgba(&decode(&sprite(32, 1, layers(v, 0, 255), vec![cels(255)])).unwrap());
    let (base, c1, c2) = (
        alone([1, 1, 0, 0]),
        alone([0, 1, 1, 0]),
        alone([0, 1, 0, 1]),
    );
    let px = |v: &[u8], i: usize| [v[i * 4], v[i * 4 + 1], v[i * 4 + 2], v[i * 4 + 3]];
    let want: Vec<u8> = (0..48)
        .flat_map(|i| {
            let sub = blend::blend(
                BlendMode::Multiply,
                blend::normal([0; 4], px(&c1, i), 255),
                px(&c2, i),
                255,
            );
            blend::blend(BlendMode::Screen, px(&base, i), sub, 150)
        })
        .collect();
    let got = rgba(&decode(&sprite(32, 1 | 2, layers([1; 4], 2, 150), vec![cels(255)])).unwrap());
    assert_eq!(got, visible_only(want));
    // フラグ 1 なし：層 0 の不透明度 37 は使わない
    let with_flag = |flags: u32, op: u8| {
        let mut ls = layers([1, 0, 0, 0], 0, 255);
        ls[0].opacity = op;
        rgba(&decode(&sprite(32, flags, ls, vec![cels(255)])).unwrap())
    };
    assert_eq!(with_flag(0, 37), with_flag(1, 255));
    assert_ne!(with_flag(1, 37), with_flag(1, 255));
}

/// パレットに不透明でない色があれば（透明の番号のほかに）、番号のまま重ねない。
#[test]
fn palette_alpha_forces_rgba() {
    let make = |opaque: bool| FileGen::Aseprite {
        w: 8,
        h: 6,
        depth: 8,
        flags: 1,
        transparent: 0,
        palette_len: 64,
        layers: vec![layer(1, 0, 0, 0, 255), layer(1, 0, 0, 0, 255)],
        frames: vec![AseFrame {
            duration: 1,
            cels: vec![
                AseCel {
                    opacity: 255,
                    ..cel(0, 0, 0, 8, 6)
                },
                AseCel {
                    opacity: 255,
                    ..cel(1, 1, 1, 6, 4)
                },
            ],
        }],
        tileset: None,
        tags: vec![],
        slices: vec![],
        seed: 3,
        opaque_palette: opaque,
    };
    let fmt = |g: FileGen| match decode(&g).unwrap() {
        Value::Image(i) => i.px.format(),
        _ => panic!(),
    };
    assert_eq!(fmt(make(true)), PixelFormat::Indexed8);
    assert_eq!(fmt(make(false)), PixelFormat::Rgba8);
}

/// パレットの画像：通常・不透明度 255 だけなら番号のまま（Indexed8）。背景の層では透明の番号も色。ほかは Rgba8。
#[test]
fn indexed_mode_and_background_layers() {
    let frames = vec![AseFrame {
        duration: 1,
        cels: vec![cel(0, 0, 0, 8, 6), cel(1, 2, 1, 3, 3)],
    }];
    let fmt = |v: &Value| match v {
        Value::Image(i) => i.px.format(),
        _ => panic!(),
    };
    let plain = decode(&sprite(
        8,
        1,
        vec![layer(1, 0, 0, 0, 255), layer(1, 0, 0, 0, 255)],
        frames.clone(),
    ))
    .unwrap();
    assert_eq!(fmt(&plain), PixelFormat::Indexed8);
    let Value::Image(img) = &plain else { panic!() };
    assert_eq!(img.px.palette().unwrap().colors[0][3], 0);
    let multiply = decode(&sprite(
        8,
        1,
        vec![layer(1, 0, 0, 0, 255), layer(1, 0, 0, 1, 255)],
        frames.clone(),
    ))
    .unwrap();
    assert_eq!(fmt(&multiply), PixelFormat::Rgba8);
    let faded = decode(&sprite(
        8,
        1,
        vec![layer(1, 0, 0, 0, 255), layer(1, 0, 0, 0, 100)],
        frames.clone(),
    ))
    .unwrap();
    assert_eq!(fmt(&faded), PixelFormat::Rgba8);
    // フラグ 1 がなければ層の不透明度は使わない → 番号のまま
    let ignored = decode(&sprite(
        8,
        0,
        vec![layer(1, 0, 0, 0, 255), layer(1, 0, 0, 0, 100)],
        frames.clone(),
    ))
    .unwrap();
    assert_eq!(fmt(&ignored), PixelFormat::Indexed8);
    // 背景の層：透明の番号もパレットの色（アルファはそのまま）
    let bg = decode(&sprite(
        8,
        1,
        vec![layer(1 | 8, 0, 0, 0, 255), layer(1, 0, 0, 0, 255)],
        frames,
    ))
    .unwrap();
    let Value::Image(img) = &bg else { panic!() };
    assert_eq!(img.px.palette().unwrap().colors[0][3], 255);
}

/// 層 `layers` 枚・フレーム `frames` 個の w×h のスプライト（どのセルもキャンバスいっぱいの圧縮した画像）。`linked` なら
/// フレーム 1 からのセルはどれもフレーム 0 のセルを指す。`groups` なら、層を 2 段の入れ子のグループに入れて別に合成する。
fn layered(w: u16, h: u16, layers: u16, frames: u16, linked: bool, groups: bool) -> FileGen {
    let mut ls = Vec::new();
    if groups {
        ls.push(layer(1, 1, 0, 0, 255));
        ls.push(layer(1, 1, 1, 0, 200));
    }
    let level = if groups { 2 } else { 0 };
    let first = ls.len() as u16;
    ls.extend((0..layers).map(|_| layer(1, 0, level, 0, 255)));
    let fs = (0..frames)
        .map(|f| AseFrame {
            duration: 10,
            cels: (first..first + layers)
                .map(|l| {
                    if linked && f > 0 {
                        AseCel {
                            kind: 1,
                            link: 0,
                            ..cel(l, 0, 0, w, h)
                        }
                    } else {
                        cel(l, 0, 0, w, h)
                    }
                })
                .collect(),
        })
        .collect();
    let mut g = sprite(32, if groups { 3 } else { 1 }, ls, fs);
    if let FileGen::Aseprite { w: gw, h: gh, .. } = &mut g {
        (*gw, *gh) = (w, h);
    }
    g
}

/// 作業領域（段 10 の検証の X2。docs/editing.md §9.9）：展開したセルは、後のフレームのリンクが指すものだけを、値の大きさまで持つ（層 × フレームの数で
/// 増えない）。見積もり（`work_bytes`・`file_work_bytes`）は、ファイル全体 ＋ 持っておくセルの上限（値の大きさ）＋ キャンバス
/// 5 枚ぶん（合成のキャンバス・展開中のセル・タイルマップ・2 段の入れ子のグループ）以上。
#[test]
fn work_covers_the_file_and_the_retained_cels() {
    for (layers, frames, linked, groups) in [
        (16, 1, false, false),
        (16, 4, false, false),
        (16, 4, true, false),
        (3, 6, true, true),
        (40, 2, true, false),
    ] {
        let g = layered(64, 48, layers, frames, linked, groups);
        let bytes = g.bytes().unwrap();
        let (v, held) = decode_counted(
            &mut Cursor::new(bytes.clone()),
            &Limits::default(),
            &NoMonitor,
        )
        .unwrap();
        assert_eq!(v, decode(&g).unwrap());
        let what = format!("層 {layers}・フレーム {frames}・リンク {linked}・グループ {groups}");
        let shape = v.shape();
        let value = shape.value_bytes();
        let canvas = 64 * 48 * 4;
        assert_eq!(held.file, bytes.len() as u64);
        if !linked {
            assert_eq!(held.retained, 0, "{what}：リンクのないセルは持たない");
        }
        assert!(held.retained <= value, "{what}：{held:?} > 値 {value}");
        let declared = AsepriteCodec.file_work_bytes("aseprite", &shape, held.file);
        assert!(
            declared >= held.file + value + 5 * canvas,
            "{what}：{declared}"
        );
        // 長さが分からなければ、ファイルは値の大きさとみなす
        assert!(AsepriteCodec.work_bytes("aseprite", &shape) >= 2 * value + 5 * canvas);
    }
}

/// 層 `layers` 枚（層 0 だけ見える）・フレーム `frames` 個の 4×4 のスプライト。フレーム 0 の層 0 は生のセル、ほかの
/// フレームの層 0 はフレーム 0 へのリンク。どのフレームも、そのあとに、ない層（層の数から `distinct` 個）のリンクのセルを
/// 並べ、残りを最後のない層の番号で埋めて、セルを `cels` 個にする（段 10 の確認で、セルの数の 2 乗の計算コストになった形）。
fn crowded(layers: u16, frames: u16, distinct: u16, cels: usize) -> FileGen {
    let link = |l: u16| AseCel {
        kind: 1,
        link: 0,
        ..cel(l, 0, 0, 0, 0)
    };
    let fs = (0..frames)
        .map(|f| {
            let mut cs = vec![if f == 0 { cel(0, 0, 0, 4, 4) } else { link(0) }];
            cs.extend((0..distinct).map(|i| link(layers + i)));
            while cs.len() < cels {
                cs.push(link(layers + distinct - 1));
            }
            AseFrame {
                duration: 10,
                cels: cs,
            }
        })
        .collect();
    let ls = (0..layers)
        .map(|i| layer(u16::from(i == 0), 0, 0, 0, 255))
        .collect();
    let mut g = sprite(32, 1, ls, fs);
    if let FileGen::Aseprite { w, h, .. } = &mut g {
        (*w, *h) = (4, 4);
    }
    g
}

/// 段 10 の確認（aseprite のセルの計算コスト）：セルの表を引く計算コストは、セルの数 ＋ 層 × フレームの数に比例する（ない層の
/// セルが多いファイルも、層が多いファイルも、セルの並びを層ごとに先頭から走査しない）。
#[test]
fn cel_lookups_grow_with_the_cels_and_layers() {
    for (layers, frames, distinct, cels) in [
        (1, 1, 3_000, 12_000),
        (2, 3, 1_500, 6_000),
        (3_000, 1, 1, 12_000),
        (1_500, 3, 1, 3_000),
    ] {
        let g = crowded(layers, frames, distinct, cels);
        let (v, held) = decode_counted(
            &mut Cursor::new(g.bytes().unwrap()),
            &Limits::default(),
            &NoMonitor,
        )
        .unwrap();
        assert_eq!(v.shape().value_bytes(), 4 * 4 * 4 * u64::from(frames));
        let size = (cels as u64 + u64::from(layers)) * u64::from(frames);
        assert!(
            held.steps <= 4 * size + 64,
            "層 {layers}・フレーム {frames}・ない層 {distinct}・セル {cels}：計算コスト {}",
            held.steps
        );
    }
}

/// 段 10 の確認（aseprite のセルの計算コスト）：セルの表を作る間・層をたどる間に要求した中止は、すぐ `Canceled` になる（計算コスト
/// `CANCEL_EVERY` ごとに確認する）。
#[test]
fn cancel_while_walking_cels_and_layers() {
    for (layers, distinct, cels) in [(1, 3_000, 12_000), (12_000, 1, 100)] {
        let bytes = crowded(layers, 1, distinct, cels).bytes().unwrap();
        for k in 1..=3 {
            let mon = kura_engine::monitor::CancelAfter::new(k);
            let mut held = Held::default();
            let r = decode_into(
                &mut Cursor::new(bytes.clone()),
                &Limits::default(),
                &mon,
                &mut held,
            );
            let what = format!("層 {layers}・ない層 {distinct}・セル {cels}・{k} 回目で中止");
            assert!(matches!(r, Err(EngineError::Canceled)), "{what}：{r:?}");
            assert!(
                held.steps <= k * CANCEL_EVERY,
                "{what}：中止までの計算コスト {}",
                held.steps
            );
        }
    }
}

/// スライス・タグ・リンク・表示時間を読む。
#[test]
fn slices_tags_links_and_durations() {
    let mut g = sprite(
        32,
        1,
        vec![layer(1, 0, 0, 0, 255)],
        vec![
            AseFrame {
                duration: 40,
                cels: vec![cel(0, 1, 1, 3, 3)],
            },
            AseFrame {
                duration: 70,
                cels: vec![AseCel {
                    kind: 1,
                    link: 0,
                    ..cel(0, 5, 5, 1, 1)
                }],
            },
        ],
    );
    if let FileGen::Aseprite { tags, slices, .. } = &mut g {
        *tags = vec![("walk".into(), 0, 1)];
        *slices = vec![AseSlice {
            name: "hit".into(),
            rect: (1, 2, 4, 3),
            center: Some((1, 1, 2, 1)),
            pivot: Some((2, 3)),
        }];
    }
    let Value::Frames(f) = decode(&g).unwrap() else {
        panic!()
    };
    assert_eq!(
        f.frames().iter().map(|x| x.duration_ms).collect::<Vec<_>>(),
        vec![40, 70]
    );
    // リンクしたセルは同じ画像
    assert_eq!(f.frames()[0].px, f.frames()[1].px);
    assert_eq!(f.meta.tags.len(), 1);
    assert_eq!((f.meta.tags[0].from, f.meta.tags[0].to), (0, 1));
    let s = &f.meta.slices[0];
    assert_eq!(s.rect, IRect::new(1, 2, 4, 3));
    assert_eq!(s.center, Some(IRect::new(2, 3, 2, 1)));
    assert_eq!(s.pivot, Some(IPoint { x: 3, y: 5 }));
}

/// タイルの反転は読めない（Unsupported）。展開爆弾・壊れたファイルは落ちずにエラー。
#[test]
fn unsupported_bombs_and_broken_files() {
    use rand_chacha::rand_core::Rng;
    let mut flipped = sprite(
        32,
        1,
        vec![layer(1, 2, 0, 0, 255)],
        vec![AseFrame {
            duration: 1,
            cels: vec![AseCel {
                kind: 3,
                flip: true,
                ..cel(0, 0, 0, 2, 2)
            }],
        }],
    );
    if let FileGen::Aseprite { tileset, .. } = &mut flipped {
        *tileset = Some((2, 2, 3));
    }
    assert!(matches!(decode(&flipped), Err(EngineError::Unsupported(_))));
    // 64×64 と言いながら、展開すると大きくなるデータ → 大きさちょうどで止める
    let good = sprite(
        32,
        1,
        vec![layer(1, 0, 0, 0, 255)],
        vec![AseFrame {
            duration: 1,
            cels: vec![cel(0, 0, 0, 8, 6)],
        }],
    )
    .bytes()
    .unwrap();
    let mut r = kura_engine::determinism::rng(1);
    for _ in 0..500 {
        let mut b = good.clone();
        for _ in 0..1 + r.next_u32() % 4 {
            let i = r.next_u32() as usize % b.len();
            b[i] = r.next_u32() as u8;
        }
        let tight = Limits {
            max_value_bytes: 1 << 20,
            max_dim: 4_096,
            ..Limits::default()
        };
        let _ = AsepriteCodec.shape(
            &mut Cursor::new(b.clone()),
            "aseprite",
            &DecodeOptions::default(),
            &tight,
        );
        let _ = AsepriteCodec.decode(
            &mut Cursor::new(b),
            "aseprite",
            &DecodeOptions::default(),
            &tight,
            &NoMonitor,
        );
    }
    let bomb = {
        let px = vec![0u8; 4 * 64 * 64 * 64];
        let z = miniz_oxide::deflate::compress_to_vec_zlib(&px, 9);
        let mut b = good.clone();
        // セルのチャンクを、64×64 と書いた大きな展開のデータに差し替える
        let at = b.windows(2).rposition(|w| w == [0x05, 0x20]).unwrap() - 4;
        b.truncate(at);
        let mut body = Vec::new();
        body.extend_from_slice(&0u16.to_le_bytes());
        body.extend_from_slice(&[0, 0, 0, 0, 255]);
        body.extend_from_slice(&2u16.to_le_bytes());
        body.extend_from_slice(&[0u8; 7]);
        body.extend_from_slice(&64u16.to_le_bytes());
        body.extend_from_slice(&64u16.to_le_bytes());
        body.extend_from_slice(&z);
        b.extend_from_slice(&(body.len() as u32 + 6).to_le_bytes());
        b.extend_from_slice(&0x2005u16.to_le_bytes());
        b.extend_from_slice(&body);
        // フレームの長さを修正する
        let frame_len = (b.len() - 128) as u32;
        b[128..132].copy_from_slice(&frame_len.to_le_bytes());
        b
    };
    assert!(decode_bytes(bomb).is_err());
}

fn decode_bytes(b: Vec<u8>) -> Result<Value, EngineError> {
    AsepriteCodec.decode(
        &mut Cursor::new(b),
        "aseprite",
        &DecodeOptions::default(),
        &Limits::default(),
        &NoMonitor,
    )
}

/// グループの入れ子が深すぎるファイル・層の深さの値があふれるファイルは、落ちずに拒否する（スタックをあふれさせない）。
#[test]
fn deep_groups_are_refused() {
    let deep: Vec<AseLayer> = (0..200u16).map(|lv| layer(1, 1, lv, 0, 255)).collect();
    let g = sprite(
        32,
        1,
        deep,
        vec![AseFrame {
            duration: 1,
            cels: vec![],
        }],
    );
    assert!(matches!(decode(&g), Err(EngineError::Limit(_))));
    let odd = sprite(
        32,
        1,
        vec![layer(1, 1, 65_535, 0, 255), layer(1, 0, 1, 0, 255)],
        vec![AseFrame {
            duration: 1,
            cels: vec![],
        }],
    );
    assert!(matches!(decode(&odd), Err(EngineError::Limit(_))));
    // 64 段までは読める
    let ok: Vec<AseLayer> = (0..=64u16).map(|lv| layer(1, 1, lv, 0, 255)).collect();
    assert!(
        decode(&sprite(
            32,
            1,
            ok,
            vec![AseFrame {
                duration: 1,
                cels: vec![]
            }]
        ))
        .is_ok()
    );
}

/// タイルマップの展開は上限で拒否する。キャンバスの外のタイルは回さない。1 フレームの中でも中止できる。
#[test]
fn tilemap_bombs_and_cancel_inside_a_frame() {
    let mut g = sprite(
        32,
        1,
        vec![layer(1, 2, 0, 0, 255)],
        vec![AseFrame {
            duration: 1,
            cels: vec![AseCel {
                kind: 3,
                ..cel(0, 0, 0, 520, 520)
            }],
        }],
    );
    if let FileGen::Aseprite { tileset, .. } = &mut g {
        *tileset = Some((1, 1, 2));
    }
    let bytes = g.bytes().unwrap();
    let small = Limits {
        max_value_bytes: 1 << 20,
        ..Limits::default()
    };
    assert!(matches!(
        AsepriteCodec.decode(
            &mut Cursor::new(bytes.clone()),
            "aseprite",
            &DecodeOptions::default(),
            &small,
            &NoMonitor
        ),
        Err(EngineError::Limit(_))
    ));
    // 既定の上限なら読める（キャンバスの 8×6 だけ描く）
    assert!(decode_bytes(bytes).is_ok());
    // 大きなセルを描く途中で中止できる（中止の確認がフレームの切れ目だけでない）
    let big = FileGen::Aseprite {
        w: 128,
        h: 128,
        depth: 32,
        flags: 1,
        transparent: 0,
        palette_len: 8,
        layers: vec![layer(1, 0, 0, 0, 255)],
        frames: vec![AseFrame {
            duration: 1,
            cels: vec![cel(0, 0, 0, 128, 128)],
        }],
        tileset: None,
        tags: vec![],
        slices: vec![],
        seed: 3,
        opaque_palette: true,
    };
    let mon = kura_engine::monitor::CancelAfter::new(2);
    let r = AsepriteCodec.decode(
        &mut Cursor::new(big.bytes().unwrap()),
        "aseprite",
        &DecodeOptions::default(),
        &Limits::default(),
        &mon,
    );
    assert!(matches!(r, Err(EngineError::Canceled)));
}
