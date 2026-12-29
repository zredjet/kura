//! フォントの純 Rust デコーダ `font-kura-dec/1`（M25 段 1。docs/editing.md §25.1）。
//!
//! - 対応形式：`ttf`（`0x00010000` / `true`）・`otf`（`OTTO`）・`ttc`（`ttcf` v1/v2）・`woff`（WOFF 1.0 `wOFF`）。
//! - `woff2`（`wOF2`）およびベクタ輪郭（`glyf` / `CFF ` / `CFF2`）を一切持たないビットマップ専用フォント
//!   （`sbix` / `CBDT` / `EBDT` のみ）は [`EngineError::Unsupported`] で拒否する。
//! - WOFF 1.0 はヘッダ・全テーブルディレクトリを事前検証し（`numTables ∈ 1..=256`・重複タグ拒否・
//!   `totalSfntSize <= limits.max_font_bytes`・4 バイト境界厳密合計一致）、自作 `codec::zlib` で
//!   各テーブルを展開して 4 バイト `tag` 厳密昇順の決定的単一 SFNT を再構成する。
//! - 全 face を `skrifa::FontRef::from_index`（`catch_unwind` 保護）で検証し、破損・パニックを
//!   [`EngineError::Decode`] へ安全変換する。

use std::collections::BTreeSet;
use std::io::SeekFrom;
use std::sync::Arc;

use skrifa::raw::{TableProvider, types::Tag};
use skrifa::{FontRef, MetadataProvider};

use crate::codec::{Decoder, ReadSeek, Stage, Tier, contain, zlib};
use crate::doc::DecodeOptions;
use crate::error::EngineError;
use crate::limits::Limits;
use crate::monitor::Monitor;
use crate::shape::Shape;
use crate::value::{FontData, FontFormat, Value};

/// デコーダ識別子。
pub const DEC_ID: &str = "font-kura-dec/1";

const MAGIC_TTF: [u8; 4] = [0x00, 0x01, 0x00, 0x00];
const MAGIC_TRUE: [u8; 4] = *b"true";
const MAGIC_OTTO: [u8; 4] = *b"OTTO";
const MAGIC_TTCF: [u8; 4] = *b"ttcf";
const MAGIC_WOFF: [u8; 4] = *b"wOFF";
const MAGIC_WOFF2: [u8; 4] = *b"wOF2";

/// WOFF 1.0 のヘッダバイト長。
const WOFF_HEADER_LEN: u64 = 44;
/// WOFF 1.0 のテーブルディレクトリ 1 件あたりのバイト長。
const WOFF_ENTRY_LEN: u64 = 20;
/// WOFF 1.0 のテーブル数上限（docs/editing.md §25.1）。
const MAX_WOFF_TABLES: u16 = 256;
/// SFNT（TTF / OTF / TTC 内 face）のテーブル数上限（悪意ある巨大テーブルディレクトリ DoS 防止）。
const MAX_SFNT_TABLES: u16 = 512;
/// TTC の face 数上限（最大級の Super-OTC でも約 40 face のため十分。DoS 防止）。
const MAX_TTC_FACES: u32 = 1_024;
/// 読み込み時の 1 チャンクサイズ（中止検査の間隔）。
const READ_CHUNK: usize = 64 * 1024;

const TAG_GLYF: [u8; 4] = *b"glyf";
const TAG_CFF: [u8; 4] = *b"CFF ";
const TAG_CFF2: [u8; 4] = *b"CFF2";
const TAG_SBIX: [u8; 4] = *b"sbix";
const TAG_CBDT: [u8; 4] = *b"CBDT";
const TAG_EBDT: [u8; 4] = *b"EBDT";
const TAG_BDAT: [u8; 4] = *b"bdat";
const TAG_HEAD: [u8; 4] = *b"head";
const TAG_MAXP: [u8; 4] = *b"maxp";
const TAG_CMAP: [u8; 4] = *b"cmap";

/// フォントの固定デコーダ（`font-kura-dec/1`）。
#[derive(Debug, Clone, Copy, Default)]
pub struct FontCodec;

fn decode_err(msg: impl Into<String>) -> EngineError {
    EngineError::Decode {
        codec: DEC_ID.to_string(),
        message: msg.into(),
    }
}

