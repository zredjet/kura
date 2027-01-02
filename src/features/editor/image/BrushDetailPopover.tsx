import { useCallback, useEffect, useId, useLayoutEffect, useRef, useState } from 'react';
import { createPortal } from 'react-dom';

import { ChevronDownIcon } from '../../../components/icons/ChevronDownIcon';
import { CloseIcon } from '../../../components/icons/CloseIcon';
import { Segmented } from '../../../components/Segmented/Segmented';
import { Switch } from '../../../components/Switch/Switch';
import { editor } from '../../../i18n/ja/editor';
import { formatCount } from '../../../lib/format';
import { isImeKey } from '../../../lib/ime';
import { SOFT_BLEND_MODES, type SoftBlendMode } from '../../../lib/paint';
import editorStyles from '../Editor.module.css';
import styles from './ToolCapsule.module.css';
import { NumberInput } from '../ParamFields';
import { setCloneAlignedOption, useImageStore } from './imageStore';
import {
  type EditorTool,
  SOFT_FLOW_MAX,
  SOFT_FLOW_MIN,
  SOFT_HARDNESS_MAX,
  SOFT_HARDNESS_MIN,
  SOFT_SPACING_MAX,
  SOFT_SPACING_MIN,
  SOFT_STABILIZER_MAX,
  SOFT_STABILIZER_MIN,
  useToolStore,
} from './toolStore';

const t = editor;

const EDGE_GAP = 8;
const POPOVER_GAP = 8;
const DETAIL_POP_W = 296;

function clampAboveAnchor(anchor: DOMRect, w: number, h: number): { left: number; top: number } {
  const vw = typeof window !== 'undefined' ? window.innerWidth : 1280;
  const vh = typeof window !== 'undefined' ? window.innerHeight : 800;
  const left = Math.max(
    EDGE_GAP,
    Math.min(anchor.left + anchor.width / 2 - w / 2, vw - w - EDGE_GAP),
  );
  const above = anchor.top - h - POPOVER_GAP;
  const top = above >= EDGE_GAP ? above : Math.min(vh - h - EDGE_GAP, anchor.bottom + POPOVER_GAP);
  return { left, top: Math.max(EDGE_GAP, top) };
}

function DetailSliderRow({
  label,
  unit,
  value,
  min,
  max,
  onChange,
}: {
  label: string;
  unit: string;
  value: number;
  min: number;
  max: number;
  onChange: (v: number) => void;
}) {
  const id = useId();
  return (
    <div className={editorStyles.paramRow}>
      <label htmlFor={id} className={editorStyles.paramLabel}>
        {label}
      </label>
      <div className={editorStyles.paramControls}>
        <input
          type="range"
          className={editorStyles.paramSlider}
          aria-label={label}
          min={min}
          max={max}
          step={1}
          value={value}
          onChange={(e) => {
            const v = Number(e.target.value);
            if (Number.isFinite(v)) onChange(v);
          }}
        />
        <NumberInput
          id={id}
          className={`${editorStyles.number} ${editorStyles.numberCompact}`}
          value={value}
          min={min}
          max={max}
          onValue={onChange}
          onSeal={() => undefined}
        />
        <span className={editorStyles.paramUnit}>{unit}</span>
      </div>
    </div>
  );
}

/**
 * 下部カプセルの `［詳細 ▾］` ポップオーバー（M23 段 5。docs/design.md §3.1・ImageBrushRetouch.html 準拠）。
 *
 * - 柔らかいブラシ：形・間隔・流量・手ぶれ補正・合成モード（整数 15 種）
 * - 柔らかい消しゴム：形・硬さ・間隔・流量・手ぶれ補正（1280pt＋選択オーバーレイ同居時に主バー ≤ 490px を厳守）
 * - グラデーション：64×64 ブルーノイズディザ ON/OFF・合成モード（整数 15 種）
 * - 修正・スタンプ系：形・（帯域系は硬さ）・間隔・手ぶれ補正・（コピースタンプは位置合わせ＆合成モード）
 */
