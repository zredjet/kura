//! glb のコンテナ・JSON の形・ノードのツリーのたどり・accessor の読み取り。

use std::collections::BTreeMap;

use serde::Deserialize;
use serde::de::{self, Deserializer, IgnoredAny, MapAccess, SeqAccess, Visitor};

use super::{ModelLimits, bad};
use crate::error::EngineError;

/// glb の先頭のマジックナンバー（"glTF"）。
const MAGIC: u32 = 0x4654_6C67;
/// JSON のチャンクの種類（"JSON"）。
const CHUNK_JSON: u32 = 0x4E4F_534A;
/// BIN のチャンクの種類（"BIN\0"）。
const CHUNK_BIN: u32 = 0x004E_4942;
/// JSON の入れ子の深さの上限（serde_json は入れ子の深さだけ再帰する。glTF のふつうの深さは 6〜8）。
pub(crate) const MAX_JSON_DEPTH: usize = 64;

/// 読んだ glb：JSON の形と BIN のチャンク、JSON を組み立てた確保の見積もり。
pub(crate) struct Glb<'a> {
    pub root: Root,
    pub bin: Option<&'a [u8]>,
    /// JSON を serde で組み立てる確保の見積もり（バイト。[`JsonCounts::heap_bytes`]）。
    pub json_heap: u64,
}

fn u32_at(b: &[u8], at: usize) -> Option<u32> {
    let s = b.get(at..at.checked_add(4)?)?;
    Some(u32::from_le_bytes([s[0], s[1], s[2], s[3]]))
}

/// glb の見出しと JSON のチャンクだけを検査し、`serde_json` を呼ぶ前に必要な確保の見積もり（`json_heap`）を返す。
pub fn estimate_glb_json_heap(bytes: &[u8], limits: &ModelLimits) -> Result<u64, EngineError> {
    let (json, _) = split_chunks(bytes, limits)?;
    let counts = check_json(
        json,
        MAX_JSON_DEPTH,
        limits.max_json_objects,
        limits.max_json_values,
    )?;
    Ok(counts.heap_bytes(json.len() as u64))
}

fn split_chunks<'a>(
    bytes: &'a [u8],
    limits: &ModelLimits,
) -> Result<(&'a [u8], Option<&'a [u8]>), EngineError> {
    if bytes.len() as u64 > limits.max_file_bytes {
        return Err(EngineError::Limit(format!(
            "glb が大きすぎます（{} バイト）",
            bytes.len()
        )));
    }
    if u32_at(bytes, 0) != Some(MAGIC) {
        return Err(bad("glb ではありません（先頭が glTF でない）"));
    }
    match u32_at(bytes, 4) {
        Some(2) => {}
        Some(v) => {
            return Err(EngineError::Unsupported(format!(
                "glb のバージョン {v} は読めません（2 だけ）"
            )));
        }
        None => return Err(bad("glb の見出しが短すぎます")),
    }
    let total = u32_at(bytes, 8).ok_or_else(|| bad("glb の見出しが短すぎます"))? as usize;
    let body = bytes
        .get(..total)
        .filter(|_| total >= 12)
        .ok_or_else(|| bad("glb の長さがファイルと合いません"))?;
    let mut at = 12usize;
    let mut json: Option<&[u8]> = None;
    let mut bin: Option<&[u8]> = None;
    let mut first = true;
    while at < body.len() {
        let len =
            u32_at(body, at).ok_or_else(|| bad("チャンクの見出しが途中で切れています"))? as usize;
        let kind =
            u32_at(body, at + 4).ok_or_else(|| bad("チャンクの見出しが途中で切れています"))?;
        let start = at + 8;
        let end = start
            .checked_add(len)
            .filter(|e| *e <= body.len())
            .ok_or_else(|| bad("チャンクの長さがファイルを超えます"))?;
        let data = &body[start..end];
        match kind {
            CHUNK_JSON if first => json = Some(data),
            CHUNK_JSON => return Err(bad("JSON のチャンクが 2 つあります")),
            CHUNK_BIN if !first && bin.is_none() => bin = Some(data),
            CHUNK_BIN if first => return Err(bad("先頭のチャンクが JSON でありません")),
            _ if first => return Err(bad("先頭のチャンクが JSON でありません")),
            // 未知の種類のチャンク・2 つめの BIN は読まない
            _ => {}
        }
        first = false;
        // チャンクは 4 バイトに揃う（揃っていないものも読めるよう、次の見出しは 4 の倍数に切り上げた位置から）。必ず 8 バイト以上進む
        at = end
            .checked_add(3)
            .map(|e| e & !3)
            .ok_or_else(|| bad("チャンクの長さがファイルを超えます"))?;
    }
    let json = json.ok_or_else(|| bad("JSON のチャンクがありません"))?;
    if json.len() as u64 > limits.max_json_bytes {
        return Err(EngineError::Limit(format!(
            "glb の JSON が大きすぎます（{} バイト）",
            json.len()
        )));
    }
    Ok((json, bin))
}

/// glb を読む（コンテナと JSON。BIN は場所だけ）。
pub(crate) fn parse<'a>(bytes: &'a [u8], limits: &ModelLimits) -> Result<Glb<'a>, EngineError> {
    let (json, bin) = split_chunks(bytes, limits)?;
    let counts = check_json(
        json,
        MAX_JSON_DEPTH,
        limits.max_json_objects,
        limits.max_json_values,
    )?;
    let root: Root =
        serde_json::from_slice(json).map_err(|e| bad(format!("JSON が読めません: {e}")))?;
    if !root.asset.version.starts_with("2.") {
        return Err(EngineError::Unsupported(format!(
            "glTF のバージョン {} は読めません（2.x だけ）",
            &*root.asset.version
        )));
    }
    if root.nodes.len() as u64 > limits.max_nodes {
        return Err(EngineError::Limit(format!(
            "ノードが多すぎます（{}）",
            root.nodes.len()
        )));
    }
    Ok(Glb {
        root,
        bin,
        json_heap: counts.heap_bytes(json.len() as u64),
    })
}

/// JSON を生のバイト列で数えたもの（[`check_json`]）。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct JsonCounts {
    /// オブジェクトの数。
    pub objects: u64,
    /// 値の数（配列の要素とオブジェクトのメンバー）。
    pub values: u64,
}

/// serde で組み立てる構造体のうち、いちばん大きいもの（配列の要素になる構造体。中の構造体は外の大きさに入る）。
const LARGEST_DEF: usize = {
    let sizes = [
        std::mem::size_of::<SceneDef>(),
        std::mem::size_of::<NodeDef>(),
        std::mem::size_of::<MeshDef>(),
        std::mem::size_of::<PrimitiveDef>(),
        std::mem::size_of::<AccessorDef>(),
        std::mem::size_of::<BufferViewDef>(),
        std::mem::size_of::<BufferDef>(),
        std::mem::size_of::<MaterialDef>(),
        std::mem::size_of::<TextureDef>(),
        std::mem::size_of::<ImageDef>(),
        std::mem::size_of::<SamplerDef>(),
        std::mem::size_of::<AnimationDef>(),
    ];
    let mut max = 0;
    let mut i = 0;
    while i < sizes.len() {
        if sizes[i] > max {
            max = sizes[i];
        }
        i += 1;
    }
    max
};

