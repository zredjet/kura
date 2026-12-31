//! 作業用の PCM のストア（M13 段 2。docs/editing.md §9.11）：直接シークして読めない形式（FLAC・Ogg・m4a・MP3・Platform・
//! External）の音声を、ストリーミングで読んで作業用の f32 WAV（アンカーの形。`wav::F32WavWriter` → `anchor::seal_wav`）に書いて
//! 置き、保存・エディタ（段 3・4）・作り直し・GC の照合がソースとして使う（`anchor::open_source`）。
//!
//! - ストアは `staging/pcm/`（`staging/engine` の隣）。名前は `<元のハッシュ 64 桁>-<キー 16 桁>.wav`。キーは BLAKE3
//!   （`kura-pcm-work-v1` ‖ 形式 ‖ 読み方の設定の正規の JSON ‖ デコーダの識別子か "any"）の先頭 8 バイト。書きかけは
//!   `.part` に書き、封をしてから改名する（見えている `.wav` はいつも封をし終えたもの）。再起動で消えるので `sync_all` しない。
//! - DB には記録しない：内容から決まる名前で、ライブラリを開くたびに `staging/` ごと消える（`clean_staging`）。バージョンの記録に
//!   入るのはアンカーに昇格したものだけ（段 3）。
//! - ディスクの空き：要る量（ヘッダ 84 ＋ 形の上限のサンプル ＋ メタデータの上限 16 MiB ＋ 余裕 1 GiB）より空きが少なければ、
//!   書く前に `CoreError::NoSpace`。空きはストアの存在するいちばん近い祖先で測る（ストアは最初に書くまでない）。空きが
//!   分からなければ確認しない。書く途中の ENOSPC は `CoreError::Io`（`is_no_space`）。
//! - 中止（`mon` の中止・デコーダの `Canceled`）は `CoreError::Canceled`（ジョブは一時停止・中止の止め方にコピーする。M13 段 3）。
//!   書きかけの `.part` は消す。
//! - 作る段の見積もり（計画なし）は [`ensure_estimate`]：実際に読む段のデコーダのストリームの作業領域（`CodecSet::shape_path_staged`
//!   で形を読めた段の `stage_stream_work_bytes`）＋ 窓の作業列 ＋ 値のダイジェスト ＋ ライターの作業列。呼び出し側は段ごとに確保し
//!   修正し、形を読めた段でストリーミングで読む（`decode` 閉包に `decode_stream_with_path(段の識別子)`。M13 段 2 の検証後の修正）。
//! - 寿命は参照の数で決める：[`WorkHandle`] を落とすと減り、0 になったら、残すフラグ（[`WorkHandle::retain_on_drop`]。一時停止
//!   した保存。ほかの利用側がまだ持っていてもフラグは保持しておき、取り直せば外す）がなければすぐ消し、あれば残す期限（30 分）まで残す。残すものの合計は min(8 GiB, 空き / 4) までで、古い順に
//!   消す（[`WorkPcmStore::sweep`]。残す手放しのたびと、GC のジョブの終わりに適用する）。一時停止したまま中止した保存の部分は
//!   中止の後始末で捨てる（[`WorkPcmStore::discard`]）。ライブラリを閉じるときは全部消す（[`WorkPcmStore::clear`]）。

use std::collections::BTreeMap;
use std::fs::File;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use kura_engine::codec::anchor::{self, AnchorContext};
use kura_engine::codec::stream::DecodeSink;
use kura_engine::codec::wav::F32WavWriter;
use kura_engine::codec::{DecodeStamp, ReadSeek};
use kura_engine::digest::{Hasher, canonical};
use kura_engine::doc::DecodeOptions;
use kura_engine::{EngineError, Limits, Monitor, Shape};

use crate::library::upgrade::FreeSpaceFn;
use crate::{CoreError, Result};

/// ストアの名前（ライブラリの `staging/` の下）。
pub const WORK_PCM_DIR: &str = "pcm";
/// 手放したものを残す期限（一時停止した保存の再開を待つ）。
pub const RETAIN_FOR: Duration = Duration::from_secs(30 * 60);
/// 残すものの合計の上限（空き / 4 とこれの小さいほう）。
pub const RETAIN_CAP: u64 = 8 << 30;
/// 空きの確認で見込む余裕。
const SPARE: u64 = 1 << 30;
/// ヘッダ（RIFF・fmt の拡張形式・data）の大きさ。
const HEADER: u64 = 44 + 40;
/// アンカーのヘッダ（メタデータ）の上限の見込み。
const META: u64 = 16 << 20;