fn read_u16_be(b: &[u8], off: usize) -> u16 {
    u16::from_be_bytes([b[off], b[off + 1]])
}

fn read_u32_be(b: &[u8], off: usize) -> u32 {
    u32::from_be_bytes([b[off], b[off + 1], b[off + 2], b[off + 3]])
}

fn is_sfnt_flavor(magic: [u8; 4]) -> bool {
    matches!(magic, MAGIC_TTF | MAGIC_TRUE | MAGIC_OTTO)
}

fn is_outline_tag(tag: [u8; 4]) -> bool {
    matches!(tag, TAG_GLYF | TAG_CFF | TAG_CFF2)
}

fn is_bitmap_tag(tag: [u8; 4]) -> bool {
    matches!(tag, TAG_SBIX | TAG_CBDT | TAG_EBDT | TAG_BDAT)
}

fn align4(n: u64) -> Option<u64> {
    n.checked_add(3).map(|v| v & !3)
}

fn stream_len(src: &mut dyn ReadSeek) -> Result<u64, EngineError> {
    let len = src.seek(SeekFrom::End(0))?;
    src.rewind()?;
    Ok(len)
}

fn read_exact_at(src: &mut dyn ReadSeek, pos: u64, buf: &mut [u8]) -> Result<(), EngineError> {
    src.seek(SeekFrom::Start(pos))?;
    src.read_exact(buf).map_err(|e| {
        if e.kind() == std::io::ErrorKind::UnexpectedEof {
            decode_err("フォントファイルが途中で途切れています")
        } else {
            EngineError::Io(e)
        }
    })
}

fn check_font_byte_limit(bytes: u64, limits: &Limits) -> Result<(), EngineError> {
    if bytes == 0 {
        return Err(decode_err("フォントファイルが空です"));
    }
    if bytes > limits.max_font_bytes {
        return Err(EngineError::Limit(format!(
            "フォントの大きさが上限（{} B）を超えます（{bytes} B）",
            limits.max_font_bytes
        )));
    }
    if bytes > limits.max_value_bytes {
        return Err(EngineError::Limit("値の大きさが上限を超えます".into()));
    }
    Ok(())
}

/// WOFF 1.0 テーブルディレクトリの検証済み 1 エントリ。
#[derive(Debug, Clone, Copy)]
struct WoffEntry {
    tag: [u8; 4],
    offset: u32,
    comp_len: u32,
    orig_len: u32,
    orig_checksum: u32,
}

/// 検証済み WOFF 1.0 ヘッダとテーブルディレクトリ。
struct WoffMeta {
    flavor: [u8; 4],
    total_sfnt_size: u32,
    entries: Vec<WoffEntry>,
}

