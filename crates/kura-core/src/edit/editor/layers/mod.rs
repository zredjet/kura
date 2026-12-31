//! レイヤー文書構造・`ChainTarget` チェーン編集・画素描画ルーティング・結合／平坦化・レイヤーサムネイル配信
//! （M22 段 2。docs/editing.md §22.3・§17 E73、ADR-264）。
//!
//! - [`tree`]：文書（`Snapshot` / `Graph`）と `Plan` から 4 種レイヤー（画素・画像・調整・分離／通過グループ）と
//!   クリッピングチェーン（`ClippedBase` ＋ `atop` 子チェーン）および既存の線形単独操作を統一認識する [`LayerTree`]・[`ChainTarget`] モデル。
//! - [`ops`]：親メインチェーン・グループ内子チェーン・クリッピングチェーンを同一の `detach` / `attach` 規則で編集する 1 回の Undo の `Step` 群、
//!   画素レイヤーへの逆写像／`image.resize` 後下流 `paint.actions` 追記、軸平行拡大縮小、通過グループ一括移動。
//! - [`merge`]：下のレイヤーと結合／選択結合／画像を統合（平坦化）の決定的可逆 PNG（`png-kura-enc/1`）一時固定素材登録と、
//!   Undo・Redo ブランチの切り捨て・未保存クローズ・下書き破棄・保存／バージョンの復元全経路での厳密な GC（`unreferenced == 0`）。
//! - [`thumb`]：右パネル `32×24px` レイヤーサムネイル用の `edit_layer_thumb`（長辺 96px 最も粗いレベル・32 MiB 予算 LRU・lock-free・`relieve` 優先解放）。

pub(in crate::edit) mod import;
pub(super) mod merge;
pub(super) mod ops;
pub(super) mod thumb;
pub(in crate::edit) mod tree;

use kura_engine::doc::{InputId, NodeId, PortRef};
use kura_engine::geom::IPoint;
use kura_engine::ops::layer::blend::LayerBlendMode;

pub use import::{LayerImportWarning, UnfoldedLayers, unfold_initial_layers};

pub(super) use thumb::PublishedLayerThumb;
pub use thumb::{
    LAYER_THUMB_LONG_EDGE, LayerThumbInfo, LayerThumbOutcome, PUBLISHED_LAYER_THUMB_LRU,
    PUBLISHED_LAYER_THUMB_MAX_BYTES, layer_thumb,
};
pub(in crate::edit) use tree::compute_ml_input_key;

/// グループ・クリッピングの入れ子深さ上限（docs/editing.md §22.3・§22.4）。
pub const MAX_LAYER_DEPTH: u8 = 64;

/// レイヤーの種類。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum LayerKind {
    /// 空の透明下地（または結合後の固定素材）から描く画素レイヤー。
    Pixel,
    /// 固定の素材（または展開済み追加主入力）を読む画像レイヤー。
    #[default]
    Image,
    /// 調整・効果レイヤー（マスク付きダイヤモンドまたは既存線形単独操作）。
    Adjustment,
    /// 分離グループ（グループ内透明下地に閉じた合成）。
    IsolatedGroup,
    /// 通過グループ（親のチェーンへ透過的に効く `composite = "mix"` グループ）。
    PassThroughGroup,
    /// 文字レイヤー（`text.render` 起点。M25 段 4）。
    Text,
    /// 図形レイヤー（`shape.render` 起点。M25 段 4）。
    Shape,
}

/// 拡大縮小の補間方法（`Step::SetLayerTransform`・[`LayerSummary`]）。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum LayerInterpolation {
    /// 自動（ドット絵は最近傍、それ以外は Lanczos3）。
    #[default]
    Auto,
    /// 滑らか（Lanczos3）。
    Smooth,
    /// 最近傍（Nearest）。
    Nearest,
}

/// レイヤーの合成モード（`layer.blend` v2 全 20 種＋グループ専用 `PassThrough`）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LayerMode {
    Blend(LayerBlendMode),
    PassThrough,
}

/// 描画・修正の書き込み先（`Step::Paint` / `Step::PaintStream`。M23 段 4。docs/editing.md §23.6）。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum PaintTarget {
    /// 非レイヤー平坦文書（従来互換：メインチェーン末尾 `st.output` へ追記・追加）。
    #[default]
    BackboneTail,
    /// レイヤー文書の背景（`ParsedTree.root_paint_node` へ追記、初回は `true_root` 直後へ挿入し `Root.items[0].entry_ports` 全体を繋ぎ替える）。
    Background,
    /// 指定レイヤー（`LayerKind::Pixel` または `LayerKind::Image`）のブランチ末尾へ累積 `offset` 逆写像して追記・追加。
    Layer(NodeId),
}

