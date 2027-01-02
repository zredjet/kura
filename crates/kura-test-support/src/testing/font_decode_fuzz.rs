//! ファズの対象 `font_decode`（M25 段 7。`fuzz/` の cargo-fuzz と `tests/fuzz_smoke.rs` の `font_decode`）：
//!
//! 変異・破損・悪意ある TTF / OTF / TTC（循環・重複・過剰オフセット・巨大 `numFaces`/`numTables`） /
//! WOFF 1.0（zlib 展開サイズ不一致・テーブル重複／未ソート・末尾ゴミ・`compLength > origLength`・展開爆弾） /
//! WOFF2 / `sbix` ビットマップ専用フォントを [`FontCodec`]（`font-kura-dec/1`）へ投入し、以下を網羅検査する：
//!
//! - `FontCodec::shape` と `FontCodec::decode` でパニック・OOM・`EngineError::Internal` が一切起きないこと
//! - `Limits::max_font_bytes` 超過や展開爆弾が上限以内で確実に拒否されること
//! - 復号成功時は 2 回復号の 1 ビット一致（決定性）、`shape.admits(&value.shape())`、および
//!   `skrifa` / `harfrust` / `text.render` v1 の描画まで通してもパニック 0・`Internal` 0・100% 決定的動作であること

use std::collections::BTreeMap;
use std::io::Cursor;

use crate::testing::font_gen::{FontPreset, build_sbix_only_ttf, preset_bytes, wrap_woff1};
use kura_engine::Digest;
use kura_engine::codec::Decoder;
use kura_engine::codec::font::FontCodec;
use kura_engine::doc::{
    DecodeOptions, Graph, InputId, InputRole, InputSlot, Node, NodeId, PortRef,
};
use kura_engine::error::EngineError;
use kura_engine::limits::Limits;
use kura_engine::monitor::NoMonitor;
use kura_engine::render::{Engine, InputValue};
use kura_engine::value::Value;
use serde_json::json;

/// 形式ヒント付きフォントファズ入力のマジック。
pub const KFNT_MAGIC: &[u8; 4] = b"KFNT";

/// ファズ用上限（展開爆弾・巨大 SFNT・巨大描画を確実に `Limit` で止める）。
pub fn font_fuzz_limits() -> Limits {
    Limits {
        max_font_bytes: 2 << 20,
        max_dim: 256,
        max_pixels: 256 * 256,
        max_value_bytes: 8 << 20,
        max_meta_bytes: 256 << 10,
        max_nodes: 64,
        ..Limits::default()
    }
}

/// 1 回の `font_decode` ファズ結果。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FontFuzzOutcome {
    /// `FontCodec` 復号成功・2 回決定性一致・`text.render` 通過まで検証を完走した。
    Decoded,
    /// 不正・非対応・上限超過フォントとして安全に拒否された（panic/`Internal` なし）。
    Refused,
}

fn infer_format(bytes: &[u8]) -> &'static str {
    if bytes.len() >= 4 {
        match &bytes[0..4] {
            b"wOFF" => "woff",
            b"wOF2" => "woff2",
            b"ttcf" => "ttc",
            b"OTTO" => "otf",
            _ => "ttf",
        }
    } else {
        "ttf"
    }
}

fn format_from_code(code: u8) -> &'static str {
    match code % 5 {
        0 => "ttf",
        1 => "otf",
        2 => "ttc",
        3 => "woff",
        _ => "woff2",
    }
}

