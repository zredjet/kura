//! 別プロセス ML ワーカー（`--kura-ml-worker`）との標準入出力プロトコル（M26 段 2。docs/editing.md §26.2）。
//!
//! 24MP 画像本体は `staging/ml-<pid>-<seq>/` 配下の一時ファイルで受け渡し、標準入力・標準出力には
//! 長さ付き軽量 JSON ヘッダ（上限 64 KiB）のみを流す。
//! - 親→子：`[8B "KURAMLW>"][4B u32 LE len][len B UTF-8 JSON RequestHead]`
//! - 子→親：`[8B "KURAMLW<"][4B u32 LE len][len B UTF-8 JSON ReplyHead]`
//!
//! 子は長さどおりに読んだら EOF を待たずに処理を開始する。

use std::io::{Read, Write};

use serde::{Deserialize, Serialize};

use super::MlColorSpace;

/// プロトコルバージョン（形を変えたら上げる。M32b-1 で 1 → 2 へ拡張）。
pub const PROTOCOL_VERSION: u32 = 2;
/// 親→子の先頭マジック。
pub const REQUEST_MAGIC: [u8; 8] = *b"KURAMLW>";
/// 子→親の先頭マジック。
pub const REPLY_MAGIC: [u8; 8] = *b"KURAMLW<";
/// ヘッダ JSON の最大バイト数（64 KiB）。
pub const MAX_HEAD: u32 = 64 << 10;
/// 1 辺の最大画素数（docs/editing.md §26.1）。
pub const MAX_DIM: u32 = 16_384;
/// 最大画素数（64MP。docs/editing.md §26.1）。
pub const MAX_PIXELS: u64 = 64_000_000;
/// 固定ヘッダ長（マジック 8B + JSON 長 4B）。
const LEAD: usize = 12;

/// ワーカーとの入出力形式種別（M32b-1 ワイヤプロトコル v2）。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum MlOutputKind {
    /// 等倍の `Gray8` マスク PNG（Vision・SAM 2.1・BiRefNet）。
    #[default]
    MaskGray8,
    /// クロップ領域の `Rgba8` 修復パッチ PNG（LaMa、`bbox` 座標付き）。
    PatchRgba8,
    /// `staging/` へ書き出す 8 MiB 埋め込みテンソル群（SAM 2.1 ImageEncoder）。
    Embedding,
}

impl MlOutputKind {
    const fn is_default(&self) -> bool {
        matches!(self, Self::MaskGray8)
    }
}

/// 親→子の要求 JSON ヘッダ（docs/editing.md §26.2、M32b-1 v2 拡張）。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct RequestHead {
    /// プロトコルバージョン（常に `2`）。
    pub protocol: u32,
    /// 親のビルド識別子（[`super::build_stamp`]）。
    pub stamp: String,
    /// 生成器識別子（例：`"vision.foreground/1"`、`"vision.person/1"`、`"coreml.lama/1"` 等）。
    pub generator: String,
    /// 生成器パラメータ（現在 `{}`）。
    pub params: serde_json::Value,
    /// 入力画像の幅（px）。
    pub width: u32,
    /// 入力画像の高さ（px）。
    pub height: u32,
    /// 入力 `Rgba8` の色空間（`srgb` または `displayP3`）。
    pub color_space: MlColorSpace,
    /// 入力生画素ファイル `input.raw` の絶対パス。
    pub input_path: String,
    /// 出力ファイル `output.png` の絶対パス（子が排他新規作成）。
    pub output_path: String,
    /// 親のタイムアウト（ミリ秒。子は `deadlineMs + SELF_GRACE` で自発終了する）。
    pub deadline_ms: u64,
    /// 期待する出力種別（省略時は `maskGray8`）。
    #[serde(default, skip_serializing_if = "MlOutputKind::is_default")]
    pub output_kind: MlOutputKind,
    /// 導入済み Core ML モデルディレクトリ（`<app_support>/models/...` 内の絶対非シンボリックリンクパス）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model_dir: Option<String>,
    /// 補助入力 `Gray8` 生マスクファイルの絶対パス（M32b-2 LaMa 修復用）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mask_path: Option<String>,
    /// 埋め込みキャッシュ用 `staging/` ディレクトリの絶対パス（M32b-3 SAM 2.1 用）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub embedding_dir: Option<String>,
}