/// 作業用の PCM を作る段の見積もり（計画なし。M13 段 3。docs/editing.md §12.10）：実際に読む段のデコーダのストリームの作業領域
/// `decoder_work`（`CodecSet::stage_stream_work_bytes`。読み取り側が持つ埋め込みの画像などを含む）＋ 窓の作業列（デコードの窓）
/// ＋ 値のダイジェスト（一括のプールの処理 `tasks` 個）＋ ライターの作業列（`F32WavWriter::work_bytes`）。長さが上限しか
/// 分からない形は上限で数える。
pub fn ensure_estimate(decoder_work: u64, shape: &Shape, tasks: u64) -> u64 {
    let Shape::Audio {
        channels, frames, ..
    } = *shape
    else {
        return u64::MAX;
    };
    decoder_work
        .saturating_add(kura_engine::codec::stream::stream_window_bytes(
            usize::from(channels),
            frames.max(),
        ))
        .saturating_add(kura_engine::audio::digest::PcmTreeDigest::work_bytes(
            usize::from(channels),
            tasks,
        ))
        .saturating_add(F32WavWriter::<File>::work_bytes())
}

/// 作業用の PCM のキー（元の内容・形式・読み方・デコーダ）。
#[derive(Debug, Clone, PartialEq)]
pub struct WorkKey {
    /// 元の内容のハッシュ。
    pub source: [u8; 32],
    /// 形式の ID。
    pub format: String,
    /// 読み方の設定。
    pub options: DecodeOptions,
    /// 読むデコーダの識別子（記録の識別子で読み直すとき。None は段の順）。
    pub decoder: Option<String>,
}

impl WorkKey {
    /// ファイルの名前（`<元のハッシュ 64 桁>-<キー 16 桁>.wav`）。
    pub fn file_name(&self) -> Result<String> {
        let opts = canonical(&self.options)
            .map_err(|e| CoreError::Invalid(format!("読み方の設定を正規の形にできません: {e}")))?;
        let d = Hasher::new("kura-pcm-work-v1")
            .bytes_with_len(self.format.as_bytes())
            .bytes_with_len(&opts)
            .bytes_with_len(self.decoder.as_deref().unwrap_or("any").as_bytes())
            .finish();
        let key: String = d.0[..8].iter().map(|b| format!("{b:02x}")).collect();
        let source: String = self.source.iter().map(|b| format!("{b:02x}")).collect();
        Ok(format!("{source}-{key}.wav"))
    }
}

/// 置いた作業用の PCM（封をした f32 WAV。アンカーの形）。
#[derive(Debug, Clone, PartialEq)]
pub struct WorkPcm {
    /// ファイルの場所。
    pub path: PathBuf,
    /// 元を読んだ記録（封のヘッダに入っている。値のダイジェストは中のサンプルのもの）。
    pub decoded: DecodeStamp,
    /// 値の形（長さは実際の長さ）。
    pub shape: Shape,
    /// ファイルの大きさ（バイト）。
    pub bytes: u64,
}

/// ストアの 1 項目。
struct Entry {
    pcm: Arc<WorkPcm>,
    refs: usize,
    /// 手放したあと残す期限（参照が 0 で、残すフラグがあったもの）。
    retained_until: Option<Instant>,
    /// 手放した順（古い順に消すため）。
    released_at: u64,
    /// 参照が 0 になったら残す（一時停止した保存が手放したとき、ほかの使い編集操作（エディタ・試聴）がまだ持っていても立てる。
    /// 取り直せば外す。M13 段 3 の検証後の修正）。
    retain_at_zero: bool,
}

/// ストアの内容（ハンドルと共有する）。
struct Inner {
    dir: PathBuf,
    free_space: Mutex<Option<Arc<FreeSpaceFn>>>,
    entries: Mutex<BTreeMap<String, Entry>>,
    retain_for: Mutex<Duration>,
    /// 書きかけの名前の通し番号・手放した順の番号。
    seq: AtomicU64,
    /// 書いている途中の作業用の PCM の分（空きの確認で、並べて書くほかの書き込みの量を引く。一括の k 本が同時に書く。M14 段 4 の
    /// 検証後の修正）。
    writing: AtomicU64,
}

/// 書いている途中の分（落とすと戻す）。
struct Writing<'a> {
    count: &'a AtomicU64,
    bytes: u64,
}

impl Drop for Writing<'_> {
    fn drop(&mut self) {
        self.count.fetch_sub(self.bytes, Ordering::AcqRel);
    }
}

impl Inner {
    fn entries(&self) -> std::sync::MutexGuard<'_, BTreeMap<String, Entry>> {
        self.entries.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// ストアのボリュームの空き。ストアはまだないことがある（開くたびの staging の掃除で消え、最初の `ensure` で作る）ので、
    /// 存在するいちばん近い祖先（同じボリュームの staging かライブラリ）で測る（ないパスでは空きを測れず、確認せずに
    /// 通ってしまうため。M13 段 2 の検証後の修正）。
    fn free(&self) -> Option<u64> {
        let f = self
            .free_space
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()?;
        let at = self.dir.ancestors().find(|p| p.exists())?;
        f(at)
    }