/// 復号に成功した `Value::Font` を `text.render` v1（`skrifa`＋`harfrust`＋`tiny-skia`）まで通し、
/// パニック・`Internal` なし、および成功時の 2 回 1 ビット決定性を検証する。
fn probe_text_render(font_val: &Value, aux: u8, limits: &Limits) -> Result<(), EngineError> {
    let faces = match font_val {
        Value::Font(f) => f.faces().max(1),
        _ => {
            return Err(EngineError::Internal(
                "FontCodec が Value::Font 以外の値を返しました".into(),
            ));
        }
    };
    let face_index = u32::from(aux) % faces;
    let vertical = (aux & 0x80) != 0;

    let mut g = Graph::new_single();
    g.inputs = vec![InputSlot {
        id: InputId(0),
        role: InputRole::Primary,
        decode: DecodeOptions::default(),
    }];
    let node_id = NodeId(1);
    g.nodes.push(Node {
        id: node_id,
        op: "text.render".into(),
        v: 1,
        params: json!({
            "text": if vertical { "「あA1」ーfi" } else { "Aあ「1」fi אב" },
            "faceIndex": face_index,
            "fontSize": 16.0,
            "writingMode": if vertical { "vertical" } else { "horizontal" },
            "layout": "box",
            "boxExtent": 64.0,
            "align": "start",
            "lineHeight": 1.3,
            "letterSpacing": 0.5,
            "underline": (aux & 0x40) != 0,
            "strikethrough": (aux & 0x20) != 0,
            "fill": { "kind": "solid", "color": [240, 220, 200, 255] },
            "stroke": { "color": [20, 24, 36, 255], "width": 1.0, "join": "round" }
        }),
        inputs: vec![PortRef::Input { id: InputId(0) }],
        seed: 1,
        enabled: true,
        meta: None,
    });
    g.next_id = 2;
    g.outputs[0].from = PortRef::Node { id: node_id };

    let engine = Engine::with_limits(limits.clone())?;
    let shapes = BTreeMap::from([(InputId(0), font_val.shape())]);
    let plan = match engine.compile(&g, &shapes) {
        Ok(p) => p,
        Err(_) => return Ok(()),
    };
    let inputs = BTreeMap::from([(
        InputId(0),
        InputValue {
            value: font_val.clone(),
            source: Digest([0xF1; 32]),
        },
    )]);
    let r1 = match engine.render(&plan, &inputs, &NoMonitor) {
        Ok(r) => r,
        Err(e) if matches!(e.root(), EngineError::Internal(_)) => return Err(e),
        Err(_) => return Ok(()),
    };
    let r2 = match engine.render(&plan, &inputs, &NoMonitor) {
        Ok(r) => r,
        Err(e) if matches!(e.root(), EngineError::Internal(_)) => return Err(e),
        Err(e) => {
            return Err(EngineError::Internal(format!(
                "text.render の 1 回目が成功したのに 2 回目が失敗しました: {e}"
            )));
        }
    };
    let d1 = r1.outputs[0].value.digest()?;
    let d2 = r2.outputs[0].value.digest()?;
    if d1 != d2 {
        return Err(EngineError::Internal(
            "font_decode 後の text.render が非決定的です".into(),
        ));
    }
    let out_shape = plan.output_shapes()[0].1;
    if !out_shape.admits(&r1.outputs[0].value.shape()) {
        return Err(EngineError::Internal(format!(
            "text.render 出力形が推論形 {:?} に収まりません: {:?}",
            out_shape,
            r1.outputs[0].value.shape()
        )));
    }
    Ok(())
}

/// 1 入力を `FontCodec` へ投入し、復号・決定性・下流 `text.render` 通過を検証する。
pub fn font_decode_case(input: &[u8]) -> Result<FontFuzzOutcome, EngineError> {
    let (fmt, aux, payload) = if input.len() >= 6 && &input[0..4] == KFNT_MAGIC {
        (format_from_code(input[4]), input[5], &input[6..])
    } else {
        (
            infer_format(input),
            input.first().copied().unwrap_or(0),
            input,
        )
    };

    let limits = font_fuzz_limits();
    let opts = DecodeOptions::default();
    let codec = FontCodec;

    let shaped = match codec.shape(&mut Cursor::new(payload), fmt, &opts, &limits) {
        Ok(s) => s,
        Err(e @ EngineError::Internal(_)) => return Err(e),
        Err(_) => {
            // shape が拒否した入力に対して decode がパニック／Internal／誤受理しないことを確認する
            match codec.decode(&mut Cursor::new(payload), fmt, &opts, &limits, &NoMonitor) {
                Ok(_) => {
                    return Err(EngineError::Internal(format!(
                        "FontCodec::shape({fmt}) が拒否したのに decode が成功しました"
                    )));
                }
                Err(e @ EngineError::Internal(_)) => return Err(e),
                Err(_) => return Ok(FontFuzzOutcome::Refused),
            }
        }
    };

    let v1 = match codec.decode(&mut Cursor::new(payload), fmt, &opts, &limits, &NoMonitor) {
        Ok(v) => v,
        Err(e @ EngineError::Internal(_)) => return Err(e),
        Err(_) => {
            // 2 回目も確実に失敗する（決定性）
            match codec.decode(&mut Cursor::new(payload), fmt, &opts, &limits, &NoMonitor) {
                Ok(_) => {
                    return Err(EngineError::Internal(
                        "FontCodec::decode の 1 回目が失敗したのに 2 回目が成功しました".into(),
                    ));
                }
                Err(e @ EngineError::Internal(_)) => return Err(e),
                Err(_) => return Ok(FontFuzzOutcome::Refused),
            }
        }
    };

    let v2 = codec
        .decode(&mut Cursor::new(payload), fmt, &opts, &limits, &NoMonitor)
        .map_err(|e| {
            EngineError::Internal(format!(
                "FontCodec::decode の 1 回目が成功したのに 2 回目が失敗しました: {e}"
            ))
        })?;

    if v1.digest()? != v2.digest()? {
        return Err(EngineError::Internal(
            "FontCodec::decode が同一入力から異なるダイジェストを返しました".into(),
        ));
    }
    if !shaped.admits(&v1.shape()) {
        return Err(EngineError::Internal(format!(
            "FontCodec::shape {:?} が実値形 {:?} を含みません",
            shaped,
            v1.shape()
        )));
    }
    if v1.shape().value_bytes() > limits.max_font_bytes {
        return Err(EngineError::Internal(format!(
            "復号後フォントバイト数 {} が上限 {} を超えました",
            v1.shape().value_bytes(),
            limits.max_font_bytes
        )));
    }

    probe_text_render(&v1, aux, &limits)?;
    Ok(FontFuzzOutcome::Decoded)
}