/// WOFF 1.0 ヘッダ（44 B）と全テーブルディレクトリ（`20 * numTables` B）を厳密検証する。
fn parse_woff_meta(
    src: &mut dyn ReadSeek,
    file_len: u64,
    limits: &Limits,
) -> Result<WoffMeta, EngineError> {
    check_font_byte_limit(file_len, limits)?;
    if file_len < WOFF_HEADER_LEN {
        return Err(decode_err("WOFF 1.0 ヘッダが短すぎます"));
    }
    let mut hdr = [0u8; 44];
    read_exact_at(src, 0, &mut hdr)?;
    let sig: [u8; 4] = [hdr[0], hdr[1], hdr[2], hdr[3]];
    if sig == MAGIC_WOFF2 {
        return Err(EngineError::Unsupported(
            "WOFF2 形式のフォントは非対応です".into(),
        ));
    }
    if sig != MAGIC_WOFF {
        return Err(decode_err("WOFF 1.0 シグネチャが不正です"));
    }
    let flavor: [u8; 4] = [hdr[4], hdr[5], hdr[6], hdr[7]];
    if !is_sfnt_flavor(flavor) {
        return Err(decode_err("WOFF 1.0 の SFNT フレーバが不正です"));
    }
    let woff_len = read_u32_be(&hdr, 8);
    if u64::from(woff_len) != file_len {
        return Err(decode_err(
            "WOFF 1.0 ヘッダの長さ表記がファイル長と一致しません",
        ));
    }
    let num_tables = read_u16_be(&hdr, 12);
    if num_tables == 0 || num_tables > MAX_WOFF_TABLES {
        return Err(decode_err(format!(
            "WOFF 1.0 のテーブル数が許容範囲（1..={MAX_WOFF_TABLES}）外です（{num_tables}）"
        )));
    }
    let reserved = read_u16_be(&hdr, 14);
    if reserved != 0 {
        return Err(decode_err("WOFF 1.0 の予約領域が 0 ではありません"));
    }
    let total_sfnt_size = read_u32_be(&hdr, 16);
    // 展開前に totalSfntSize を上限検査する（展開爆弾防止）
    check_font_byte_limit(u64::from(total_sfnt_size), limits)?;

    let dir_bytes = WOFF_ENTRY_LEN
        .checked_mul(u64::from(num_tables))
        .ok_or_else(|| decode_err("WOFF 1.0 テーブルディレクトリ長があふれました"))?;
    let dir_end = WOFF_HEADER_LEN
        .checked_add(dir_bytes)
        .ok_or_else(|| decode_err("WOFF 1.0 テーブルディレクトリ終端があふれました"))?;
    if dir_end > file_len {
        return Err(decode_err(
            "WOFF 1.0 テーブルディレクトリがファイル長を超えています",
        ));
    }

    // 任意のメタデータ・プライベート領域の境界チェック（存在する場合）
    let meta_offset = read_u32_be(&hdr, 24);
    let meta_len = read_u32_be(&hdr, 28);
    if meta_len > 0 {
        let end = u64::from(meta_offset)
            .checked_add(u64::from(meta_len))
            .ok_or_else(|| decode_err("WOFF 1.0 メタデータ範囲があふれました"))?;
        if end > file_len {
            return Err(decode_err(
                "WOFF 1.0 メタデータ領域がファイル長を超えています",
            ));
        }
    }
    let priv_offset = read_u32_be(&hdr, 36);
    let priv_len = read_u32_be(&hdr, 40);
    if priv_len > 0 {
        let end = u64::from(priv_offset)
            .checked_add(u64::from(priv_len))
            .ok_or_else(|| decode_err("WOFF 1.0 プライベート領域があふれました"))?;
        if end > file_len {
            return Err(decode_err(
                "WOFF 1.0 プライベート領域がファイル長を超えています",
            ));
        }
    }

    let mut dir_buf = Vec::new();
    dir_buf.try_reserve_exact(dir_bytes as usize).map_err(|_| {
        EngineError::Limit("WOFF 1.0 ディレクトリのメモリ確保に失敗しました".into())
    })?;
    dir_buf.resize(dir_bytes as usize, 0);
    read_exact_at(src, WOFF_HEADER_LEN, &mut dir_buf)?;

    let mut entries = Vec::with_capacity(usize::from(num_tables));
    let mut seen_tags: BTreeSet<[u8; 4]> = BTreeSet::new();
    let mut has_outline = false;
    let mut has_bitmap = false;
    let mut has_head = false;
    let mut has_maxp = false;
    let mut has_cmap = false;

    let sfnt_header_and_dir = 12u64
        .checked_add(16u64.saturating_mul(u64::from(num_tables)))
        .ok_or_else(|| decode_err("SFNT ヘッダ長があふれました"))?;
    let mut expected_sfnt = sfnt_header_and_dir;

    for i in 0..usize::from(num_tables) {
        let base = i * 20;
        let tag: [u8; 4] = [
            dir_buf[base],
            dir_buf[base + 1],
            dir_buf[base + 2],
            dir_buf[base + 3],
        ];
        if !seen_tags.insert(tag) {
            return Err(decode_err("WOFF 1.0 に重複するテーブルタグがあります"));
        }
        let offset = read_u32_be(&dir_buf, base + 4);
        let comp_len = read_u32_be(&dir_buf, base + 8);
        let orig_len = read_u32_be(&dir_buf, base + 12);
        let orig_checksum = read_u32_be(&dir_buf, base + 16);

        if u64::from(offset) < dir_end {
            return Err(decode_err(
                "WOFF 1.0 テーブル開始位置がヘッダ／ディレクトリと重複しています",
            ));
        }
        let comp_end = u64::from(offset)
            .checked_add(u64::from(comp_len))
            .ok_or_else(|| decode_err("WOFF 1.0 テーブル終端があふれました"))?;
        if comp_end > file_len {
            return Err(decode_err("WOFF 1.0 テーブルがファイル長を超えています"));
        }
        if comp_len > orig_len {
            return Err(decode_err(
                "WOFF 1.0 テーブルの圧縮長が展開後長を超えています",
            ));
        }
        if orig_len > total_sfnt_size {
            return Err(decode_err(
                "WOFF 1.0 テーブルの展開後長が totalSfntSize を超えています",
            ));
        }
        let aligned = align4(u64::from(orig_len))
            .ok_or_else(|| decode_err("SFNT アライン長があふれました"))?;
        expected_sfnt = expected_sfnt
            .checked_add(aligned)
            .ok_or_else(|| decode_err("SFNT 合計長があふれました"))?;

        if is_outline_tag(tag) {
            has_outline = true;
        }
        if is_bitmap_tag(tag) {
            has_bitmap = true;
        }
        if tag == TAG_HEAD {
            has_head = true;
        } else if tag == TAG_MAXP {
            has_maxp = true;
        } else if tag == TAG_CMAP {
            has_cmap = true;
        }

        entries.push(WoffEntry {
            tag,
            offset,
            comp_len,
            orig_len,
            orig_checksum,
        });
    }

    if expected_sfnt != u64::from(total_sfnt_size) {
        return Err(decode_err(format!(
            "WOFF 1.0 の展開後合計長（{expected_sfnt} B）が totalSfntSize（{total_sfnt_size} B）と一致しません"
        )));
    }
    if !has_outline && (has_bitmap || (has_head && has_maxp && has_cmap)) {
        return Err(EngineError::Unsupported(
            "ビットマップ専用などベクタ輪郭を持たないフォントは非対応です".into(),
        ));
    }
    if !has_head || !has_maxp || !has_cmap {
        return Err(decode_err(
            "フォントに必須テーブル（head/maxp/cmap）が不足しています",
        ));
    }

    Ok(WoffMeta {
        flavor,
        total_sfnt_size,
        entries,
    })
}