    /// 参照を 1 つ減らす（0 になったら、残すフラグがなければ消す。フラグは参照が残っていても保持しておき、最後の参照で効く）。残したときは、期限と残す上限をその場で適用する（[`Inner::sweep`]。
    /// GC のジョブを待たない。M13 段 3 の検証後の修正）。
    fn release(&self, name: &str, retain: bool) {
        let remove = {
            let mut entries = self.entries();
            let Some(e) = entries.get_mut(name) else {
                return;
            };
            e.refs = e.refs.saturating_sub(1);
            if retain {
                e.retain_at_zero = true;
            }
            if e.refs > 0 {
                return;
            }
            if e.retain_at_zero {
                let d = *self
                    .retain_for
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner);
                e.retained_until = Some(Instant::now() + d);
                e.released_at = self.seq.fetch_add(1, Ordering::Relaxed);
                None
            } else {
                entries.remove(name)
            }
        };
        match remove {
            Some(e) => remove_file(&e.pcm.path),
            None => self.sweep(),
        }
    }

    /// 期限を過ぎた・残す上限（min(8 GiB, 空き / 4)）を超えた手放したものを、古い順に消す。
    fn sweep(&self) {
        let now = Instant::now();
        let cap = self.free().map_or(RETAIN_CAP, |f| (f / 4).min(RETAIN_CAP));
        let removed: Vec<Entry> = {
            let mut entries = self.entries();
            let mut out = Vec::new();
            let expired: Vec<String> = entries
                .iter()
                .filter(|(_, e)| e.refs == 0 && e.retained_until.is_some_and(|t| t <= now))
                .map(|(k, _)| k.clone())
                .collect();
            for k in expired {
                out.extend(entries.remove(&k));
            }
            let mut retained: Vec<(u64, String, u64)> = entries
                .iter()
                .filter(|(_, e)| e.refs == 0)
                .map(|(k, e)| (e.released_at, k.clone(), e.pcm.bytes))
                .collect();
            retained.sort();
            let mut total: u64 = retained.iter().map(|r| r.2).sum();
            for (_, k, bytes) in retained {
                if total <= cap {
                    break;
                }
                out.extend(entries.remove(&k));
                total = total.saturating_sub(bytes);
            }
            out
        };
        for e in removed {
            remove_file(&e.pcm.path);
        }
    }
}

fn remove_file(path: &Path) {
    match std::fs::remove_file(path) {
        Ok(()) => {}
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => tracing::debug!(%e, path = %path.display(), "作業用の PCM を消せませんでした"),
    }
}

/// 作業用の PCM のストア（モジュールの説明）。
pub struct WorkPcmStore {
    inner: Arc<Inner>,
}

/// 作業用の PCM の参照（落とすと参照が減る）。
pub struct WorkHandle {
    pcm: Arc<WorkPcm>,
    name: String,
    inner: Arc<Inner>,
    retain: bool,
}

impl WorkHandle {
    /// 置いた作業用の PCM。
    pub fn pcm(&self) -> &WorkPcm {
        &self.pcm
    }

    /// ソースとして開く閉包（`anchor::open_source` に渡す）。
    pub fn opener(&self) -> kura_engine::audio::source::Opener {
        let path = self.pcm.path.clone();
        Arc::new(move || {
            let f = File::open(&path)?;
            Ok(Box::new(std::io::BufReader::new(f)) as Box<dyn ReadSeek + Send>)
        })
    }

    /// 手放したあとも残す期限まで残す（一時停止した保存。再開で作り直さない）。ほかの利用側がまだ持っていれば、最後の参照を
    /// 落としたときに残す。
    pub fn retain_on_drop(&mut self) {
        self.retain = true;
    }
}

impl Drop for WorkHandle {
    fn drop(&mut self) {
        self.inner.release(&self.name, self.retain);
    }
}

/// コピーすると参照が 1 つ増える（エディタが保存に入力を貸すとき。M13 段 3）。残すフラグはコピーせず、取り直したのでストアのフラグも外す。
impl Clone for WorkHandle {
    fn clone(&self) -> Self {
        if let Some(e) = self.inner.entries().get_mut(&self.name) {
            e.refs += 1;
            e.retained_until = None;
            e.retain_at_zero = false;
        }
        Self {
            pcm: self.pcm.clone(),
            name: self.name.clone(),
            inner: self.inner.clone(),
            retain: false,
        }
    }
}

/// 書きかけの `.part`（落とすと消す）。
struct Part(PathBuf);

impl Drop for Part {
    fn drop(&mut self) {
        remove_file(&self.0);
    }
}