/// オブジェクト 1 つあたりの確保の上限（構造体の配列は伸ばすときに古いものと新しいもの（2 倍）が同時に生きるので 3 倍、
/// 中の短い文字列（[`Short`]）と min・max（16 個まで）の部分を足す）。
const OBJECT_HEAP: u64 = 3 * LARGEST_DEF as u64 + 1_024;
/// 値 1 つあたりの確保の上限（u32 の並び（children・シーンの nodes）は 1 つ 8 バイトまでで、伸ばすときに 3 倍。TEXCOORD の組
/// （`BTreeMap<u32, u32>`）は節の分け方で 1 つ 20 バイトほど）。名前や文字列の並びは数を抑えたコンテナに読むので、値の数で
/// 増えない。
const VALUE_HEAP: u64 = 24;

impl JsonCounts {
    /// serde で組み立てる確保の見積もり（オブジェクト × [`OBJECT_HEAP`] ＋ 値 × [`VALUE_HEAP`] ＋ JSON の長さ（逃がし文字の
    /// ある文字列を読むときの serde_json の作業領域））。
    pub fn heap_bytes(&self, json_len: u64) -> u64 {
        self.objects
            .saturating_mul(OBJECT_HEAP)
            .saturating_add(self.values.saturating_mul(VALUE_HEAP))
            .saturating_add(json_len)
    }
}

/// JSON の入れ子の深さ（オブジェクトと配列）・オブジェクトの数・値の数（配列の要素とオブジェクトのメンバー）を、生の
/// バイト列で数えて拒否する（文字列の中の括弧・区切りは数えない）。serde が組み立てる確保は、オブジェクトと値の数で抑える
/// （[`JsonCounts::heap_bytes`]。M11 の検証 S3：配列の要素と文字列に上限がなく、32 MiB の JSON で 650 MiB を確保していた）。
/// 1 バイトずつ必ず進む。
pub(crate) fn check_json(
    b: &[u8],
    max_depth: usize,
    max_objects: u64,
    max_values: u64,
) -> Result<JsonCounts, EngineError> {
    let mut counts = JsonCounts::default();
    // 開いているコンテナ：(配列か, まだ要素がないか)。深さは max_depth までなので、追加する数も抑えられる
    let mut open: Vec<(bool, bool)> = Vec::new();
    let (mut in_str, mut esc) = (false, false);
    let add_value = |counts: &mut JsonCounts| -> Result<(), EngineError> {
        counts.values += 1;
        if counts.values > max_values {
            return Err(EngineError::Limit(format!(
                "JSON の値が多すぎます（{max_values} を超える）"
            )));
        }
        Ok(())
    };
    for &c in b {
        if in_str {
            if esc {
                esc = false;
            } else if c == b'\\' {
                esc = true;
            } else if c == b'"' {
                in_str = false;
            }
            continue;
        }
        if c.is_ascii_whitespace() {
            continue;
        }
        // 配列の最初の要素の始まり（閉じ括弧のほか）
        if !matches!(c, b']' | b'}' | b',' | b':')
            && let Some((true, empty)) = open.last_mut()
            && *empty
        {
            *empty = false;
            add_value(&mut counts)?;
        }
        match c {
            b'"' => in_str = true,
            b'{' | b'[' => {
                if open.len() >= max_depth {
                    return Err(EngineError::Limit(format!(
                        "JSON の入れ子が深すぎます（{max_depth} 段を超える）"
                    )));
                }
                open.push((c == b'[', true));
                if c == b'{' {
                    counts.objects += 1;
                    if counts.objects > max_objects {
                        return Err(EngineError::Limit(format!(
                            "JSON のオブジェクトが多すぎます（{max_objects} を超える）"
                        )));
                    }
                }
            }
            b'}' | b']' => {
                open.pop();
            }
            // 配列の次の要素・オブジェクトのメンバーの値
            b',' if matches!(open.last(), Some((true, _))) => add_value(&mut counts)?,
            b':' if matches!(open.last(), Some((false, _))) => add_value(&mut counts)?,
            _ => {}
        }
    }
    Ok(counts)
}

// ---- 確保を抑えて読むコンテナ（M11 の検証 S3。読む値は前と同じ：受け付ける型・重なったキーは後ろが優先される・比べる結果） ----

/// 先頭の `N` バイトだけを持つ文字列（文字の途中では切らない）。比べる相手（"SCALAR"・"OPAQUE" など）より長い `N` にするので、
/// 切ったものが有効な値と同じになることはない。文字列でなければ読めない（`String` と同じ）。
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub(crate) struct Short<const N: usize>(String);

impl<const N: usize> std::ops::Deref for Short<N> {
    type Target = str;
    fn deref(&self) -> &str {
        &self.0
    }
}

/// `s` の先頭の `n` バイトまで（文字の途中では切らない）。
fn head(s: &str, n: usize) -> &str {
    let mut end = n.min(s.len());
    while !s.is_char_boundary(end) {
        end -= 1;
    }
    s.get(..end).unwrap_or("")
}

impl<'de, const N: usize> Deserialize<'de> for Short<N> {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        struct V<const N: usize>;
        impl<const N: usize> Visitor<'_> for V<N> {
            type Value = Short<N>;
            fn expecting(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
                f.write_str("文字列")
            }
            fn visit_str<E: de::Error>(self, v: &str) -> Result<Short<N>, E> {
                Ok(Short(head(v, N).to_string()))
            }
        }
        d.deserialize_str(V::<N>)
    }
}

/// 文字列があったというフラグだけ（内容は持たない。buffer・image の uri）。文字列でなければ読めない。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Present;

impl<'de> Deserialize<'de> for Present {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        struct V;
        impl Visitor<'_> for V {
            type Value = Present;
            fn expecting(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
                f.write_str("文字列")
            }
            fn visit_str<E: de::Error>(self, _: &str) -> Result<Present, E> {
                Ok(Present)
            }
        }
        d.deserialize_str(V)
    }
}

/// 拡張の名前の並び（`extensionsUsed`・`extensionsRequired`）。名前は先頭の [`MAX_EXTENSION_NAME`] バイトまで、数は
/// [`MAX_EXTENSIONS`] まで（超えたら読めない。有効な glb は数個）。
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub(crate) struct Names(pub Vec<String>);

/// 拡張の名前の数の上限。
pub(crate) const MAX_EXTENSIONS: usize = 64;
/// 拡張の名前の長さ（バイト）の上限。知っている名前（いちばん長いもので 40 バイトほど）より長い。
pub(crate) const MAX_EXTENSION_NAME: usize = 128;

impl<'de> Deserialize<'de> for Names {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        struct V;
        impl<'de> Visitor<'de> for V {
            type Value = Names;
            fn expecting(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
                f.write_str("拡張の名前の配列")
            }
            fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Names, A::Error> {
                let mut out = Vec::new();
                while let Some(name) = seq.next_element::<Short<MAX_EXTENSION_NAME>>()? {
                    if out.len() >= MAX_EXTENSIONS {
                        return Err(de::Error::custom(format!(
                            "拡張の名前が多すぎます（{MAX_EXTENSIONS} を超える）"
                        )));
                    }
                    out.push(name.0);
                }
                Ok(Names(out))
            }
        }
        d.deserialize_seq(V)
    }
}

