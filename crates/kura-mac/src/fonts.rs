//! SVG の文字を描くシステムのフォント（M11 の決定 12）。
//!
//! - `/System/Library/Fonts` とその `Supplemental` の ttf・otf・ttc を、読み取り専用の私的なマッピング（mmap）で開き、エンジンの
//!   `SvgFonts` にコンテナ（`FontSource`）として渡す。内容をヒープにコピーしない（全部を読むと約 840 MB。マップすれば、触ったページだけが
//!   常駐し、ファイルに戻せるページなのでメモリが足りなくなれば OS が捨てる）。
//! - マップするのは読み取り専用のボリュームにあるファイルだけ（システムのボリュームは封をした読み取り専用で、マップしたあとに内容が
//!   変わらない）。書き換えうるボリュームのファイルは、マップしたあとに縮められると読むときに SIGBUS で落ちるので、ヒープに読む。
//! - 集まりはプロセスで 1 つ（`system_svg_fonts`）。文字を含む SVG を初めて読むときに作る（`SvgFonts::lazy`）。解析・
//!   サムネイル・アニメ・エディタ（M12）で共通に使う（`pinned_options` を `codec_set`・`full_codec_set` に渡す）。
//! - 総称の書体は WebKit の macOS の既定に合わせる（serif = Times、sans-serif = Helvetica、monospace = Courier、
//!   cursive = Apple Chancery、fantasy = Papyrus）。
//! - unsafe は、このファイルの `map` の中（mmap・munmap・マップした領域をスライスとして見る・Send と Sync・fstatfs）だけ。

#[cfg(target_os = "macos")]
use std::collections::BTreeMap;
use std::io::Read;
use std::path::{Path, PathBuf};

use kura_engine::codec::{
    CodecSet, FontBytes, FontSource, GenericFamilies, PinnedOptions, SvgFonts,
};
use kura_engine::doc::DecodeOptions;
use kura_engine::{EngineError, Limits, Shape};
use serde::{Deserialize, Serialize};

/// システムのフォントのフォルダ（入れ子は見ない）。
pub const SYSTEM_FONT_DIRS: [&str; 2] = [
    "/System/Library/Fonts",
    "/System/Library/Fonts/Supplemental",
];

/// コンテナにする拡張子（小文字で比べる）。
const FONT_EXTS: [&str; 3] = ["ttf", "otf", "ttc"];

/// 1 ファイルの上限（いちばん大きい Apple Color Emoji.ttc で約 190 MB）。
const MAX_FONT_FILE: u64 = 1 << 30;

/// WebKit の macOS の既定に合わせた総称の書体。
pub fn macos_generic_families() -> GenericFamilies {
    GenericFamilies {
        serif: "Times".into(),
        sans_serif: "Helvetica".into(),
        cursive: "Apple Chancery".into(),
        fantasy: "Papyrus".into(),
        monospace: "Courier".into(),
    }
}

/// システムのフォントの集まり（プロセスで 1 つ。文字を含む SVG を初めて読むときに作る）。macOS 以外は None。
pub fn system_svg_fonts() -> Option<SvgFonts> {
    #[cfg(target_os = "macos")]
    {
        use std::sync::OnceLock;
        static FONTS: OnceLock<SvgFonts> = OnceLock::new();
        Some(
            FONTS
                .get_or_init(|| {
                    SvgFonts::lazy(macos_generic_families(), || {
                        let dirs: Vec<PathBuf> =
                            SYSTEM_FONT_DIRS.iter().map(PathBuf::from).collect();
                        font_sources(&dirs)
                    })
                })
                .clone(),
        )
    }
    #[cfg(not(target_os = "macos"))]
    {
        None
    }
}

/// アプリの固定の段の設定（SVG の文字にシステムのフォントを使う）。`codec_set`・`full_codec_set` に渡す。
pub fn pinned_options() -> PinnedOptions {
    PinnedOptions {
        svg_fonts: system_svg_fonts(),
    }
}

