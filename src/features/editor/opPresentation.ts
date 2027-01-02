/**
 * エディタ操作の UI 描画方式の単一宣言表（ADR-304）。
 *
 * Rust 側 `ParamSchema` に UI 都合のフラグを漏らさず、フロント側で実ランタイムの 3 階層構造
 * （1. 本体全体を専用部品に置き換える 6 操作、2. 汎用 `ParamField` 内に専用フィールド欄を差し込む併用 3 操作、
 *  3. OpsPanel 外の専用ツール面で扱う操作群、それ以外の汎用スキーマ駆動操作）を一元管理する。
 * `ImageOpBody.tsx` と `OpsPanel.tsx` の描画分岐および `opsCatalog.test.ts` の網羅不変条件は
 * すべて本モジュールを単一ソースとして参照する。
 */

/** `OpsPanel` 本体全体を専用コンポーネントへ置き換える 6 操作の識別子。 */
export type CustomBodyPanelId =
  'curves' | 'levels' | 'colorBalance' | 'channelMixer' | 'whiteBalance' | 'rotate';

/** 汎用 `ParamField` の中に専用フィールド欄を差し込む併用スロット識別子。 */
export type CustomFieldSlotId = 'eqBands' | 'bandRegions' | 'sidechain';

/** OpsPanel 外の専用ツール面で主に操作する操作の識別子。 */
export type DedicatedPaneId =
  'paint' | 'text' | 'shape' | 'layerEffects' | 'colorSpace' | 'mask' | 'layerBlend';

/** 1 操作の UI 描画方式宣言。 */
export interface OpUiPresentation {
  /** 本体全体の描画方式（汎用スキーマ駆動、または専用 6 部品のいずれか）。 */
  readonly body:
    { readonly kind: 'generic' } | { readonly kind: 'custom'; readonly panelId: CustomBodyPanelId };
  /** 汎用本体内で特定パラメータを専用欄へ差し替えるスロット定義（空配列なら差し替えなし）。 */
  readonly fieldOverrides: readonly {
    readonly paramKey: string;
    readonly slot: CustomFieldSlotId;
  }[];
  /** OpsPanel 外の専用ツール面がある場合の識別子（なければ null）。 */
  readonly dedicatedPane: DedicatedPaneId | null;
}

const GENERIC_PRESENTATION: OpUiPresentation = {
  body: { kind: 'generic' },
  fieldOverrides: [],
  dedicatedPane: null,
};

/** 本体全体を専用コンポーネントへ置き換える 6 操作の単一表（`ImageOpBody.tsx` と共有）。 */
export const CUSTOM_BODY_PANELS: Readonly<Record<string, CustomBodyPanelId>> = {
  'adjust.curves': 'curves',
  'adjust.levels': 'levels',
  'adjust.color_balance': 'colorBalance',
  'adjust.channel_mixer': 'channelMixer',
  'adjust.white_balance': 'whiteBalance',
  'image.rotate': 'rotate',
};

/** 汎用パネル内に専用フィールド欄を差し込む併用 3 操作の単一表（`OpsPanel.tsx` と共有）。 */
export const HYBRID_FIELD_OVERRIDES: Readonly<
  Record<string, readonly { readonly paramKey: string; readonly slot: CustomFieldSlotId }[]>
> = {
  'audio.eq': [{ paramKey: 'bands', slot: 'eqBands' }],
  'audio.band_edit': [{ paramKey: 'regions', slot: 'bandRegions' }],
  'audio.compress': [{ paramKey: 'sidechain', slot: 'sidechain' }],
};

/** 専用ツール面（ペイント・文字・図形・レイヤー効果・色空間・マスク・ブレンド）で主に扱う操作の単一表。 */
export const DEDICATED_PANE_OPS: Readonly<Record<string, DedicatedPaneId>> = {
  'paint.actions': 'paint',
  'text.render': 'text',
  'shape.render': 'shape',
  'layer.effects': 'layerEffects',
  'color.convert': 'colorSpace',
  'layer.blend': 'layerBlend',
  'mask.shape': 'mask',
  'mask.paint': 'mask',
  'mask.combine': 'mask',
  'mask.refine': 'mask',
  'mask.wand': 'mask',
  'mask.color_range': 'mask',
  'mask.fill': 'mask',
  'mask.erase': 'mask',
};

/** 操作 ID に対する UI 描画方式宣言を返す（未登録の通常操作は汎用スキーマ駆動）。 */
export function opUiPresentation(opId: string): OpUiPresentation {
  const customBody = CUSTOM_BODY_PANELS[opId];
  const fieldOverrides = HYBRID_FIELD_OVERRIDES[opId] ?? [];
  const dedicatedPane = DEDICATED_PANE_OPS[opId] ?? null;
  if (!customBody && fieldOverrides.length === 0 && !dedicatedPane) {
    return GENERIC_PRESENTATION;
  }
  return {
    body: customBody ? { kind: 'custom', panelId: customBody } : { kind: 'generic' },
    fieldOverrides,
    dedicatedPane,
  };
}

/** 指定操作の本体全体が専用コンポーネントかどうか（`ImageOpBody.tsx` 用）。 */
export function hasCustomOpBody(opId: string): boolean {
  return opUiPresentation(opId).body.kind === 'custom';
}

/** 指定操作・パラメータキーに対応する専用フィールドスロットを返す（なければ null）。 */
export function customFieldSlotFor(opId: string, paramKey: string): CustomFieldSlotId | null {
  const match = opUiPresentation(opId).fieldOverrides.find((o) => o.paramKey === paramKey);
  return match?.slot ?? null;
}
