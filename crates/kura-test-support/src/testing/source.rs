//! テストの合成のソース（M13 段 1）：チャンクをシードと位置から決定的に作る音声のソース。60 分・3 時間の音声を、全体を持たずに
//! 遅延の値として作る（E41・`mem_smoke`）。作ったチャンクは LRU に置き（ファイルのソースと同じくストリーミング用の領域を持つ）、作った数を
//! 統計の `reads` で数える。

use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use rand_chacha::rand_core::Rng;

use kura_engine::audio::source::{AudioSource, ChunkLru, SourceStats, chunk_span};
use kura_engine::error::EngineError;

/// 合成のソース。サンプルは −0.5〜0.5 の一様な乱数（チャンネル `ch` の位置 i は `rng_at(seed, ch, i)` のストリームの u32。チャンクの
/// 区切りによらず位置で決まる）。
pub struct SyntheticSource {
    rate: u32,
    channels: usize,
    frames: u64,
    seed: u64,
    lru: ChunkLru,
    reads: AtomicU64,
    hits: AtomicU64,
}

impl SyntheticSource {
    /// ソースを作る。`lru_bytes` は作ったチャンクを置く LRU の上限。
    pub fn new(rate: u32, channels: usize, frames: u64, seed: u64, lru_bytes: u64) -> Self {
        Self {
            rate,
            channels,
            frames,
            seed,
            lru: ChunkLru::for_source(lru_bytes, channels, frames),
            reads: AtomicU64::new(0),
            hits: AtomicU64::new(0),
        }
    }

    /// 作ったチャンクの LRU（テストと測るため）。
    pub fn lru(&self) -> &ChunkLru {
        &self.lru
    }

    /// 位置 `i` から `n` 個のサンプル（チャンネル `ch`）。
    pub fn samples(&self, ch: usize, start: u64, n: usize) -> Vec<f32> {
        let mut r = kura_engine::determinism::rng_at(self.seed, ch as u64, u128::from(start));
        (0..n)
            .map(|_| (f64::from(r.next_u32()) / 4_294_967_296.0 - 0.5) as f32)
            .collect()
    }
}

impl AudioSource for SyntheticSource {
    fn rate(&self) -> u32 {
        self.rate
    }

    fn channels(&self) -> usize {
        self.channels
    }

    fn frames(&self) -> u64 {
        self.frames
    }

    fn read_chunk(&self, index: u32) -> Result<Vec<Arc<Vec<f32>>>, EngineError> {
        let (out, hit) = self.lru.get_or_load(index, || {
            let (start, end) = chunk_span(self.frames, index).ok_or_else(|| {
                EngineError::Internal(format!("合成のソースのチャンク {index} は範囲の外です"))
            })?;
            let n = usize::try_from(end - start)
                .map_err(|_| EngineError::Limit("チャンクが大きすぎます".into()))?;
            let out: Vec<Arc<Vec<f32>>> = (0..self.channels)
                .map(|ch| Arc::new(self.samples(ch, start, n)))
                .collect();
            self.reads.fetch_add(1, Ordering::Relaxed);
            Ok(out)
        })?;
        if hit {
            self.hits.fetch_add(1, Ordering::Relaxed);
        }
        Ok(out)
    }

    fn resident_bytes(&self) -> u64 {
        self.lru.capacity()
    }

    fn stats(&self) -> SourceStats {
        SourceStats {
            reads: self.reads.load(Ordering::Relaxed),
            hits: self.hits.load(Ordering::Relaxed),
            bytes_read: 0,
            streamed: self.lru.streamed(),
        }
    }
}