/// フォルダ（入れ子は見ない）の ttf・otf・ttc を開いてコンテナにする（名前はファイルのパス）。シンボリックリンク・
/// 開けないもの・大きすぎるものはスキップする。
pub fn font_sources(dirs: &[PathBuf]) -> Vec<FontSource> {
    let mut paths: Vec<PathBuf> = dirs
        .iter()
        .filter_map(|d| std::fs::read_dir(d).ok())
        .flat_map(|entries| entries.filter_map(Result::ok))
        .filter(|e| e.file_type().is_ok_and(|t| t.is_file()))
        .map(|e| e.path())
        .filter(|p| {
            p.extension()
                .and_then(|e| e.to_str())
                .is_some_and(|e| FONT_EXTS.contains(&e.to_ascii_lowercase().as_str()))
        })
        .collect();
    paths.sort();
    paths
        .into_iter()
        .filter_map(|p| match open_font(&p) {
            Ok((data, _)) => Some(FontSource {
                name: p.to_string_lossy().into_owned(),
                data,
            }),
            Err(e) => {
                tracing::warn!("フォント {} を開けません: {e}", p.display());
                None
            }
        })
        .collect()
}

/// フォントのファイルを開く。読み取り専用のボリュームならマップし（真）、そうでなければヒープに読む（偽）。
fn open_font(path: &Path) -> std::io::Result<(FontBytes, bool)> {
    let file = std::fs::File::open(path)?;
    let len = file.metadata()?.len();
    if len == 0 || len > MAX_FONT_FILE {
        return Err(std::io::Error::other(format!(
            "大きさが範囲の外です（{len} バイト）"
        )));
    }
    #[cfg(target_os = "macos")]
    {
        if map::read_only_volume(&file)? {
            return Ok((std::sync::Arc::new(map::Mapped::new(&file, len)?), true));
        }
    }
    let mut bytes = Vec::new();
    bytes
        .try_reserve_exact(len as usize)
        .map_err(std::io::Error::other)?;
    std::io::Read::read_to_end(&mut std::io::Read::take(file, len), &mut bytes)?;
    Ok((std::sync::Arc::new(bytes), false))
}

#[cfg(target_os = "macos")]
mod map {
    use std::fs::File;
    use std::os::fd::AsRawFd;
    use std::ptr::NonNull;

    /// 読み取り専用の私的なマッピング（PROT_READ・MAP_PRIVATE）。落とすと解く。
    pub(super) struct Mapped {
        ptr: NonNull<u8>,
        len: usize,
    }

    // SAFETY: マッピングは読み取り専用で、作ったあとは誰も書かない（PROT_READ）。どのスレッドから読んでも、落とす（munmap）のは
    // 最後の持ち主の 1 回だけ。
    unsafe impl Send for Mapped {}
    // SAFETY: 同上（共有の参照からは読むだけ）。
    unsafe impl Sync for Mapped {}

    impl Mapped {
        /// `file` の先頭から `len` バイトをマップする（`len` はファイルの大きさ、0 でない）。
        pub(super) fn new(file: &File, len: u64) -> std::io::Result<Self> {
            let len = usize::try_from(len).map_err(std::io::Error::other)?;
            // SAFETY: 開いている fd を、アドレスを任せて読み取り専用・私的にマップする。失敗は MAP_FAILED で返る（下で確認する）。
            // マッピングは fd を閉じても残る。
            let ptr = unsafe {
                libc::mmap(
                    std::ptr::null_mut(),
                    len,
                    libc::PROT_READ,
                    libc::MAP_PRIVATE,
                    file.as_raw_fd(),
                    0,
                )
            };
            if ptr == libc::MAP_FAILED {
                return Err(std::io::Error::last_os_error());
            }
            let ptr = NonNull::new(ptr.cast::<u8>())
                .ok_or_else(|| std::io::Error::other("mmap が NULL を返しました"))?;
            Ok(Self { ptr, len })
        }
    }

    impl AsRef<[u8]> for Mapped {
        fn as_ref(&self) -> &[u8] {
            // SAFETY: ptr から len バイトは、この値が生きているあいだマップしてあり（Drop まで解かない）、読み取り専用で誰も書かない。
            // マップしたのは読み取り専用のボリュームのファイルなので、内容が縮んで SIGBUS になることもない。
            unsafe { std::slice::from_raw_parts(self.ptr.as_ptr(), self.len) }
        }
    }

