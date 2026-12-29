/**
 * レイヤー効果（`layer.effects` v1）引数の正規化・直列化・既定値（M25 段 6）。
 *
 * Rust `crates/kura-engine/src/ops/layer/effects.rs` の
 * `#[serde(rename_all = "camelCase", deny_unknown_fields)]` 契約および全値域境界と 1:1 一致する。
 */

import type { JsonValue } from '../../../ipc/bindings';

export type EffectStrokePosition = 'outside' | 'center' | 'inside';

export interface StrokeEffectParam {
  enabled: boolean;
  position: EffectStrokePosition;
  width: number;
  color: [number, number, number, number];
  opacity: number;
}

export interface DropShadowEffectParam {
  enabled: boolean;
  offsetX: number;
  offsetY: number;
  blur: number;
  spread: number;
  color: [number, number, number, number];
  opacity: number;
}

export interface OuterGlowEffectParam {
  enabled: boolean;
  blur: number;
  spread: number;
  color: [number, number, number, number];
  opacity: number;
}

export interface InnerGlowEffectParam {
  enabled: boolean;
  blur: number;
  choke: number;
  color: [number, number, number, number];
  opacity: number;
}

export interface LayerEffectsParams {
  stroke: StrokeEffectParam | null;
  dropShadow: DropShadowEffectParam | null;
  outerGlow: OuterGlowEffectParam | null;
  innerGlow: InnerGlowEffectParam | null;
}

export const EFFECT_STROKE_POSITIONS: readonly EffectStrokePosition[] = [
  'outside',
  'center',
  'inside',
];

export const EFFECT_STROKE_WIDTH_MIN = 1;
export const EFFECT_STROKE_WIDTH_MAX = 100;
export const EFFECT_SHADOW_OFFSET_MIN = -500;
export const EFFECT_SHADOW_OFFSET_MAX = 500;
export const EFFECT_BLUR_MIN = 0;
export const EFFECT_BLUR_MAX = 250;
export const EFFECT_SPREAD_MIN = 0;
export const EFFECT_SPREAD_MAX = 100;
export const EFFECT_OPACITY_MIN = 0;
export const EFFECT_OPACITY_MAX = 100;

export const DEFAULT_STROKE_EFFECT: StrokeEffectParam = {
  enabled: true,
  position: 'outside',
  width: 3,
  color: [255, 255, 255, 255],
  opacity: 100,
};

export const DEFAULT_DROP_SHADOW_EFFECT: DropShadowEffectParam = {
  enabled: true,
  offsetX: 0,
  offsetY: 6,
  blur: 14,
  spread: 0,
  color: [0, 0, 0, 255],
  opacity: 55,
};

export const DEFAULT_OUTER_GLOW_EFFECT: OuterGlowEffectParam = {
  enabled: true,
  blur: 16,
  spread: 2,
  color: [108, 174, 255, 255],
  opacity: 75,
};

export const DEFAULT_INNER_GLOW_EFFECT: InnerGlowEffectParam = {
  enabled: true,
  blur: 10,
  choke: 0,
  color: [255, 255, 255, 255],
  opacity: 55,
};

export const EMPTY_LAYER_EFFECTS: LayerEffectsParams = {
  stroke: null,
  dropShadow: null,
  outerGlow: null,
  innerGlow: null,
};

function clampInt(v: number, lo: number, hi: number, fallback: number): number {
  if (!Number.isFinite(v)) return fallback;
  return Math.min(hi, Math.max(lo, Math.round(v)));
}

function normalizeRgba(
  raw: unknown,
  fallback: readonly [number, number, number, number],
): [number, number, number, number] {
  if (!Array.isArray(raw) || raw.length !== 4) {
    return [fallback[0], fallback[1], fallback[2], fallback[3]];
  }
  return [
    clampInt(Number(raw[0]), 0, 255, fallback[0]),
    clampInt(Number(raw[1]), 0, 255, fallback[1]),
    clampInt(Number(raw[2]), 0, 255, fallback[2]),
    clampInt(Number(raw[3]), 0, 255, fallback[3]),
  ];
}

