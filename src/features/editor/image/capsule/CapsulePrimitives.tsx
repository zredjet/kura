import { useCallback, useId, useState } from 'react';
import { ChevronLeftIcon } from '../../../../components/icons/ChevronLeftIcon';
import { ChevronRightIcon } from '../../../../components/icons/ChevronRightIcon';
import { editor } from '../../../../i18n/ja/editor';
import { formatCount } from '../../../../lib/format';
import editorStyles from '../../Editor.module.css';
import styles from '../ToolCapsule.module.css';
import { NumberInput } from '../../ParamFields';
import { toHex } from '../color';
import { ColorPicker, Swatch } from '../ColorPicker';
import { setEditorFrame, stepEditorFrame, useImageStore } from '../imageStore';
import { useToolStore } from '../toolStore';

const t = editor;

const EDGE_GAP = 8;

const POPOVER_GAP = 8;

export function clampAboveAnchor(
  anchor: DOMRect,
  w: number,
  h: number,
): { left: number; top: number } {
  const vw = typeof window !== 'undefined' ? window.innerWidth : 1280;
  const vh = typeof window !== 'undefined' ? window.innerHeight : 800;
  const left = Math.max(EDGE_GAP, Math.min(anchor.left, vw - w - EDGE_GAP));
  const above = anchor.top - h - POPOVER_GAP;
  const top = above >= EDGE_GAP ? above : Math.min(vh - h - EDGE_GAP, anchor.bottom + POPOVER_GAP);
  return { left, top: Math.max(EDGE_GAP, top) };
}

/**
 * 大きさ・許容差・切り抜きの枠の数の欄（引数パネルと同じ数の欄：打っている間は手元の文字で、空や範囲の外の値は送らず、
 * Enter・欄を離れたときに収めて確定する）。
 */
export function NumberField({
  label,
  ariaLabel,
  title,
  value,
  min,
  max,
  step = 1,
  integer = true,
  wide = false,
  compact = false,
  unit,
  disabled = false,
  onChange,
  onSeal,
}: {
  label: string;
  /** 可視ラベルに単位を含めない場合に単位付きのアクセシブル名を明示する。 */
  ariaLabel?: string;
  title?: string;
  value: number;
  min: number;
  max: number;
  step?: number;
  integer?: boolean;
  /** 5 桁まで入る幅にする（切り抜きの座標・大きさ。16384 まで）。 */
  wide?: boolean;
  /** 移動・ブラシカプセル用の省スペース幅（1280pt 窓の 2 段共存で横溢れしない 46px 幅）。 */
  compact?: boolean;
  /** 入力欄の右に添える短い単位（例：`%`）。 */
  unit?: string;
  disabled?: boolean;
  onChange: (v: number) => void;
  onSeal?: () => void;
}) {
  const id = useId();
  const inputClass = compact
    ? `${editorStyles.number} ${editorStyles.numberCompact}`
    : wide
      ? `${editorStyles.number} ${editorStyles.numberWide}`
      : editorStyles.number;
  return (
    <span
      className={compact ? `${styles.field} ${styles.fieldCompact}` : styles.field}
      title={title}
    >
      <label htmlFor={id} className={styles.fieldLabel}>
        {label}
      </label>
      <NumberInput
        id={id}
        ariaLabel={ariaLabel}
        className={inputClass}
        value={value}
        min={min}
        max={max}
        step={step}
        integer={integer}
        disabled={disabled}
        onValue={onChange}
        onSeal={onSeal ?? (() => undefined)}
      />
      {unit && <span className={editorStyles.capUnit}>{unit}</span>}
    </span>
  );
}

/** 柔らかい筆用の省スペース色見本（最近の 8 色はピッカー内で選べるため主バーは 1 見本に収める）。 */
export function CompactColorSwatch() {
  const color = useToolStore((s) => s.color);
  const recent = useToolStore((s) => s.recent);
  const setColor = useToolStore((s) => s.setColor);
  const colorSpace = useImageStore((s) => s.view?.colorSpace ?? 'srgb');
  const [open, setOpen] = useState(false);
  const close = useCallback(() => setOpen(false), []);
  return (
    <div className={styles.pickerAnchor}>
      <Swatch
        color={color}
        colorSpace={colorSpace}
        large
        label={t.pickColor(toHex(color.rgba))}
        pressed={open}
        onClick={() => setOpen((v) => !v)}
      />
      {open && (
        <ColorPicker
          color={color}
          colorSpace={colorSpace}
          recent={recent}
          onChange={setColor}
          onClose={close}
        />
      )}
    </div>
  );
}

/** 色：今の色の見本（押すと色を選ぶ部品）と最近の 8 色。 */
export function ColorGroup() {
  const color = useToolStore((s) => s.color);
  const recent = useToolStore((s) => s.recent);
  const setColor = useToolStore((s) => s.setColor);
  const colorSpace = useImageStore((s) => s.view?.colorSpace ?? 'srgb');
  const [open, setOpen] = useState(false);
  const close = useCallback(() => setOpen(false), []);
  return (
    <div className={styles.colorGroup}>
      <div className={styles.pickerAnchor}>
        <Swatch
          color={color}
          colorSpace={colorSpace}
          large
          label={t.pickColor(toHex(color.rgba))}
          pressed={open}
          onClick={() => setOpen((v) => !v)}
        />
        {open && (
          <ColorPicker
            color={color}
            colorSpace={colorSpace}
            recent={recent}
            onChange={setColor}
            onClose={close}
          />
        )}
      </div>
      {recent.length > 0 && (
        <div className={styles.recent} role="group" aria-label={t.recent}>
          {recent.map((c) => (
            <Swatch
              key={`${c.rgba.join(',')}:${c.index ?? ''}`}
              color={c}
              colorSpace={colorSpace}
              label={t.useRecent(toHex(c.rgba))}
              onClick={() => setColor(c)}
            />
          ))}
        </div>
      )}
    </div>
  );
}

/** アニメの画像のコマ（「3 / 8」と ← →）。 */
export function FrameGroup() {
  const frame = useImageStore((s) => s.frame);
  const count = useImageStore((s) => s.view?.frames.length ?? 1);
  if (count <= 1) return null;
  return (
    <div className={styles.frames} role="group" aria-label={t.frames}>
      <button
        type="button"
        className={editorStyles.iconButton}
        aria-label={t.prevFrame}
        title={t.prevFrame}
        onClick={() => stepEditorFrame(-1)}
      >
        <ChevronLeftIcon size={14} strokeWidth={2} />
      </button>
      <span className={styles.framePosition}>
        {t.framePosition(formatCount(frame + 1), formatCount(count))}
      </span>
      <button
        type="button"
        className={editorStyles.iconButton}
        aria-label={t.nextFrame}
        title={t.nextFrame}
        onClick={() => setEditorFrame((frame + 1) % count)}
      >
        <ChevronRightIcon size={14} strokeWidth={2} />
      </button>
    </div>
  );
}