    impl Drop for Mapped {
        fn drop(&mut self) {
            // SAFETY: new でマップした領域を、ちょうどその大きさで 1 度だけ解く。
            unsafe {
                libc::munmap(self.ptr.as_ptr().cast(), self.len);
            }
        }
    }

    /// `file` のあるボリュームが読み取り専用か（fstatfs の MNT_RDONLY）。
    pub(super) fn read_only_volume(file: &File) -> std::io::Result<bool> {
        let mut st = std::mem::MaybeUninit::<libc::statfs>::zeroed();
        // SAFETY: 開いている fd と、書き込み先の statfs の領域を渡す。成功（0）したときだけ内容を読む。
        let rc = unsafe { libc::fstatfs(file.as_raw_fd(), st.as_mut_ptr()) };
        if rc != 0 {
            return Err(std::io::Error::last_os_error());
        }
        // SAFETY: fstatfs が成功したので st は書き込まれている（0 で埋めた領域でもある）。
        let st = unsafe { st.assume_init() };
        Ok(st.f_flags & (libc::MNT_RDONLY as u32) != 0)
    }
}

/// OS にインストールされたシステムフォント 1 書体の情報（M25 段 4。docs/editing.md §25.5）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SystemFontEntry {
    /// 書体ファミリー名（例：`"Hiragino Sans"`・`"Helvetica Neue"`）。
    pub family: String,
    /// ウェイト・スタイル名（例：`"Regular"`・`"W6"`・`"Bold Italic"`）。
    pub style: String,
    /// PostScript 名（書体識別子）。
    pub postscript_name: String,
    /// フォントファイルの絶対パス。
    pub path: String,
    /// TTC 等のフォントコレクション内の 0 始まり書体番号。
    pub face_index: u32,
    /// 検出されたフォント形式名（`"ttf"` / `"otf"` / `"ttc"` / `"woff"` / `"woff2"` 等）。
    pub format: String,
    /// 文字レイヤー（`font-kura-dec/1`）で利用可能か。
    pub supported: bool,
    /// 利用不可時の日本語案内理由（利用可能時は `None`）。
    pub unsupported_reason: Option<String>,
}

/// フォントファイル 1 件の文字レイヤー対応判定結果。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FontFileSupport {
    /// 検出されたフォント形式名。
    pub format: String,
    /// 文字レイヤー（`font-kura-dec/1`）で利用可能か。
    pub supported: bool,
    /// 含まれる書体数（TTC 等で複数、判定不能・非対応時は `None`）。
    pub faces: Option<u32>,
    /// 利用不可時の日本語案内理由（利用可能時は `None`）。
    pub unsupported_reason: Option<String>,
}

/// 先頭 4 バイトのマジックからフォント形式名を推定する（判定できなければ拡張子へフォールバック）。
fn detect_font_format(path: &Path) -> String {
    let mut head = [0u8; 4];
    if let Ok(mut f) = std::fs::File::open(path)
        && f.read_exact(&mut head).is_ok()
    {
        match &head {
            b"\x00\x01\x00\x00" | b"true" => return "ttf".into(),
            b"OTTO" => return "otf".into(),
            b"ttcf" => return "ttc".into(),
            b"wOFF" => return "woff".into(),
            b"wOF2" => return "woff2".into(),
            _ => {}
        }
    }
    path.extension()
        .and_then(|e| e.to_str())
        .map(str::to_ascii_lowercase)
        .unwrap_or_default()
}

/// 指定パスのフォントファイルが文字レイヤー（`font-kura-dec/1`）で利用可能かを非パニックで判定する。
/// WOFF2・`sbix`/`CBDT`/`EBDT` 等のビットマップ専用絵文字フォント・`128 MiB` 超過・破損ファイルを明確な理由付きで拒否する。
pub fn inspect_font_file_support(path: &Path) -> FontFileSupport {
    let codecs = CodecSet::pinned();
    inspect_font_file_support_with(&codecs, path)
}