/// 子→親の応答状態。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum ReplyStatus {
    /// 非空マスクを `outputPath` へ書き出した。
    Ok,
    /// 検出 0 件または全画素 0（`outputPath` は作成していない）。
    Empty,
    /// 失敗（`errorCode` と `message` を参照）。
    Error,
}

/// 子→親のエラー種別。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum WireErrorCode {
    /// 別のビルド・プロトコル不一致（親は一時的利用不能 `Unavailable` として扱う）。
    Foreign,
    /// 未対応環境・未対応生成器。
    Unsupported,
    /// 必要な Core ML モデルが未導入または破損している。
    ModelUnavailable,
    /// 不正な入力・引数。
    Invalid,
    /// 上限超過。
    Limit,
    /// `AllocMeter` による確保上限超過。
    MemoryLimit,
    /// ファイル入出力失敗。
    Io,
    /// 推論または PNG 符号化の失敗。
    Failed,
    /// ワーカーの内部エラー。
    Internal,
}

/// 子→親の応答 JSON ヘッダ（docs/editing.md §26.2、M32b-1 v2 拡張）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ReplyHead {
    /// 子のビルド識別子（[`super::build_stamp`]）。
    pub stamp: String,
    /// 応答状態（`"ok"` / `"empty"` / `"error"`）。
    pub status: ReplyStatus,
    /// 出力マスク・パッチの幅（`Empty` / `Error` 時は `0`）。
    pub width: u32,
    /// 出力マスク・パッチの高さ（`Empty` / `Error` 時は `0`）。
    pub height: u32,
    /// マスク内の非ゼロ画素数（`Ok` 時は 1 以上）。
    pub non_zero_pixels: u64,
    /// 推論を実行した OS 版。
    pub os_version: String,
    /// 推論を実行した装置情報。
    pub compute_device: String,
    /// 子側での処理時間（ミリ秒）。
    pub elapsed_ms: u64,
    /// 出力種別（省略時は `maskGray8`）。
    #[serde(default, skip_serializing_if = "MlOutputKind::is_default")]
    pub output_kind: MlOutputKind,
    /// 修復パッチ出力時の元画像上の矩形 `[x, y, w, h]`（M32b-2 LaMa 用）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bbox: Option<[u32; 4]>,
    /// `errorCode == ModelUnavailable` 時の破損フラグ（`Some(true)` = 破損、`Some(false)` = 未導入。文字列判定廃止用）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model_corrupt: Option<bool>,
    /// `status == Error` 時のエラー種別。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error_code: Option<WireErrorCode>,
    /// `status == Error` 時の日本語エラー文言。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub message: Option<String>,
}

/// 子の要求読み取り失敗理由。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RequestError {
    /// 別のビルドまたはプロトコルバージョン違いの親からの要求。
    Foreign(String),
    /// 破損・上限超過の要求。
    Broken(String),
}

impl std::fmt::Display for RequestError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Foreign(m) | Self::Broken(m) => f.write_str(m),
        }
    }
}

/// 親の応答読み取り・検証の失敗理由。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ReplyError {
    /// 別のビルドまたはプロトコルバージョン違いのワーカーからの応答。
    Foreign(String),
    /// 破損・長さ不足・形式不正の応答。
    Broken(String),
}

impl std::fmt::Display for ReplyError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Foreign(m) | Self::Broken(m) => f.write_str(m),
        }
    }
}