/// 先頭の 16 個だけを持つ数の並び（accessor の min・max。成分は 16 個まで）。残りも数として読む（数でなければ読めない）。
fn first_floats<'de, D: Deserializer<'de>>(d: D) -> Result<Option<Vec<f64>>, D::Error> {
    struct V;
    impl<'de> Visitor<'de> for V {
        type Value = Option<Vec<f64>>;
        fn expecting(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
            f.write_str("数の配列")
        }
        fn visit_none<E: de::Error>(self) -> Result<Self::Value, E> {
            Ok(None)
        }
        fn visit_unit<E: de::Error>(self) -> Result<Self::Value, E> {
            Ok(None)
        }
        fn visit_some<D: Deserializer<'de>>(self, d: D) -> Result<Self::Value, D::Error> {
            d.deserialize_seq(self)
        }
        fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Self::Value, A::Error> {
            let mut out = Vec::new();
            while let Some(v) = seq.next_element::<f64>()? {
                if out.len() < 16 {
                    out.push(v);
                }
            }
            Ok(Some(out))
        }
    }
    d.deserialize_option(V)
}

/// オブジェクトのキーのうち、リーダーが使うもの（ほかは持たない）。
enum Key {
    Position,
    Normal,
    Color0,
    /// `TEXCOORD_<n>`（n は先頭に 0 のない 10 進。`TEXCOORD_{n}` で引くので、ほかの書き方は別のキー）。
    TexCoord(u32),
    Draco,
    Meshopt,
    Unlit,
    Other,
}

impl<'de> Deserialize<'de> for Key {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        struct V;
        impl Visitor<'_> for V {
            type Value = Key;
            fn expecting(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
                f.write_str("キー")
            }
            fn visit_str<E: de::Error>(self, v: &str) -> Result<Key, E> {
                Ok(match v {
                    "POSITION" => Key::Position,
                    "NORMAL" => Key::Normal,
                    "COLOR_0" => Key::Color0,
                    "KHR_draco_mesh_compression" => Key::Draco,
                    "EXT_meshopt_compression" => Key::Meshopt,
                    "KHR_materials_unlit" => Key::Unlit,
                    _ => match v
                        .strip_prefix("TEXCOORD_")
                        .and_then(|n| n.parse::<u32>().ok().filter(|k| k.to_string() == n))
                    {
                        Some(k) => Key::TexCoord(k),
                        None => Key::Other,
                    },
                })
            }
        }
        d.deserialize_str(V)
    }
}

/// プリミティブの属性（`attributes`）のうち、リーダーが引くもの。値はどのキーでも u32 として読む（前の `BTreeMap<String, u32>`
/// と同じく、数でない値があれば読めない）。同じキーは後ろが優先される。
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub(crate) struct Attributes {
    position: Option<u32>,
    normal: Option<u32>,
    color0: Option<u32>,
    /// n → accessor。違う n を多く並べても 1 つ O(log k) で入れる（M11 の確認 R2：`Vec` を線形に探すと 2 乗になり、値の
    /// 上限の内側で 1 回の読み取りが数分止まった）。1 つの確保は節の分け方で 20 バイトほどで、[`VALUE_HEAP`] に収まる。
    texcoords: BTreeMap<u32, u32>,
}

impl Attributes {
    /// 名前で引く（前の `BTreeMap::get` と同じ結果）。
    pub(crate) fn get(&self, name: &str) -> Option<u32> {
        match name {
            "POSITION" => self.position,
            "NORMAL" => self.normal,
            "COLOR_0" => self.color0,
            _ => {
                let n = name.strip_prefix("TEXCOORD_")?;
                let k = n.parse::<u32>().ok().filter(|k| k.to_string() == n)?;
                self.texcoords.get(&k).copied()
            }
        }
    }
}

impl<'de> Deserialize<'de> for Attributes {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        struct V;
        impl<'de> Visitor<'de> for V {
            type Value = Attributes;
            fn expecting(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
                f.write_str("属性のオブジェクト")
            }
            fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Attributes, A::Error> {
                let mut out = Attributes::default();
                while let Some(key) = map.next_key::<Key>()? {
                    let v: u32 = map.next_value()?;
                    match key {
                        Key::Position => out.position = Some(v),
                        Key::Normal => out.normal = Some(v),
                        Key::Color0 => out.color0 = Some(v),
                        Key::TexCoord(k) => {
                            out.texcoords.insert(k, v);
                        }
                        _ => {}
                    }
                }
                Ok(out)
            }
        }
        d.deserialize_map(V)
    }
}

/// `extensions` のオブジェクトのうち、リーダーが見る名前があるか（値は何でもよい。前の `BTreeMap<String, IgnoredAny>` の
/// `contains_key` と同じ結果）。
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub(crate) struct ExtKeys {
    pub draco: bool,
    pub meshopt: bool,
    pub unlit: bool,
}

impl ExtKeys {
    /// 名前があるか（リーダーが見る名前だけ）。
    pub(crate) fn contains_key(&self, name: &str) -> bool {
        match name {
            "KHR_draco_mesh_compression" => self.draco,
            "EXT_meshopt_compression" => self.meshopt,
            "KHR_materials_unlit" => self.unlit,
            _ => false,
        }
    }
}

impl<'de> Deserialize<'de> for ExtKeys {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        struct V;
        impl<'de> Visitor<'de> for V {
            type Value = ExtKeys;
            fn expecting(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
                f.write_str("拡張のオブジェクト")
            }
            fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<ExtKeys, A::Error> {
                let mut out = ExtKeys::default();
                while let Some(key) = map.next_key::<Key>()? {
                    map.next_value::<IgnoredAny>()?;
                    match key {
                        Key::Draco => out.draco = true,
                        Key::Meshopt => out.meshopt = true,
                        Key::Unlit => out.unlit = true,
                        _ => {}
                    }
                }
                Ok(out)
            }
        }
        d.deserialize_map(V)
    }
}

// ---- JSON の形（使う項目だけ。未知の項目は読み飛ばす：glTF は extras・extensions を足せる） ----

#[derive(Debug, Default, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub(crate) struct Root {
    pub asset: Asset,
    pub scene: Option<u32>,
    pub scenes: Vec<SceneDef>,
    pub nodes: Vec<NodeDef>,
    pub meshes: Vec<MeshDef>,
    pub accessors: Vec<AccessorDef>,
    pub buffer_views: Vec<BufferViewDef>,
    pub buffers: Vec<BufferDef>,
    pub materials: Vec<MaterialDef>,
    pub textures: Vec<TextureDef>,
    pub images: Vec<ImageDef>,
    pub samplers: Vec<SamplerDef>,
    pub animations: Animations,
    pub skins: Vec<IgnoredAny>,
    pub extensions_used: Names,
    pub extensions_required: Names,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
