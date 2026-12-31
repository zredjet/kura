//! 別プロセス ML ワーカー（`--kura-ml-worker`）のプロトコル・リサイズ・出力 PNG 検証の構造化ファズ本体
//! （M26 段 5・E94。`fuzz/fuzz_targets/ml_wire.rs` および常時 CI テストから呼ぶ）。
//!
//! `kura-engine` には一切触れず、`kura-core::ml_worker` 側の外部境界（親⇔子フレーム読み書き・
//! チャンク分割受信・`RequestHead`／`ReplyHead` 検証・純整数凍結双線形リサイズ `resize_gray8_bilinear`・
//! ホスト FS 非接触のハーメティック `child::serve_request`・固定コーデックによる小寸 `Gray8` PNG 符号化決定性＆
//! 復号 1 ビット往復および破損 PNG 検証・`alloc_limit_bytes`）を
//! 任意バイト列と構造化変異で網羅検査する。

use std::io::Cursor;
use std::sync::Arc;

use kura_engine::codec::CodecSet;
use kura_engine::doc::DecodeOptions;
use kura_engine::value::{Image, ImageMeta, PixelFormat, Raster, Value};
use kura_engine::{Limits, NoMonitor};

use super::wire::{
    MAX_DIM, MAX_HEAD, MAX_PIXELS, MlOutputKind, PROTOCOL_VERSION, REPLY_MAGIC, REQUEST_MAGIC,
    ReplyError, ReplyHead, ReplyReader, ReplyStatus, RequestError, RequestHead, WireErrorCode,
    read_request, write_reply, write_request,
};
use super::{
    MlBackend, MlBackendError, MlBackendMeta, MlColorSpace, MlGenerator, RawMask,
    alloc_limit_bytes, child, resize_gray8_bilinear,
};

/// ファズで使う固定の期待ビルド識別子。
const FUZZ_STAMP: &str = r#"{"protocol":2,"core":"0.3.0","engine":"0.3.0","profile":"fuzz"}"#;
/// 別ビルド検出の照合に使う異スタンプ。
const OTHER_STAMP: &str = r#"{"protocol":2,"core":"9.9.9","engine":"9.9.9","profile":"other"}"#;

/// ファズ用の最小メモリ内バックエンド（ディスク非依存・無パニック）。
struct FuzzBackend;

impl MlBackend for FuzzBackend {
    fn env_meta(&self) -> MlBackendMeta {
        MlBackendMeta {
            os_version: "fuzz-os 1.0".into(),
            compute_device: "fuzz-cpu".into(),
        }
    }

    fn run(
        &self,
        _generator: MlGenerator,
        _color_space: MlColorSpace,
        _rgba: &[u8],
        _width: u32,
        _height: u32,
        _model_dir: Option<&std::path::Path>,
    ) -> Result<Option<RawMask>, MlBackendError> {
        Ok(None)
    }
}

/// `ml_wire` 構造化ファズの 1 入力を検査する。
///
/// 先頭バイトで 5 経路へ振り分け、パニック・無制限確保・往復不整合・チャンク分割不整合・
/// 補間値域違反／決定性違反／対称性違反がないことを検証する。
pub fn fuzz_ml_wire(data: &[u8]) {
    let Some((&mode, body)) = data.split_first() else {
        return;
    };
    match mode % 5 {
        0 => fuzz_raw_wire_frames(body),
        1 => fuzz_structured_heads(body),
        2 => fuzz_resize_bilinear(body),
        3 => fuzz_child_serve_and_png(body),
        _ => fuzz_alloc_and_mixed(body),
    }
}