/// 編集対象となるチェーン（親メインチェーン・グループ内子チェーン・クリッピングチェーン）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ChainTarget {
    /// 出力 0 の親メインチェーン。
    Root,
    /// 分離／通過グループ `group` の子チェーン。
    Group(NodeId),
    /// クリッピング基底 `base` にぶら下がる `atop` クリッピングチェーン。
    Clip(NodeId),
}

/// 軸平行拡大縮小の指定（`Step::SetLayerTransform`）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LayerResizeSpec {
    pub width: u32,
    pub height: u32,
    pub interpolation: LayerInterpolation,
}

/// レイヤーマスク新規追加時の初期内容（`Step::AddLayerMask`）。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum LayerMaskInit {
    /// 全白（全体を表示）。
    #[default]
    RevealAll,
    /// 全黒（全体を隠す・疎 `Tile::Zero`）。
    HideAll,
    /// 現在の画面状態選択範囲（`SelectionState`）から作成して選択を解除する。
    FromSelection,
}

/// レイヤー 1 行の要約（フロントの右パネル・移動ツール・描画ルーティング用）。
#[derive(Debug, Clone, PartialEq)]
pub struct LayerSummary {
    /// 代表ノード ID（`layer.blend` ノード ID、既存線形単独操作はそのノード ID）。
    pub id: NodeId,
    pub kind: LayerKind,
    /// 親グループまたはクリッピング基底の代表ノード ID（`Root` 直下は None）。
    pub parent: Option<NodeId>,
    /// 所属するチェーン。
    pub chain: ChainTarget,
    /// 所属するチェーンの中での 0 始まり添字（0 が背面・大きいほど前面）。
    pub index_in_chain: usize,
    /// クリッピング基底にクリップされている子レイヤーか（`composite == "atop"`）。
    pub clipped: bool,
    /// 1 つ以上のクリップ子を持つクリッピング基底か。
    pub clipped_base: bool,
    /// 入れ子深さ（`Root` 直下は `0`、値域 `0..=63`＝`0..MAX_LAYER_DEPTH`）。
    pub depth: u8,
    pub name: Option<String>,
    pub locked: bool,
    pub visible: bool,
    pub mode: LayerMode,
    pub opacity: f64,
    /// レイヤーの左上配置座標（調整・通過グループは `(0, 0)`）。
    pub offset: IPoint,
    /// ブランチ出力の等倍幅・高さ（推論済み。移動ツールのバウンディングボックス用）。
    pub width: Option<u64>,
    pub height: Option<u64>,
    /// ブランチ出力ポートの画素形式名（`rgba8`・`rgb8`・`gray8`・`indexed8` 等。M23 段 5）。
    pub format: Option<String>,
    /// 調整・効果レイヤーの内包操作ノード ID（単独操作はそのノード ID）。
    pub op_node: Option<NodeId>,
    /// 内包操作の ID 名（例 `"adjust.exposure"`）。
    pub op_name: Option<String>,
    /// レイヤーマスクブランチの末尾ノード ID（マスク付きなら Some）。
    pub mask_node: Option<NodeId>,
    /// マスク入力ポートを持つか。
    pub has_mask: bool,
    /// マスクブランチが下地画素を参照する操作（`mask.wand` / `mask.color_range`）を含むか（M27-2）。
    pub mask_reads_prev_pixels: bool,
    /// ブランチ末尾の `image.resize` ノード ID（あれば Some）。
    pub resize_node: Option<NodeId>,
    /// ブランチ末尾の `image.resize` の補間種別（あれば Some）。
    pub interpolation: Option<LayerInterpolation>,
    /// ブランチ末尾の有効・排他 `image.transform` ノード ID（あれば Some。M24 段 4）。
    pub transform_node: Option<NodeId>,
    /// ブランチ末尾の有効・排他 `image.warp` ノード ID（あれば Some。M24 段 4）。
    pub warp_node: Option<NodeId>,
    /// ブランチ末尾の有効・排他 `image.liquify` ノード ID（あれば Some。M24 段 4）。
    pub liquify_node: Option<NodeId>,
    /// `transform_node` / `warp_node` が存在するときの、そのノード入力 0 の等倍幅（非破壊再編集の 0px 基準復元用。M24 段 5）。
    pub transform_base_width: Option<u64>,
    /// `transform_node` / `warp_node` が存在するときの、そのノード入力 0 の等倍高さ（非破壊再編集の 0px 基準復元用。M24 段 5）。
    pub transform_base_height: Option<u64>,
    /// 画素・画像レイヤーブランチ末尾の `paint.actions` ノード ID（あれば Some）。
    pub paint_node: Option<NodeId>,
    /// 画像レイヤー／結合済み画素レイヤーが読む固定素材スロット ID（あれば Some）。
    pub fixed_input: Option<InputId>,
    /// 既存の M19/M21 単独線形ノード（`layer.blend` 未ラップ）なら true。
    pub standalone: bool,
    /// 文字レイヤーの `text.render` ノード ID（文字レイヤーのみ Some。M25 段 4）。
    pub text_node: Option<NodeId>,
    /// 図形レイヤーの `shape.render` ノード ID（図形レイヤーのみ Some。M25 段 4）。
    pub shape_node: Option<NodeId>,
    /// ブランチ末尾の排他 `layer.effects` ノード ID（有効・無効とも吸収。M25 段 4）。
    pub effects_node: Option<NodeId>,
    /// `effects_node` が存在し有効かつ 1 つ以上の有効効果を持つか（`fx` バッジ用。M25 段 4）。
    pub effects_enabled: bool,
    /// `effects_node` 有効時の実拡張量 `[left, top, right, bottom]`（無効・不在時は None。M25 段 4）。
    pub effects_pad: Option<[u32; 4]>,
    /// 文字レイヤーのアンカー基準原点 `[origin_x, origin_y]`（`text_layout_metrics` より。M25 段 4）。
    pub text_origin: Option<[i64; 2]>,
    /// 文字レイヤーが参照する固定フォント群 `[主フォント, 補助1..=7]` の BLAKE3 16 進ハッシュ列（M25 段 5）。
    pub text_font_hashes: Option<Vec<String>>,
    /// 図形レイヤーの切り出し原点 `[origin_x, origin_y]`（`shape_bounds` より。M25 段 4）。
    pub shape_origin: Option<[i64; 2]>,
    /// ブランチに 1 つ以上の有効な下流変形（`resize` / `transform` / `warp` / `liquify`）が付いているか（M25 段 4）。
    pub has_downstream_transform: bool,
    /// 単一 ML ルートを持つ `edit_ml_assets` 由来マスクの生成器識別子（例 `"vision.foreground/1"`・`"vision.person/1"`。対象外なら None。M26 段 3）。
    pub ml_mask_generator: Option<String>,
    /// 単一 ML ルートの由来 `input_key` と現入力が食い違っているか（`ml_mask_generator` が None なら常に false。M26 段 3）。
    pub ml_mask_stale: bool,
    /// `coreml.lama/1` 修復パッチレイヤーの生成器識別子（対象外なら None。M32b-2）。
    pub ml_patch_generator: Option<String>,
    /// 修復パッチの由来 `input_key`（ベース `prev` ポート）と現入力が食い違っているか（`ml_patch_generator` が None なら常に false。M32b-2）。
    pub ml_patch_stale: bool,
}