function normalizeStrokeEffect(raw: unknown): StrokeEffectParam | null {
  if (!raw || typeof raw !== 'object') return null;
  const r = raw as Record<string, unknown>;
  const position: EffectStrokePosition =
    r.position === 'center' || r.position === 'inside' || r.position === 'outside'
      ? r.position
      : 'outside';
  return {
    enabled: Boolean(r.enabled),
    position,
    width: clampInt(
      Number(r.width ?? DEFAULT_STROKE_EFFECT.width),
      EFFECT_STROKE_WIDTH_MIN,
      EFFECT_STROKE_WIDTH_MAX,
      DEFAULT_STROKE_EFFECT.width,
    ),
    color: normalizeRgba(r.color, DEFAULT_STROKE_EFFECT.color),
    opacity: clampInt(
      Number(r.opacity ?? DEFAULT_STROKE_EFFECT.opacity),
      EFFECT_OPACITY_MIN,
      EFFECT_OPACITY_MAX,
      DEFAULT_STROKE_EFFECT.opacity,
    ),
  };
}

function normalizeDropShadowEffect(raw: unknown): DropShadowEffectParam | null {
  if (!raw || typeof raw !== 'object') return null;
  const r = raw as Record<string, unknown>;
  return {
    enabled: Boolean(r.enabled),
    offsetX: clampInt(
      Number(r.offsetX ?? DEFAULT_DROP_SHADOW_EFFECT.offsetX),
      EFFECT_SHADOW_OFFSET_MIN,
      EFFECT_SHADOW_OFFSET_MAX,
      DEFAULT_DROP_SHADOW_EFFECT.offsetX,
    ),
    offsetY: clampInt(
      Number(r.offsetY ?? DEFAULT_DROP_SHADOW_EFFECT.offsetY),
      EFFECT_SHADOW_OFFSET_MIN,
      EFFECT_SHADOW_OFFSET_MAX,
      DEFAULT_DROP_SHADOW_EFFECT.offsetY,
    ),
    blur: clampInt(
      Number(r.blur ?? DEFAULT_DROP_SHADOW_EFFECT.blur),
      EFFECT_BLUR_MIN,
      EFFECT_BLUR_MAX,
      DEFAULT_DROP_SHADOW_EFFECT.blur,
    ),
    spread: clampInt(
      Number(r.spread ?? DEFAULT_DROP_SHADOW_EFFECT.spread),
      EFFECT_SPREAD_MIN,
      EFFECT_SPREAD_MAX,
      DEFAULT_DROP_SHADOW_EFFECT.spread,
    ),
    color: normalizeRgba(r.color, DEFAULT_DROP_SHADOW_EFFECT.color),
    opacity: clampInt(
      Number(r.opacity ?? DEFAULT_DROP_SHADOW_EFFECT.opacity),
      EFFECT_OPACITY_MIN,
      EFFECT_OPACITY_MAX,
      DEFAULT_DROP_SHADOW_EFFECT.opacity,
    ),
  };
}

function normalizeOuterGlowEffect(raw: unknown): OuterGlowEffectParam | null {
  if (!raw || typeof raw !== 'object') return null;
  const r = raw as Record<string, unknown>;
  return {
    enabled: Boolean(r.enabled),
    blur: clampInt(
      Number(r.blur ?? DEFAULT_OUTER_GLOW_EFFECT.blur),
      EFFECT_BLUR_MIN,
      EFFECT_BLUR_MAX,
      DEFAULT_OUTER_GLOW_EFFECT.blur,
    ),
    spread: clampInt(
      Number(r.spread ?? DEFAULT_OUTER_GLOW_EFFECT.spread),
      EFFECT_SPREAD_MIN,
      EFFECT_SPREAD_MAX,
      DEFAULT_OUTER_GLOW_EFFECT.spread,
    ),
    color: normalizeRgba(r.color, DEFAULT_OUTER_GLOW_EFFECT.color),
    opacity: clampInt(
      Number(r.opacity ?? DEFAULT_OUTER_GLOW_EFFECT.opacity),
      EFFECT_OPACITY_MIN,
      EFFECT_OPACITY_MAX,
      DEFAULT_OUTER_GLOW_EFFECT.opacity,
    ),
  };
}