/// 親→子の要求フレームを書き出す。
pub fn write_request(w: &mut dyn Write, head: &RequestHead) -> std::io::Result<()> {
    let body = serde_json::to_vec(head).map_err(std::io::Error::other)?;
    if body.len() > MAX_HEAD as usize {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "ML 要求ヘッダが上限（64 KiB）を超えています",
        ));
    }
    w.write_all(&REQUEST_MAGIC)?;
    w.write_all(&(body.len() as u32).to_le_bytes())?;
    w.write_all(&body)?;
    Ok(())
}

/// 子→親の応答フレームを書き出す。
pub fn write_reply(w: &mut dyn Write, head: &ReplyHead) -> std::io::Result<()> {
    let body = serde_json::to_vec(head).map_err(std::io::Error::other)?;
    if body.len() > MAX_HEAD as usize {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "ML 応答ヘッダが上限（64 KiB）を超えています",
        ));
    }
    w.write_all(&REPLY_MAGIC)?;
    w.write_all(&(body.len() as u32).to_le_bytes())?;
    w.write_all(&body)?;
    Ok(())
}

/// 子のエラー応答を手早く構築して書き出す。
pub fn write_error(
    w: &mut dyn Write,
    stamp: &str,
    code: WireErrorCode,
    message: impl Into<String>,
) -> std::io::Result<()> {
    write_error_with_corrupt(w, stamp, code, None, message)
}

/// 子のエラー応答を `model_corrupt` 情報付きで書き出す。
pub fn write_error_with_corrupt(
    w: &mut dyn Write,
    stamp: &str,
    code: WireErrorCode,
    model_corrupt: Option<bool>,
    message: impl Into<String>,
) -> std::io::Result<()> {
    write_reply(
        w,
        &ReplyHead {
            stamp: stamp.to_string(),
            status: ReplyStatus::Error,
            width: 0,
            height: 0,
            non_zero_pixels: 0,
            os_version: String::new(),
            compute_device: String::new(),
            elapsed_ms: 0,
            output_kind: MlOutputKind::MaskGray8,
            bbox: None,
            model_corrupt,
            error_code: Some(code),
            message: Some(message.into()),
        },
    )
}

/// 先行チェック用の緩やかな要求ヘッダ（プロトコルバージョンとビルド識別子だけを先に照合する）。
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct RequestProbe {
    protocol: Option<u32>,
    stamp: Option<String>,
}

/// 子側で標準入力から要求フレームを 1 つ読む（EOF を待たない）。
pub fn read_request(r: &mut dyn Read, expected_stamp: &str) -> Result<RequestHead, RequestError> {
    let mut lead = [0u8; LEAD];
    r.read_exact(&mut lead)
        .map_err(|e| RequestError::Broken(format!("要求のヘッダを読めません: {e}")))?;
    if lead[..8] != REQUEST_MAGIC {
        return Err(RequestError::Foreign(
            "別のビルドまたは不正な先頭マジックの親からの要求です".into(),
        ));
    }
    let len = u32::from_le_bytes([lead[8], lead[9], lead[10], lead[11]]);
    if len == 0 || len > MAX_HEAD {
        return Err(RequestError::Broken(format!(
            "要求ヘッダ長 {len} が範囲外です"
        )));
    }
    let mut body = vec![0u8; len as usize];
    r.read_exact(&mut body)
        .map_err(|e| RequestError::Broken(format!("要求ヘッダ本文を読めません: {e}")))?;

    // 厳密デシリアライズ前にプロトコルバージョン・ビルド識別子を照合し、別ビルドからの追加フィールドでも Foreign を返せるようにする
    let probe: RequestProbe = serde_json::from_slice(&body)
        .map_err(|e| RequestError::Broken(format!("要求 JSON が壊れています: {e}")))?;
    if probe.protocol != Some(PROTOCOL_VERSION) {
        return Err(RequestError::Foreign(format!(
            "別のビルドのプロトコルバージョン（{:?}、期待 {PROTOCOL_VERSION}）です",
            probe.protocol
        )));
    }
    if probe.stamp.as_deref() != Some(expected_stamp) {
        return Err(RequestError::Foreign(
            "別のビルドの親からの要求（ビルド識別子の不一致）です".into(),
        ));
    }

    serde_json::from_slice::<RequestHead>(&body)
        .map_err(|e| RequestError::Broken(format!("要求 JSON の形が不正です: {e}")))
}