/// WOFF 1.0 から単一の決定的 SFNT バイト列を展開する（テーブルは `tag` 厳密昇順・4 バイト境界ゼロパディング）。
fn decode_woff_to_sfnt(
    src: &mut dyn ReadSeek,
    meta: WoffMeta,
    mon: &dyn Monitor,
) -> Result<(Vec<u8>, FontFormat), EngineError> {
    let mut entries = meta.entries;
    entries.sort_by_key(|e| e.tag);

    let total_size = meta.total_sfnt_size as usize;
    let mut sfnt = Vec::new();
    sfnt.try_reserve_exact(total_size)
        .map_err(|_| EngineError::Limit("展開済み SFNT のメモリ確保に失敗しました".into()))?;

    let num_tables = entries.len() as u16;
    let entry_selector = (15u32.saturating_sub(num_tables.leading_zeros())) as u16;
    let max_pow2 = 1u16 << entry_selector;
    let search_range = max_pow2.saturating_mul(16);
    let range_shift = num_tables.saturating_mul(16).saturating_sub(search_range);

    // SFNT オフセットテーブル（12 B）
    sfnt.extend_from_slice(&meta.flavor);
    sfnt.extend_from_slice(&num_tables.to_be_bytes());
    sfnt.extend_from_slice(&search_range.to_be_bytes());
    sfnt.extend_from_slice(&entry_selector.to_be_bytes());
    sfnt.extend_from_slice(&range_shift.to_be_bytes());

    // テーブルレコード領域（16 * numTables B）を予約
    let dir_start = sfnt.len();
    sfnt.resize(dir_start + usize::from(num_tables) * 16, 0);

    let mut comp_buf = Vec::new();
    for (i, entry) in entries.iter().enumerate() {
        if mon.canceled() {
            return Err(EngineError::Canceled);
        }
        let table_offset = u32::try_from(sfnt.len())
            .map_err(|_| decode_err("SFNT テーブルオフセットが u32 を超えました"))?;
        let comp_len = entry.comp_len as usize;
        let orig_len = entry.orig_len as usize;

        comp_buf.clear();
        if comp_buf.capacity() < comp_len {
            comp_buf
                .try_reserve_exact(comp_len - comp_buf.len())
                .map_err(|_| {
                    EngineError::Limit("WOFF 1.0 テーブル読み込み領域の確保に失敗しました".into())
                })?;
        }
        comp_buf.resize(comp_len, 0);
        read_exact_at(src, u64::from(entry.offset), &mut comp_buf)?;

        if comp_len == orig_len {
            sfnt.extend_from_slice(&comp_buf);
        } else {
            let inflated = zlib::inflate_exact(&comp_buf, orig_len).map_err(|e| {
                if matches!(e, zlib::Error::Z(zlib::ZError::Alloc(_))) {
                    EngineError::Limit("WOFF 1.0 テーブル展開時のメモリ確保に失敗しました".into())
                } else {
                    decode_err(format!("WOFF 1.0 テーブル展開に失敗しました: {e:?}"))
                }
            })?;
            if inflated.len() != orig_len {
                return Err(decode_err(
                    "WOFF 1.0 テーブル展開後の長さが origLength と一致しません",
                ));
            }
            sfnt.extend_from_slice(&inflated);
        }

        // 4 バイト境界へ 0x00 パディング
        let pad = (4 - (orig_len & 3)) & 3;
        sfnt.extend(std::iter::repeat_n(0u8, pad));

        // テーブルレコードを書き込む（16 B）
        let rec = dir_start + i * 16;
        sfnt[rec..rec + 4].copy_from_slice(&entry.tag);
        sfnt[rec + 4..rec + 8].copy_from_slice(&entry.orig_checksum.to_be_bytes());
        sfnt[rec + 8..rec + 12].copy_from_slice(&table_offset.to_be_bytes());
        sfnt[rec + 12..rec + 16].copy_from_slice(&entry.orig_len.to_be_bytes());
    }

    if sfnt.len() != total_size {
        return Err(decode_err(
            "再構成した SFNT の長さが totalSfntSize と一致しません",
        ));
    }
    let format = if meta.flavor == MAGIC_OTTO {
        FontFormat::Otf
    } else {
        FontFormat::Ttf
    };
    Ok((sfnt, format))
}