pub(crate) struct Asset {
    pub version: Short<16>,
    /// 作ったツール（先頭の 256 バイトまで）。
    pub generator: Option<Short<256>>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
pub(crate) struct SceneDef {
    pub nodes: Vec<u32>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
pub(crate) struct NodeDef {
    pub children: Vec<u32>,
    pub mesh: Option<u32>,
    pub skin: Option<u32>,
    pub matrix: Option<Box<[f64; 16]>>,
    pub translation: Option<[f64; 3]>,
    pub rotation: Option<[f64; 4]>,
    pub scale: Option<[f64; 3]>,
}

/// 表示専用フィールドを寛容に読む（型違い・null・配列・オブジェクトはエラーにせず None に落とす）。
fn opt_short_128<'de, D: Deserializer<'de>>(d: D) -> Result<Option<String>, D::Error> {
    struct V;
    impl<'de> Visitor<'de> for V {
        type Value = Option<String>;
        fn expecting(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
            f.write_str("任意の文字列")
        }
        fn visit_str<E: de::Error>(self, v: &str) -> Result<Self::Value, E> {
            Ok(Some(head(v, 128).to_string()))
        }
        fn visit_string<E: de::Error>(self, v: String) -> Result<Self::Value, E> {
            Ok(Some(head(&v, 128).to_string()))
        }
        fn visit_bool<E: de::Error>(self, _: bool) -> Result<Self::Value, E> {
            Ok(None)
        }
        fn visit_i64<E: de::Error>(self, _: i64) -> Result<Self::Value, E> {
            Ok(None)
        }
        fn visit_u64<E: de::Error>(self, _: u64) -> Result<Self::Value, E> {
            Ok(None)
        }
        fn visit_f64<E: de::Error>(self, _: f64) -> Result<Self::Value, E> {
            Ok(None)
        }
        fn visit_none<E: de::Error>(self) -> Result<Self::Value, E> {
            Ok(None)
        }
        fn visit_unit<E: de::Error>(self) -> Result<Self::Value, E> {
            Ok(None)
        }
        fn visit_some<D: Deserializer<'de>>(self, d: D) -> Result<Self::Value, D::Error> {
            d.deserialize_any(self)
        }
        fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Self::Value, A::Error> {
            while seq.next_element::<IgnoredAny>()?.is_some() {}
            Ok(None)
        }
        fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
            while map.next_entry::<IgnoredAny, IgnoredAny>()?.is_some() {}
            Ok(None)
        }
    }
    d.deserialize_any(V)
}

/// 表示専用の浮動小数を寛容に読む（型違い・非有限値は None）。
fn opt_f64<'de, D: Deserializer<'de>>(d: D) -> Result<Option<f64>, D::Error> {
    struct V;
    impl<'de> Visitor<'de> for V {
        type Value = Option<f64>;
        fn expecting(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
            f.write_str("任意の数値")
        }
        fn visit_f64<E: de::Error>(self, v: f64) -> Result<Self::Value, E> {
            Ok(v.is_finite().then_some(v))
        }
        fn visit_i64<E: de::Error>(self, v: i64) -> Result<Self::Value, E> {
            Ok(Some(v as f64))
        }
        fn visit_u64<E: de::Error>(self, v: u64) -> Result<Self::Value, E> {
            Ok(Some(v as f64))
        }
        fn visit_bool<E: de::Error>(self, _: bool) -> Result<Self::Value, E> {
            Ok(None)
        }
        fn visit_str<E: de::Error>(self, _: &str) -> Result<Self::Value, E> {
            Ok(None)
        }
        fn visit_none<E: de::Error>(self) -> Result<Self::Value, E> {
            Ok(None)
        }
        fn visit_unit<E: de::Error>(self) -> Result<Self::Value, E> {
            Ok(None)
        }
        fn visit_some<D: Deserializer<'de>>(self, d: D) -> Result<Self::Value, D::Error> {
            d.deserialize_any(self)
        }
        fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Self::Value, A::Error> {
            while seq.next_element::<IgnoredAny>()?.is_some() {}
            Ok(None)
        }
        fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
            while map.next_entry::<IgnoredAny, IgnoredAny>()?.is_some() {}
            Ok(None)
        }
    }
    d.deserialize_any(V)
}

/// 表示専用のテクスチャ参照有無を寛容に読む（オブジェクトなら true、ほかは内容をスキップして false）。
fn opt_tex_present<'de, D: Deserializer<'de>>(d: D) -> Result<bool, D::Error> {
    struct V;
    impl<'de> Visitor<'de> for V {
        type Value = bool;
        fn expecting(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
            f.write_str("任意のテクスチャ参照")
        }
        fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<bool, A::Error> {
            while map.next_entry::<IgnoredAny, IgnoredAny>()?.is_some() {}
            Ok(true)
        }
        fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<bool, A::Error> {
            while seq.next_element::<IgnoredAny>()?.is_some() {}
            Ok(false)
        }
        fn visit_bool<E: de::Error>(self, _: bool) -> Result<bool, E> {
            Ok(false)
        }
        fn visit_i64<E: de::Error>(self, _: i64) -> Result<bool, E> {
            Ok(false)
        }
        fn visit_u64<E: de::Error>(self, _: u64) -> Result<bool, E> {
            Ok(false)
        }
        fn visit_f64<E: de::Error>(self, _: f64) -> Result<bool, E> {
            Ok(false)
        }
        fn visit_str<E: de::Error>(self, _: &str) -> Result<bool, E> {
            Ok(false)
        }
        fn visit_none<E: de::Error>(self) -> Result<bool, E> {
            Ok(false)
        }
        fn visit_unit<E: de::Error>(self) -> Result<bool, E> {
            Ok(false)
        }
        fn visit_some<D: Deserializer<'de>>(self, d: D) -> Result<bool, D::Error> {
            d.deserialize_any(self)
        }
    }
    d.deserialize_any(V)
}

/// 配列要素数だけを寛容に数える（配列以外は 0）。
fn opt_seq_len<'de, D: Deserializer<'de>>(d: D) -> Result<u32, D::Error> {
    struct V;
    impl<'de> Visitor<'de> for V {
        type Value = u32;
        fn expecting(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
            f.write_str("任意の配列")
        }
        fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<u32, A::Error> {
            let mut n = 0u32;
            while seq.next_element::<IgnoredAny>()?.is_some() {
                n = n.saturating_add(1);
            }
            Ok(n)
        }
        fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<u32, A::Error> {
            while map.next_entry::<IgnoredAny, IgnoredAny>()?.is_some() {}
            Ok(0)
        }
        fn visit_bool<E: de::Error>(self, _: bool) -> Result<u32, E> {
            Ok(0)
        }
        fn visit_i64<E: de::Error>(self, _: i64) -> Result<u32, E> {
            Ok(0)
        }
        fn visit_u64<E: de::Error>(self, _: u64) -> Result<u32, E> {
            Ok(0)
        }
        fn visit_f64<E: de::Error>(self, _: f64) -> Result<u32, E> {
            Ok(0)
        }
        fn visit_str<E: de::Error>(self, _: &str) -> Result<u32, E> {
            Ok(0)
        }
        fn visit_none<E: de::Error>(self) -> Result<u32, E> {
            Ok(0)
        }
        fn visit_unit<E: de::Error>(self) -> Result<u32, E> {
            Ok(0)
        }
        fn visit_some<D: Deserializer<'de>>(self, d: D) -> Result<u32, D::Error> {
            d.deserialize_any(self)
        }
    }
    d.deserialize_any(V)
}

/// アニメーションの並び（最大 [`super::details::MAX_DETAIL_LIST`] 件だけ詳細を保持し、残りは `IgnoredAny` で
/// 件数だけ数える。S3 の確保上限を守る）。
#[derive(Debug, Default)]
pub(crate) struct Animations {
    pub count: u32,
    pub head: Vec<AnimationDef>,
}

impl<'de> Deserialize<'de> for Animations {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        struct V;
        impl<'de> Visitor<'de> for V {
            type Value = Animations;
            fn expecting(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
                f.write_str("アニメーションの配列")
            }
            fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Animations, A::Error> {
                let mut count = 0u32;
                let mut head = Vec::new();
                while count < super::details::MAX_DETAIL_LIST as u32 {
                    let Some(def) = seq.next_element::<AnimationDef>()? else {
                        return Ok(Animations { count, head });
                    };
                    head.push(def);
                    count = count.saturating_add(1);
                }
                while seq.next_element::<IgnoredAny>()?.is_some() {
                    count = count.saturating_add(1);
                }
                Ok(Animations { count, head })
            }
        }
        d.deserialize_seq(V)
    }
}