/// 既存の [`CodecSet`] を再利用してフォントファイルの対応可否を判定する。
pub fn inspect_font_file_support_with(codecs: &CodecSet, path: &Path) -> FontFileSupport {
    let limits = Limits::default();
    let meta = match std::fs::metadata(path) {
        Ok(m) if m.is_file() => m,
        _ => {
            return FontFileSupport {
                format: path
                    .extension()
                    .and_then(|e| e.to_str())
                    .map(str::to_ascii_lowercase)
                    .unwrap_or_default(),
                supported: false,
                faces: None,
                unsupported_reason: Some("フォントファイルを読み込めません".into()),
            };
        }
    };
    let len = meta.len();
    let format = detect_font_format(path);
    if len == 0 {
        return FontFileSupport {
            format,
            supported: false,
            faces: None,
            unsupported_reason: Some("フォントファイルが空です".into()),
        };
    }
    if len > limits.max_font_bytes {
        return FontFileSupport {
            format,
            supported: false,
            faces: None,
            unsupported_reason: Some(format!(
                "ファイルサイズが上限（{} MiB）を超えています",
                limits.max_font_bytes / (1024 * 1024)
            )),
        };
    }
    if format == "woff2" {
        return FontFileSupport {
            format,
            supported: false,
            faces: None,
            unsupported_reason: Some(
                "WOFF2 形式は文字レイヤーでは使えません（TTF / OTF / TTC / WOFF に対応）".into(),
            ),
        };
    }
    if !matches!(format.as_str(), "ttf" | "otf" | "ttc" | "woff") {
        return FontFileSupport {
            format,
            supported: false,
            faces: None,
            unsupported_reason: Some(
                "文字レイヤーで対応していないフォント形式です（TTF / OTF / TTC / WOFF に対応）"
                    .into(),
            ),
        };
    }
    match codecs.shape_path(path, &format, &DecodeOptions::default(), &limits) {
        Ok((Shape::Font { faces, .. }, _)) => FontFileSupport {
            format,
            supported: true,
            faces: Some(faces),
            unsupported_reason: None,
        },
        Ok(_) => FontFileSupport {
            format,
            supported: false,
            faces: None,
            unsupported_reason: Some("フォントとして解釈できません".into()),
        },
        Err(err) => {
            let reason = match err.root() {
                EngineError::Unsupported(msg) => msg.clone(),
                EngineError::Limit(msg) => msg.clone(),
                other => format!("フォントファイルを読み込めません（{other}）"),
            };
            FontFileSupport {
                format,
                supported: false,
                faces: None,
                unsupported_reason: Some(reason),
            }
        }
    }
}

#[cfg(target_os = "macos")]
mod system_list {
    use std::ffi::{CStr, c_char};

    use serde::Deserialize;

    #[derive(Debug, Deserialize)]
    #[serde(rename_all = "camelCase")]
    pub(super) struct RawSystemFont {
        pub(super) family: String,
        pub(super) style: String,
        pub(super) postscript_name: String,
        pub(super) path: String,
        pub(super) face_index: u32,
    }

    unsafe extern "C" {
        fn kura_list_system_fonts() -> *mut c_char;
        fn kura_free_string(pointer: *mut c_char);
    }

    pub(super) fn fetch_raw() -> Vec<RawSystemFont> {
        // SAFETY: 引数なしでヒープ確保済み NUL 終端 UTF-8 JSON 文字列（または NULL）を返す Swift 関数。
        let ptr = unsafe { kura_list_system_fonts() };
        if ptr.is_null() {
            return Vec::new();
        }
        // SAFETY: Swift の `strdup` が返した有効な NUL 終端 C 文字列を読み取り、直後に `kura_free_string` で解放する。
        let json = unsafe { CStr::from_ptr(ptr).to_string_lossy().into_owned() };
        // SAFETY: `kura_list_system_fonts` が返したポインタをちょうど 1 度だけ解放する。
        unsafe { kura_free_string(ptr) };
        serde_json::from_str(&json).unwrap_or_default()
    }
}