/// 経路 0：生の任意バイト列およびマジック前置フレームを `read_request`・`ReplyReader` へ流す。
fn fuzz_raw_wire_frames(body: &[u8]) {
    // 1. 生バイト列そのままの要求読み取り
    if let Ok(req) = read_request(&mut Cursor::new(body), FUZZ_STAMP) {
        let mut reencoded = Vec::new();
        if write_request(&mut reencoded, &req).is_ok() {
            let round = read_request(&mut Cursor::new(reencoded.as_slice()), FUZZ_STAMP);
            assert_eq!(round, Ok(req));
            let foreign = read_request(&mut Cursor::new(reencoded.as_slice()), OTHER_STAMP);
            assert!(matches!(foreign, Err(RequestError::Foreign(_))));
        }
    }

    // 2. 生バイト列そのままの応答読み取り（1 チャンク vs 分割チャンクの完全一致）
    let single = push_all_reply(body, FUZZ_STAMP, body.len().max(1));
    let step = body.first().map_or(1, |&b| (usize::from(b) % 13) + 1);
    let chunked = push_all_reply(body, FUZZ_STAMP, step);
    assert_eq!(single, chunked, "ReplyReader はチャンク分割に依存しない");
    if let Ok(reply) = single {
        let mut reencoded = Vec::new();
        if write_reply(&mut reencoded, &reply).is_ok() {
            let round = push_all_reply(&reencoded, FUZZ_STAMP, 7);
            assert_eq!(round, Ok(reply));
            let foreign = push_all_reply(&reencoded, OTHER_STAMP, 5);
            assert!(matches!(foreign, Err(ReplyError::Foreign(_))));
        }
    }

    // 3. マジック前置フレーム（巨大長・0 長・上限境界を含む）で深い JSON 経路へ到達させる
    let sel = body.first().copied().unwrap_or(0);
    let payload = if body.len() > 1 { &body[1..] } else { body };
    let claimed_len: u32 = match sel % 6 {
        0 => u32::try_from(payload.len()).unwrap_or(u32::MAX),
        1 => 0,
        2 => MAX_HEAD,
        3 => MAX_HEAD.saturating_add(1),
        4 => u32::MAX,
        _ => {
            if payload.len() >= 4 {
                u32::from_le_bytes([payload[0], payload[1], payload[2], payload[3]])
            } else {
                u32::try_from(payload.len()).unwrap_or(0)
            }
        }
    };

    let mut req_frame = Vec::with_capacity(12 + payload.len());
    req_frame.extend_from_slice(&REQUEST_MAGIC);
    req_frame.extend_from_slice(&claimed_len.to_le_bytes());
    req_frame.extend_from_slice(payload);
    let _ = read_request(&mut Cursor::new(req_frame.as_slice()), FUZZ_STAMP);

    let mut rep_frame = Vec::with_capacity(12 + payload.len());
    rep_frame.extend_from_slice(&REPLY_MAGIC);
    rep_frame.extend_from_slice(&claimed_len.to_le_bytes());
    rep_frame.extend_from_slice(payload);
    let r1 = push_all_reply(&rep_frame, FUZZ_STAMP, rep_frame.len().max(1));
    let r2 = push_all_reply(&rep_frame, FUZZ_STAMP, 3);
    assert_eq!(r1, r2);
}

