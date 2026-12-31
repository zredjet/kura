//! `kura://localhost/...` で返すものを決める（docs/architecture.md §4）。HTTP の組み立ては src-tauri が行う。
//!
//! | パス | 返すもの |
//! |---|---|
//! | `/thumb/{hash}/s`・`/thumb/{hash}/l` | サムネイル（長辺 512 / 1600。png、jpg の順に探す。M11） |
//! | `/art/{hash}` | 音楽のジャケット |
//! | `/file/{hash}` | 元ファイル |
//! | `/play/{hash}` | 再生用：プロキシがあればプロキシ、なければ元ファイル |
//! | `/peaks/{hash}` | 波形のレベル（`peaks/ab/<hash>.peaks`。解析のジョブが書く） |
//! | `/pcm/{hash}/{start}-{end}` | 試聴用の PCM（WAV。その場で作る。[`crate::asset::pcm`]。元は [`pcm_source`]） |
//! | `/anim/{hash}/{バージョン}` | アニメのストリップ（`anim/ab/<hash>-<バージョン>.png`。`item_anim_get` が書く。[`crate::asset::anim`]） |
//! | `/wave/{hash}/{バージョン}` | グリッドの実波形（棒のアルファの PNG。波形のレベルからその場で作る。[`crate::asset::wave`]。M13） |
//! | `/edit/{session}/{rev}/{レベル}/{frame}/{tx}/{ty}` | エディタの表示のタイル（M12。RGBA8 の行、`{ty}.png` なら PNG。その場で表示の値から作る。[`crate::edit::editor::tile`]） |
//!
//! 受け付け（WebView のラベル・Origin・メソッド）と応答のヘッダ・CSP の確認は [`access`]。

pub mod access;

pub use access::{
    ALLOWED_METHODS, Admit, AppOrigin, MAIN_WEBVIEW, RELEASE_ORIGIN, admit, csp_problems,
    origin_of, preflight_headers, response_headers,
};

use std::path::{Path, PathBuf};

use kura_engine::render::preview::MAX_LEVEL;

use crate::edit::editor::is_session_id;
use crate::import::{MediaKind, classify, format_id, mime_for};
use kura_engine::analysis::audio::peaks::PEAK_BINS;

use crate::library::{ANIM_V, Layout, ThumbFormat, ThumbSize};

/// 1 回の応答で返す最大の大きさ（Range のとき）。
pub const MAX_CHUNK: u64 = 4 * 1024 * 1024;

/// パスの種類。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Route {
    Thumb {
        hash: String,
        size: ThumbSize,
    },
    Art {
        hash: String,
    },
    File {
        hash: String,
    },
    Play {
        hash: String,
    },
    /// 波形のレベル（`kura-peaks`）。
    Peaks {
        hash: String,
    },
    /// 試聴用の PCM。フレーム `[start, end)`（`start < end`）。
    Pcm {
        hash: String,
        start: u64,
        end: u64,
    },
    /// アニメのストリップの PNG。`version` はストリップの並べ方のバージョン（1 から）。
    Anim {
        hash: String,
        version: u32,
    },
    /// グリッドの実波形の PNG（M13）。`version` は形のバージョン（1 から。今のバージョンでなければ作る側が 404）。
    Wave {
        hash: String,
        version: u32,
    },
    /// 3D モデルの対話表示バイナリパック（M29-3：`KMSH` v1）。上限超過は 413。
    ModelMesh {
        hash: String,
    },
    /// 3D モデルのソフトウェア回転描画 PNG（M29-3：Option A フォールバック）。クエリは `yaw`・`pitch`・`w`。
    ModelOrbit {
        hash: String,
    },
    /// エディタの表示のタイル（M12）：セッション・文書の番号・レベル（0〜3）・フレーム・タイルの位置（1 辺 256、フレームの画像の
    /// 座標）。`png` なら PNG、ほかは行を詰めた RGBA8。(セッション, rev, レベル, フレーム, タイル) の内容は変わらない。
    Edit {
        session: String,
        rev: u64,
        level: u8,
        frame: u32,
        tx: u32,
        ty: u32,
        png: bool,
    },
    /// 画像エディタの比較表示のタイル（M19 段 7）：`/edit/{session}/compare/{key}/{level}/{frame}/{tx}/{ty}[.png|.rgba]`。
    /// `key` は比較対象の出力指紋の先頭 8 バイトの小文字 16 進（16 文字）。内容は不変（immutable）。
    EditCompare {
        session: String,
        key: String,
        level: u8,
        frame: u32,
        tx: u32,
        ty: u32,
        png: bool,
    },
    /// 画像エディタの選択範囲マスクタイル（M21 段 4）：`/edit/{session}/selection/{gen}/{level}/{tx}/{ty}`。
    /// 生 `Gray8`（1 辺 256、最大 64 KiB）。`generation` は単調増加の世代で内容は不変（immutable）。
    EditSelection {
        session: String,
        generation: u64,
        level: u8,
        tx: u32,
        ty: u32,
    },
    /// 画像エディタの確定済みマスクブランチタイル（M21 段 4・段 6）：`/edit/{session}/mask/{key}/{level}/{tx}/{ty}`。
    /// `key` はマスクポートの出力指紋の先頭 8 バイトの小文字 16 進（16 文字）。生 `Gray8`・不変（immutable）。
    EditMask {
        session: String,
        key: String,
        level: u8,
        tx: u32,
        ty: u32,
    },
    /// 画像エディタのレイヤーサムネイルタイル（M22 段 2）：`/edit/{session}/layer/{key}/{level}/{tx}/{ty}`。
    /// `key` はレイヤーブランチ出力指紋の先頭 8 バイトの小文字 16 進（16 文字）。生 RGBA8・不変（immutable）。
    EditLayer {
        session: String,
        key: String,
        level: u8,
        tx: u32,
        ty: u32,
    },
    /// 音声のエディタの出力の PCM（M13 段 4）：公開した今か直前の rev の、出力のフレーム `[start, end)`（`start < end`）。
    EditPcm {
        session: String,
        rev: u64,
        start: u64,
        end: u64,
    },
    /// 音声のエディタの元（文書の入力）の PCM：フレーム `[start, end)`。
    EditInputPcm {
        session: String,
        start: u64,
        end: u64,
    },
    /// 音声のエディタの試聴の PCM（M17 段 6。一時的に外して聞く音）：公開した今か直前の試聴の値のうち `auditionId`（小文字の
    /// 16 進 16 文字）が同じものの、出力のフレーム `[start, end)`。
    EditAuditionPcm {
        session: String,
        id: String,
        start: u64,
        end: u64,
    },
    /// 音声のエディタの波形のレベルのタイル：公開したレベルの世代 `rev`（表示の情報の `peaks.rev`。文書の rev ではない）のレベル `bin`
    /// （1 ビンのフレーム数）のタイル `tile`（1,024 ビンずつ）。(セッション, 世代, レベル, タイル) の内容は変わらない。
    EditPeaks {
        session: String,
        /// レベルの世代。
        rev: u64,
        bin: u32,
        tile: u32,
    },
    /// 音声のエディタのスペクトルのタイル（M17 段 4・8）：ポートのキー（32 文字の 16 進）・チャンネル（`0` から・`m`・`s`・`sum`）・
    /// 時間の縮小のレベル（0〜[`MAX_SPEC_LEVEL`]）・タイルの番号（レベル 0 はチャンク）。(セッション, キー, チャンネル, レベル, 番号) の内容は
    /// 変わらない。
    EditSpec {
        session: String,
        key: String,
        channel: String,
        level: u8,
        tile: u64,
    },
    /// 音声のエディタの圧縮量のレベルのタイル（M18 段 5）：ノードの出力のポートのキー（32 文字の 16 進）・レベルのビン（
    /// `DYN_BINS` のどれか）・タイルの番号（1,024 列ずつ）。(セッション, キー, ビン, 番号) の内容は変わらない。
    EditDyn {
        session: String,
        key: String,
        bin: u32,
        tile: u64,
    },
}