function normalizeInnerGlowEffect(raw: unknown): InnerGlowEffectParam | null {
  if (!raw || typeof raw !== 'object') return null;
  const r = raw as Record<string, unknown>;
  return {
    enabled: Boolean(r.enabled),
    blur: clampInt(
      Number(r.blur ?? DEFAULT_INNER_GLOW_EFFECT.blur),
      EFFECT_BLUR_MIN,
      EFFECT_BLUR_MAX,
      DEFAULT_INNER_GLOW_EFFECT.blur,
    ),
    choke: clampInt(
      Number(r.choke ?? DEFAULT_INNER_GLOW_EFFECT.choke),
      EFFECT_SPREAD_MIN,
      EFFECT_SPREAD_MAX,
      DEFAULT_INNER_GLOW_EFFECT.choke,
    ),
    color: normalizeRgba(r.color, DEFAULT_INNER_GLOW_EFFECT.color),
    opacity: clampInt(
      Number(r.opacity ?? DEFAULT_INNER_GLOW_EFFECT.opacity),
      EFFECT_OPACITY_MIN,
      EFFECT_OPACITY_MAX,
      DEFAULT_INNER_GLOW_EFFECT.opacity,
    ),
  };
}

/** `doc.nodes[effectsNode].params` から正規化済み `LayerEffectsParams` を読む。 */
export function parseLayerEffectsParams(raw: unknown): LayerEffectsParams {
  if (!raw || typeof raw !== 'object') return cloneLayerEffectsParams(EMPTY_LAYER_EFFECTS);
  const r = raw as Record<string, unknown>;
  return {
    stroke: normalizeStrokeEffect(r.stroke),
    dropShadow: normalizeDropShadowEffect(r.dropShadow),
    outerGlow: normalizeOuterGlowEffect(r.outerGlow),
    innerGlow: normalizeInnerGlowEffect(r.innerGlow),
  };
}

export function cloneLayerEffectsParams(p: LayerEffectsParams): LayerEffectsParams {
  return {
    stroke: p.stroke ? { ...p.stroke, color: [...p.stroke.color] } : null,
    dropShadow: p.dropShadow ? { ...p.dropShadow, color: [...p.dropShadow.color] } : null,
    outerGlow: p.outerGlow ? { ...p.outerGlow, color: [...p.outerGlow.color] } : null,
    innerGlow: p.innerGlow ? { ...p.innerGlow, color: [...p.innerGlow.color] } : null,
  };
}

/** Rust `LayerEffectsParams`（`deny_unknown_fields`）へ厳密一致する JSON へ直列化する。 */
export function serializeLayerEffectsParams(p: LayerEffectsParams): Record<string, JsonValue> {
  const norm = parseLayerEffectsParams(p);
  return {
    stroke: norm.stroke
      ? {
          enabled: norm.stroke.enabled,
          position: norm.stroke.position,
          width: norm.stroke.width,
          color: [...norm.stroke.color],
          opacity: norm.stroke.opacity,
        }
      : null,
    dropShadow: norm.dropShadow
      ? {
          enabled: norm.dropShadow.enabled,
          offsetX: norm.dropShadow.offsetX,
          offsetY: norm.dropShadow.offsetY,
          blur: norm.dropShadow.blur,
          spread: norm.dropShadow.spread,
          color: [...norm.dropShadow.color],
          opacity: norm.dropShadow.opacity,
        }
      : null,
    outerGlow: norm.outerGlow
      ? {
          enabled: norm.outerGlow.enabled,
          blur: norm.outerGlow.blur,
          spread: norm.outerGlow.spread,
          color: [...norm.outerGlow.color],
          opacity: norm.outerGlow.opacity,
        }
      : null,
    innerGlow: norm.innerGlow
      ? {
          enabled: norm.innerGlow.enabled,
          blur: norm.innerGlow.blur,
          choke: norm.innerGlow.choke,
          color: [...norm.innerGlow.color],
          opacity: norm.innerGlow.opacity,
        }
      : null,
  };
}

export function hasActiveLayerEffects(p: LayerEffectsParams): boolean {
  return Boolean(
    (p.stroke && p.stroke.enabled && p.stroke.opacity > 0 && p.stroke.color[3] > 0) ||
    (p.dropShadow &&
      p.dropShadow.enabled &&
      p.dropShadow.opacity > 0 &&
      p.dropShadow.color[3] > 0) ||
    (p.outerGlow && p.outerGlow.enabled && p.outerGlow.opacity > 0 && p.outerGlow.color[3] > 0) ||
    (p.innerGlow && p.innerGlow.enabled && p.innerGlow.opacity > 0 && p.innerGlow.color[3] > 0),
  );
}