/// 単一 SFNT ヘッダとテーブルディレクトリだけを検査し、(outline_present, bitmap_present, required_present) を返す。
fn inspect_sfnt_dir(
    src: &mut dyn ReadSeek,
    base_offset: u64,
    file_len: u64,
) -> Result<([u8; 4], bool, bool, bool), EngineError> {
    let hdr_end = base_offset
        .checked_add(12)
        .ok_or_else(|| decode_err("SFNT オフセットがあふれました"))?;
    if hdr_end > file_len {
        return Err(decode_err("SFNT ヘッダがファイル長を超えています"));
    }
    let mut hdr = [0u8; 12];
    read_exact_at(src, base_offset, &mut hdr)?;
    let flavor: [u8; 4] = [hdr[0], hdr[1], hdr[2], hdr[3]];
    if flavor == MAGIC_WOFF2 {
        return Err(EngineError::Unsupported(
            "WOFF2 形式のフォントは非対応です".into(),
        ));
    }
    if !is_sfnt_flavor(flavor) {
        return Err(decode_err("SFNT シグネチャが不正です"));
    }
    let num_tables = read_u16_be(&hdr, 4);
    if num_tables == 0 || num_tables > MAX_SFNT_TABLES {
        return Err(decode_err(format!(
            "SFNT のテーブル数が許容範囲（1..={MAX_SFNT_TABLES}）外です（{num_tables}）"
        )));
    }
    let dir_bytes = u64::from(num_tables) * 16;
    let dir_end = hdr_end
        .checked_add(dir_bytes)
        .ok_or_else(|| decode_err("SFNT テーブルディレクトリ長があふれました"))?;
    if dir_end > file_len {
        return Err(decode_err(
            "SFNT テーブルディレクトリがファイル長を超えています",
        ));
    }
    let mut dir = Vec::new();
    dir.try_reserve_exact(dir_bytes as usize)
        .map_err(|_| EngineError::Limit("SFNT ディレクトリのメモリ確保に失敗しました".into()))?;
    dir.resize(dir_bytes as usize, 0);
    read_exact_at(src, hdr_end, &mut dir)?;

    let mut has_outline = false;
    let mut has_bitmap = false;
    let mut has_head = false;
    let mut has_maxp = false;
    let mut has_cmap = false;
    for i in 0..usize::from(num_tables) {
        let base = i * 16;
        let tag = [dir[base], dir[base + 1], dir[base + 2], dir[base + 3]];
        if is_outline_tag(tag) {
            has_outline = true;
        }
        if is_bitmap_tag(tag) {
            has_bitmap = true;
        }
        if tag == TAG_HEAD {
            has_head = true;
        } else if tag == TAG_MAXP {
            has_maxp = true;
        } else if tag == TAG_CMAP {
            has_cmap = true;
        }
    }
    Ok((
        flavor,
        has_outline,
        has_bitmap,
        has_head && has_maxp && has_cmap,
    ))
}