/// CoreText で利用可能なシステムフォント一覧を決定的なソート順で返す（M25 段 4。docs/editing.md §25.5）。
/// macOS 以外では空の `Vec` を返す。
pub fn list_system_fonts() -> Vec<SystemFontEntry> {
    #[cfg(target_os = "macos")]
    {
        let raw_entries = system_list::fetch_raw();
        let codecs = CodecSet::pinned();
        let mut support_cache: BTreeMap<String, FontFileSupport> = BTreeMap::new();
        let mut entries: Vec<SystemFontEntry> = Vec::with_capacity(raw_entries.len());
        for raw in raw_entries {
            let support = support_cache
                .entry(raw.path.clone())
                .or_insert_with(|| inspect_font_file_support_with(&codecs, Path::new(&raw.path)));
            let (supported, unsupported_reason) = if support.supported {
                if let Some(faces) = support.faces
                    && raw.face_index >= faces
                {
                    (
                        false,
                        Some("この書体番号はフォントファイル内にありません".into()),
                    )
                } else {
                    (true, None)
                }
            } else {
                (false, support.unsupported_reason.clone())
            };
            entries.push(SystemFontEntry {
                family: raw.family,
                style: raw.style,
                postscript_name: raw.postscript_name,
                path: raw.path,
                face_index: raw.face_index,
                format: support.format.clone(),
                supported,
                unsupported_reason,
            });
        }
        entries.sort_by(|a, b| {
            a.family
                .to_ascii_lowercase()
                .cmp(&b.family.to_ascii_lowercase())
                .then_with(|| a.family.cmp(&b.family))
                .then_with(|| {
                    a.style
                        .to_ascii_lowercase()
                        .cmp(&b.style.to_ascii_lowercase())
                })
                .then_with(|| a.style.cmp(&b.style))
                .then_with(|| a.postscript_name.cmp(&b.postscript_name))
                .then_with(|| a.path.cmp(&b.path))
                .then_with(|| a.face_index.cmp(&b.face_index))
        });
        entries
    }
    #[cfg(not(target_os = "macos"))]
    {
        Vec::new()
    }
}

#[cfg(test)]
#[cfg(target_os = "macos")]
mod tests {
    use super::*;

    use kura_engine::Value;
    use kura_engine::codec::CodecSet;

    fn system_dirs() -> Vec<PathBuf> {
        SYSTEM_FONT_DIRS.iter().map(PathBuf::from).collect()
    }

    /// システムのフォントはマップし、内容はファイルと同じ。書き換えうるボリューム（一時フォルダ）のファイルはヒープに読む。
    #[test]
    fn system_fonts_are_mapped_and_others_are_read() {
        let geneva = Path::new("/System/Library/Fonts/Geneva.ttf");
        let (data, mapped) = open_font(geneva).unwrap();
        assert!(mapped, "システムのボリュームは読み取り専用のはず");
        assert_eq!((*data).as_ref(), std::fs::read(geneva).unwrap().as_slice());

        let dir = tempfile::tempdir().unwrap();
        let copy = dir.path().join("geneva.ttf");
        std::fs::copy(geneva, &copy).unwrap();
        let (data, mapped) = open_font(&copy).unwrap();
        assert!(!mapped);
        assert_eq!((*data).as_ref(), std::fs::read(geneva).unwrap().as_slice());

        let empty = dir.path().join("empty.ttf");
        std::fs::write(&empty, b"").unwrap();
        assert!(open_font(&empty).is_err());
    }

    #[test]
    fn font_sources_are_sorted_fonts_only() {
        let dir = tempfile::tempdir().unwrap();
        let geneva = std::fs::read("/System/Library/Fonts/Geneva.ttf").unwrap();
        for name in ["b.TTF", "a.otf", "c.txt", "d"] {
            std::fs::write(dir.path().join(name), &geneva).unwrap();
        }
        std::fs::create_dir(dir.path().join("sub.ttf")).unwrap();
        std::os::unix::fs::symlink(dir.path().join("a.otf"), dir.path().join("e.ttf")).unwrap();
        let names: Vec<String> = font_sources(&[dir.path().to_path_buf()])
            .into_iter()
            .map(|s| {
                Path::new(&s.name)
                    .file_name()
                    .unwrap()
                    .to_string_lossy()
                    .into_owned()
            })
            .collect();
        assert_eq!(names, ["a.otf", "b.TTF"]);
    }