/// 経路 1：構造化 `RequestHead` / `ReplyHead` の境界値・異プロトコル・異スタンプ・末尾ゴミ検査。
fn fuzz_structured_heads(body: &[u8]) {
    let b = |i: usize| body.get(i).copied().unwrap_or(0);
    let protocol = match b(0) % 4 {
        0 => PROTOCOL_VERSION,
        1 => 0,
        2 => PROTOCOL_VERSION + 1,
        _ => u32::MAX,
    };
    let stamp = match b(1) % 3 {
        0 => FUZZ_STAMP.to_string(),
        1 => OTHER_STAMP.to_string(),
        _ => String::new(),
    };
    let generator = match b(2) % 6 {
        0 => "vision.foreground/1".to_string(),
        1 => "vision.person/1".to_string(),
        2 => "coreml.lama/1".to_string(),
        3 => "coreml.sam2/1".to_string(),
        4 => "coreml.birefnet/1".to_string(),
        _ => "unknown.model/9".to_string(),
    };
    let params = match b(3) % 4 {
        0 => serde_json::json!({}),
        1 => serde_json::json!({"threshold": b(4)}),
        2 => serde_json::json!([1, 2, 3]),
        _ => serde_json::json!(null),
    };
    let width = pick_dim(b(5), b(6));
    let height = pick_dim(b(7), b(8));
    let color_space = if b(9) & 1 == 0 {
        MlColorSpace::Srgb
    } else {
        MlColorSpace::DisplayP3
    };
    let req = RequestHead {
        protocol,
        stamp: stamp.clone(),
        generator,
        params,
        width,
        height,
        color_space,
        input_path: if b(10) & 1 == 0 {
            "/nonexistent/kura-ml-fuzz/input.raw".into()
        } else {
            "relative/input.raw".into()
        },
        output_path: if b(10) & 2 == 0 {
            "/nonexistent/kura-ml-fuzz/output.png".into()
        } else {
            "relative/output.png".into()
        },
        deadline_ms: u64::from(b(11)) * 1_000,
        output_kind: match b(10) >> 4 {
            0 => MlOutputKind::MaskGray8,
            1 => MlOutputKind::PatchRgba8,
            _ => MlOutputKind::Embedding,
        },
        model_dir: if b(10) & 4 != 0 {
            Some("/nonexistent/kura-ml-fuzz/model".into())
        } else {
            None
        },
        mask_path: if b(10) & 8 != 0 {
            Some("/nonexistent/kura-ml-fuzz/mask.raw".into())
        } else {
            None
        },
        embedding_dir: if b(11) & 1 != 0 {
            Some("/nonexistent/kura-ml-fuzz/emb".into())
        } else {
            None
        },
    };

    let mut req_buf = Vec::new();
    if write_request(&mut req_buf, &req).is_ok() {
        let got = read_request(&mut Cursor::new(req_buf.as_slice()), FUZZ_STAMP);
        if protocol == PROTOCOL_VERSION && stamp == FUZZ_STAMP {
            assert_eq!(got, Ok(req.clone()));
        } else {
            assert!(matches!(got, Err(RequestError::Foreign(_))));
        }
    }

    let status = match b(12) % 3 {
        0 => ReplyStatus::Ok,
        1 => ReplyStatus::Empty,
        _ => ReplyStatus::Error,
    };
    let error_code = match b(13) % 9 {
        0 => None,
        1 => Some(WireErrorCode::Foreign),
        2 => Some(WireErrorCode::Unsupported),
        3 => Some(WireErrorCode::Invalid),
        4 => Some(WireErrorCode::Limit),
        5 => Some(WireErrorCode::MemoryLimit),
        6 => Some(WireErrorCode::Io),
        7 => Some(WireErrorCode::Failed),
        _ => Some(WireErrorCode::Internal),
    };
    let reply = ReplyHead {
        stamp: stamp.clone(),
        status,
        width,
        height,
        non_zero_pixels: u64::from(b(14)),
        os_version: "macOS 26.2".into(),
        compute_device: "Apple Vision".into(),
        elapsed_ms: u64::from(b(15)),
        output_kind: match b(14) % 3 {
            0 => MlOutputKind::MaskGray8,
            1 => MlOutputKind::PatchRgba8,
            _ => MlOutputKind::Embedding,
        },
        bbox: if b(14) & 8 != 0 {
            Some([1, 2, 32, 24])
        } else {
            None
        },
        model_corrupt: None,
        error_code,
        message: if status == ReplyStatus::Error {
            Some("error".into())
        } else {
            None
        },
    };

    let mut rep_buf = Vec::new();
    if write_reply(&mut rep_buf, &reply).is_ok() {
        let got = push_all_reply(&rep_buf, FUZZ_STAMP, 5);
        if stamp == FUZZ_STAMP {
            assert_eq!(got, Ok(reply));
        } else {
            assert!(matches!(got, Err(ReplyError::Foreign(_))));
        }
        // 末尾に 1 バイト余分なゴミを付けると ReplyReader が必ず拒否する
        let mut with_tail = rep_buf;
        with_tail.push(b(16));
        assert!(push_all_reply(&with_tail, FUZZ_STAMP, 4).is_err());
    }
}