/// TTC ヘッダと各 face ディレクトリを検査し face 数を返す。
fn inspect_ttc_header(src: &mut dyn ReadSeek, file_len: u64) -> Result<u32, EngineError> {
    if file_len < 12 {
        return Err(decode_err("TTC ヘッダが短すぎます"));
    }
    let mut hdr = [0u8; 12];
    read_exact_at(src, 0, &mut hdr)?;
    let sig = [hdr[0], hdr[1], hdr[2], hdr[3]];
    if sig != MAGIC_TTCF {
        return Err(decode_err("TTC シグネチャ（ttcf）が不正です"));
    }
    let version = read_u32_be(&hdr, 4);
    if version != 0x0001_0000 && version != 0x0002_0000 {
        return Err(decode_err(format!(
            "未対応の TTC バージョンです（{version:#010x}）"
        )));
    }
    let num_fonts = read_u32_be(&hdr, 8);
    if num_fonts == 0 || num_fonts > MAX_TTC_FACES {
        return Err(decode_err(format!(
            "TTC の face 数が許容範囲（1..={MAX_TTC_FACES}）外です（{num_fonts}）"
        )));
    }
    let table_bytes = u64::from(num_fonts)
        .checked_mul(4)
        .ok_or_else(|| decode_err("TTC オフセット表長があふれました"))?;
    let table_end = 12u64
        .checked_add(table_bytes)
        .ok_or_else(|| decode_err("TTC オフセット表終端があふれました"))?;
    if table_end > file_len {
        return Err(decode_err("TTC オフセット表がファイル長を超えています"));
    }
    let mut offs_buf = Vec::new();
    offs_buf
        .try_reserve_exact(table_bytes as usize)
        .map_err(|_| EngineError::Limit("TTC オフセット表のメモリ確保に失敗しました".into()))?;
    offs_buf.resize(table_bytes as usize, 0);
    read_exact_at(src, 12, &mut offs_buf)?;

    let mut seen_offsets: BTreeSet<u64> = BTreeSet::new();
    let mut any_outline = false;
    let mut any_bitmap = false;
    let mut all_required = true;
    for i in 0..num_fonts as usize {
        let off = u64::from(read_u32_be(&offs_buf, i * 4));
        if !seen_offsets.insert(off) {
            continue;
        }
        let (_, has_outline, has_bitmap, has_req) = inspect_sfnt_dir(src, off, file_len)?;
        any_outline |= has_outline;
        any_bitmap |= has_bitmap;
        all_required &= has_req;
    }
    if !any_outline && (any_bitmap || all_required) {
        return Err(EngineError::Unsupported(
            "ビットマップ専用などベクタ輪郭を持たないフォントは非対応です".into(),
        ));
    }
    if !all_required {
        return Err(decode_err(
            "TTC 内に必須テーブル（head/maxp/cmap）を欠く face があります",
        ));
    }
    Ok(num_fonts)
}

/// ストリーム全体を `try_reserve_exact` と定期的な中止検査つきで読み込む。
fn read_all_checked(
    src: &mut dyn ReadSeek,
    file_len: u64,
    mon: &dyn Monitor,
) -> Result<Vec<u8>, EngineError> {
    let total = usize::try_from(file_len)
        .map_err(|_| EngineError::Limit("フォントの大きさがメモリ上限を超えます".into()))?;
    let mut out = Vec::new();
    out.try_reserve_exact(total)
        .map_err(|_| EngineError::Limit("フォント読み込み用のメモリ確保に失敗しました".into()))?;
    src.rewind()?;
    let mut buf = [0u8; READ_CHUNK];
    while out.len() < total {
        if mon.canceled() {
            return Err(EngineError::Canceled);
        }
        let want = (total - out.len()).min(buf.len());
        let n = src.read(&mut buf[..want])?;
        if n == 0 {
            return Err(decode_err("フォントファイルが途中で途切れています"));
        }
        out.extend_from_slice(&buf[..n]);
    }
    Ok(out)
}