    /// 決定 12：システムのフォントをマップして渡すと、日本語と英字の文字を含む SVG を描ける。総称の書体はどれも集まりにある。
    #[test]
    fn system_fonts_draw_svg_text() {
        let fonts = system_svg_fonts().unwrap();
        let set = CodecSet::pinned_with(&pinned_options());
        let svg = r##"<svg xmlns="http://www.w3.org/2000/svg" width="200" height="60"><text x="4" y="40" font-family="Hiragino Sans" font-size="32" fill="#000">永あAa</text><text x="150" y="40" font-family="sans-serif" font-size="32">Kq</text></svg>"##;
        let (v, _) =
            crate::codec::testutil::decode(&set, svg.as_bytes(), "svg").expect("文字の SVG");
        let Value::Image(img) = v else {
            panic!("画像でない")
        };
        let rgba = kura_engine::imaging::convert::to_rgba8_rows(&img.px).unwrap();
        let ink = |x0: u32, x1: u32| {
            (0..60u32)
                .flat_map(|y| (x0..x1).map(move |x| (x, y)))
                .filter(|(x, y)| rgba[((y * 200 + x) * 4 + 3) as usize] > 128)
                .count()
        };
        assert!(ink(4, 140) > 500, "日本語の文字が描かれていない");
        assert!(ink(150, 200) > 100, "総称の書体の文字が描かれていない");
        assert!(fonts.is_built());
        let r = fonts.report();
        assert!(r.faces > 300, "{r:?}");
        assert!(r.skipped * 20 < r.sources, "{r:?}");
        let g = macos_generic_families();
        for family in [g.serif, g.sans_serif, g.cursive, g.fantasy, g.monospace] {
            assert!(fonts.has_family(&family), "{family} がない");
        }
        // 同じ集まりを指す
        assert!(system_svg_fonts().unwrap().is_built());
    }

    /// プロセスの物理フットプリントと常駐のバイト数（proc_pid_rusage）。
    fn footprint() -> (u64, u64) {
        let mut info = std::mem::MaybeUninit::<libc::rusage_info_v2>::zeroed();
        // SAFETY: 自分のプロセスの番号と、書き込み先の rusage_info_v2 の領域を渡す。成功したときだけ読む。
        let rc = unsafe {
            libc::proc_pid_rusage(
                std::process::id() as i32,
                libc::RUSAGE_INFO_V2,
                info.as_mut_ptr().cast(),
            )
        };
        assert_eq!(rc, 0);
        // SAFETY: 成功したので書き込まれている。
        let info = unsafe { info.assume_init() };
        (info.ri_phys_footprint, info.ri_resident_size)
    }

    /// メモリの増え方を測る（`cargo test -p kura-mac --release fonts::tests::measure -- --ignored --nocapture`）。
    /// マップする経路とヒープに読む経路を、同じプロセスで順に測る（マップする経路を先に）。
    #[test]
    #[ignore]
    fn measure_font_memory() {
        let mib = |b: u64| b as f64 / (1024.0 * 1024.0);
        let svg = r##"<svg xmlns="http://www.w3.org/2000/svg" width="400" height="80"><text x="4" y="50" font-family="Hiragino Sans" font-size="40">永あAa</text><text x="200" y="50" font-family="serif" font-size="40">Kq</text></svg>"##;
        for heap in [false, true] {
            let before = footprint();
            let t = std::time::Instant::now();
            let sources = if heap {
                system_dirs()
                    .iter()
                    .filter_map(|d| std::fs::read_dir(d).ok())
                    .flat_map(|e| e.filter_map(Result::ok))
                    .filter(|e| e.file_type().is_ok_and(|t| t.is_file()))
                    .filter(|e| {
                        e.path()
                            .extension()
                            .and_then(|x| x.to_str())
                            .is_some_and(|x| FONT_EXTS.contains(&x.to_ascii_lowercase().as_str()))
                    })
                    .map(|e| FontSource {
                        name: e.path().to_string_lossy().into_owned(),
                        data: std::sync::Arc::new(std::fs::read(e.path()).unwrap()),
                    })
                    .collect()
            } else {
                font_sources(&system_dirs())
            };
            let fonts = SvgFonts::new(sources, macos_generic_families());
            let built = (footprint(), t.elapsed());
            let set = CodecSet::pinned_with(&PinnedOptions {
                svg_fonts: Some(fonts.clone()),
            });
            crate::codec::testutil::decode(&set, svg.as_bytes(), "svg").unwrap();
            let drawn = footprint();
            let r = fonts.report();
            eprintln!(
                "{}: 書体 {}・コンテナ {}（{:.0} MiB）・作る {:?}／フットプリント +{:.1} MiB（作った後）+{:.1} MiB（描いた後）・常駐 +{:.1} MiB（描いた後）",
                if heap {
                    "ヒープに読む"
                } else {
                    "マップする"
                },
                r.faces,
                r.sources,
                mib(r.bytes),
                built.1,
                mib(built.0.0.saturating_sub(before.0)),
                mib(drawn.0.saturating_sub(before.0)),
                mib(drawn.1.saturating_sub(before.1)),
            );
            drop(set);
            drop(fonts);
        }
    }