/// 親側で標準出力のチャンクを受け取り、上限・マジック・ビルド識別子を検証しながら応答を組み立てる。
#[derive(Debug)]
pub struct ReplyReader {
    expected_stamp: String,
    buf: Vec<u8>,
    expected_total: Option<usize>,
    foreign: Option<String>,
}

impl ReplyReader {
    /// 期待するビルド識別子 `expected_stamp` で受信器を作る。
    pub fn new(expected_stamp: &str) -> Self {
        Self {
            expected_stamp: expected_stamp.to_string(),
            buf: Vec::new(),
            expected_total: None,
            foreign: None,
        }
    }

    /// 受け取れる最大バイト数（`tools::Budget::max_stdout` に渡す）。
    pub const fn max_len(&self) -> usize {
        LEAD + MAX_HEAD as usize
    }

    /// 別のビルドのワーカーだった場合の理由。
    pub fn foreign(&self) -> Option<&str> {
        self.foreign.as_deref()
    }

    /// 子プロセスの標準出力チャンクを追加する。不正・上限超過なら即時エラーを返して子を止めさせる。
    pub fn push(&mut self, chunk: &[u8]) -> Result<(), String> {
        if self.buf.len().saturating_add(chunk.len()) > self.max_len() {
            return Err("応答が上限（64 KiB）を超えました".into());
        }
        self.buf.extend_from_slice(chunk);
        if self.expected_total.is_none() && self.buf.len() >= LEAD {
            if self.buf[..8] != REPLY_MAGIC {
                let why = "別のビルドまたは不正な応答マジックのワーカーです".to_string();
                self.foreign = Some(why.clone());
                return Err(why);
            }
            let len = u32::from_le_bytes([self.buf[8], self.buf[9], self.buf[10], self.buf[11]]);
            if len == 0 || len > MAX_HEAD {
                return Err(format!("応答ヘッダ長 {len} が範囲外です"));
            }
            self.expected_total = Some(LEAD + len as usize);
        }
        if let Some(total) = self.expected_total
            && self.buf.len() > total
        {
            return Err("応答の末尾に余分なバイトがあります".into());
        }
        Ok(())
    }