/// 経路 2：純整数凍結双線形リサイズ `resize_gray8_bilinear` の境界・値域・決定性・対称性検査。
fn fuzz_resize_bilinear(body: &[u8]) {
    if body.len() < 4 {
        return;
    }
    let mode = body[0];
    // 1. 無効寸法・上限超過・バイト長不一致の早期拒否（OOM せずに必ず Err を返す）
    if mode & 0x80 != 0 {
        let mw = pick_dim(body[0], body[1]);
        let mh = pick_dim(body[2], body[3]);
        let dw = pick_dim(body.get(4).copied().unwrap_or(0), body[1]);
        let dh = pick_dim(body.get(5).copied().unwrap_or(0), body[3]);
        let src = body.get(6..).unwrap_or(&[]);
        let expected = u64::from(mw).saturating_mul(u64::from(mh));
        let dst_pixels = u64::from(dw).saturating_mul(u64::from(dh));
        // 巨大有効配列を割り当てない範囲（または必ず失敗する無効入力）だけそのまま流す
        let invalid = mw == 0
            || mh == 0
            || dw == 0
            || dh == 0
            || mw > MAX_DIM
            || mh > MAX_DIM
            || dw > MAX_DIM
            || dh > MAX_DIM
            || expected > MAX_PIXELS
            || dst_pixels > MAX_PIXELS
            || (usize::try_from(expected) != Ok(src.len()));
        if invalid {
            assert!(resize_gray8_bilinear(src, mw, mh, dw, dh).is_err());
        } else if expected <= 4096 && dst_pixels <= 4096 {
            verify_small_resize(src, mw, mh, dw, dh);
        }
        return;
    }

    // 2. 小寸法の正当入力での数学的不変条件検査（値域・決定性・恒等・左右／上下反転対称性）
    let mw = u32::from(body[0] % 32) + 1;
    let mh = u32::from(body[1] % 32) + 1;
    let dw = u32::from(body[2] % 48) + 1;
    let dh = u32::from(body[3] % 48) + 1;
    let n = (mw as usize) * (mh as usize);
    let mut src = vec![0u8; n];
    let payload = &body[4..];
    if !payload.is_empty() {
        for (i, px) in src.iter_mut().enumerate() {
            *px = payload[i % payload.len()];
        }
    }

    verify_small_resize(&src, mw, mh, dw, dh);
}

/// 小寸法 `Gray8` リサイズの決定性・値域・恒等性・水平／垂直反転対称性を検証する。
fn verify_small_resize(src: &[u8], mw: u32, mh: u32, dw: u32, dh: u32) {
    let res1 = resize_gray8_bilinear(src, mw, mh, dw, dh);
    let res2 = resize_gray8_bilinear(src, mw, mh, dw, dh);
    assert!(
        res1.is_ok(),
        "valid small resize {mw}x{mh} -> {dw}x{dh} failed: {res1:?}"
    );
    assert!(res2.is_ok(), "second resize failed: {res2:?}");
    let (Ok(out1), Ok(out2)) = (res1, res2) else {
        return;
    };
    let dw_u = dw as usize;
    let dh_u = dh as usize;
    let mw_u = mw as usize;
    let mh_u = mh as usize;
    assert_eq!(out1.len(), dw_u * dh_u);
    assert_eq!(out1, out2, "resize_gray8_bilinear は 1 ビット決定的");

    // 値域不変条件：非負重み和 = 1 なので全出力画素は [min(src), max(src)] の内側
    let min_v = src.iter().copied().min().unwrap_or(0);
    let max_v = src.iter().copied().max().unwrap_or(0);
    for &v in &out1 {
        assert!(
            (min_v..=max_v).contains(&v),
            "値域逸脱: {v} not in [{min_v}, {max_v}]"
        );
    }

    if mw == dw && mh == dh {
        assert_eq!(out1, src, "同寸リサイズは恒等写像");
    }

    // 水平反転対称性：入力各行を左右反転すると出力各行も左右反転に 1 ビット一致
    let mut h_flipped = vec![0u8; src.len()];
    for y in 0..mh_u {
        for x in 0..mw_u {
            h_flipped[y * mw_u + (mw_u - 1 - x)] = src[y * mw_u + x];
        }
    }
    let h_res = resize_gray8_bilinear(&h_flipped, mw, mh, dw, dh);
    assert!(h_res.is_ok(), "水平反転リサイズが失敗: {h_res:?}");
    if let Ok(out_hflip) = h_res {
        for y in 0..dh_u {
            for x in 0..dw_u {
                assert_eq!(
                    out_hflip[y * dw_u + (dw_u - 1 - x)],
                    out1[y * dw_u + x],
                    "水平反転対称性が破れました ({mw}x{mh} -> {dw}x{dh})"
                );
            }
        }
    }

    // 垂直反転対称性：入力行順を上下反転すると出力行順も上下反転に 1 ビット一致
    let mut v_flipped = vec![0u8; src.len()];
    for y in 0..mh_u {
        let src_row = &src[y * mw_u..(y + 1) * mw_u];
        let dst_row = &mut v_flipped[(mh_u - 1 - y) * mw_u..(mh_u - y) * mw_u];
        dst_row.copy_from_slice(src_row);
    }
    let v_res = resize_gray8_bilinear(&v_flipped, mw, mh, dw, dh);
    assert!(v_res.is_ok(), "垂直反転リサイズが失敗: {v_res:?}");
    if let Ok(out_vflip) = v_res {
        for y in 0..dh_u {
            for x in 0..dw_u {
                assert_eq!(
                    out_vflip[(dh_u - 1 - y) * dw_u + x],
                    out1[y * dw_u + x],
                    "垂直反転対称性が破れました ({mw}x{mh} -> {dw}x{dh})"
                );
            }
        }
    }
}

