//! 3D LUT の値（`.cube`。M33b）。
//!
//! Adobe Cube LUT 1.0 形式の 3D LUT 格子（`R` 最速・`G` 中間・`B` 最遅：`idx = (b * size + g) * size + r`）と、
//! 元の `.cube` ファイルバイト列（`raw_bytes`。一時固定資源の Undo / Redo 復元で元の BLAKE3 ハッシュを
//! 厳密に再現するため）を共有 `Arc` で保持する。

use std::sync::Arc;

use crate::digest::Hasher;
use crate::error::EngineError;

/// 3D LUT 格子サイズの下限（Adobe Cube LUT 1.0 仕様）。
pub const MIN_LUT_SIZE: u32 = 2;
/// 3D LUT 格子サイズの上限（Adobe Cube LUT 1.0 仕様の一般的な最大）。
pub const MAX_LUT_SIZE: u32 = 65;

/// `-0.0` を `+0.0` へ正規化した IEEE-754 ビット表現。
#[inline]
pub(crate) fn canonical_f32_bits(v: f32) -> u32 {
    if v == 0.0 {
        0.0f32.to_bits()
    } else {
        v.to_bits()
    }
}

/// エンジン内で扱う 3D LUT データ（`Value::Lut(Arc<Lut3d>)` の内容）。
#[derive(Debug, Clone, PartialEq)]
pub struct Lut3d {
    /// 1 辺の格子点数（`2..=65`）。
    size: u32,
    /// 入力ドメイン下限（RGB 各成分が有限で `domain_max > domain_min`）。
    domain_min: [f32; 3],
    /// 入力ドメイン上限（RGB 各成分が有限で `domain_max > domain_min`）。
    domain_max: [f32; 3],
    /// 任意のタイトル文字列（`TITLE "..."`）。
    title: Option<String>,
    /// `size^3` 個の有限 RGB エントリ（R 最速 / G 中間 / B 最遅）。
    entries: Arc<[[f32; 3]]>,
    /// 元の `.cube` ファイルの生バイト列（復元時の BLAKE3 完全一致用）。
    raw_bytes: Arc<[u8]>,
}

impl Lut3d {
    /// 検証済みの成分から [`Lut3d`] を作る。
    pub fn new(
        size: u32,
        domain_min: [f32; 3],
        domain_max: [f32; 3],
        title: Option<String>,
        entries: Arc<[[f32; 3]]>,
        raw_bytes: Arc<[u8]>,
    ) -> Result<Self, EngineError> {
        if !(MIN_LUT_SIZE..=MAX_LUT_SIZE).contains(&size) {
            return Err(EngineError::Internal(format!(
                "3D LUT のサイズ {size} が範囲外です（{MIN_LUT_SIZE}〜{MAX_LUT_SIZE}）"
            )));
        }
        for c in 0..3 {
            if !domain_min[c].is_finite() || !domain_max[c].is_finite() {
                return Err(EngineError::Internal(
                    "3D LUT のドメイン値が有限ではありません".into(),
                ));
            }
            if domain_max[c] <= domain_min[c] {
                return Err(EngineError::Internal(
                    "3D LUT の DOMAIN_MAX は DOMAIN_MIN より大きくしてください".into(),
                ));
            }
        }
        let expected = (size as usize)
            .checked_mul(size as usize)
            .and_then(|n| n.checked_mul(size as usize))
            .ok_or_else(|| EngineError::Internal("3D LUT の要素数が溢れました".into()))?;
        if entries.len() != expected {
            return Err(EngineError::Internal(format!(
                "3D LUT のエントリ数が一致しません（期待 {expected}、実際 {}）",
                entries.len()
            )));
        }
        if entries
            .iter()
            .any(|e| !e[0].is_finite() || !e[1].is_finite() || !e[2].is_finite())
        {
            return Err(EngineError::Internal(
                "3D LUT のエントリに有限でない値が含まれています".into(),
            ));
        }
        Ok(Self {
            size,
            domain_min,
            domain_max,
            title,
            entries,
            raw_bytes,
        })
    }

    /// 1 辺の格子点数（`2..=65`）。
    #[inline]
    pub fn size(&self) -> u32 {
        self.size
    }

    /// 入力ドメイン下限。
    #[inline]
    pub fn domain_min(&self) -> [f32; 3] {
        self.domain_min
    }

    /// 入力ドメイン上限。
    #[inline]
    pub fn domain_max(&self) -> [f32; 3] {
        self.domain_max
    }

    /// タイトル文字列（あれば）。
    #[inline]
    pub fn title(&self) -> Option<&str> {
        self.title.as_deref()
    }

    /// 格子エントリスライス（R 最速 / G 中間 / B 最遅）。
    #[inline]
    pub fn entries(&self) -> &[[f32; 3]] {
        &self.entries
    }

    /// 元の `.cube` ファイルバイト列。
    #[inline]
    pub fn raw_bytes(&self) -> &[u8] {
        &self.raw_bytes
    }

    /// 格子点 `(r, g, b)` のエントリを返す（境界外は各軸 `size - 1` へクランプ）。
    #[inline]
    pub fn at(&self, r: u32, g: u32, b: u32) -> [f32; 3] {
        let max = self.size - 1;
        let s = self.size as usize;
        let idx = ((b.min(max) as usize) * s + (g.min(max) as usize)) * s + (r.min(max) as usize);
        self.entries[idx]
    }

    /// エントリ配列のメモリ占有バイト数。
    #[inline]
    pub fn entries_byte_len(&self) -> u64 {
        (self.entries.len() as u64).saturating_mul(12)
    }

    /// エントリ配列・元バイト列・タイトル文字列を合わせたバイト数（`Shape::Lut.bytes`）。
    #[inline]
    pub fn byte_len(&self) -> u64 {
        self.entries_byte_len()
            .saturating_add(self.raw_bytes.len() as u64)
            .saturating_add(self.title.as_deref().map_or(0, |t| t.len() as u64))
    }

    /// キャッシュ・予算の重複排除計上用チャンク `(実体先頭アドレス, バイト長)` を追記する。
    #[inline]
    pub(crate) fn chunks_into(&self, out: &mut Vec<(usize, u64)>) {
        if !self.entries.is_empty() {
            out.push((self.entries.as_ptr() as usize, self.entries_byte_len()));
        }
        if !self.raw_bytes.is_empty() {
            out.push((
                self.raw_bytes.as_ptr() as usize,
                self.raw_bytes.len() as u64,
            ));
        }
        if let Some(t) = self.title.as_deref()
            && !t.is_empty()
        {
            out.push((t.as_ptr() as usize, t.len() as u64));
        }
    }

    /// `kura-lut-v1` ダイジェストへ内容を書き込む（`-0.0 → +0.0` 正規化）。
    pub(crate) fn digest_into(&self, h: &mut Hasher) {
        h.u32(self.size);
        for &v in self.domain_min.iter().chain(self.domain_max.iter()) {
            h.u32(canonical_f32_bits(v));
        }
        for e in self.entries.iter() {
            h.u32(canonical_f32_bits(e[0]))
                .u32(canonical_f32_bits(e[1]))
                .u32(canonical_f32_bits(e[2]));
        }
    }
}