    /// 子プロセス終了後に応答を確定・検証する。
    pub fn finish(mut self) -> Result<ReplyHead, ReplyError> {
        let Some(total) = self.expected_total else {
            return Err(ReplyError::Broken("応答のヘッダが途中で切れました".into()));
        };
        if self.buf.len() != total {
            return Err(ReplyError::Broken(format!(
                "応答の長さが足りません（期待 {total}、実測 {}）",
                self.buf.len()
            )));
        }
        let body = &self.buf[LEAD..total];
        // 先にビルド識別子を照合
        #[derive(Deserialize)]
        #[serde(rename_all = "camelCase")]
        struct ReplyProbe {
            stamp: Option<String>,
        }
        let probe: ReplyProbe = serde_json::from_slice(body)
            .map_err(|e| ReplyError::Broken(format!("応答 JSON が壊れています: {e}")))?;
        if probe.stamp.as_deref() != Some(self.expected_stamp.as_str()) {
            let why = "別のビルドのワーカーからの応答（ビルド識別子の不一致）です".to_string();
            self.foreign = Some(why.clone());
            return Err(ReplyError::Foreign(why));
        }
        serde_json::from_slice::<ReplyHead>(body)
            .map_err(|e| ReplyError::Broken(format!("応答 JSON の形が不正です: {e}")))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_req(stamp: &str) -> RequestHead {
        RequestHead {
            protocol: PROTOCOL_VERSION,
            stamp: stamp.into(),
            generator: "vision.foreground/1".into(),
            params: serde_json::json!({}),
            width: 64,
            height: 48,
            color_space: MlColorSpace::Srgb,
            input_path: "/tmp/in.raw".into(),
            output_path: "/tmp/out.png".into(),
            deadline_ms: 30_000,
            output_kind: MlOutputKind::MaskGray8,
            model_dir: None,
            mask_path: None,
            embedding_dir: None,
        }
    }

    #[test]
    fn request_and_reply_round_trip_and_detect_foreign_build() {
        let stamp = r#"{"protocol":2,"core":"0.3.0"}"#;
        let req = sample_req(stamp);
        let mut buf = Vec::new();
        write_request(&mut buf, &req).unwrap();
        let decoded = read_request(&mut buf.as_slice(), stamp).unwrap();
        assert_eq!(decoded, req);
        // Vision v2 要求は既定フィールドを省略してコンパクトに送る
        let json_str = std::str::from_utf8(&buf[LEAD..]).unwrap();
        assert!(!json_str.contains("outputKind"), "{json_str}");
        assert!(!json_str.contains("modelDir"), "{json_str}");

        // 旧プロトコル v1 は先行プローブで Foreign を返す
        let mut v1_req = req.clone();
        v1_req.protocol = 1;
        let mut v1_buf = Vec::new();
        write_request(&mut v1_buf, &v1_req).unwrap();
        let v1_err = read_request(&mut v1_buf.as_slice(), stamp).unwrap_err();
        assert!(matches!(v1_err, RequestError::Foreign(_)), "{v1_err:?}");

        // 別スタンプは Foreign
        let err =
            read_request(&mut buf.as_slice(), r#"{"protocol":2,"core":"9.9.9"}"#).unwrap_err();
        assert!(matches!(err, RequestError::Foreign(_)), "{err:?}");

        // Core ML v2 拡張フィールド付き往復
        let v2_req = RequestHead {
            generator: "coreml.lama/1".into(),
            output_kind: MlOutputKind::PatchRgba8,
            model_dir: Some("/Users/me/Library/Application Support/dev.kura.Kura/models/coreml-lama-1/abcdef0123456789".into()),
            mask_path: Some("/tmp/mask.raw".into()),
            embedding_dir: Some("/tmp/emb".into()),
            ..req
        };
        let mut v2_buf = Vec::new();
        write_request(&mut v2_buf, &v2_req).unwrap();
        let v2_decoded = read_request(&mut v2_buf.as_slice(), stamp).unwrap();
        assert_eq!(v2_decoded, v2_req);

        // 応答往復と余分バイト拒否（bbox 付き含む）
        let reply = ReplyHead {
            stamp: stamp.into(),
            status: ReplyStatus::Ok,
            width: 64,
            height: 48,
            non_zero_pixels: 120,
            os_version: "macOS 26.2".into(),
            compute_device: "Apple Vision".into(),
            elapsed_ms: 12,
            output_kind: MlOutputKind::PatchRgba8,
            bbox: Some([10, 20, 64, 48]),
            model_corrupt: None,
            error_code: None,
            message: None,
        };
        let mut rbuf = Vec::new();
        write_reply(&mut rbuf, &reply).unwrap();
        let mut reader = ReplyReader::new(stamp);
        reader.push(&rbuf[..7]).unwrap();
        reader.push(&rbuf[7..]).unwrap();
        assert_eq!(reader.finish().unwrap(), reply);

        let mut reader_extra = ReplyReader::new(stamp);
        let mut with_extra = rbuf.clone();
        with_extra.push(0x00);
        assert!(reader_extra.push(&with_extra).is_err());

        // 応答スタンプ不一致は型付き ReplyError::Foreign を返す
        let mut reader_other = ReplyReader::new("other");
        reader_other.push(&rbuf).unwrap();
        let err = reader_other.finish().unwrap_err();
        assert!(matches!(err, ReplyError::Foreign(_)), "{err:?}");
    }
}