/// `skrifa::FontRef::from_index` で全 face を `catch_unwind` 保護つきで検証する。
fn validate_faces_with_skrifa(
    bytes: &[u8],
    faces: u32,
    mon: &dyn Monitor,
) -> Result<(), EngineError> {
    contain(DEC_ID, Stage::Decode, || {
        let is_ttc = bytes.len() >= 12 && bytes[0..4] == MAGIC_TTCF;
        let mut seen_offsets: BTreeSet<u32> = BTreeSet::new();
        let mut any_outline = false;
        for i in 0..faces {
            if mon.canceled() {
                return Err(EngineError::Canceled);
            }
            if is_ttc {
                let pos = 12usize.saturating_add((i as usize).saturating_mul(4));
                if let Some(off_bytes) = bytes.get(pos..pos + 4) {
                    let off = u32::from_be_bytes([
                        off_bytes[0],
                        off_bytes[1],
                        off_bytes[2],
                        off_bytes[3],
                    ]);
                    if !seen_offsets.insert(off) {
                        continue;
                    }
                }
            }
            let font = FontRef::from_index(bytes, i)
                .map_err(|e| decode_err(format!("フォント face {i} の解析に失敗しました: {e}")))?;
            // 必須テーブル（head / maxp / cmap）の存在と解析可能性を確かめる
            let _ = font
                .head()
                .map_err(|e| decode_err(format!("face {i} の head テーブルが不正です: {e}")))?;
            let _ = font
                .maxp()
                .map_err(|e| decode_err(format!("face {i} の maxp テーブルが不正です: {e}")))?;
            let _ = font
                .cmap()
                .map_err(|e| decode_err(format!("face {i} の cmap テーブルが不正です: {e}")))?;
            let _ = font.charmap();
            let has_outline = font.table_data(Tag::new(b"glyf")).is_some()
                || font.table_data(Tag::new(b"CFF ")).is_some()
                || font.table_data(Tag::new(b"CFF2")).is_some();
            if has_outline {
                any_outline = true;
            }
        }
        if !any_outline {
            return Err(EngineError::Unsupported(
                "ビットマップ専用などベクタ輪郭を持たないフォントは非対応です".into(),
            ));
        }
        Ok(())
    })
}

