//! Core ML BiRefNet-lite（`coreml.birefnet/1`）の定数・`params_json` ヘルパ（M32b-4。
//! docs/research/m32b-coreml-spike.md・docs/editing/ml-selection.md §26.11・ADR-291）。

use kura_engine::geom::IPoint;

/// コンパイル済み Core ML バンドル名（`.cpuAndGPU` 厳密固定）。
pub const BIREFNET_BUNDLE_NAME: &str = "birefnet-lite.mlmodelc";

/// `edit_ml_assets.compute_device` へ記録する計算装置表記。
pub const BIREFNET_COMPUTE_DEVICE: &str = "Core ML (BiRefNet-lite, cpuAndGPU)";

/// モデルの固定入力・出力辺長。
pub const BIREFNET_SIZE: u32 = 1024;

/// 全画面（`offset == (0, 0)`・等寸法）BiRefNet マスクの正規 `edit_ml_assets.params_json`（キー辞書順）。
pub fn birefnet_params_json(model_sha256: &str) -> String {
    serde_json::json!({ "modelSha256": model_sha256 }).to_string()
}

/// 配置レイヤーを含む任意対象 BiRefNet マスクの正規 `edit_ml_assets.params_json`（キー辞書順）。
pub fn birefnet_canonical_params_json(
    target_w: u32,
    target_h: u32,
    canvas_w: u32,
    canvas_h: u32,
    body_offset: IPoint,
    model_sha256: &str,
) -> String {
    if body_offset == (IPoint { x: 0, y: 0 }) && target_w == canvas_w && target_h == canvas_h {
        birefnet_params_json(model_sha256)
    } else {
        serde_json::json!({
            "canvas": [canvas_w, canvas_h],
            "modelSha256": model_sha256,
            "offset": [body_offset.x, body_offset.y],
        })
        .to_string()
    }
}

/// 64 桁小文字 16 進 SHA-256 文字列かを検証する。
pub fn is_valid_sha256_hex(s: &str) -> bool {
    s.len() == 64
        && s.bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

/// `edit_ml_assets.params_json` がポータブルな全画面 BiRefNet 形式
/// `{"modelSha256":"<64-hex>"}`（`canvas` / `offset` なし）である場合、その `modelSha256` を返す。
pub fn parse_portable_birefnet_params(params: &serde_json::Value) -> Option<&str> {
    let obj = params.as_object()?;
    if obj.len() != 1 {
        return None;
    }
    let sha = obj.get("modelSha256")?.as_str()?;
    is_valid_sha256_hex(sha).then_some(sha)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn params_json_is_sorted_and_portable_detection_rejects_placed_layers() {
        let sha = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";
        let full = birefnet_canonical_params_json(100, 80, 100, 80, IPoint { x: 0, y: 0 }, sha);
        assert_eq!(full, format!(r#"{{"modelSha256":"{sha}"}}"#));
        let full_val: serde_json::Value = serde_json::from_str(&full).unwrap();
        assert_eq!(parse_portable_birefnet_params(&full_val), Some(sha));

        let placed = birefnet_canonical_params_json(50, 40, 100, 80, IPoint { x: 10, y: 5 }, sha);
        assert_eq!(
            placed,
            format!(r#"{{"canvas":[100,80],"modelSha256":"{sha}","offset":[10,5]}}"#)
        );
        let placed_val: serde_json::Value = serde_json::from_str(&placed).unwrap();
        assert_eq!(parse_portable_birefnet_params(&placed_val), None);

        assert_eq!(
            parse_portable_birefnet_params(&serde_json::json!({ "modelSha256": "BAD" })),
            None
        );
        assert_eq!(parse_portable_birefnet_params(&serde_json::json!({})), None);
    }
}