/// スペクトルのタイルのレベルの上限（`kura-spec/1` のレベルは 1 チャンクのフレームの数で決まり、多くて 6。読める綴りの上限）。
pub const MAX_SPEC_LEVEL: u8 = 15;

/// 内容が変わらないものの `Cache-Control`。
const IMMUTABLE: &str = "public, max-age=31536000, immutable";

impl Route {
    /// 内容が変わらないもの（ハッシュ名のサムネイル・ジャケット・波形のレベル・アニメのストリップ・実波形・エディタのタイル）。長く
    /// キャッシュしてよい。
    pub fn immutable(&self) -> bool {
        matches!(
            self,
            Self::Thumb { .. }
                | Self::Art { .. }
                | Self::Peaks { .. }
                | Self::Anim { .. }
                | Self::Wave { .. }
                | Self::Edit { .. }
                | Self::EditCompare { .. }
                | Self::EditSelection { .. }
                | Self::EditMask { .. }
                | Self::EditLayer { .. }
                | Self::EditPeaks { .. }
                | Self::EditSpec { .. }
                | Self::EditDyn { .. }
        )
    }

    /// `Cache-Control` の値（付けないなら None）。PCM はその場で作るので残させない。
    pub fn cache_control(&self) -> Option<&'static str> {
        match self {
            Self::Thumb { .. }
            | Self::Art { .. }
            | Self::Peaks { .. }
            | Self::Anim { .. }
            | Self::Wave { .. }
            | Self::Edit { .. }
            | Self::EditCompare { .. }
            | Self::EditSelection { .. }
            | Self::EditMask { .. }
            | Self::EditLayer { .. }
            | Self::EditPeaks { .. }
            | Self::EditSpec { .. }
            | Self::EditDyn { .. } => Some(IMMUTABLE),
            Self::Pcm { .. }
            | Self::EditPcm { .. }
            | Self::EditInputPcm { .. }
            | Self::EditAuditionPcm { .. } => Some("no-store"),
            Self::ModelMesh { .. } | Self::ModelOrbit { .. } => Some("private, max-age=300"),
            Self::File { .. } | Self::Play { .. } => None,
        }
    }
}

/// `/thumb/<hash>/s` などを読む。ハッシュは 64 桁の小文字の 16 進のみ。
pub fn parse_route(path: &str) -> Option<Route> {
    let mut parts = path.trim_start_matches('/').split('/');
    let kind = parts.next()?;
    if kind == "edit" {
        return parse_edit(parts);
    }
    let hash = parts.next().filter(|h| is_hash(h))?.to_string();
    let rest = parts.next();
    if parts.next().is_some() {
        return None;
    }
    match (kind, rest) {
        ("thumb", Some(size)) => Some(Route::Thumb {
            hash,
            size: ThumbSize::parse(size)?,
        }),
        ("art", None) => Some(Route::Art { hash }),
        ("file", None) => Some(Route::File { hash }),
        ("play", None) => Some(Route::Play { hash }),
        ("peaks", None) => Some(Route::Peaks { hash }),
        ("pcm", Some(span)) => {
            let (start, end) = span.split_once('-')?;
            let (start, end) = (parse_decimal(start)?, parse_decimal(end)?);
            (start < end).then_some(Route::Pcm { hash, start, end })
        }
        ("anim", Some(version)) => {
            let version = u32::try_from(parse_decimal(version)?).ok()?;
            (version >= 1).then_some(Route::Anim { hash, version })
        }
        ("wave", Some(version)) => {
            let version = u32::try_from(parse_decimal(version)?).ok()?;
            (version >= 1).then_some(Route::Wave { hash, version })
        }
        ("model", Some("mesh")) => Some(Route::ModelMesh { hash }),
        ("model", Some("orbit")) => Some(Route::ModelOrbit { hash }),
        _ => None,
    }
}