impl Decoder for FontCodec {
    fn id(&self) -> &'static str {
        DEC_ID
    }

    fn tier(&self) -> Tier {
        Tier::Pinned
    }

    fn can_decode(&self, format: &str) -> bool {
        matches!(format, "ttf" | "otf" | "ttc" | "woff")
    }

    fn work_bytes(&self, format: &str, shape: &Shape) -> u64 {
        let Shape::Font { bytes, .. } = *shape else {
            return 0;
        };
        if format == "woff" {
            // ファイル長不明時の保守的見積もり（ファイル長判明時は `file_work_bytes` が正確値 `len + totalSfntSize` を返す）
            bytes.saturating_mul(2)
        } else {
            bytes
        }
    }

    fn file_work_bytes(&self, format: &str, shape: &Shape, len: u64) -> u64 {
        let Shape::Font { bytes, .. } = *shape else {
            return 0;
        };
        if format == "woff" {
            len.saturating_add(bytes)
        } else {
            bytes
        }
    }

    fn shape(
        &self,
        src: &mut dyn ReadSeek,
        format: &str,
        opts: &DecodeOptions,
        limits: &Limits,
    ) -> Result<Shape, EngineError> {
        if opts.layer.is_some() {
            return Err(EngineError::Unsupported(
                "フォントデコーダはレイヤー指定読み出しに対応していません".into(),
            ));
        }
        if format == "woff2" {
            return Err(EngineError::Unsupported(
                "WOFF2 形式のフォントは非対応です".into(),
            ));
        }
        if !self.can_decode(format) {
            return Err(EngineError::Unsupported(format!(
                "{format} 形式はフォントデコーダ非対応です"
            )));
        }
        let file_len = stream_len(src)?;
        if file_len == 0 {
            return Err(decode_err("フォントファイルが空です"));
        }

        match format {
            "woff" => {
                let meta = parse_woff_meta(src, file_len, limits)?;
                let shape = Shape::Font {
                    bytes: u64::from(meta.total_sfnt_size),
                    faces: 1,
                };
                limits.check(&shape).map_err(EngineError::Limit)?;
                Ok(shape)
            }
            "ttc" => {
                check_font_byte_limit(file_len, limits)?;
                let faces = inspect_ttc_header(src, file_len)?;
                let shape = Shape::Font {
                    bytes: file_len,
                    faces,
                };
                limits.check(&shape).map_err(EngineError::Limit)?;
                Ok(shape)
            }
            "ttf" | "otf" => {
                check_font_byte_limit(file_len, limits)?;
                let (_, has_outline, has_bitmap, has_req) = inspect_sfnt_dir(src, 0, file_len)?;
                if !has_outline && (has_bitmap || has_req) {
                    return Err(EngineError::Unsupported(
                        "ビットマップ専用などベクタ輪郭を持たないフォントは非対応です".into(),
                    ));
                }
                if !has_req {
                    return Err(decode_err(
                        "フォントに必須テーブル（head/maxp/cmap）が不足しています",
                    ));
                }
                let shape = Shape::Font {
                    bytes: file_len,
                    faces: 1,
                };
                limits.check(&shape).map_err(EngineError::Limit)?;
                Ok(shape)
            }
            _ => Err(EngineError::Unsupported(format!(
                "{format} 形式はフォントデコーダ非対応です"
            ))),
        }
    }

    fn decode(
        &self,
        src: &mut dyn ReadSeek,
        format: &str,
        opts: &DecodeOptions,
        limits: &Limits,
        mon: &dyn Monitor,
    ) -> Result<Value, EngineError> {
        if mon.canceled() {
            return Err(EngineError::Canceled);
        }
        if opts.layer.is_some() {
            return Err(EngineError::Unsupported(
                "フォントデコーダはレイヤー指定読み出しに対応していません".into(),
            ));
        }
        if format == "woff2" {
            return Err(EngineError::Unsupported(
                "WOFF2 形式のフォントは非対応です".into(),
            ));
        }
        if !self.can_decode(format) {
            return Err(EngineError::Unsupported(format!(
                "{format} 形式はフォントデコーダ非対応です"
            )));
        }
        let file_len = stream_len(src)?;
        if file_len == 0 {
            return Err(decode_err("フォントファイルが空です"));
        }

        let (bytes, faces, font_fmt) = match format {
            "woff" => {
                let meta = parse_woff_meta(src, file_len, limits)?;
                let (sfnt, fmt) = decode_woff_to_sfnt(src, meta, mon)?;
                (sfnt, 1u32, fmt)
            }
            "ttc" => {
                check_font_byte_limit(file_len, limits)?;
                let faces = inspect_ttc_header(src, file_len)?;
                let bytes = read_all_checked(src, file_len, mon)?;
                (bytes, faces, FontFormat::Ttc)
            }
            "ttf" | "otf" => {
                check_font_byte_limit(file_len, limits)?;
                let (flavor, has_outline, has_bitmap, has_req) =
                    inspect_sfnt_dir(src, 0, file_len)?;
                if !has_outline && (has_bitmap || has_req) {
                    return Err(EngineError::Unsupported(
                        "ビットマップ専用などベクタ輪郭を持たないフォントは非対応です".into(),
                    ));
                }
                if !has_req {
                    return Err(decode_err(
                        "フォントに必須テーブル（head/maxp/cmap）が不足しています",
                    ));
                }
                let bytes = read_all_checked(src, file_len, mon)?;
                let fmt = if flavor == MAGIC_OTTO {
                    FontFormat::Otf
                } else {
                    FontFormat::Ttf
                };
                (bytes, 1u32, fmt)
            }
            _ => {
                return Err(EngineError::Unsupported(format!(
                    "{format} 形式はフォントデコーダ非対応です"
                )));
            }
        };

        validate_faces_with_skrifa(&bytes, faces, mon)?;

        let data = FontData::new(Arc::from(bytes), faces, font_fmt)?;
        let value = Value::Font(Arc::new(data));
        limits.check(&value.shape()).map_err(EngineError::Limit)?;
        Ok(value)
    }
}