impl WorkPcmStore {
    /// ストア `dir`（`staging/pcm`）と空きを測る関数で作る（まだ何も作らない）。
    pub fn new(dir: PathBuf, free_space: Option<Arc<FreeSpaceFn>>) -> Self {
        Self {
            inner: Arc::new(Inner {
                dir,
                free_space: Mutex::new(free_space),
                entries: Mutex::new(BTreeMap::new()),
                retain_for: Mutex::new(RETAIN_FOR),
                seq: AtomicU64::new(0),
                writing: AtomicU64::new(0),
            }),
        }
    }

    /// ストアの場所。
    pub fn dir(&self) -> &Path {
        &self.inner.dir
    }

    /// 空きを測る関数を入れ替える（ライブラリを開くとき。kura-mac の `volume_capacity`）。
    pub fn set_free_space(&self, f: Option<Arc<FreeSpaceFn>>) {
        *self
            .inner
            .free_space
            .lock()
            .unwrap_or_else(PoisonError::into_inner) = f;
    }

    /// 手放したものを残す期限を変える（テスト）。
    pub fn set_retention(&self, d: Duration) {
        *self
            .inner
            .retain_for
            .lock()
            .unwrap_or_else(PoisonError::into_inner) = d;
    }

    /// 置いたものの数と大きさの和（テスト・調べ物）。
    pub fn usage(&self) -> (usize, u64) {
        let entries = self.inner.entries();
        (
            entries.len(),
            entries.values().map(|e| e.pcm.bytes).sum::<u64>(),
        )
    }

    fn handle(&self, name: &str, e: &mut Entry) -> WorkHandle {
        e.refs += 1;
        e.retained_until = None;
        e.retain_at_zero = false;
        WorkHandle {
            pcm: e.pcm.clone(),
            name: name.to_string(),
            inner: self.inner.clone(),
            retain: false,
        }
    }

    /// 封をし終えた作業用の PCM があれば、その参照。
    pub fn find(&self, key: &WorkKey) -> Option<WorkHandle> {
        let name = key.file_name().ok()?;
        let mut entries = self.inner.entries();
        let e = entries.get_mut(&name)?;
        Some(self.handle(&name, e))
    }