    /// M25 段 4 (E89)：CoreText システムフォント列挙の決定性・属性・非対応判定（Apple Color Emoji.ttc 等）を検証する。
    #[test]
    fn list_system_fonts_is_deterministic_and_classifies_support() {
        let t0 = std::time::Instant::now();
        let first = list_system_fonts();
        let elapsed = t0.elapsed();
        let second = list_system_fonts();

        assert!(
            first.len() >= 100,
            "macOS システムフォントが 100 件以上列挙されるはず: got {}",
            first.len()
        );
        assert_eq!(first, second, "同一環境での 2 回呼び出しは完全一致");
        assert!(
            first
                .iter()
                .any(|e| e.supported && !e.family.is_empty() && !e.path.is_empty()),
            "対応済みシステムフォントが 1 件以上あるはず"
        );
        // 決定的なソート順を維持
        for pair in first.windows(2) {
            let key = |e: &SystemFontEntry| {
                (
                    e.family.to_ascii_lowercase(),
                    e.family.clone(),
                    e.style.to_ascii_lowercase(),
                    e.style.clone(),
                    e.postscript_name.clone(),
                    e.path.clone(),
                    e.face_index,
                )
            };
            assert!(
                key(&pair[0]) <= key(&pair[1]),
                "ソート順違反: {:?} > {:?}",
                pair[0],
                pair[1]
            );
        }
        // 非対応の項目には必ず日本語理由が付き、対応済み項目は理由 None
        for entry in &first {
            assert!(!entry.family.starts_with('.'));
            if entry.supported {
                assert!(entry.unsupported_reason.is_none(), "{entry:?}");
                assert!(
                    matches!(entry.format.as_str(), "ttf" | "otf" | "ttc" | "woff"),
                    "対応済み形式の整合: {entry:?}"
                );
            } else {
                assert!(
                    entry
                        .unsupported_reason
                        .as_deref()
                        .is_some_and(|s| !s.is_empty()),
                    "非対応理由が欠落: {entry:?}"
                );
            }
        }
        // Apple Color Emoji.ttc がシステムにあれば必ず supported == false（128 MiB 超過またはビットマップ専用）
        if let Some(emoji) = first
            .iter()
            .find(|e| e.path.ends_with("Apple Color Emoji.ttc"))
        {
            assert!(
                !emoji.supported,
                "Apple Color Emoji は非対応のはず: {emoji:?}"
            );
            assert!(emoji.unsupported_reason.is_some());
        }
        eprintln!(
            "list_system_fonts: {} entries ({} supported) in {:?}",
            first.len(),
            first.iter().filter(|e| e.supported).count(),
            elapsed
        );
    }
}

#[cfg(test)]
mod support_tests {
    use super::*;