/// ホスト任意 FS に一切触れないハーメティックな子側要求処理検証。
///
/// `read_request` が `Ok` のときは `input_path` / `output_path` を必ず固定相対パスへ差し替えてから
/// `child::serve_request` へ渡すことで、`symlink_metadata` / `File::open` のホスト FS 接触を 0 回に封じつつ
/// 生成器・パラメータ・寸法・画素上限検証および応答フレーム生成の整合性を検査する。
fn serve_hermetic(raw: &[u8], chunk_size: usize) {
    let mut req = read_request(&mut Cursor::new(raw), FUZZ_STAMP);
    if let Ok(ref mut head) = req {
        head.input_path = "fuzz-hermetic/input.raw".into();
        head.output_path = "fuzz-hermetic/output.png".into();
        head.model_dir = None;
        head.mask_path = None;
        head.embedding_dir = None;
    }
    let mut out = Vec::new();
    let res = child::serve_request(&FuzzBackend, FUZZ_STAMP, req, None, true, &mut out);
    assert!(res.is_ok(), "serve_request 書き出し失敗: {res:?}");
    let parsed = push_all_reply(&out, FUZZ_STAMP, chunk_size);
    assert!(
        parsed.is_ok(),
        "serve_request の出力が ReplyReader で読めません: {parsed:?}"
    );
}