/// `/edit/{session}/{rev}/{レベル}/{frame}/{tx}/{ty}`（`{ty}` は `.png`・`.rgba` を付けてよい）、`/edit/{session}/{rev}/pcm/{a}-{b}`、
/// `/edit/{session}/input/pcm/{a}-{b}` の `edit` より後を読む。セッションは小文字の 16 進（1〜64 文字）、レベルは 0〜[`MAX_LEVEL`]、
/// ほかは符号・空白のない 10 進（あふれたら None）。レベルは 10 進なので `input`・`pcm` と綴りは重ならない。
fn parse_edit<'a>(mut parts: impl Iterator<Item = &'a str>) -> Option<Route> {
    let session = parts.next().filter(|s| is_session_id(s))?.to_string();
    let second = parts.next()?;
    if second == "spec" {
        let key = parts.next()?;
        crate::edit::editor::audio::spec::parse_key_hex(key)?;
        let channel = parts.next()?;
        crate::edit::editor::audio::spec::parse_chan_token(channel)?;
        // レベルと番号は先頭に 0 を付けない（immutable なので、同じ内容を指す別の URL を作らない。チャンネルの綴りと揃える）
        let canonical = |t: &str| parse_decimal(t).filter(|_| t.len() == 1 || !t.starts_with('0'));
        let level = u8::try_from(canonical(parts.next()?)?)
            .ok()
            .filter(|l| *l <= MAX_SPEC_LEVEL)?;
        let tile = canonical(parts.next()?)?;
        if parts.next().is_some() {
            return None;
        }
        return Some(Route::EditSpec {
            session,
            key: key.to_string(),
            channel: channel.to_string(),
            level,
            tile,
        });
    }
    if second == "dyn" {
        let key = parts.next()?;
        crate::edit::editor::audio::spec::parse_key_hex(key)?;
        // ビンと番号は先頭に 0 を付けない（同じ内容を指す別の URL を作らない）
        let canonical = |t: &str| parse_decimal(t).filter(|_| t.len() == 1 || !t.starts_with('0'));
        let bin = u32::try_from(canonical(parts.next()?)?)
            .ok()
            .filter(|b| crate::edit::editor::audio::dynamics::DYN_BINS.contains(b))?;
        let tile = canonical(parts.next()?)?;
        if parts.next().is_some() {
            return None;
        }
        return Some(Route::EditDyn {
            session,
            key: key.to_string(),
            bin,
            tile,
        });
    }
    if second == "selection" {
        let canonical = |t: &str| parse_decimal(t).filter(|_| t.len() == 1 || !t.starts_with('0'));
        let generation = canonical(parts.next()?).filter(|&g| g >= 1)?;
        let level = u8::try_from(canonical(parts.next()?)?)
            .ok()
            .filter(|l| *l <= MAX_LEVEL)?;
        let tx = u32::try_from(canonical(parts.next()?)?).ok()?;
        let ty = u32::try_from(canonical(parts.next()?)?).ok()?;
        if parts.next().is_some() {
            return None;
        }
        return Some(Route::EditSelection {
            session,
            generation,
            level,
            tx,
            ty,
        });
    }
    if second == "mask" {
        let key = parts.next().filter(|k| is_audition_id(k))?.to_string();
        let canonical = |t: &str| parse_decimal(t).filter(|_| t.len() == 1 || !t.starts_with('0'));
        let level = u8::try_from(canonical(parts.next()?)?)
            .ok()
            .filter(|l| *l <= MAX_LEVEL)?;
        let tx = u32::try_from(canonical(parts.next()?)?).ok()?;
        let ty = u32::try_from(canonical(parts.next()?)?).ok()?;
        if parts.next().is_some() {
            return None;
        }
        return Some(Route::EditMask {
            session,
            key,
            level,
            tx,
            ty,
        });
    }
    if second == "layer" {
        let key = parts.next().filter(|k| is_audition_id(k))?.to_string();
        let canonical = |t: &str| parse_decimal(t).filter(|_| t.len() == 1 || !t.starts_with('0'));
        let level = u8::try_from(canonical(parts.next()?)?)
            .ok()
            .filter(|l| *l <= MAX_LEVEL)?;
        let tx = u32::try_from(canonical(parts.next()?)?).ok()?;
        let ty = u32::try_from(canonical(parts.next()?)?).ok()?;
        if parts.next().is_some() {
            return None;
        }
        return Some(Route::EditLayer {
            session,
            key,
            level,
            tx,
            ty,
        });
    }
    if second == "compare" {
        let key = parts.next().filter(|k| is_audition_id(k))?.to_string();
        let level = u8::try_from(parse_decimal(parts.next()?)?)
            .ok()
            .filter(|l| *l <= MAX_LEVEL)?;
        let frame = u32::try_from(parse_decimal(parts.next()?)?).ok()?;
        let tx = u32::try_from(parse_decimal(parts.next()?)?).ok()?;
        let last = parts.next()?;
        if parts.next().is_some() {
            return None;
        }
        let (ty, png) = match last.split_once('.') {
            Some((ty, "png")) => (ty, true),
            Some((ty, "rgba")) => (ty, false),
            Some(_) => return None,
            None => (last, false),
        };
        let ty = u32::try_from(parse_decimal(ty)?).ok()?;
        return Some(Route::EditCompare {
            session,
            key,
            level,
            frame,
            tx,
            ty,
            png,
        });
    }
    if second == "audition" {
        let id = parts.next().filter(|i| is_audition_id(i))?.to_string();
        let (start, end) = match (parts.next()?, parts.next()?, parts.next()) {
            ("pcm", span, None) => parse_span(span)?,
            _ => return None,
        };
        return Some(Route::EditAuditionPcm {
            session,
            id,
            start,
            end,
        });
    }
    if second == "input" {
        let (start, end) = match (parts.next()?, parts.next()?, parts.next()) {
            ("pcm", span, None) => parse_span(span)?,
            _ => return None,
        };
        return Some(Route::EditInputPcm {
            session,
            start,
            end,
        });
    }
    let rev = parse_decimal(second)?;
    let third = parts.next()?;
    if third == "peaks" {
        let bin = u32::try_from(parse_decimal(parts.next()?)?)
            .ok()
            .filter(|b| PEAK_BINS.contains(b))?;
        let tile = u32::try_from(parse_decimal(parts.next()?)?).ok()?;
        if parts.next().is_some() {
            return None;
        }
        return Some(Route::EditPeaks {
            session,
            rev,
            bin,
            tile,
        });
    }
    if third == "pcm" {
        let span = parts.next()?;
        if parts.next().is_some() {
            return None;
        }
        let (start, end) = parse_span(span)?;
        return Some(Route::EditPcm {
            session,
            rev,
            start,
            end,
        });
    }
    let level = u8::try_from(parse_decimal(third)?)
        .ok()
        .filter(|l| *l <= MAX_LEVEL)?;
    let frame = u32::try_from(parse_decimal(parts.next()?)?).ok()?;
    let tx = u32::try_from(parse_decimal(parts.next()?)?).ok()?;
    let last = parts.next()?;
    if parts.next().is_some() {
        return None;
    }
    let (ty, png) = match last.split_once('.') {
        Some((ty, "png")) => (ty, true),
        Some((ty, "rgba")) => (ty, false),
        Some(_) => return None,
        None => (last, false),
    };
    let ty = u32::try_from(parse_decimal(ty)?).ok()?;
    Some(Route::Edit {
        session,
        rev,
        level,
        frame,
        tx,
        ty,
        png,
    })
}