/// cargo-fuzz・`fuzz_smoke` 共通入口。
pub fn fuzz_font_decode(input: &[u8]) -> Result<(), String> {
    font_decode_case(input)
        .map(|_| ())
        .map_err(|e| e.to_string())
}

fn wrap_kfnt(fmt_code: u8, aux: u8, payload: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(6 + payload.len());
    out.extend_from_slice(KFNT_MAGIC);
    out.push(fmt_code);
    out.push(aux);
    out.extend_from_slice(payload);
    out
}

/// `font_decode` の初期シード集（有効 5 プリセット＋WOFF2/`sbix`/悪意ある TTC・SFNT・WOFF1 破損種）。
pub fn font_decode_seeds() -> Vec<Vec<u8>> {
    let mut seeds = Vec::new();

    // 1. 有効 5 プリセット（生バイト＆KFNT ラップの両方）
    let std_ttf = preset_bytes(FontPreset::Standard);
    let var_ttf = preset_bytes(FontPreset::Variable);
    let fb_ttf = preset_bytes(FontPreset::FallbackExtra);
    let ttc_2f = preset_bytes(FontPreset::Ttc2Face);
    let woff_1 = preset_bytes(FontPreset::Woff1);

    seeds.push(std_ttf.clone());
    seeds.push(wrap_kfnt(0, 0x00, &std_ttf));
    seeds.push(wrap_kfnt(0, 0x80, &std_ttf)); // vertical text probe
    seeds.push(wrap_kfnt(0, 0x60, &var_ttf));
    seeds.push(wrap_kfnt(0, 0x00, &fb_ttf));
    seeds.push(ttc_2f.clone());
    seeds.push(wrap_kfnt(2, 0x01, &ttc_2f)); // face 1
    seeds.push(woff_1.clone());
    seeds.push(wrap_kfnt(3, 0x00, &woff_1));
    // WOFF1 非圧縮テーブル版
    seeds.push(wrap_kfnt(3, 0x00, &wrap_woff1(&std_ttf, false)));

    // 2. 非対応：sbix 専用ビットマップ TTF & WOFF2 ヘッダ
    seeds.push(wrap_kfnt(0, 0x00, &build_sbix_only_ttf()));
    let mut woff2 = b"wOF2".to_vec();
    woff2.extend_from_slice(&[0u8; 48]);
    seeds.push(wrap_kfnt(4, 0x00, &woff2));
    seeds.push(woff2);

    // 3. 悪意ある TTC（重複・循環オフセット・過剰 numFaces=2000）
    {
        let mut ttc_dup = Vec::new();
        ttc_dup.extend_from_slice(b"ttcf");
        ttc_dup.extend_from_slice(&0x0001_0000u32.to_be_bytes());
        ttc_dup.extend_from_slice(&8u32.to_be_bytes());
        // 8 face すべてが先頭オフセット 0（循環）を指す
        for _ in 0..8 {
            ttc_dup.extend_from_slice(&0u32.to_be_bytes());
        }
        seeds.push(wrap_kfnt(2, 0x00, &ttc_dup));

        let mut ttc_huge = Vec::new();
        ttc_huge.extend_from_slice(b"ttcf");
        ttc_huge.extend_from_slice(&0x0001_0000u32.to_be_bytes());
        ttc_huge.extend_from_slice(&2_000u32.to_be_bytes());
        seeds.push(wrap_kfnt(2, 0x00, &ttc_huge));
    }

    // 4. 悪意ある SFNT（numTables=600 > MAX_SFNT_TABLES）
    {
        let mut sfnt_huge = Vec::new();
        sfnt_huge.extend_from_slice(&[0x00, 0x01, 0x00, 0x00]);
        sfnt_huge.extend_from_slice(&600u16.to_be_bytes());
        sfnt_huge.extend_from_slice(&[0u8; 6]);
        seeds.push(wrap_kfnt(0, 0x00, &sfnt_huge));
    }

    // 5. 悪意ある WOFF 1.0 各種（展開爆弾・サイズ不一致・重複タグ・未ソートタグ・末尾ゴミ・comp > orig）
    {
        // (a) totalSfntSize = 64 MiB（max_font_bytes 超過）
        let mut bomb = woff_1.clone();
        if bomb.len() >= 20 {
            bomb[16..20].copy_from_slice(&(64u32 << 20).to_be_bytes());
        }
        seeds.push(wrap_kfnt(3, 0x00, &bomb));

        // (b) 末尾ゴミバイト付加（file_len != header.length）
        let mut trailing = woff_1.clone();
        trailing.extend_from_slice(&[0xDE, 0xAD, 0xBE, 0xEF]);
        seeds.push(wrap_kfnt(3, 0x00, &trailing));

        // (c) テーブル 0 の origLength を改ざん（zlib 展開サイズ不一致）
        let mut bad_orig = woff_1.clone();
        if bad_orig.len() >= 44 + 16 {
            let orig = u32::from_be_bytes([
                bad_orig[44 + 12],
                bad_orig[44 + 13],
                bad_orig[44 + 14],
                bad_orig[44 + 15],
            ]);
            bad_orig[44 + 12..44 + 16].copy_from_slice(&orig.saturating_add(16).to_be_bytes());
        }
        seeds.push(wrap_kfnt(3, 0x00, &bad_orig));

        // (d) 重複テーブルタグ（テーブル 1 のタグをテーブル 0 と同じにする）
        let mut dup_tag = woff_1.clone();
        if dup_tag.len() >= 44 + 24 {
            let t0 = [dup_tag[44], dup_tag[45], dup_tag[46], dup_tag[47]];
            dup_tag[64..68].copy_from_slice(&t0);
        }
        seeds.push(wrap_kfnt(3, 0x00, &dup_tag));

        // (e) 未ソートテーブルタグ（テーブル 0 とテーブル 1 のディレクトリ行を入れ替える）
        let mut unsorted = woff_1.clone();
        if unsorted.len() >= 44 + 40 {
            let mut e0 = [0u8; 20];
            let mut e1 = [0u8; 20];
            e0.copy_from_slice(&unsorted[44..64]);
            e1.copy_from_slice(&unsorted[64..84]);
            unsorted[44..64].copy_from_slice(&e1);
            unsorted[64..84].copy_from_slice(&e0);
        }
        seeds.push(wrap_kfnt(3, 0x00, &unsorted));

        // (f) compLength > origLength
        let mut comp_gt_orig = woff_1.clone();
        if comp_gt_orig.len() >= 44 + 16 {
            let orig = u32::from_be_bytes([
                comp_gt_orig[44 + 12],
                comp_gt_orig[44 + 13],
                comp_gt_orig[44 + 14],
                comp_gt_orig[44 + 15],
            ]);
            comp_gt_orig[44 + 8..44 + 12].copy_from_slice(&orig.saturating_add(4).to_be_bytes());
        }
        seeds.push(wrap_kfnt(3, 0x00, &comp_gt_orig));
    }

    // 6. 空・極短・切断
    seeds.push(Vec::new());
    seeds.push(wrap_kfnt(0, 0x00, &std_ttf[..std_ttf.len().min(64)]));
    seeds
}