    /// 最小のビットマップ専用 SFNT（`head` + `maxp` + `cmap` + `sbix`、`glyf`/`CFF` なし）を合成する。
    fn make_bitmap_only_sfnt(bitmap_tag: [u8; 4]) -> Vec<u8> {
        let mut out = Vec::new();
        // SFNT header: TrueType flavor, numTables = 4
        out.extend_from_slice(&[0x00, 0x01, 0x00, 0x00]);
        out.extend_from_slice(&4u16.to_be_bytes());
        out.extend_from_slice(&64u16.to_be_bytes());
        out.extend_from_slice(&2u16.to_be_bytes());
        out.extend_from_slice(&0u16.to_be_bytes());
        let mut tags = [*b"cmap", *b"head", *b"maxp", bitmap_tag];
        tags.sort();
        let mut offset = 12u32 + 4 * 16;
        for tag in tags {
            out.extend_from_slice(&tag);
            out.extend_from_slice(&0u32.to_be_bytes());
            out.extend_from_slice(&offset.to_be_bytes());
            out.extend_from_slice(&16u32.to_be_bytes());
            offset += 16;
        }
        out.resize(offset as usize, 0);
        out
    }

    #[test]
    fn inspect_font_file_support_handles_valid_woff2_bitmap_corrupt_and_missing() {
        let dir = tempfile::tempdir().unwrap();

        // 1. WOFF2 は非対応＋日本語理由
        let woff2 = dir.path().join("sample.woff2");
        std::fs::write(&woff2, b"wOF2\x00\x01\x00\x00\x00\x00\x00\x40dummy").unwrap();
        let sup_woff2 = inspect_font_file_support(&woff2);
        assert!(!sup_woff2.supported);
        assert_eq!(sup_woff2.format, "woff2");
        assert!(
            sup_woff2
                .unsupported_reason
                .as_deref()
                .is_some_and(|s| s.contains("WOFF2"))
        );

        // 2. ビットマップ専用（sbix / CBDT）SFNT は非対応＋日本語理由
        for (name, tag) in [("emoji_sbix.ttf", *b"sbix"), ("emoji_cbdt.ttf", *b"CBDT")] {
            let p = dir.path().join(name);
            std::fs::write(&p, make_bitmap_only_sfnt(tag)).unwrap();
            let sup = inspect_font_file_support(&p);
            assert!(!sup.supported, "{name} は非対応のはず: {sup:?}");
            assert_eq!(sup.format, "ttf");
            assert!(
                sup.unsupported_reason
                    .as_deref()
                    .is_some_and(|s| !s.is_empty()),
                "{sup:?}"
            );
        }

        // 3. 破損・空・不在ファイルで絶対にパニックしない
        let corrupt = dir.path().join("broken.ttf");
        std::fs::write(&corrupt, b"\x00\x01\x00\x00\xff\xfftruncated").unwrap();
        let sup_corrupt = inspect_font_file_support(&corrupt);
        assert!(!sup_corrupt.supported);
        assert!(sup_corrupt.unsupported_reason.is_some());

        let empty = dir.path().join("empty.otf");
        std::fs::write(&empty, b"").unwrap();
        let sup_empty = inspect_font_file_support(&empty);
        assert!(!sup_empty.supported);
        assert!(sup_empty.unsupported_reason.is_some());

        let missing = dir.path().join("does-not-exist.ttf");
        let sup_missing = inspect_font_file_support(&missing);
        assert!(!sup_missing.supported);
        assert!(sup_missing.unsupported_reason.is_some());

        // 4. 正常な TTF / TTC / WOFF1（kura-engine 合成テストフォント）は対応済み
        for (name, preset, expect_fmt, expect_faces) in [
            (
                "valid.ttf",
                kura_engine::testing::font_gen::FontPreset::Standard,
                "ttf",
                1u32,
            ),
            (
                "valid.ttc",
                kura_engine::testing::font_gen::FontPreset::Ttc2Face,
                "ttc",
                2u32,
            ),
            (
                "valid.woff",
                kura_engine::testing::font_gen::FontPreset::Woff1,
                "woff",
                1u32,
            ),
        ] {
            let p = dir.path().join(name);
            std::fs::write(&p, kura_engine::testing::font_gen::preset_bytes(preset)).unwrap();
            let sup = inspect_font_file_support(&p);
            assert!(sup.supported, "{name}: {sup:?}");
            assert_eq!(sup.format, expect_fmt);
            assert_eq!(sup.faces, Some(expect_faces));
            assert!(sup.unsupported_reason.is_none());
        }
    }
}