/// 文書全体のレイヤー木要約（[`super::view::ImageViewInfo::layers`]）。
#[derive(Debug, Clone, PartialEq)]
pub struct LayerTree {
    /// 親メインチェーンの真の起点ポート（通常 `Input(0)`、展開済み PSD は `image.blank`、平坦化後は平坦化済み固定素材スロット等）。
    /// `root_paint_node` とは厳密分離し、レイヤー文書判定（`rootInput.from === 'node'`）を壊さない。
    pub root_input: PortRef,
    /// 真の起点ポート直後の背景 `paint.actions` ノード ID（あれば Some。M23 段 4）。
    pub root_paint_node: Option<NodeId>,
    /// 背景プリアンブル末尾の有効な `image.transform`（`canvas: keep`）ノード ID（あれば Some。M24 段 4）。
    pub root_transform_node: Option<NodeId>,
    /// 背景プリアンブル末尾の有効な `image.warp`（`canvas: keep`）ノード ID（あれば Some。M24 段 4）。
    pub root_warp_node: Option<NodeId>,
    /// 背景プリアンブル末尾の `image.liquify` ノード ID（あれば Some。M24 段 4）。
    pub root_liquify_node: Option<NodeId>,
    /// 背景（`root_input`）がアルファチャンネルを持つ形式か（不透明背景での消しゴム無効案内に使用。M23 段 4）。
    pub root_has_alpha: bool,
    /// 背景（`root_input`）の画素形式名（`rgba8`・`rgb8`・`gray8`・`indexed8` 等。M23 段 5）。
    pub root_format: Option<String>,
    /// 出力 0 の等倍キャンバス寸法（幅, 高さ）。
    pub canvas: (u64, u64),
    /// すべてのレイヤー要約（背面→前面、親→子の決定順）。
    pub layers: Vec<LayerSummary>,
}