    /// ディスクの空きを確認し、書き終えるまでその部分を取っておく（形の上限 `bound` の音声を書く前）。要る空きは、この 1 本と、
    /// 書いている途中のほかの書き込みの量と、余裕（ほかの書き込みがすでに書いた箇所も数えるので、多めに見る）。
    fn check_space(&self, bound: &Shape) -> Result<Writing<'_>> {
        let Shape::Audio {
            channels, frames, ..
        } = bound
        else {
            return Err(CoreError::Invalid("音声の形ではありません".into()));
        };
        let bytes = HEADER
            .saturating_add(
                frames
                    .max()
                    .saturating_mul(u64::from(*channels))
                    .saturating_mul(4),
            )
            .saturating_add(META);
        let others = self.inner.writing.fetch_add(bytes, Ordering::AcqRel);
        let writing = Writing {
            count: &self.inner.writing,
            bytes,
        };
        let needed = others.saturating_add(bytes).saturating_add(SPARE);
        if let Some(available) = self.inner.free()
            && available < needed
        {
            return Err(CoreError::NoSpace { needed, available });
        }
        Ok(writing)
    }

    /// キー `key` の作業用の PCM を返す。なければ、`decode`（受け手にストリーミングで読む。`CodecSet::decode_stream_path` など）で
    /// `.part` に書き、元の読み取りの記録で封をして改名し、置く。形の上限 `bound` で空きを先に確認する。
    pub fn ensure(
        &self,
        key: &WorkKey,
        bound: &Shape,
        cx: AnchorContext,
        decode: impl FnOnce(&mut dyn DecodeSink) -> std::result::Result<DecodeStamp, EngineError>,
        limits: &Limits,
        mon: &dyn Monitor,
    ) -> Result<WorkHandle> {
        if let Some(h) = self.find(key) {
            return Ok(h);
        }
        let _writing = self.check_space(bound)?;
        let name = key.file_name()?;
        std::fs::create_dir_all(&self.inner.dir)?;
        let seq = self.inner.seq.fetch_add(1, Ordering::Relaxed);
        let part = Part(self.inner.dir.join(format!("{name}.{seq}.part")));
        let file = std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .create_new(true)
            .open(&part.0)?;
        let mut writer = F32WavWriter::new(file);
        let decoded = decode(&mut writer).map_err(engine_err)?;
        if mon.canceled() {
            return Err(CoreError::Canceled);
        }
        let end = writer
            .stream_end()
            .cloned()
            .ok_or_else(|| CoreError::Invalid("作業用の PCM を書き終えていません".into()))?;
        let (rate, channels) = writer.format();
        let data_end = writer.data_end();
        let mut file = writer.into_inner();
        let stamp = anchor::seal_wav(&mut file, data_end, &decoded, &cx, &end.meta, limits)
            .map_err(engine_err)?;
        drop(file);
        let path = self.inner.dir.join(&name);
        let pcm = Arc::new(WorkPcm {
            path: path.clone(),
            decoded,
            shape: Shape::Audio {
                rate,
                channels: u16::try_from(channels)
                    .map_err(|_| CoreError::Invalid("チャンネルが多すぎます".into()))?,
                frames: kura_engine::Dim::Exact(end.frames),
            },
            bytes: stamp.bytes,
        });
        let mut entries = self.inner.entries();
        // 同じキーをほかが先に置いていれば、そちらを使う（こちらの .part は落とすと消える）
        if let Some(e) = entries.get_mut(&name) {
            return Ok(self.handle(&name, e));
        }
        std::fs::rename(&part.0, &path)?;
        std::mem::forget(part);
        let mut e = Entry {
            pcm,
            refs: 0,
            retained_until: None,
            released_at: 0,
            retain_at_zero: false,
        };
        let h = self.handle(&name, &mut e);
        entries.insert(name, e);
        Ok(h)
    }

    /// 期限を過ぎた・残す上限（min(8 GiB, 空き / 4)）を超えた手放したものを、古い順に消す（残す手放しのたびにも適用する）。
    pub fn sweep(&self) {
        self.inner.sweep();
    }

    /// キー `key` の作業用の PCM を捨てる（一時停止したまま中止した保存の後始末。M13 段 3 の検証後の修正）：残すフラグを外し、参照が
    /// なければ消す（参照があれば、最後の参照を落としたときに消える）。なければ何もしない。
    pub fn discard(&self, key: &WorkKey) {
        let Ok(name) = key.file_name() else {
            return;
        };
        let removed = {
            let mut entries = self.inner.entries();
            match entries.get_mut(&name) {
                Some(e) if e.refs == 0 => entries.remove(&name),
                Some(e) => {
                    e.retained_until = None;
                    e.retain_at_zero = false;
                    None
                }
                None => None,
            }
        };
        if let Some(e) = removed {
            remove_file(&e.pcm.path);
        }
    }

    /// 全部消す（ライブラリを閉じるとき。ジョブを止めたあと）。空になったストアも消す。
    pub fn clear(&self) {
        let all: Vec<Entry> = std::mem::take(&mut *self.inner.entries())
            .into_values()
            .collect();
        for e in all {
            remove_file(&e.pcm.path);
        }
        if let Ok(entries) = std::fs::read_dir(&self.inner.dir) {
            for entry in entries.flatten() {
                let p = entry.path();
                if p.extension().is_some_and(|x| x == "part" || x == "wav") {
                    remove_file(&p);
                }
            }
        }
        match std::fs::remove_dir(&self.inner.dir) {
            Ok(()) => {}
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => tracing::debug!(%e, "作業用の PCM のストアを残しました"),
        }
    }
}