#[derive(Debug, Default)]
pub(crate) struct AnimationDef {
    pub name: Option<String>,
    pub channels: u32,
    pub samplers: u32,
}

impl<'de> Deserialize<'de> for AnimationDef {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        struct LenWrap(u32);
        impl<'de> Deserialize<'de> for LenWrap {
            fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
                opt_seq_len(d).map(LenWrap)
            }
        }
        struct NameWrap(Option<String>);
        impl<'de> Deserialize<'de> for NameWrap {
            fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
                opt_short_128(d).map(NameWrap)
            }
        }
        struct V;
        impl<'de> Visitor<'de> for V {
            type Value = AnimationDef;
            fn expecting(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
                f.write_str("任意のアニメーション定義")
            }
            fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<AnimationDef, A::Error> {
                let mut out = AnimationDef::default();
                while let Some(key) = map.next_key::<Short<16>>()? {
                    match &*key {
                        "name" => out.name = map.next_value::<NameWrap>()?.0,
                        "channels" => out.channels = map.next_value::<LenWrap>()?.0,
                        "samplers" => out.samplers = map.next_value::<LenWrap>()?.0,
                        _ => {
                            map.next_value::<IgnoredAny>()?;
                        }
                    }
                }
                Ok(out)
            }
            fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<AnimationDef, A::Error> {
                while seq.next_element::<IgnoredAny>()?.is_some() {}
                Ok(AnimationDef::default())
            }
            fn visit_bool<E: de::Error>(self, _: bool) -> Result<AnimationDef, E> {
                Ok(AnimationDef::default())
            }
            fn visit_i64<E: de::Error>(self, _: i64) -> Result<AnimationDef, E> {
                Ok(AnimationDef::default())
            }
            fn visit_u64<E: de::Error>(self, _: u64) -> Result<AnimationDef, E> {
                Ok(AnimationDef::default())
            }
            fn visit_f64<E: de::Error>(self, _: f64) -> Result<AnimationDef, E> {
                Ok(AnimationDef::default())
            }
            fn visit_str<E: de::Error>(self, _: &str) -> Result<AnimationDef, E> {
                Ok(AnimationDef::default())
            }
            fn visit_none<E: de::Error>(self) -> Result<AnimationDef, E> {
                Ok(AnimationDef::default())
            }
            fn visit_unit<E: de::Error>(self) -> Result<AnimationDef, E> {
                Ok(AnimationDef::default())
            }
            fn visit_some<D: Deserializer<'de>>(self, d: D) -> Result<AnimationDef, D::Error> {
                d.deserialize_any(self)
            }
        }
        d.deserialize_any(V)
    }
}

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
pub(crate) struct MeshDef {
    #[serde(deserialize_with = "opt_short_128")]
    pub name: Option<String>,
    pub primitives: Vec<PrimitiveDef>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
pub(crate) struct PrimitiveDef {
    pub attributes: Attributes,
    pub indices: Option<u32>,
    pub material: Option<u32>,
    pub mode: Option<u32>,
    pub extensions: ExtKeys,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub(crate) struct AccessorDef {
    pub buffer_view: Option<u32>,
    pub byte_offset: u64,
    pub component_type: u32,
    pub normalized: bool,
    pub count: u64,
    #[serde(rename = "type")]
    pub kind: Short<16>,
    #[serde(deserialize_with = "first_floats")]
    pub min: Option<Vec<f64>>,
    #[serde(deserialize_with = "first_floats")]
    pub max: Option<Vec<f64>>,
    pub sparse: Option<IgnoredAny>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub(crate) struct BufferViewDef {
    pub buffer: u32,
    pub byte_offset: u64,
    pub byte_length: u64,
    pub byte_stride: Option<u64>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub(crate) struct BufferDef {
    pub byte_length: u64,
    pub uri: Option<Present>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub(crate) struct MaterialDef {
    #[serde(deserialize_with = "opt_short_128")]
    pub name: Option<String>,
    pub pbr_metallic_roughness: Option<PbrDef>,
    #[serde(deserialize_with = "opt_tex_present")]
    pub normal_texture: bool,
    pub alpha_mode: Option<Short<16>>,
    pub alpha_cutoff: Option<f64>,
    pub double_sided: bool,
    pub emissive_factor: Option<[f64; 3]>,
    pub extensions: ExtKeys,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub(crate) struct PbrDef {
    pub base_color_factor: Option<[f64; 4]>,
    pub base_color_texture: Option<TextureInfoDef>,
    #[serde(deserialize_with = "opt_f64")]
    pub metallic_factor: Option<f64>,
    #[serde(deserialize_with = "opt_f64")]
    pub roughness_factor: Option<f64>,
    #[serde(deserialize_with = "opt_tex_present")]
    pub metallic_roughness_texture: bool,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub(crate) struct TextureInfoDef {
    pub index: u32,
    pub tex_coord: u32,
    pub extensions: TextureInfoExt,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
pub(crate) struct TextureInfoExt {
    #[serde(rename = "KHR_texture_transform")]
    pub transform: Option<TextureTransformDef>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub(crate) struct TextureTransformDef {
    pub offset: Option<[f64; 2]>,
    pub rotation: Option<f64>,
    pub scale: Option<[f64; 2]>,
    pub tex_coord: Option<u32>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
pub(crate) struct TextureDef {
    pub source: Option<u32>,
    pub sampler: Option<u32>,
    pub extensions: TextureExt,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
pub(crate) struct TextureExt {
    #[serde(rename = "EXT_texture_webp")]
    pub webp: Option<SourceRef>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
pub(crate) struct SourceRef {
    pub source: Option<u32>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub(crate) struct ImageDef {
    pub buffer_view: Option<u32>,
    pub mime_type: Option<Present>,
    pub uri: Option<Present>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub(crate) struct SamplerDef {
    pub mag_filter: Option<u32>,
    pub wrap_s: Option<u32>,
    pub wrap_t: Option<u32>,
}

// ---- 変換の行列（列優先の 4×4。glTF と同じ並び） ----

pub(crate) type Mat4 = [f64; 16];

pub(crate) const IDENTITY: Mat4 = [
    1.0, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 0.0, 1.0,
];

/// a · b（列優先）。
pub(crate) fn mul(a: &Mat4, b: &Mat4) -> Mat4 {
    let mut out = [0.0; 16];
    for c in 0..4 {
        for r in 0..4 {
            let mut s = 0.0;
            for k in 0..4 {
                s += a[k * 4 + r] * b[c * 4 + k];
            }
            out[c * 4 + r] = s;
        }
    }
    out
}

/// ノードの局所の変換（matrix か、T · R · S）。
pub(crate) fn local(node: &NodeDef) -> Mat4 {
    if let Some(m) = &node.matrix {
        return **m;
    }
    let t = node.translation.unwrap_or([0.0; 3]);
    let s = node.scale.unwrap_or([1.0; 3]);
    let [mut x, mut y, mut z, mut w] = node.rotation.unwrap_or([0.0, 0.0, 0.0, 1.0]);
    let n = (x * x + y * y + z * z + w * w).sqrt();
    if n > 0.0 && n.is_finite() {
        (x, y, z, w) = (x / n, y / n, z / n, w / n);
    } else {
        (x, y, z, w) = (0.0, 0.0, 0.0, 1.0);
    }
    // 回転の行列（列優先）に、列ごとに拡大を掛ける
    let r = [
        1.0 - 2.0 * (y * y + z * z),
        2.0 * (x * y + z * w),
        2.0 * (x * z - y * w),
        2.0 * (x * y - z * w),
        1.0 - 2.0 * (x * x + z * z),
        2.0 * (y * z + x * w),
        2.0 * (x * z + y * w),
        2.0 * (y * z - x * w),
        1.0 - 2.0 * (x * x + y * y),
    ];
    [
        r[0] * s[0],
        r[1] * s[0],
        r[2] * s[0],
        0.0,
        r[3] * s[1],
        r[4] * s[1],
        r[5] * s[1],
        0.0,
        r[6] * s[2],
        r[7] * s[2],
        r[8] * s[2],
        0.0,
        t[0],
        t[1],
        t[2],
        1.0,
    ]
}

/// 点をコピーする。
pub(crate) fn transform_point(m: &Mat4, p: [f64; 3]) -> [f64; 3] {
    [
        m[0] * p[0] + m[4] * p[1] + m[8] * p[2] + m[12],
        m[1] * p[0] + m[5] * p[1] + m[9] * p[2] + m[13],
        m[2] * p[0] + m[6] * p[1] + m[10] * p[2] + m[14],
    ]
}

/// 左上の 3×3 の行列式（負なら面の向きが裏返る）。
pub(crate) fn det3(m: &Mat4) -> f64 {
    m[0] * (m[5] * m[10] - m[9] * m[6]) - m[4] * (m[1] * m[10] - m[9] * m[2])
        + m[8] * (m[1] * m[6] - m[5] * m[2])
}

/// 法線をコピーする行列（左上の 3×3 の逆の転置。行列式に比例した余因子の行列で、向きだけを使う）。列優先の 3×3。
pub(crate) fn normal_matrix(m: &Mat4) -> [f64; 9] {
    let (a, b, c) = (m[0], m[4], m[8]);
    let (d, e, f) = (m[1], m[5], m[9]);
    let (g, h, i) = (m[2], m[6], m[10]);
    // 余因子の行列（= 逆の転置 × 行列式）。行列式の符号を掛けて、裏返る変換でも外向きを保つ
    let sign = if det3(m) < 0.0 { -1.0 } else { 1.0 };
    [
        sign * (e * i - f * h),
        sign * (c * h - b * i),
        sign * (b * f - c * e),
        sign * (f * g - d * i),
        sign * (a * i - c * g),
        sign * (c * d - a * f),
        sign * (d * h - e * g),
        sign * (b * g - a * h),
        sign * (a * e - b * d),
    ]
}

// ---- ノードのツリー ----

/// 描くノードの実体：ノードの番号と世界の変換。
pub(crate) struct Instance {
    pub node: u32,
    pub world: Mat4,
}

/// 既定のシーン（`scene`、なければ `scenes[0]`、シーンがなければどのノードの子でもないノード）のルートから、ノードのツリーを
/// 深さ優先・子の順にたどる。再帰しない。同じノードは 1 度だけ（輪・共有の子を断つ）。範囲の外の番号はスキップする。
pub(crate) fn walk(root: &Root) -> Result<Vec<Instance>, EngineError> {
    let n = root.nodes.len();
    let roots: Vec<u32> = match root
        .scene
        .and_then(|s| root.scenes.get(s as usize))
        .or_else(|| root.scenes.first())
    {
        Some(s) => s.nodes.clone(),
        None => {
            let mut child = crate::codec::try_vec(n, false)?;
            for node in &root.nodes {
                for c in &node.children {
                    if let Some(slot) = child.get_mut(*c as usize) {
                        *slot = true;
                    }
                }
            }
            (0..n as u32).filter(|i| !child[*i as usize]).collect()
        }
    };
    // 追加するときにフラグを付ける（同じノードを 2 度積まない。追加する数はノードの数まで）
    let mut queued = crate::codec::try_vec(n, false)?;
    let mut out = Vec::new();
    let mut stack: Vec<(u32, Mat4)> = Vec::new();
    for r in roots.iter().rev() {
        if let Some(slot) = queued.get_mut(*r as usize)
            && !std::mem::replace(slot, true)
        {
            stack.push((*r, IDENTITY));
        }
    }
    while let Some((i, parent)) = stack.pop() {
        let Some(node) = root.nodes.get(i as usize) else {
            continue;
        };
        let world = mul(&parent, &local(node));
        for c in node.children.iter().rev() {
            if let Some(slot) = queued.get_mut(*c as usize)
                && !std::mem::replace(slot, true)
            {
                stack.push((*c, world));
            }
        }
        out.push(Instance { node: i, world });
    }
    Ok(out)
}

// ---- accessor ----

/// accessor の要素の成分の数。
pub(crate) fn components(kind: &str) -> Option<usize> {
    Some(match kind {
        "SCALAR" => 1,
        "VEC2" => 2,
        "VEC3" => 3,
        "VEC4" => 4,
        "MAT2" => 4,
        "MAT3" => 9,
        "MAT4" => 16,
        _ => return None,
    })
}

/// 成分の型のバイト数。
fn component_size(t: u32) -> Option<usize> {
    Some(match t {
        5120 | 5121 => 1,
        5122 | 5123 => 2,
        5125 | 5126 => 4,
        _ => return None,
    })
}

/// accessor が指す BIN の範囲と、要素の間隔。
struct View<'a> {
    data: &'a [u8],
    stride: usize,
    elem: usize,
    count: usize,
}

/// accessor の場所を確認する（範囲・間隔・成分の型）。`bufferView` がなければ None（値はすべて 0）。外部・data: の
/// バッファ、疎な accessor は `Unsupported`。
fn view<'a>(
    root: &Root,
    bin: Option<&'a [u8]>,
    acc: &AccessorDef,
    comps: usize,
) -> Result<Option<View<'a>>, EngineError> {
    if acc.sparse.is_some() {
        return Err(EngineError::Unsupported(
            "疎な accessor は読めません".into(),
        ));
    }
    let csize =
        component_size(acc.component_type).ok_or_else(|| bad("accessor の成分の型が不明です"))?;
    let elem = csize * comps;
    let count = usize::try_from(acc.count).map_err(|_| bad("accessor の数が大きすぎます"))?;
    let Some(v) = acc.buffer_view else {
        return Ok(None);
    };
    let bv = root
        .buffer_views
        .get(v as usize)
        .ok_or_else(|| bad("bufferView の番号が範囲の外です"))?;
    let buffer = root
        .buffers
        .get(bv.buffer as usize)
        .ok_or_else(|| bad("buffer の番号が範囲の外です"))?;
    if bv.buffer != 0 || buffer.uri.is_some() {
        return Err(EngineError::Unsupported(
            "glb の BIN のチャンクでないバッファ（外部・data:）は読みません".into(),
        ));
    }
    let bin = bin.ok_or_else(|| bad("BIN のチャンクがありません"))?;
    let start = usize::try_from(bv.byte_offset).map_err(|_| bad("bufferView が範囲の外です"))?;
    let len = usize::try_from(bv.byte_length).map_err(|_| bad("bufferView が範囲の外です"))?;
    let data = start
        .checked_add(len)
        .and_then(|end| bin.get(start..end))
        .ok_or_else(|| bad("bufferView が BIN のチャンクを超えます"))?;
    let stride = match bv.byte_stride {
        Some(s) => usize::try_from(s).map_err(|_| bad("byteStride が不正です"))?,
        None => elem,
    };
    if stride < elem {
        return Err(bad("byteStride が要素より小さい"));
    }
    let offset = usize::try_from(acc.byte_offset).map_err(|_| bad("accessor が範囲の外です"))?;
    let data = data
        .get(offset..)
        .ok_or_else(|| bad("accessor が bufferView を超えます"))?;
    if count > 0 {
        let need = (count - 1)
            .checked_mul(stride)
            .and_then(|x| x.checked_add(elem))
            .ok_or_else(|| bad("accessor が bufferView を超えます"))?;
        if need > data.len() {
            return Err(bad("accessor が bufferView を超えます"));
        }
    }
    Ok(Some(View {
        data,
        stride,
        elem,
        count,
    }))
}

/// 1 成分を読む（正規化された整数は [0, 1]・[-1, 1] に）。
fn component(b: &[u8], t: u32, normalized: bool) -> f32 {
    match (t, b) {
        (5126, [a, b, c, d, ..]) => f32::from_le_bytes([*a, *b, *c, *d]),
        (5120, [a, ..]) => {
            let v = f32::from(*a as i8);
            if normalized {
                crate::math::max32(v / 127.0, -1.0)
            } else {
                v
            }
        }
        (5121, [a, ..]) => {
            let v = f32::from(*a);
            if normalized { v / 255.0 } else { v }
        }
        (5122, [a, b, ..]) => {
            let v = f32::from(i16::from_le_bytes([*a, *b]));
            if normalized {
                crate::math::max32(v / 32767.0, -1.0)
            } else {
                v
            }
        }
        (5123, [a, b, ..]) => {
            let v = f32::from(u16::from_le_bytes([*a, *b]));
            if normalized { v / 65535.0 } else { v }
        }
        (5125, [a, b, c, d, ..]) => u32::from_le_bytes([*a, *b, *c, *d]) as f32,
        _ => 0.0,
    }
}

/// 浮動小数の要素の列として読む（`N` 成分。accessor の成分がそれより少なければ残りは `fill`）。`max` を超える数は拒否する。
pub(crate) fn read_floats<const N: usize>(
    root: &Root,
    bin: Option<&[u8]>,
    index: u32,
    fill: [f32; N],
    max: u64,
) -> Result<Vec<[f32; N]>, EngineError> {
    let acc = root
        .accessors
        .get(index as usize)
        .ok_or_else(|| bad("accessor の番号が範囲の外です"))?;
    let comps = components(&acc.kind).ok_or_else(|| bad("accessor の型が不明です"))?;
    if comps > N || comps == 0 {
        return Err(bad("accessor の成分の数が合いません"));
    }
    if acc.count > max {
        return Err(EngineError::Limit(format!(
            "頂点が多すぎます（{}）",
            acc.count
        )));
    }
    let v = view(root, bin, acc, comps)?;
    let count = usize::try_from(acc.count).map_err(|_| bad("accessor の数が大きすぎます"))?;
    let mut out = Vec::new();
    out.try_reserve_exact(count)
        .map_err(|_| EngineError::Limit(format!("{count} 個の頂点を確保できません")))?;
    match v {
        None => out.resize(count, fill),
        Some(v) => {
            let csize = v.elem / comps;
            for i in 0..v.count {
                let at = i * v.stride;
                let e = &v.data[at..at + v.elem];
                let mut item = fill;
                for (k, slot) in item.iter_mut().enumerate().take(comps) {
                    *slot = component(&e[k * csize..], acc.component_type, acc.normalized);
                }
                out.push(item);
            }
        }
    }
    Ok(out)
}

/// 索引の列として読む（スカラーの符号なしの整数だけ）。
pub(crate) fn read_indices(
    root: &Root,
    bin: Option<&[u8]>,
    index: u32,
    max: u64,
) -> Result<Vec<u32>, EngineError> {
    let acc = root
        .accessors
        .get(index as usize)
        .ok_or_else(|| bad("accessor の番号が範囲の外です"))?;
    if &*acc.kind != "SCALAR" || !matches!(acc.component_type, 5121 | 5123 | 5125) {
        return Err(bad("索引の accessor の型が不正です"));
    }
    if acc.count > max {
        return Err(EngineError::Limit(format!(
            "索引が多すぎます（{}）",
            acc.count
        )));
    }
    let count = usize::try_from(acc.count).map_err(|_| bad("accessor の数が大きすぎます"))?;
    let mut out = Vec::new();
    out.try_reserve_exact(count)
        .map_err(|_| EngineError::Limit(format!("{count} 個の索引を確保できません")))?;
    match view(root, bin, acc, 1)? {
        None => out.resize(count, 0),
        Some(v) => {
            for i in 0..v.count {
                let at = i * v.stride;
                let e = &v.data[at..at + v.elem];
                out.push(match e {
                    [a] => u32::from(*a),
                    [a, b] => u32::from(u16::from_le_bytes([*a, *b])),
                    [a, b, c, d] => u32::from_le_bytes([*a, *b, *c, *d]),
                    _ => 0,
                });
            }
        }
    }
    Ok(out)
}

/// 画像の bufferView の内容。
pub(crate) fn view_bytes<'a>(
    root: &Root,
    bin: Option<&'a [u8]>,
    view: u32,
) -> Result<&'a [u8], EngineError> {
    let bv = root
        .buffer_views
        .get(view as usize)
        .ok_or_else(|| bad("bufferView の番号が範囲の外です"))?;
    let buffer = root
        .buffers
        .get(bv.buffer as usize)
        .ok_or_else(|| bad("buffer の番号が範囲の外です"))?;
    if bv.buffer != 0 || buffer.uri.is_some() {
        return Err(EngineError::Unsupported(
            "glb の BIN のチャンクでないバッファ（外部・data:）は読みません".into(),
        ));
    }
    let bin = bin.ok_or_else(|| bad("BIN のチャンクがありません"))?;
    let start = usize::try_from(bv.byte_offset).map_err(|_| bad("bufferView が範囲の外です"))?;
    let len = usize::try_from(bv.byte_length).map_err(|_| bad("bufferView が範囲の外です"))?;
    start
        .checked_add(len)
        .and_then(|end| bin.get(start..end))
        .ok_or_else(|| bad("bufferView が BIN のチャンクを超えます"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn json_depth_and_objects_are_counted_outside_strings() {
        let deep = "[".repeat(65) + &"]".repeat(65);
        assert!(matches!(
            check_json(deep.as_bytes(), 64, 100, 1_000),
            Err(EngineError::Limit(_))
        ));
        let ok = "[".repeat(64) + &"]".repeat(64);
        assert!(check_json(ok.as_bytes(), 64, 100, 1_000).is_ok());
        // 文字列の中の括弧・エスケープした引用符は数えない
        let s = format!(r#"{{"a":"{}\"{}"}}"#, "[".repeat(100), "{".repeat(100));
        assert!(check_json(s.as_bytes(), 64, 1, 1_000).is_ok());
        assert!(matches!(
            check_json(b"[{},{},{}]", 64, 2, 1_000),
            Err(EngineError::Limit(_))
        ));
    }

    /// 検証 S3：値の数（配列の要素とオブジェクトのメンバー）を、文字列の中の区切りを除いて数え、上限で拒否する。
    #[test]
    fn json_values_are_counted_and_limited() {
        let count = |s: &str| check_json(s.as_bytes(), 64, 1_000, 1_000).unwrap();
        assert_eq!(count("[]").values, 0);
        assert_eq!(count("{}").values, 0);
        assert_eq!(count("[ 1 ]").values, 1);
        assert_eq!(count("[1,2,3]").values, 3);
        assert_eq!(
            count(r#"{"a":1,"b":[true,null,{}]}"#),
            JsonCounts {
                objects: 2,
                values: 5
            }
        );
        assert_eq!(count(r#"["a,b:c","[{",[[]]]"#).values, 4);
        assert_eq!(count(r#"{"k\":":[1]}"#).values, 2);
        assert!(matches!(
            check_json(b"[0,0,0,0]", 64, 10, 3),
            Err(EngineError::Limit(_))
        ));
        assert!(check_json(b"[0,0,0]", 64, 10, 3).is_ok());
        // 見積もりはオブジェクトと値の数で増える
        let small = count("[1]").heap_bytes(3);
        assert!(count("[1,2,{}]").heap_bytes(8) > small + OBJECT_HEAP);
    }

    /// 検証 S3：確保を抑えたコンテナは、前の型（`String`・`BTreeMap`・`Vec`）と同じ値を結果、同じものを拒否する。
    #[test]
    fn bounded_fields_read_like_the_plain_types() {
        let root: Root = serde_json::from_str(
            r#"{"asset":{"version":"2.0","generator":"g"},"extensionsUsed":["A","A"],
               "meshes":[{"primitives":[{"attributes":{"POSITION":1,"NORMAL":2,"TEXCOORD_0":3,"TEXCOORD_10":4,
               "TEXCOORD_01":5,"_X":6,"POSITION":7},"extensions":{"KHR_draco_mesh_compression":{"a":[1]}}}]}],
               "accessors":[{"type":"VEC3","min":[1,2,3,4,5,6,7,8,9,10,11,12,13,14,15,16,17,18]}],
               "buffers":[{"uri":"x"}],"materials":[{"alphaMode":"MASK","extensions":{"KHR_materials_unlit":{}}}]}"#,
        )
        .unwrap();
        assert_eq!(&*root.asset.version, "2.0");
        assert_eq!(
            root.extensions_used.0,
            vec!["A".to_string(), "A".to_string()]
        );
        let p = &root.meshes[0].primitives[0];
        // 同じキーは後ろが優先される。TEXCOORD_n は先頭に 0 のない書き方だけ
        assert_eq!(p.attributes.get("POSITION"), Some(7));
        assert_eq!(p.attributes.get("NORMAL"), Some(2));
        assert_eq!(p.attributes.get("TEXCOORD_0"), Some(3));
        assert_eq!(p.attributes.get("TEXCOORD_10"), Some(4));
        assert_eq!(p.attributes.get("TEXCOORD_1"), None);
        assert_eq!(p.attributes.get("TEXCOORD_01"), None);
        assert_eq!(p.attributes.get("COLOR_0"), None);
        assert!(p.extensions.contains_key("KHR_draco_mesh_compression"));
        assert!(!p.extensions.contains_key("EXT_meshopt_compression"));
        assert_eq!(root.accessors[0].min.as_ref().map(Vec::len), Some(16));
        assert!(root.buffers[0].uri.is_some());
        assert_eq!(root.materials[0].alpha_mode.as_deref(), Some("MASK"));
        assert!(
            root.materials[0]
                .extensions
                .contains_key("KHR_materials_unlit")
        );
        // 長い文字列は先頭だけ（文字の途中では切らない）
        let long: Asset = serde_json::from_str(&format!(
            r#"{{"version":"2.{}","generator":"{}"}}"#,
            "0".repeat(100),
            "あ".repeat(100)
        ))
        .unwrap();
        assert!(long.version.starts_with("2.") && long.version.len() == 16);
        assert_eq!(long.generator.as_deref().map(str::len), Some(255));
        // 前の型が拒否していたもの（数でない属性・文字列でない uri・数でない min）は拒否する
        for bad in [
            r#"{"meshes":[{"primitives":[{"attributes":{"_X":"a"}}]}]}"#,
            r#"{"buffers":[{"uri":1}]}"#,
            r#"{"images":[{"mimeType":1}]}"#,
            r#"{"accessors":[{"min":[1,"a"]}]}"#,
            r#"{"asset":{"version":2}}"#,
        ] {
            assert!(serde_json::from_str::<Root>(bad).is_err(), "{bad}");
        }
        // 拡張の名前は 64 個まで
        let names = |n: usize| {
            format!(
                r#"{{"extensionsRequired":[{}]}}"#,
                vec![r#""a""#; n].join(",")
            )
        };
        assert!(serde_json::from_str::<Root>(&names(MAX_EXTENSIONS)).is_ok());
        assert!(serde_json::from_str::<Root>(&names(MAX_EXTENSIONS + 1)).is_err());
    }

    /// M11 の確認 R2：違う n の `TEXCOORD_n` を多く並べても、読む時間は数に比例する（S3 の修正でコンテナを `Vec` にして
    /// 受けるたびに線形に探したので 2 乗になり、値の上限の内側の約 140 万個で 1 回 4 分を超えていた）。同じ n は後ろが優先される。
    #[test]
    #[allow(clippy::disallowed_methods)] // 読む時間（2 乗にならないこと）を確認するだけ
    fn many_distinct_texcoords_read_in_linear_time() {
        use std::fmt::Write as _;
        let k = 300_000u32;
        let mut s = String::from(r#"{"meshes":[{"primitives":[{"attributes":{"#);
        for i in 0..k {
            if i > 0 {
                s.push(',');
            }
            write!(s, r#""TEXCOORD_{i}":{}"#, i ^ 1).unwrap();
        }
        s.push_str(r#","TEXCOORD_7":99,"TEXCOORD_007":5}}]}]}"#);
        let t = std::time::Instant::now();
        let root: Root = serde_json::from_str(&s).unwrap();
        let elapsed = t.elapsed();
        let a = &root.meshes[0].primitives[0].attributes;
        assert_eq!(a.get("TEXCOORD_0"), Some(1));
        assert_eq!(a.get("TEXCOORD_1"), Some(0));
        assert_eq!(a.get("TEXCOORD_7"), Some(99));
        assert_eq!(a.get(&format!("TEXCOORD_{}", k - 1)), Some((k - 1) ^ 1));
        assert_eq!(a.get(&format!("TEXCOORD_{k}")), None);
        assert_eq!(a.get("TEXCOORD_007"), None);
        // 線形なら debug でも 1 秒ほど。2 乗では release でも 10 秒を超える
        assert!(
            elapsed < std::time::Duration::from_secs(5),
            "{k} 個の TEXCOORD_n を読むのに {elapsed:?}"
        );
    }

    #[test]
    fn trs_and_matrix_agree() {
        let node = NodeDef {
            translation: Some([1.0, 2.0, 3.0]),
            // z の周りに 90 度（x, y, z, w）
            rotation: Some([
                0.0,
                0.0,
                std::f64::consts::FRAC_1_SQRT_2,
                std::f64::consts::FRAC_1_SQRT_2,
            ]),
            scale: Some([2.0, 2.0, 2.0]),
            ..NodeDef::default()
        };
        let m = local(&node);
        let p = transform_point(&m, [1.0, 0.0, 0.0]);
        assert!(
            (p[0] - 1.0).abs() < 1e-12 && (p[1] - 4.0).abs() < 1e-12 && (p[2] - 3.0).abs() < 1e-12
        );
        assert!(det3(&m) > 0.0);
        let mirror = NodeDef {
            scale: Some([-1.0, 1.0, 1.0]),
            ..NodeDef::default()
        };
        assert!(det3(&local(&mirror)) < 0.0);
    }
}