/// 試聴の id（`auditionId`：出力の指紋の先頭 8 バイトの小文字の 16 進）。
fn is_audition_id(text: &str) -> bool {
    text.len() == 16
        && text
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

/// `{start}-{end}`（10 進、`start < end`。等しい・逆なら None）。
fn parse_span(span: &str) -> Option<(u64, u64)> {
    let (start, end) = span.split_once('-')?;
    let (start, end) = (parse_decimal(start)?, parse_decimal(end)?);
    (start < end).then_some((start, end))
}

/// 符号・空白のない 10 進（u64 にあふれたら None）。
fn parse_decimal(text: &str) -> Option<u64> {
    if text.is_empty() || !text.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    text.parse().ok()
}

fn is_hash(text: &str) -> bool {
    text.len() == 64
        && text
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

/// パスに対応するファイル（なければ None）。PCM・実波形・エディタのタイルはファイルではなくその場で作るので None（PCM の元は
/// [`pcm_source`]、実波形は [`crate::asset::wave::serve`]）。
pub fn resolve(layout: &Layout, route: &Route) -> Option<PathBuf> {
    let path = match route {
        Route::Thumb { hash, size } => return thumb_file(layout, hash, *size),
        Route::Art { hash } => layout.art_path(hash),
        Route::File { hash } => find_content(layout, hash)?,
        // 波形のレベル（解析のジョブが書く）。解析していなければ 404
        Route::Peaks { hash } => layout.peaks_path(hash),
        // アニメのストリップ（item_anim_get が書く）。並べ方のバージョンが今のものだけ（古いバージョンは残さない）
        Route::Anim { hash, version } if *version == ANIM_V => layout.anim_path(hash),
        Route::Anim { .. }
        | Route::Pcm { .. }
        | Route::Wave { .. }
        | Route::ModelMesh { .. }
        | Route::ModelOrbit { .. }
        | Route::Edit { .. }
        | Route::EditCompare { .. }
        | Route::EditSelection { .. }
        | Route::EditMask { .. }
        | Route::EditLayer { .. }
        | Route::EditPcm { .. }
        | Route::EditInputPcm { .. }
        | Route::EditAuditionPcm { .. }
        | Route::EditPeaks { .. }
        | Route::EditSpec { .. }
        | Route::EditDyn { .. } => {
            return None;
        }
        Route::Play { hash } => {
            let proxy = layout.proxy_path(hash);
            if proxy.is_file() {
                proxy
            } else {
                find_content(layout, hash)?
            }
        }
    };
    path.is_file().then_some(path)
}

/// サムネイルのファイル：png、jpg の順に探す（透明のあるものは PNG。M11 の決定 4。URL に形式を含めないので DB を引かない）。
fn thumb_file(layout: &Layout, hash: &str, size: ThumbSize) -> Option<PathBuf> {
    [ThumbFormat::Png, ThumbFormat::Jpeg]
        .into_iter()
        .map(|format| layout.thumb_path_as(hash, size, format))
        .find(|path| path.is_file())
}

/// 試聴の PCM の元（files/ の中の音声のファイルと、コーデックの形式の ID）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PcmSource {
    pub path: PathBuf,
    pub format: &'static str,
}

/// `/pcm/{hash}/…` の元を探す（files/ になければ、音声の形式でなければ None）。
pub fn pcm_source(layout: &Layout, hash: &str) -> Option<PcmSource> {
    let path = find_content(layout, hash)?;
    let ext = path.extension()?.to_str()?.to_ascii_lowercase();
    if classify(&ext) != Some(MediaKind::Audio) {
        return None;
    }
    Some(PcmSource {
        format: format_id(&ext)?,
        path,
    })
}

/// `/model/{hash}/mesh`・`/model/{hash}/orbit` の元ファイル探索結果。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ModelSource {
    Missing,
    NotGlb,
    Found(PathBuf),
}

/// `/model/{hash}/mesh`・`/model/{hash}/orbit` で配信してよいハッシュか（アクティブライブラリの DB に
/// `kind = 'model'` として登録済みのものだけ許可し、ディスク上の未登録・孤立ファイルは 404 で拒否する）。
pub fn is_registered_model_hash(conn: &rusqlite::Connection, hash: &str) -> bool {
    let Some(bytes) = crate::library::parse_hex32(hash) else {
        return false;
    };
    conn.query_row(
        "SELECT 1 FROM items WHERE hash = ?1 AND kind = 'model' LIMIT 1",
        [&bytes[..]],
        |_| Ok(()),
    )
    .is_ok()
}

/// `/model/{hash}/…` の元ファイルを探す（存在しないなら `Missing`、`.glb` 以外なら `NotGlb`）。
pub fn model_source(layout: &Layout, hash: &str) -> ModelSource {
    let Some(path) = find_content(layout, hash) else {
        return ModelSource::Missing;
    };
    let is_glb = path
        .extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| e.eq_ignore_ascii_case("glb"));
    if is_glb {
        ModelSource::Found(path)
    } else {
        ModelSource::NotGlb
    }
}

/// `/model/{hash}/orbit` のクエリ（`yaw`・`pitch`・`w`）を量子化・クランプして返す。
pub fn parse_orbit_query(query: Option<&str>) -> (i32, i32, u32) {
    let mut yaw = crate::asset::model::ORBIT_DEFAULT_YAW;
    let mut pitch = crate::asset::model::ORBIT_DEFAULT_PITCH;
    let mut width = crate::asset::model::ORBIT_DEFAULT_DIM;
    if let Some(q) = query {
        for pair in q.split('&') {
            let Some((k, v)) = pair.split_once('=') else {
                continue;
            };
            match k {
                "yaw" => {
                    if let Ok(n) = v.parse::<f64>()
                        && n.is_finite()
                    {
                        yaw = (n.round() as i32).clamp(
                            crate::asset::model::ORBIT_MIN_YAW,
                            crate::asset::model::ORBIT_MAX_YAW,
                        );
                    }
                }
                "pitch" => {
                    if let Ok(n) = v.parse::<f64>()
                        && n.is_finite()
                    {
                        pitch = (n.round() as i32).clamp(
                            crate::asset::model::ORBIT_MIN_PITCH,
                            crate::asset::model::ORBIT_MAX_PITCH,
                        );
                    }
                }
                "w" => {
                    if let Ok(n) = v.parse::<u32>() {
                        width = n.clamp(
                            crate::asset::model::ORBIT_MIN_DIM,
                            crate::asset::model::ORBIT_MAX_DIM,
                        );
                    }
                }
                _ => {}
            }
        }
    }
    (yaw, pitch, width)
}

/// `files/ab/cd/<hash>.<ext>` を探す（拡張子は URL に含めないので、フォルダの中から探す）。
fn find_content(layout: &Layout, hash: &str) -> Option<PathBuf> {
    let prefix = format!("{hash}.");
    std::fs::read_dir(layout.content_dir(hash)?)
        .ok()?
        .filter_map(|entry| entry.ok())
        .find(|entry| entry.file_name().to_string_lossy().starts_with(&prefix))
        .map(|entry| entry.path())
}

/// 拡張子から Content-Type を決める。応答に `nosniff` を付けるので、`<img>` で出す SVG は `image/svg+xml` にする。
pub fn content_type(path: &Path) -> &'static str {
    let ext = path
        .extension()
        .map(|e| e.to_string_lossy().to_ascii_lowercase())
        .unwrap_or_default();
    // 形式の表（kura-engine の FORMATS）の MIME。表にない派生のファイル（`.peaks` など）はバイト列として配る
    mime_for(&ext).unwrap_or("application/octet-stream")
}

/// Range ヘッダの解釈。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RangeRequest {
    /// Range なし（全体を返す）。
    Full,
    /// `start`〜`end`（両端を含む）を返す。返す量は `MAX_CHUNK` まで。
    Partial { start: u64, end: u64 },
    /// 返せない（416）。
    Unsatisfiable,
}