fn engine_err(e: EngineError) -> CoreError {
    match e {
        EngineError::Io(io) => CoreError::Io(io),
        EngineError::Limit(m) => CoreError::TooLarge(m),
        EngineError::Unsupported(m) => CoreError::Unsupported(m),
        EngineError::Canceled => CoreError::Canceled,
        other => CoreError::Invalid(format!("作業用の PCM を作れませんでした: {other}")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use kura_engine::NoMonitor;
    use kura_engine::codec::CodecSet;

    fn fixture(name: &str) -> PathBuf {
        Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../kura-engine/fixtures")
            .join(name)
    }

    fn key(source: u8) -> WorkKey {
        WorkKey {
            source: [source; 32],
            format: "flac".into(),
            options: DecodeOptions::default(),
            decoder: None,
        }
    }

    fn shape(set: &CodecSet, path: &Path) -> Shape {
        set.shape_path(path, "flac", &DecodeOptions::default(), &Limits::default())
            .unwrap()
            .0
    }

    /// FLAC をストリーミングで読んで置く（読んだ回数を数える）。
    fn ensure(store: &WorkPcmStore, k: &WorkKey, reads: &AtomicU64) -> Result<WorkHandle> {
        let set = CodecSet::pinned();
        let path = fixture("flac-24.flac");
        let bound = shape(&set, &path);
        store.ensure(
            k,
            &bound,
            AnchorContext::default(),
            |sink| {
                reads.fetch_add(1, Ordering::SeqCst);
                set.decode_stream_path(
                    &path,
                    "flac",
                    &DecodeOptions::default(),
                    &Limits::default(),
                    sink,
                    &NoMonitor,
                )
            },
            &Limits::default(),
            &NoMonitor,
        )
    }

    fn files(dir: &Path) -> Vec<String> {
        let mut v: Vec<String> = std::fs::read_dir(dir)
            .map(|d| {
                d.flatten()
                    .map(|e| e.file_name().to_string_lossy().into_owned())
                    .collect()
            })
            .unwrap_or_default();
        v.sort();
        v
    }

    /// 封をし終えたものは使い回す（2 度目は読まない）。置いたものはアンカーとして開け、値は元をデコードしたものと同じ。
    #[test]
    fn ensure_reuses_finished_files() {
        let d = tempfile::tempdir().unwrap();
        let store = WorkPcmStore::new(d.path().join("pcm"), None);
        let reads = AtomicU64::new(0);
        let a = ensure(&store, &key(1), &reads).unwrap();
        let b = ensure(&store, &key(1), &reads).unwrap();
        assert_eq!(reads.load(Ordering::SeqCst), 1);
        assert_eq!(a.pcm().path, b.pcm().path);
        assert!(store.find(&key(1)).is_some());
        assert!(store.find(&key(2)).is_none());
        let name = a
            .pcm()
            .path
            .file_name()
            .unwrap()
            .to_string_lossy()
            .into_owned();
        assert!(
            name.starts_with(&"01".repeat(32)) && name.ends_with(".wav"),
            "{name}"
        );
        let set = CodecSet::pinned();
        let (v, stamp) = set
            .decode_path(
                &fixture("flac-24.flac"),
                "flac",
                &DecodeOptions::default(),
                &Limits::default(),
                &NoMonitor,
            )
            .unwrap();
        assert_eq!(a.pcm().decoded, stamp);
        assert!(v.shape() == a.pcm().shape);
        let opened = set
            .open_audio_source(
                &a.opener(),
                anchor::FORMAT,
                &DecodeOptions::default(),
                &Limits::default(),
                1 << 20,
            )
            .unwrap()
            .unwrap();
        assert_eq!(opened.value.digest().unwrap(), stamp.value_digest);
        anchor::verify_stream(&a.opener(), &stamp, &Limits::default(), &NoMonitor).unwrap();
        // 別の読み方・デコーダは別のファイル
        let mut other = key(1);
        other.decoder = Some("flac-symphonia-dec/1".into());
        assert_ne!(other.file_name().unwrap(), key(1).file_name().unwrap());
    }

    /// 書きかけ（.part）は見える名前にならない：読みが失敗したら .part を残さず、ストアにも入れない。
    #[test]
    fn part_is_never_visible() {
        let d = tempfile::tempdir().unwrap();
        let dir = d.path().join("pcm");
        let store = WorkPcmStore::new(dir.clone(), None);
        let set = CodecSet::pinned();
        let path = fixture("flac-24.flac");
        let bound = shape(&set, &path);
        let seen = Mutex::new(Vec::new());
        let r = store.ensure(
            &key(3),
            &bound,
            AnchorContext::default(),
            |sink| {
                // 途中まで読んだところで、ストアには .part だけがある
                let got = set.decode_stream_path(
                    &path,
                    "flac",
                    &DecodeOptions::default(),
                    &Limits::default(),
                    sink,
                    &NoMonitor,
                );
                seen.lock().unwrap().extend(files(&dir));
                got?;
                Err(EngineError::Decode {
                    codec: "x".into(),
                    message: "壊れた".into(),
                })
            },
            &Limits::default(),
            &NoMonitor,
        );
        assert!(r.is_err());
        let seen = seen.into_inner().unwrap();
        assert!(seen.len() == 1 && seen[0].ends_with(".part"), "{seen:?}");
        assert!(files(&dir).is_empty(), "{:?}", files(&dir));
        assert!(store.find(&key(3)).is_none());
    }

    /// M13 段 3：中止（デコーダの `Canceled`・読み終えたあとの `mon` の中止）は `CoreError::Canceled`（ジョブが止め方にコピーする）。
    /// 書きかけの .part は残らない。
    #[test]
    fn cancel_is_reported_as_canceled() {
        let d = tempfile::tempdir().unwrap();
        let dir = d.path().join("pcm");
        let store = WorkPcmStore::new(dir.clone(), None);
        let set = CodecSet::pinned();
        let path = fixture("flac-24.flac");
        let bound = shape(&set, &path);
        // デコーダが中止を返す
        let r = store.ensure(
            &key(4),
            &bound,
            AnchorContext::default(),
            |_| Err(EngineError::Canceled),
            &Limits::default(),
            &NoMonitor,
        );
        assert!(matches!(r, Err(CoreError::Canceled)), "{:?}", r.err());
        // 読み終えたあとに中止を要求されていた
        let stop = kura_engine::monitor::CancelFlag::default();
        stop.cancel();
        let r = store.ensure(
            &key(4),
            &bound,
            AnchorContext::default(),
            |sink| {
                set.decode_stream_path(
                    &path,
                    "flac",
                    &DecodeOptions::default(),
                    &Limits::default(),
                    sink,
                    &NoMonitor,
                )
            },
            &Limits::default(),
            &stop,
        );
        assert!(matches!(r, Err(CoreError::Canceled)), "{:?}", r.err());
        assert!(files(&dir).is_empty(), "{:?}", files(&dir));
    }

    /// 作る段の見積もりは、デコーダの作業領域 ＋ 窓 ＋ ダイジェスト ＋ ライターで、長さによらない（60 分と 3 時間の差が窓の
    /// 分まで）。
    #[test]
    fn ensure_estimate_does_not_grow_with_length() {
        let shape = |minutes: u64| Shape::Audio {
            rate: 48_000,
            channels: 2,
            frames: kura_engine::Dim::Exact(48_000 * 60 * minutes),
        };
        let one = ensure_estimate(4 << 20, &shape(60), 3);
        let three = ensure_estimate(4 << 20, &shape(180), 3);
        assert_eq!(one, three);
        assert!(one > (4 << 20) + 8 * (1 << 20) && one < 32 << 20, "{one}");
    }

    /// 空きが足りなければ、書く前に NoSpace（ファイルを作らない）。
    /// 空きを測るダミーの関数（本物の `kura_mac::volume_capacity` と同じく、ないパスでは測れない）。
    fn free_space(bytes: u64) -> Arc<FreeSpaceFn> {
        Arc::new(move |p: &Path| p.exists().then_some(bytes))
    }

    /// ストアがまだなくても（開いたあとの最初の作成）、存在する祖先で空きを測って、書く前に拒否する。
    #[test]
    fn no_space_is_refused_before_writing() {
        let d = tempfile::tempdir().unwrap();
        let dir = d.path().join("staging").join("pcm");
        let store = WorkPcmStore::new(dir.clone(), Some(free_space(100 << 20)));
        let reads = AtomicU64::new(0);
        match ensure(&store, &key(4), &reads) {
            Err(CoreError::NoSpace { needed, available }) => {
                assert_eq!(available, 100 << 20);
                assert!(needed > SPARE);
            }
            Err(other) => panic!("{other}"),
            Ok(_) => panic!("書けてしまった"),
        }
        assert_eq!(reads.load(Ordering::SeqCst), 0);
        assert!(!dir.exists() && !d.path().join("staging").exists());
        // 空きが分からなければ確認しない
        store.set_free_space(Some(Arc::new(|_: &Path| None) as Arc<FreeSpaceFn>));
        assert!(ensure(&store, &key(4), &reads).is_ok());
    }

    /// 参照が 0 になったら消す。残すフラグがあれば期限まで残し、期限を過ぎたら sweep で消す。取り直せばフラグは外れる。
    #[test]
    fn released_files_are_removed_unless_retained() {
        let d = tempfile::tempdir().unwrap();
        let dir = d.path().join("pcm");
        let store = WorkPcmStore::new(dir.clone(), None);
        let reads = AtomicU64::new(0);
        let a = ensure(&store, &key(5), &reads).unwrap();
        let b = store.find(&key(5)).unwrap();
        let path = a.pcm().path.clone();
        drop(a);
        assert!(path.is_file(), "まだ参照がある");
        drop(b);
        assert!(!path.exists(), "参照が 0 になったら消す");
        assert_eq!(store.usage().0, 0);
        // 残すフラグ
        let mut c = ensure(&store, &key(5), &reads).unwrap();
        c.retain_on_drop();
        drop(c);
        assert!(path.is_file());
        store.sweep();
        assert!(path.is_file(), "期限の前は残す");
        let again = store.find(&key(5)).unwrap();
        assert_eq!(reads.load(Ordering::SeqCst), 2, "残したものを使い回す");
        drop(again);
        assert!(!path.exists(), "取り直したらフラグは外れる");
        // 期限を過ぎたもの
        store.set_retention(Duration::ZERO);
        let mut e = ensure(&store, &key(5), &reads).unwrap();
        e.retain_on_drop();
        drop(e);
        std::thread::sleep(Duration::from_millis(5));
        store.sweep();
        assert!(!path.exists());
        // 残す上限（空き / 4）を超えたものは古い順に消す
        store.set_retention(Duration::from_secs(3_600));
        let mut f = ensure(&store, &key(6), &reads).unwrap();
        let mut g = ensure(&store, &key(7), &reads).unwrap();
        let (pf, pg) = (f.pcm().path.clone(), g.pcm().path.clone());
        let one = f.pcm().bytes;
        f.retain_on_drop();
        g.retain_on_drop();
        drop(f);
        drop(g);
        store.set_free_space(Some(free_space(one * 4 + 4)));
        store.sweep();
        assert!(!pf.exists() && pg.is_file(), "古いほうから消す");
    }

    /// 残すフラグのある手放しは、そのたびに期限と上限を適用する（GC のジョブを待たない。M13 段 3 の検証後の修正 #5）。
    #[test]
    fn retaining_release_applies_the_cap_and_expiry() {
        let d = tempfile::tempdir().unwrap();
        let dir = d.path().join("pcm");
        let store = WorkPcmStore::new(dir.clone(), None);
        store.set_retention(Duration::from_secs(3_600));
        let reads = AtomicU64::new(0);
        let mut a = ensure(&store, &key(9), &reads).unwrap();
        let one = a.pcm().bytes;
        let pa = a.pcm().path.clone();
        a.retain_on_drop();
        drop(a);
        assert!(pa.is_file());
        // 上限（空き / 4）が 2 つ分に満たない：2 つ目を残したところで古いほうを消す（sweep を呼ばずに）
        let mut b = ensure(&store, &key(10), &reads).unwrap();
        let pb = b.pcm().path.clone();
        store.set_free_space(Some(free_space(one * 6)));
        b.retain_on_drop();
        drop(b);
        assert!(!pa.exists() && pb.is_file(), "上限を超えた古いものを消す");
        // 期限：期限 0 で残すと、その手放しのうちに消える（期限の前のものは残る）
        store.set_free_space(None);
        store.set_retention(Duration::ZERO);
        let mut c = ensure(&store, &key(11), &reads).unwrap();
        let pc = c.pcm().path.clone();
        c.retain_on_drop();
        drop(c);
        assert!(!pc.exists() && pb.is_file(), "期限を過ぎたものだけを消す");
    }

    /// ほかの使い編集操作（エディタ・試聴）と共有していても、残すフラグは捨てない：最後の参照を落としたときに残す（M13 段 3 の検証の
    /// 修正 #9）。取り直せば（find・ensure・コピー）フラグは外れる。
    #[test]
    fn retain_survives_while_shared() {
        let d = tempfile::tempdir().unwrap();
        let dir = d.path().join("pcm");
        let store = WorkPcmStore::new(dir.clone(), None);
        let reads = AtomicU64::new(0);
        // エディタが持つ
        let editor = ensure(&store, &key(14), &reads).unwrap();
        let path = editor.pcm().path.clone();
        // 保存が同じものを取り、一時停止で残すフラグを立てて手放す
        let mut save = store.find(&key(14)).unwrap();
        save.retain_on_drop();
        drop(save);
        // エディタを閉じても残る
        drop(editor);
        assert!(path.is_file(), "共有していた残すフラグが捨てられた");
        assert_eq!(store.usage().0, 1);
        // 再開で取り直すとフラグは外れる（使い終えれば消える）
        let again = store.find(&key(14)).unwrap();
        drop(again);
        assert!(!path.exists());
        // コピーで取り直しても外れる
        let editor = ensure(&store, &key(14), &reads).unwrap();
        let mut save = store.find(&key(14)).unwrap();
        save.retain_on_drop();
        drop(save);
        let lent = editor.clone();
        drop(lent);
        drop(editor);
        assert!(!path.exists(), "コピーで取り直したらフラグは外れる");
    }

    /// 捨てる（中止した保存の後始末）：残すフラグを外し、参照がなければ消す。参照があれば、最後の参照を落としたときに消す。
    #[test]
    fn discard_removes_retained_files() {
        let d = tempfile::tempdir().unwrap();
        let dir = d.path().join("pcm");
        let store = WorkPcmStore::new(dir.clone(), None);
        let reads = AtomicU64::new(0);
        let mut a = ensure(&store, &key(12), &reads).unwrap();
        let path = a.pcm().path.clone();
        a.retain_on_drop();
        drop(a);
        assert!(path.is_file());
        store.discard(&key(12));
        assert!(!path.exists());
        assert_eq!(store.usage(), (0, 0));
        // 参照があるうちは消さず、最後の参照で消す
        let b = ensure(&store, &key(12), &reads).unwrap();
        store.discard(&key(12));
        assert!(path.is_file());
        drop(b);
        assert!(!path.exists());
        // ないものは何もしない
        store.discard(&key(13));
    }

    /// 閉じるときは全部消し、空のストアも消す（残っていた .part・.wav も）。
    #[test]
    fn clear_on_close_and_staging_cleanup() {
        let d = tempfile::tempdir().unwrap();
        let dir = d.path().join("pcm");
        let store = WorkPcmStore::new(dir.clone(), None);
        let reads = AtomicU64::new(0);
        let a = ensure(&store, &key(8), &reads).unwrap();
        std::fs::write(dir.join("left.0.part"), b"x").unwrap();
        store.clear();
        assert!(!dir.exists());
        assert_eq!(store.usage().0, 0);
        // 持っていたハンドルを落としても何も起きない
        drop(a);
        assert!(!dir.exists());
    }
}