export function BrushDetailPopover({
  tool,
  pixelMode = false,
}: {
  tool: EditorTool;
  /** ドット消しゴム時に形・ピクセルパーフェクトを詳細ポップオーバーへ収める（M23 段 5 M5a）。 */
  pixelMode?: boolean;
}) {
  const [open, setOpen] = useState(false);
  const [pos, setPos] = useState<{ left: number; top: number }>({ left: 0, top: 0 });
  const btnRef = useRef<HTMLButtonElement>(null);
  const popRef = useRef<HTMLDivElement>(null);
  const blendId = useId();

  const shape = useToolStore((s) => s.shape);
  const pixelPerfect = useToolStore((s) => s.pixelPerfect);
  const softShape = useToolStore((s) => s.softShape);
  const softHardness = useToolStore((s) => s.softHardness);
  const softSpacing = useToolStore((s) => s.softSpacing);
  const softFlow = useToolStore((s) => s.softFlow);
  const softStabilizer = useToolStore((s) => s.softStabilizer);
  const softBlend = useToolStore((s) => s.softBlend);
  const gradientDither = useToolStore((s) => s.gradientDither);
  const gradientBlend = useToolStore((s) => s.gradientBlend);
  const cloneAligned = useToolStore((s) => s.cloneAligned);
  const cloneBlend = useToolStore((s) => s.cloneBlend);
  const cloneSource = useImageStore((s) => s.cloneSource);
  const healSource = useImageStore((s) => s.healSource);
  const tools = useToolStore.getState();

  const isGradient = tool === 'gradient';
  const isPixelEraser = tool === 'eraser' && pixelMode;
  const needHardness =
    (tool === 'eraser' && !pixelMode) || tool === 'dodge' || tool === 'burn' || tool === 'sponge';
  const needFlow = tool === 'softBrush' || (tool === 'eraser' && !pixelMode);
  const needBlend = tool === 'softBrush' || tool === 'cloneStamp' || tool === 'gradient';
  const estH = isGradient || isPixelEraser ? 148 : 272;

  const closePopover = useCallback((restoreFocus: boolean) => {
    setOpen(false);
    if (restoreFocus) btnRef.current?.focus();
  }, []);

  useLayoutEffect(() => {
    if (!open || !btnRef.current) return;
    setPos(clampAboveAnchor(btnRef.current.getBoundingClientRect(), DETAIL_POP_W, estH));
  }, [open, estH]);

  useEffect(() => {
    if (!open) return;
    const onPointerDown = (e: PointerEvent) => {
      const target = e.target as Node | null;
      if (!target) return;
      if (popRef.current?.contains(target) || btnRef.current?.contains(target)) return;
      closePopover(false);
    };
    const onKeyDown = (e: KeyboardEvent) => {
      if (e.defaultPrevented || isImeKey(e)) return;
      if (e.key === 'Escape') {
        e.preventDefault();
        e.stopPropagation();
        closePopover(true);
      }
    };
    const onResize = () => {
      if (btnRef.current) {
        setPos(clampAboveAnchor(btnRef.current.getBoundingClientRect(), DETAIL_POP_W, estH));
      }
    };
    document.addEventListener('pointerdown', onPointerDown, true);
    window.addEventListener('keydown', onKeyDown);
    window.addEventListener('resize', onResize);
    return () => {
      document.removeEventListener('pointerdown', onPointerDown, true);
      window.removeEventListener('keydown', onKeyDown);
      window.removeEventListener('resize', onResize);
    };
  }, [open, estH, closePopover]);

  const title = t.brush.detailTitle(t.toolNames[tool]);
  const blendValue: SoftBlendMode =
    tool === 'gradient' ? gradientBlend : tool === 'cloneStamp' ? cloneBlend : softBlend;
  const onBlendChange = (next: SoftBlendMode) => {
    if (tool === 'gradient') tools.setGradientBlend(next);
    else if (tool === 'cloneStamp') tools.setCloneBlend(next);
    else tools.setSoftBlend(next);
  };

  return (
    <>
      <button
        ref={btnRef}
        type="button"
        className={`${editorStyles.capBtn} ${editorStyles.capBtnCompact}`}
        aria-haspopup="dialog"
        aria-expanded={open}
        aria-label={title}
        title={title}
        onClick={() => setOpen((v) => !v)}
      >
        <span>{t.brush.detailButton}</span>
        <ChevronDownIcon size={12} strokeWidth={2.2} />
      </button>
      {open &&
        typeof document !== 'undefined' &&
        createPortal(
          <div
            ref={popRef}
            className={editorStyles.detailPopover}
            data-popover="true"
            role="dialog"
            aria-label={title}
            style={{ left: pos.left, top: pos.top }}
          >
            <div className={editorStyles.detailHead}>
              <h3 className={editorStyles.popTitle}>{title}</h3>
              <button
                type="button"
                className={editorStyles.iconBtnSm}
                aria-label={t.brush.closeDetail}
                onClick={() => closePopover(true)}
              >
                <CloseIcon size={13} strokeWidth={2} />
              </button>
            </div>
            {isPixelEraser ? (
              <>
                <div className={editorStyles.refineSwitchRow}>
                  <span className={editorStyles.paramLabel}>{t.shape}</span>
                  <Segmented
                    label={t.shape}
                    value={shape}
                    options={[
                      { value: 'square', label: t.square },
                      { value: 'circle', label: t.circle },
                    ]}
                    onChange={tools.setShape}
                  />
                </div>
                <label className={editorStyles.refineSwitchRow}>
                  <span>{t.pixelPerfect}</span>
                  <Switch
                    checked={pixelPerfect}
                    aria-label={t.pixelPerfect}
                    onChange={tools.setPixelPerfect}
                  />
                </label>
              </>
            ) : isGradient ? (
              <>
                <label className={editorStyles.refineSwitchRow}>
                  <span>{t.brush.gradientDitherLabel}</span>
                  <Switch
                    checked={gradientDither}
                    aria-label={t.brush.gradientDither}
                    onChange={tools.setGradientDither}
                  />
                </label>
                <div className={editorStyles.detailFieldCol}>
                  <label htmlFor={blendId} className={editorStyles.paramLabel}>
                    {t.brush.blendModeDetail}
                  </label>
                  <select
                    id={blendId}
                    className={editorStyles.blendSelect}
                    value={blendValue}
                    onChange={(e) => onBlendChange(e.target.value as SoftBlendMode)}
                  >
                    {SOFT_BLEND_MODES.map((m) => (
                      <option key={m} value={m}>
                        {t.brush.blendModes[m]}
                      </option>
                    ))}
                  </select>
                </div>
              </>
            ) : (
              <>
                {tool === 'cloneStamp' && (
                  <>
                    <label className={editorStyles.refineSwitchRow}>
                      <span>{t.brush.cloneAlignedLabel}</span>
                      <Switch
                        checked={cloneAligned}
                        aria-label={t.brush.cloneAligned}
                        onChange={setCloneAlignedOption}
                      />
                    </label>
                    <p className={styles.detailSourceStatus}>
                      {cloneSource
                        ? t.brush.sourceDetailSet(
                            formatCount(Math.round(cloneSource.point[0] / 256)),
                            formatCount(Math.round(cloneSource.point[1] / 256)),
                          )
                        : t.brush.sourceDetailUnset}
                    </p>
                  </>
                )}
                {tool === 'healBrush' && (
                  <p className={styles.detailSourceStatus}>
                    {healSource
                      ? t.brush.sourceDetailSet(
                          formatCount(Math.round(healSource.point[0] / 256)),
                          formatCount(Math.round(healSource.point[1] / 256)),
                        )
                      : t.brush.sourceDetailUnset}
                  </p>
                )}
                <div className={editorStyles.refineSwitchRow}>
                  <span className={editorStyles.paramLabel}>{t.shape}</span>
                  <Segmented
                    label={t.shape}
                    value={softShape}
                    options={[
                      { value: 'circle', label: t.circle },
                      { value: 'square', label: t.square },
                    ]}
                    onChange={tools.setSoftShape}
                  />
                </div>
                {needHardness && (
                  <DetailSliderRow
                    label={t.brush.hardness}
                    unit="%"
                    value={softHardness}
                    min={SOFT_HARDNESS_MIN}
                    max={SOFT_HARDNESS_MAX}
                    onChange={tools.setSoftHardness}
                  />
                )}
                <DetailSliderRow
                  label={t.brush.spacing}
                  unit="%"
                  value={softSpacing}
                  min={SOFT_SPACING_MIN}
                  max={SOFT_SPACING_MAX}
                  onChange={tools.setSoftSpacing}
                />
                {needFlow && (
                  <DetailSliderRow
                    label={t.brush.flow}
                    unit="%"
                    value={softFlow}
                    min={SOFT_FLOW_MIN}
                    max={SOFT_FLOW_MAX}
                    onChange={tools.setSoftFlow}
                  />
                )}
                <DetailSliderRow
                  label={t.brush.stabilizerHint}
                  unit={t.units.px ?? 'px'}
                  value={softStabilizer}
                  min={SOFT_STABILIZER_MIN}
                  max={SOFT_STABILIZER_MAX}
                  onChange={tools.setSoftStabilizer}
                />
                {needBlend && (
                  <div className={editorStyles.detailFieldCol}>
                    <label htmlFor={blendId} className={editorStyles.paramLabel}>
                      {t.brush.blendModeDetail}
                    </label>
                    <select
                      id={blendId}
                      className={editorStyles.blendSelect}
                      value={blendValue}
                      onChange={(e) => onBlendChange(e.target.value as SoftBlendMode)}
                    >
                      {SOFT_BLEND_MODES.map((m) => (
                        <option key={m} value={m}>
                          {t.brush.blendModes[m]}
                        </option>
                      ))}
                    </select>
                  </div>
                )}
              </>
            )}
          </div>,
          document.body,
        )}
    </>
  );
}