/// `bytes=start-end`・`bytes=start-`・`bytes=-suffix` を読む（1 区間だけ。複数指定は最初の区間）。
pub fn parse_range(header: Option<&str>, len: u64) -> RangeRequest {
    let Some(header) = header else {
        return RangeRequest::Full;
    };
    let Some(spec) = header.trim().strip_prefix("bytes=") else {
        return RangeRequest::Unsatisfiable;
    };
    let first = spec.split(',').next().unwrap_or("").trim();
    let Some((a, b)) = first.split_once('-') else {
        return RangeRequest::Unsatisfiable;
    };
    if len == 0 {
        return RangeRequest::Unsatisfiable;
    }
    let (start, end) = match (a.trim(), b.trim()) {
        ("", "") => return RangeRequest::Unsatisfiable,
        ("", suffix) => match suffix.parse::<u64>() {
            Ok(n) if n > 0 => (len - n.min(len), len - 1),
            _ => return RangeRequest::Unsatisfiable,
        },
        (start, "") => match start.parse::<u64>() {
            Ok(s) => (s, len - 1),
            Err(_) => return RangeRequest::Unsatisfiable,
        },
        (start, end) => match (start.parse::<u64>(), end.parse::<u64>()) {
            (Ok(s), Ok(e)) if s <= e => (s, e.min(len - 1)),
            _ => return RangeRequest::Unsatisfiable,
        },
    };
    if start >= len {
        return RangeRequest::Unsatisfiable;
    }
    RangeRequest::Partial {
        start,
        end: end.min(start + MAX_CHUNK - 1),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const HASH: &str = "abcdef0123456789abcdef0123456789abcdef0123456789abcdef0123456789";

    #[test]
    fn parses_routes() {
        assert_eq!(
            parse_route(&format!("/thumb/{HASH}/s")),
            Some(Route::Thumb {
                hash: HASH.into(),
                size: ThumbSize::Small
            })
        );
        assert_eq!(
            parse_route(&format!("/art/{HASH}")),
            Some(Route::Art { hash: HASH.into() })
        );
        assert_eq!(
            parse_route(&format!("/file/{HASH}")),
            Some(Route::File { hash: HASH.into() })
        );
        assert_eq!(
            parse_route(&format!("/play/{HASH}")),
            Some(Route::Play { hash: HASH.into() })
        );
        assert_eq!(parse_route(&format!("/thumb/{HASH}/x")), None);
        assert_eq!(parse_route(&format!("/thumb/{HASH}")), None);
        assert_eq!(parse_route("/file/../../etc/passwd"), None);
        assert_eq!(parse_route(&format!("/file/{}", HASH.to_uppercase())), None);
        assert_eq!(parse_route(&format!("/file/{HASH}/extra")), None);
        assert!(
            parse_route(&format!("/thumb/{HASH}/l"))
                .unwrap()
                .immutable()
        );
        assert!(!parse_route(&format!("/play/{HASH}")).unwrap().immutable());
    }

    #[test]
    fn parses_model_routes_and_orbit_query() {
        assert_eq!(
            parse_route(&format!("/model/{HASH}/mesh")),
            Some(Route::ModelMesh { hash: HASH.into() })
        );
        assert_eq!(
            parse_route(&format!("/model/{HASH}/orbit")),
            Some(Route::ModelOrbit { hash: HASH.into() })
        );
        assert_eq!(parse_route(&format!("/model/{HASH}/other")), None);
        assert_eq!(parse_route(&format!("/model/{HASH}")), None);
        assert_eq!(parse_route("/model/badhash/mesh"), None);

        assert_eq!(parse_orbit_query(None), (30, 20, 512));
        assert_eq!(
            parse_orbit_query(Some("yaw=-45.4&pitch=12.6&w=384")),
            (-45, 13, 384)
        );
        assert_eq!(
            parse_orbit_query(Some("yaw=999&pitch=-999&w=50")),
            (180, -85, 128)
        );
        assert_eq!(
            parse_orbit_query(Some("yaw=-999&pitch=999&w=9999")),
            (-180, 85, 768)
        );
        assert_eq!(
            parse_orbit_query(Some("yaw=NaN&pitch=abc&w=xyz")),
            (30, 20, 512)
        );
    }

    #[test]
    fn parses_peaks_pcm_anim_routes() {
        assert_eq!(
            parse_route(&format!("/peaks/{HASH}")),
            Some(Route::Peaks { hash: HASH.into() })
        );
        assert_eq!(
            parse_route(&format!("/pcm/{HASH}/0-100")),
            Some(Route::Pcm {
                hash: HASH.into(),
                start: 0,
                end: 100
            })
        );
        assert_eq!(
            parse_route(&format!("/pcm/{HASH}/44100-{}", u64::MAX)),
            Some(Route::Pcm {
                hash: HASH.into(),
                start: 44100,
                end: u64::MAX
            })
        );
        assert_eq!(
            parse_route(&format!("/anim/{HASH}/1")),
            Some(Route::Anim {
                hash: HASH.into(),
                version: 1
            })
        );
        // 実波形：形のバージョンは 1 以上（今のバージョンでないものは作る側が 404）
        assert_eq!(
            parse_route(&format!("/wave/{HASH}/1")),
            Some(Route::Wave {
                hash: HASH.into(),
                version: 1
            })
        );
        assert_eq!(
            parse_route(&format!("/wave/{HASH}/2")),
            Some(Route::Wave {
                hash: HASH.into(),
                version: 2
            })
        );
        // 逆の範囲・空の範囲・片側だけ・あふれ・符号・空白・余分な区切り
        for bad in [
            format!("/pcm/{HASH}/100-0"),
            format!("/pcm/{HASH}/5-5"),
            format!("/pcm/{HASH}/0-"),
            format!("/pcm/{HASH}/-100"),
            format!("/pcm/{HASH}/0-18446744073709551616"),
            format!("/pcm/{HASH}/+1-2"),
            format!("/pcm/{HASH}/1 -2"),
            format!("/pcm/{HASH}/1-2-3"),
            format!("/pcm/{HASH}"),
            format!("/pcm/{HASH}/0-100/x"),
            format!("/peaks/{HASH}/x"),
            format!("/anim/{HASH}"),
            format!("/anim/{HASH}/0"),
            format!("/anim/{HASH}/4294967296"),
            format!("/anim/{HASH}/x"),
            "/peaks/abc".to_string(),
            format!("/wave/{HASH}"),
            format!("/wave/{HASH}/0"),
            format!("/wave/{HASH}/1/x"),
            format!("/wave/{HASH}/4294967296"),
            format!("/wave/{HASH}/+1"),
            format!("/wave/{HASH}/1.png"),
            format!("/wave/{}/1", HASH.to_uppercase()),
            "/wave/abc/1".to_string(),
        ] {
            assert_eq!(parse_route(&bad), None, "{bad}");
        }
    }

    #[test]
    fn cache_control_by_route() {
        let immutable = Some("public, max-age=31536000, immutable");
        for (path, expected) in [
            (format!("/thumb/{HASH}/s"), immutable),
            (format!("/art/{HASH}"), immutable),
            (format!("/peaks/{HASH}"), immutable),
            (format!("/anim/{HASH}/1"), immutable),
            (format!("/wave/{HASH}/1"), immutable),
            (format!("/model/{HASH}/mesh"), Some("private, max-age=300")),
            (format!("/model/{HASH}/orbit"), Some("private, max-age=300")),
            (format!("/pcm/{HASH}/0-1"), Some("no-store")),
            (format!("/file/{HASH}"), None),
            (format!("/play/{HASH}"), None),
            ("/edit/0af/3/0/0/1/2".to_string(), immutable),
            (
                "/edit/0af/compare/0123456789abcdef/1/0/2/3.png".to_string(),
                immutable,
            ),
            ("/edit/0af/selection/1/2/0/3".to_string(), immutable),
            (
                "/edit/0af/mask/0123456789abcdef/1/2/3".to_string(),
                immutable,
            ),
            ("/edit/0af/3/pcm/0-65536".to_string(), Some("no-store")),
            ("/edit/0af/input/pcm/5-9".to_string(), Some("no-store")),
            ("/edit/0af/3/peaks/256/0".to_string(), immutable),
        ] {
            let route = parse_route(&path).unwrap();
            assert_eq!(route.cache_control(), expected, "{path}");
            assert_eq!(route.immutable(), expected == immutable, "{path}");
        }
    }

    /// エディタのタイル：セッション（小文字の 16 進）・rev・レベル（0〜3）・フレーム・タイル。`.png` で PNG、`.rgba` か拡張子なしで
    /// RGBA8。ファイルではないので resolve は None。ほかの綴りは 404 になる（None）。
    #[test]
    fn parses_edit_tile_routes() {
        let edit = |rev, level, frame, tx, ty, png| Route::Edit {
            session: "3fa9c0de".into(),
            rev,
            level,
            frame,
            tx,
            ty,
            png,
        };
        assert_eq!(
            parse_route("/edit/3fa9c0de/12/2/0/3/4"),
            Some(edit(12, 2, 0, 3, 4, false))
        );
        assert_eq!(
            parse_route("/edit/3fa9c0de/12/0/1/3/4.png"),
            Some(edit(12, 0, 1, 3, 4, true))
        );
        assert_eq!(
            parse_route("/edit/3fa9c0de/0/3/0/0/0.rgba"),
            Some(edit(0, 3, 0, 0, 0, false))
        );
        let long = "a".repeat(64);
        assert!(parse_route(&format!("/edit/{long}/1/0/0/0/0")).is_some());
        for bad in [
            "/edit/3fa9c0de/12/4/0/0/0".to_string(), // レベルは 3 まで
            "/edit/3FA9/12/0/0/0/0".to_string(),     // 大文字
            "/edit/xyz/12/0/0/0/0".to_string(),      // 16 進でない
            format!("/edit/{}/1/0/0/0/0", "a".repeat(65)), // 長すぎる
            "/edit//12/0/0/0/0".to_string(),
            "/edit/3fa9/12/0/0/0".to_string(),     // 足りない
            "/edit/3fa9/12/0/0/0/0/0".to_string(), // 多い
            "/edit/3fa9/12/0/0/0/0.jpg".to_string(),
            "/edit/3fa9/12/0/0/0/.png".to_string(),
            "/edit/3fa9/-1/0/0/0/0".to_string(),
            "/edit/3fa9/1/0/0/0/+1".to_string(),
            "/edit/3fa9/1/0/4294967296/0/0".to_string(), // フレームが u32 を超える
            "/edit/3fa9/18446744073709551616/0/0/0/0".to_string(),
        ] {
            assert_eq!(parse_route(&bad), None, "{bad}");
        }
        let dir = tempfile::tempdir().unwrap();
        let layout = Layout::new(dir.path());
        assert_eq!(resolve(&layout, &edit(1, 0, 0, 0, 0, true)), None);
    }

    /// 音声のエディタの PCM（M13 段 4）：`/edit/{s}/{rev}/pcm/{a}-{b}`・`/edit/{s}/input/pcm/{a}-{b}`。区間は `/pcm` と同じ
    /// （10 進・`start < end`）。ファイルではないので resolve は None。
    #[test]
    fn parses_edit_audio_routes() {
        let session = "3fa9c0de".to_string();
        assert_eq!(
            parse_route("/edit/3fa9c0de/12/pcm/65536-131072"),
            Some(Route::EditPcm {
                session: session.clone(),
                rev: 12,
                start: 65_536,
                end: 131_072
            })
        );
        assert_eq!(
            parse_route("/edit/3fa9c0de/input/pcm/0-1"),
            Some(Route::EditInputPcm {
                session: session.clone(),
                start: 0,
                end: 1
            })
        );
        assert_eq!(
            parse_route("/edit/3fa9c0de/audition/0123456789abcdef/pcm/0-9"),
            Some(Route::EditAuditionPcm {
                session,
                id: "0123456789abcdef".into(),
                start: 0,
                end: 9
            })
        );
        assert_eq!(
            parse_route("/edit/3fa9c0de/audition/0123456789abcdef/pcm/0-9")
                .and_then(|r| r.cache_control()),
            Some("no-store")
        );
        for bad in [
            "/edit/3fa9c0de/12/pcm/5-5",
            "/edit/3fa9c0de/12/pcm/9-5",
            "/edit/3fa9c0de/12/pcm/5",
            "/edit/3fa9c0de/12/pcm/-1-5",
            "/edit/3fa9c0de/12/pcm/0-5/x",
            "/edit/3fa9c0de/12/pcm",
            "/edit/3fa9c0de/input/pcm/5-5",
            "/edit/3fa9c0de/input/pcm",
            "/edit/3fa9c0de/input/wave/0-5",
            "/edit/3fa9c0de/input/pcm/0-5/x",
            "/edit/3fa9c0de/input/3/pcm/0-5",
            "/edit/3fa9c0de/audition/0123456789abcde/pcm/0-5",
            "/edit/3fa9c0de/audition/0123456789ABCDEF/pcm/0-5",
            "/edit/3fa9c0de/audition/0123456789abcdef/pcm/5-5",
            "/edit/3fa9c0de/audition/0123456789abcdef/pcm/0-5/x",
            "/edit/3fa9c0de/audition/0123456789abcdef/wave/0-5",
            "/edit/3fa9c0de/audition/pcm/0-5",
            "/edit/3fa9c0de/x/pcm/0-5",
        ] {
            assert_eq!(parse_route(bad), None, "{bad}");
        }
        assert_eq!(
            parse_route("/edit/3fa9c0de/7/peaks/65536/12"),
            Some(Route::EditPeaks {
                session: "3fa9c0de".into(),
                rev: 7,
                bin: 65_536,
                tile: 12
            })
        );
        for bad in [
            "/edit/3fa9c0de/7/peaks/512/0",
            "/edit/3fa9c0de/7/peaks/256",
            "/edit/3fa9c0de/7/peaks/256/0/1",
            "/edit/3fa9c0de/7/peaks/256/4294967296",
            "/edit/3fa9c0de/input/peaks/256/0",
        ] {
            assert_eq!(parse_route(bad), None, "{bad}");
        }
        // スペクトルのタイル（M17 段 4）：キーは小文字の 16 進 32 文字、チャンネルは番号・m・s・sum
        let key = "0123456789abcdef0123456789abcdef";
        for (ch, level, tile) in [
            ("0", 0, 0),
            ("17", 0, 3),
            ("m", 1, 12),
            ("s", 3, 1),
            ("sum", 15, 99),
        ] {
            let route =
                parse_route(&format!("/edit/3fa9c0de/spec/{key}/{ch}/{level}/{tile}")).unwrap();
            assert_eq!(
                route,
                Route::EditSpec {
                    session: "3fa9c0de".into(),
                    key: key.into(),
                    channel: ch.into(),
                    level,
                    tile,
                }
            );
            assert!(route.immutable());
            assert_eq!(resolve(&Layout::new(Path::new("/x")), &route), None);
        }
        for bad in [
            format!("/edit/3fa9c0de/spec/{key}/0"),
            format!("/edit/3fa9c0de/spec/{key}/0/1"),
            format!("/edit/3fa9c0de/spec/{key}/0/1/2/3"),
            format!("/edit/3fa9c0de/spec/{key}/01/0/1"),
            format!("/edit/3fa9c0de/spec/{key}/M/0/1"),
            format!("/edit/3fa9c0de/spec/{key}/sum/0/-1"),
            format!("/edit/3fa9c0de/spec/{key}/sum/-1/0"),
            format!("/edit/3fa9c0de/spec/{key}/sum/16/0"),
            format!("/edit/3fa9c0de/spec/{key}/sum/256/0"),
            format!("/edit/3fa9c0de/spec/{key}/sum/01/0"),
            format!("/edit/3fa9c0de/spec/{}/0/0/1", key.to_uppercase()),
            format!("/edit/3fa9c0de/spec/{}/0/0/1", &key[..30]),
            format!("/edit/3fa9c0de/7/spec/{key}/0/0/1"),
            format!("/edit/3fa9c0de/spec/{key}/0/0/007"),
        ] {
            assert_eq!(parse_route(&bad), None, "{bad}");
        }
        // 圧縮量のレベルのタイル（M18 段 5）：ビンはレベルのどれか、番号は先頭に 0 を付けない
        for (bin, tile) in [(256u32, 0u64), (65_536, 12)] {
            let route = parse_route(&format!("/edit/3fa9c0de/dyn/{key}/{bin}/{tile}")).unwrap();
            assert_eq!(
                route,
                Route::EditDyn {
                    session: "3fa9c0de".into(),
                    key: key.into(),
                    bin,
                    tile,
                }
            );
            assert!(route.immutable());
            assert_eq!(resolve(&Layout::new(Path::new("/x")), &route), None);
        }
        for bad in [
            format!("/edit/3fa9c0de/dyn/{key}/256"),
            format!("/edit/3fa9c0de/dyn/{key}/300/0"),
            format!("/edit/3fa9c0de/dyn/{key}/0256/0"),
            format!("/edit/3fa9c0de/dyn/{key}/256/01"),
            format!("/edit/3fa9c0de/dyn/{key}/256/0/1"),
            format!("/edit/3fa9c0de/dyn/{}/256/0", key.to_uppercase()),
        ] {
            assert_eq!(parse_route(&bad), None, "{bad}");
        }
        let dir = tempfile::tempdir().unwrap();
        let layout = Layout::new(dir.path());
        let route = parse_route("/edit/3fa9c0de/1/pcm/0-1").unwrap();
        assert_eq!(resolve(&layout, &route), None);
        assert!(!route.immutable());
    }

    fn put(path: &Path, bytes: &[u8]) {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, bytes).unwrap();
    }

    /// 波形のレベルとストリップは、作ってあれば派生のファイルを返す（作るのは解析のジョブと item_anim_get）。ストリップは今のバージョンだけ。
    /// PCM はファイルではない（その場で作る。[`pcm_source`]）。
    #[test]
    fn peaks_and_anim_resolve_to_their_derived_files() {
        let dir = tempfile::tempdir().unwrap();
        let layout = Layout::new(dir.path());
        let peaks = parse_route(&format!("/peaks/{HASH}")).unwrap();
        let anim = parse_route(&format!("/anim/{HASH}/1")).unwrap();
        let pcm = parse_route(&format!("/pcm/{HASH}/0-1")).unwrap();
        let wave = parse_route(&format!("/wave/{HASH}/1")).unwrap();
        // まだ作っていない
        for route in [&peaks, &anim, &pcm, &wave] {
            assert_eq!(resolve(&layout, route), None, "{route:?}");
        }
        put(&layout.peaks_path(HASH), b"kurapeak");
        put(&layout.anim_path(HASH), b"png");
        assert_eq!(resolve(&layout, &peaks), Some(layout.peaks_path(HASH)));
        assert_eq!(resolve(&layout, &anim), Some(layout.anim_path(HASH)));
        assert_eq!(resolve(&layout, &pcm), None, "PCM はファイルから返さない");
        assert_eq!(
            resolve(&layout, &wave),
            None,
            "実波形はレベルのファイルから毎回作る"
        );
        // ストリップのバージョンが違えば（古い・新しい並べ方）404
        let other = parse_route(&format!("/anim/{HASH}/2")).unwrap();
        assert_eq!(resolve(&layout, &other), None);
        assert_eq!(
            content_type(&layout.anim_path(HASH)),
            "image/png",
            "ストリップは PNG"
        );
    }

    /// サムネイルは png、jpg の順に探す（透明のあるものは PNG、ないものは JPEG。作り直して形式が変わっても古い形式を
    /// 出さない。書いたら別の形式の古いファイルを消すのはサムネイルのジョブ）。
    #[test]
    fn resolve_prefers_png_thumb_then_jpg() {
        let dir = tempfile::tempdir().unwrap();
        let layout = Layout::new(dir.path());
        for size in [ThumbSize::Small, ThumbSize::Large] {
            let route = Route::Thumb {
                hash: HASH.into(),
                size,
            };
            let jpg = layout.thumb_path_as(HASH, size, ThumbFormat::Jpeg);
            let png = layout.thumb_path_as(HASH, size, ThumbFormat::Png);
            assert_eq!(resolve(&layout, &route), None);
            put(&jpg, b"jpg");
            assert_eq!(resolve(&layout, &route), Some(jpg.clone()));
            assert_eq!(content_type(&jpg), "image/jpeg");
            put(&png, b"png");
            assert_eq!(resolve(&layout, &route), Some(png.clone()), "PNG が先");
            assert_eq!(content_type(&png), "image/png");
            std::fs::remove_file(&jpg).unwrap();
            assert_eq!(resolve(&layout, &route), Some(png));
        }
    }

    /// 試聴の PCM の元：files/ の中の音声のファイルだけ（画像・動画・ないものは None）。
    #[test]
    fn pcm_source_is_an_audio_file_in_the_library() {
        let dir = tempfile::tempdir().unwrap();
        let layout = Layout::new(dir.path());
        let hash: [u8; 32] = crate::library::parse_hex32(HASH).unwrap();
        assert_eq!(pcm_source(&layout, HASH), None);
        let png = layout.content_path(&hash, "png");
        put(&png, b"png");
        assert_eq!(pcm_source(&layout, HASH), None, "画像は試聴しない");
        std::fs::remove_file(&png).unwrap();
        let ogg = layout.content_path(&hash, "ogg");
        put(&ogg, b"ogg");
        assert_eq!(
            pcm_source(&layout, HASH),
            Some(PcmSource {
                path: ogg,
                format: "ogg"
            })
        );
    }

    #[test]
    fn content_types_for_new_kinds() {
        for (name, mime) in [
            ("x.svg", "image/svg+xml"),
            ("x.SVG", "image/svg+xml"),
            ("x.ttf", "font/ttf"),
            ("x.otf", "font/otf"),
            ("x.woff", "font/woff"),
            ("x.woff2", "font/woff2"),
            ("x.ttc", "font/collection"),
            ("x.glb", "model/gltf-binary"),
            ("x.psd", "image/vnd.adobe.photoshop"),
            ("x.psb", "image/vnd.adobe.photoshop"),
            ("x.peaks", "application/octet-stream"),
            // 形式の表の MIME（WebKit は描かないが、nosniff と CSP: sandbox で文書としても開かない）
            ("x.aseprite", "image/x-aseprite"),
            ("x.ase", "image/x-aseprite"),
            ("x.png", "image/png"),
            ("x.wav", "audio/wav"),
            ("x", "application/octet-stream"),
        ] {
            assert_eq!(content_type(Path::new(name)), mime, "{name}");
        }
    }

    #[test]
    fn ranges() {
        use RangeRequest::*;
        assert_eq!(parse_range(None, 100), Full);
        assert_eq!(
            parse_range(Some("bytes=0-1"), 100),
            Partial { start: 0, end: 1 }
        );
        assert_eq!(
            parse_range(Some("bytes=10-"), 100),
            Partial { start: 10, end: 99 }
        );
        assert_eq!(
            parse_range(Some("bytes=90-200"), 100),
            Partial { start: 90, end: 99 }
        );
        assert_eq!(
            parse_range(Some("bytes=-10"), 100),
            Partial { start: 90, end: 99 }
        );
        assert_eq!(
            parse_range(Some("bytes=-500"), 100),
            Partial { start: 0, end: 99 }
        );
        assert_eq!(
            parse_range(Some("bytes=0-1, 5-6"), 100),
            Partial { start: 0, end: 1 }
        );
        assert_eq!(parse_range(Some("bytes=100-"), 100), Unsatisfiable);
        assert_eq!(parse_range(Some("bytes=5-1"), 100), Unsatisfiable);
        assert_eq!(parse_range(Some("bytes=abc"), 100), Unsatisfiable);
        assert_eq!(parse_range(Some("items=0-1"), 100), Unsatisfiable);
        assert_eq!(parse_range(Some("bytes=0-"), 0), Unsatisfiable);
    }

    #[test]
    fn large_ranges_are_cut_to_chunks() {
        let len = 10 * MAX_CHUNK;
        assert_eq!(
            parse_range(Some("bytes=0-"), len),
            RangeRequest::Partial {
                start: 0,
                end: MAX_CHUNK - 1
            }
        );
        assert_eq!(
            parse_range(Some(&format!("bytes={}-", 9 * MAX_CHUNK + 5)), len),
            RangeRequest::Partial {
                start: 9 * MAX_CHUNK + 5,
                end: len - 1
            }
        );
    }

    #[test]
    fn resolves_files_thumbs_and_play() {
        let dir = tempfile::tempdir().unwrap();
        let layout = Layout::new(dir.path());
        let hash: [u8; 32] = crate::library::parse_hex32(HASH).unwrap();
        let file = layout.content_path(&hash, "mov");
        std::fs::create_dir_all(file.parent().unwrap()).unwrap();
        std::fs::write(&file, b"movie").unwrap();

        let play = Route::Play { hash: HASH.into() };
        assert_eq!(resolve(&layout, &play), Some(file.clone()));
        assert_eq!(
            resolve(&layout, &Route::File { hash: HASH.into() }),
            Some(file.clone())
        );
        assert_eq!(content_type(&file), "video/quicktime");

        // プロキシがあればそちら
        let proxy = layout.proxy_path(HASH);
        std::fs::create_dir_all(proxy.parent().unwrap()).unwrap();
        std::fs::write(&proxy, b"proxy").unwrap();
        assert_eq!(resolve(&layout, &play), Some(proxy));

        // サムネイルはできるまで見つからない
        let thumb = Route::Thumb {
            hash: HASH.into(),
            size: ThumbSize::Small,
        };
        assert_eq!(resolve(&layout, &thumb), None);
        let path = layout.thumb_path(HASH, ThumbSize::Small);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, b"jpg").unwrap();
        assert_eq!(resolve(&layout, &thumb), Some(path.clone()));
        assert_eq!(content_type(&path), "image/jpeg");
    }

    #[test]
    fn parses_edit_selection_and_mask_routes() {
        assert_eq!(
            parse_route("/edit/3fa9c0de/selection/12/2/0/3"),
            Some(Route::EditSelection {
                session: "3fa9c0de".into(),
                generation: 12,
                level: 2,
                tx: 0,
                ty: 3,
            })
        );
        assert_eq!(
            parse_route("/edit/3fa9c0de/selection/1/0/0/0"),
            Some(Route::EditSelection {
                session: "3fa9c0de".into(),
                generation: 1,
                level: 0,
                tx: 0,
                ty: 0,
            })
        );
        assert_eq!(
            parse_route("/edit/3fa9c0de/mask/0123456789abcdef/3/1/2"),
            Some(Route::EditMask {
                session: "3fa9c0de".into(),
                key: "0123456789abcdef".into(),
                level: 3,
                tx: 1,
                ty: 2,
            })
        );
        for bad in [
            "/edit/3fa9c0de/selection/0/0/0/0",          // 世代は 1 以上
            "/edit/3fa9c0de/selection/01/0/0/0",         // 先頭ゼロ
            "/edit/3fa9c0de/selection/1/00/0/0",         // レベルの先頭ゼロ
            "/edit/3fa9c0de/selection/1/4/0/0",          // レベルは 3 まで
            "/edit/3fa9c0de/selection/1/0/0/0.png",      // 拡張子不可
            "/edit/3fa9c0de/selection/1/0/0",            // 足りない
            "/edit/3fa9c0de/selection/1/0/0/0/0",        // 多い
            "/edit/3fa9c0de/mask/0123456789abcde/0/0/0", // キーは 16 桁
            "/edit/3fa9c0de/mask/0123456789ABCDEF/0/0/0",
            "/edit/3fa9c0de/mask/0123456789abcdef/4/0/0",
            "/edit/3fa9c0de/mask/0123456789abcdef/0/01/0",
            "/edit/3fa9c0de/mask/0123456789abcdef/0/0/0.png",
            "/edit/3fa9c0de/layer/0123456789abcde/0/0/0",
            "/edit/3fa9c0de/layer/0123456789ABCDEF/0/0/0",
            "/edit/3fa9c0de/layer/0123456789abcdef/4/0/0",
            "/edit/3fa9c0de/layer/0123456789abcdef/0/01/0",
            "/edit/3fa9c0de/layer/0123456789abcdef/0/0/0.png",
        ] {
            assert_eq!(parse_route(bad), None, "{bad}");
        }
        let layer_route = parse_route("/edit/3fa9c0de/layer/0123456789abcdef/2/1/3").unwrap();
        assert_eq!(
            layer_route,
            Route::EditLayer {
                session: "3fa9c0de".into(),
                key: "0123456789abcdef".into(),
                level: 2,
                tx: 1,
                ty: 3,
            }
        );
        assert!(layer_route.immutable());
        assert_eq!(layer_route.cache_control(), Some(IMMUTABLE));
    }
}