/// 経路 3：ハーメティック `child::serve_request` 応答整合性と、`CodecSet::pinned()` による
/// `Gray8` PNG 符号化決定性・復号 1 ビット往復一致および破損 PNG 無パニック検査。
fn fuzz_child_serve_and_png(body: &[u8]) {
    // 1. 任意バイト列をハーメティックに処理し、出力は必ず ReplyReader で読める正規応答
    serve_hermetic(body, 11);

    // 2. マジック前置フレームでもホスト FS に一切触れず正規応答を返す
    if let Some((&sel, rest)) = body.split_first() {
        let mut frame = Vec::with_capacity(12 + rest.len());
        frame.extend_from_slice(&REQUEST_MAGIC);
        let len = if sel & 1 == 0 {
            u32::try_from(rest.len()).unwrap_or(0)
        } else {
            MAX_HEAD.saturating_add(7)
        };
        frame.extend_from_slice(&len.to_le_bytes());
        frame.extend_from_slice(rest);
        serve_hermetic(&frame, 9);
    }

    let codecs = CodecSet::pinned();
    let limits = Limits {
        max_pixels: 4096,
        max_dim: 128,
        ..Limits::default()
    };

    // 3. 任意の破損バイト列を固定 PNG デコーダ＋厳格 Limits へ流して無パニック・無 OOM
    let _ = codecs.decode(
        &mut Cursor::new(body),
        "png",
        &DecodeOptions::default(),
        &limits,
        &NoMonitor,
    );

    // 4. 小寸 Gray8 マスク（1..=64 × 1..=64、最大 4,096 px）のメモリ内 PNG 符号化決定性＋復号 1 ビット往復オラクル
    if body.len() >= 2 {
        let w = u32::from(body[0] % 64) + 1;
        let h = u32::from(body[1] % 64) + 1;
        let n = (w as usize) * (h as usize);
        let mut pixels = vec![0u8; n];
        let payload = &body[2..];
        if !payload.is_empty() {
            for (i, px) in pixels.iter_mut().enumerate() {
                *px = payload[i % payload.len()];
            }
        }
        let raster_res = Raster::from_rows(w, h, PixelFormat::Gray8, None, &pixels);
        assert!(raster_res.is_ok(), "Gray8 Raster 生成失敗: {raster_res:?}");
        if let Ok(px) = raster_res {
            let val = Value::Image(Arc::new(Image {
                px,
                meta: ImageMeta::default(),
            }));
            let opts = serde_json::json!({});
            let enc1 = codecs.encode_bytes(&val, "png", &opts, &NoMonitor);
            let enc2 = codecs.encode_bytes(&val, "png", &opts, &NoMonitor);
            assert!(enc1.is_ok(), "Gray8 PNG 符号化 1 回目失敗: {enc1:?}");
            assert!(enc2.is_ok(), "Gray8 PNG 符号化 2 回目失敗: {enc2:?}");
            if let (Ok((png1, _)), Ok((png2, _))) = (enc1, enc2) {
                assert_eq!(png1, png2, "CodecSet::pinned() PNG 符号化は 1 バイト決定的");
                let dec = codecs.decode(
                    &mut Cursor::new(&png1),
                    "png",
                    &DecodeOptions::default(),
                    &limits,
                    &NoMonitor,
                );
                assert!(dec.is_ok(), "符号化済み Gray8 PNG の復号失敗: {dec:?}");
                if let Ok((decoded, _)) = dec {
                    let is_image = matches!(decoded, Value::Image(_));
                    assert!(is_image, "復号結果が Value::Image ではありません");
                    if let Value::Image(im) = decoded {
                        assert_eq!(im.px.format(), PixelFormat::Gray8);
                        assert_eq!((im.px.width(), im.px.height()), (w, h));
                        let rows = im.px.to_rows();
                        assert_eq!(
                            rows.ok().as_deref(),
                            Some(pixels.as_slice()),
                            "Gray8 PNG 符号化⇔復号が 1 ビット一致しません ({w}x{h})"
                        );
                    }
                }
            }
        }
    }
}

/// 経路 4：`alloc_limit_bytes` のオーバーフロー耐性・単調性と、プロトコル識別子パース検査。
fn fuzz_alloc_and_mixed(body: &[u8]) {
    let w = if body.len() >= 4 {
        u32::from_le_bytes([body[0], body[1], body[2], body[3]])
    } else {
        0
    };
    let h = if body.len() >= 8 {
        u32::from_le_bytes([body[4], body[5], body[6], body[7]])
    } else {
        0
    };
    let lim = alloc_limit_bytes(w, h);
    assert!(lim >= (64 << 20), "alloc_limit_bytes 下限割れ: {lim}");
    let lim_larger = alloc_limit_bytes(w.saturating_add(1), h);
    assert!(lim_larger >= lim, "alloc_limit_bytes 単調性違反");

    if let Ok(s) = std::str::from_utf8(body) {
        let parsed = MlGenerator::parse(s);
        match s {
            "vision.foreground/1" => assert_eq!(parsed, Some(MlGenerator::Foreground)),
            "vision.person/1" => assert_eq!(parsed, Some(MlGenerator::Person)),
            "coreml.lama/1" => assert_eq!(parsed, Some(MlGenerator::Lama)),
            "coreml.sam2/1" => assert_eq!(parsed, Some(MlGenerator::Sam2)),
            "coreml.birefnet/1" => assert_eq!(parsed, Some(MlGenerator::BiRefNet)),
            _ => assert_eq!(parsed, None),
        }
    }
}

fn push_all_reply(bytes: &[u8], stamp: &str, chunk_size: usize) -> Result<ReplyHead, ReplyError> {
    let mut reader = ReplyReader::new(stamp);
    let step = chunk_size.max(1);
    for chunk in bytes.chunks(step) {
        if let Err(why) = reader.push(chunk) {
            return if reader.foreign().is_some() {
                Err(ReplyError::Foreign(why))
            } else {
                Err(ReplyError::Broken(why))
            };
        }
    }
    reader.finish()
}

fn pick_dim(sel: u8, fine: u8) -> u32 {
    match sel % 7 {
        0 => 0,
        1 => 1,
        2 => u32::from(fine % 16) + 1,
        3 => MAX_DIM,
        4 => MAX_DIM + 1,
        5 => 10_000, // 10_000 * 10_000 = 100MP > MAX_PIXELS
        _ => u32::MAX,
    }
}

/// `ml_wire` ファズ用の決定的シードコーパスを返す（全 5 経路・境界値を網羅）。
pub fn ml_wire_seeds() -> Vec<Vec<u8>> {
    let mut seeds = Vec::new();

    // 1. 正常 RequestHead フレーム（経路 0・経路 3）
    let req = RequestHead {
        protocol: PROTOCOL_VERSION,
        stamp: FUZZ_STAMP.into(),
        generator: "vision.foreground/1".into(),
        params: serde_json::json!({}),
        width: 32,
        height: 24,
        color_space: MlColorSpace::Srgb,
        input_path: "/nonexistent/in.raw".into(),
        output_path: "/nonexistent/out.png".into(),
        deadline_ms: 30_000,
        output_kind: MlOutputKind::MaskGray8,
        model_dir: None,
        mask_path: None,
        embedding_dir: None,
    };
    let mut req_frame = Vec::new();
    if write_request(&mut req_frame, &req).is_ok() {
        let mut s0 = vec![0u8];
        s0.extend_from_slice(&req_frame);
        seeds.push(s0);

        let mut s3 = vec![3u8];
        s3.extend_from_slice(&req_frame);
        seeds.push(s3);
    }

    // 2. 正常 ReplyHead フレーム（経路 0）
    let rep = ReplyHead {
        stamp: FUZZ_STAMP.into(),
        status: ReplyStatus::Ok,
        width: 32,
        height: 24,
        non_zero_pixels: 256,
        os_version: "macOS 26.2".into(),
        compute_device: "Apple Vision".into(),
        elapsed_ms: 15,
        output_kind: MlOutputKind::MaskGray8,
        bbox: None,
        model_corrupt: None,
        error_code: None,
        message: None,
    };
    let mut rep_frame = Vec::new();
    if write_reply(&mut rep_frame, &rep).is_ok() {
        let mut s0 = vec![0u8];
        s0.extend_from_slice(&rep_frame);
        seeds.push(s0);
    }

    // 3. 構造化ヘッド（経路 1）
    seeds.push(vec![
        1, 0, 0, 0, 0, 0, 2, 4, 2, 4, 0, 0, 10, 0, 0, 12, 5, 0xFF,
    ]);
    seeds.push(vec![
        1, 2, 1, 2, 2, 1, 4, 1, 5, 1, 1, 3, 2, 2, 5, 0, 0, 0x00,
    ]);

    // 4. リサイズ正常＋無効巨大寸法（経路 2）
    seeds.push(vec![2, 3, 2, 7, 5, 0, 64, 128, 192, 255, 17, 240]);
    seeds.push(vec![2, 0x85, 5, 5, 5, 5, 5, 1, 2, 3]);
    seeds.push(vec![2, 0x80, 0, 0, 0, 0, 0]);

    // 5. 壊れた PNG 先頭＋小寸 Gray8 PNG 往復シード（経路 3）
    seeds.push(vec![
        3, 0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A, 0, 0, 0, 13, b'I', b'H', b'D', b'R',
    ]);
    seeds.push(vec![3, 7, 5, 0, 64, 128, 192, 255, 17, 240]);
    // 経路 0 マジック前置 JSON 到達シード（sel = 0 → claimed_len == payload.len()）
    let mut s0_json = vec![0u8, 0u8];
    s0_json.extend_from_slice(br#"{"protocol":1,"stamp":"bad"}"#);
    seeds.push(s0_json);
    // 経路 2 mode & 0x80 != 0 かつ小寸有効入力（0x80 % 7 == 2 → mw=1, mh=1, dw=1, dh=1, len=1）シード
    seeds.push(vec![2, 0x80, 0, 1, 0, 1, 1, 42]);

    // 6. alloc_limit_bytes 極値（経路 4）
    seeds.push(vec![4, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF]);
    let mut s4_gen = vec![4u8];
    s4_gen.extend_from_slice(b"vision.foreground/1");
    seeds.push(s4_gen);

    seeds
}
