/**
 * 波形の面を canvas に描く（M13 の段 6。design.md §3.1 の「音声エディタ」の案文、設計 §2.3）。`WaveController` が作った
 * 内容（`WaveScene`）をそのまま描くだけで、状態を持たない。
 *
 * - 上から目盛り（時刻の刻みは 11px tertiary、ループのマーカーとマーカーの刻みもここ）・全体図（最も粗いレベルで全体、見ている
 *   範囲を --fill-2 の地と 1px の --text-secondary の枠で）・チャンネルのレーン（区切りは 1px --stroke-1、左上に「L」「R」…）。
 * - 波形の線は --text-secondary（M11 と同じ）。ループは --loop-region の地と両端 1px --accent。選択は --wave-selection、
 *   切り詰めの外は --wave-outside。フェードは 1.5px --accent の曲線と、レーンの上の角の 10px の三角（--text-on-media）。
 *   カーソルは 1px --text-primary。再生位置は canvas の外の要素（描かない）。
 * - 圧縮量の重ね（M18 段 5。`scene.gr`）：各レーンの上から下へ、波形の後ろに塗り（--gr-fill）と 1.5px の --accent の線。尺は
 *   レーンの高さの `GR_HEIGHT` が `gr.scale` dB。右端に尺の半分と尺の目盛り（--stroke-3 の 30px と文字）、右上に「圧縮量」のラベル。
 *   見えている範囲の最も深い箇所に、波形の上から --accent の点（縁は --bg-media）。吹き出しは面の要素（`grMarkerAt`）。
 * - スペクトログラムの面（M17 段 8。`scene.spectro`）：レーンの内容は下の canvas が描くので、波形の線・サンプルの点を描かない。レーンの
 *   左に周波数（100・1k・10k）、右上にレーンの名前（--text-on-media）。選択は地に両端の 1px --text-primary を足す（明るい部分でも
 *   見えるように）。
 */

import { editorAudio } from '../../../i18n/ja/editor/audio';
import { bandRegionBadge, lanesForBandChannel, spectroFreqToY } from './bandEditMath';
import { spectroFreqTicks } from './spectrogramModel';
import type { WaveScene } from './waveController';
import { FADE_HANDLE_PX, fadeCurvePoints, frameToX } from './waveMath';

const t = editorAudio;
const td = t.dynamics;

/** 圧縮量の重ねの尺の深さが届く、レーンの高さの割合（画面のイメージの 0.42）。 */
export const GR_HEIGHT = 0.42;

/** フェードの曲線を描く点の数。 */
const CURVE_STEPS = 32;

/** レーンの中の波形の高さの割合（上下に少し余白）。 */
const WAVE_FILL = 0.92;

/** スペクトログラムのレーンの文字の濃さ（メディアの上。画面のイメージの 0.75）。 */
const MEDIA_TEXT_ALPHA = 0.75;

export function drawWave(canvas: HTMLCanvasElement, s: WaveScene): void {
  const ctx = canvas.getContext('2d');
  if (!ctx) return;
  const d = s.dpr;
  ctx.setTransform(1, 0, 0, 1, 0, 0);
  ctx.clearRect(0, 0, canvas.width, canvas.height);
  const ix = Math.round(s.inner.x * d);
  const iy = Math.round(s.inner.y * d);
  const iw = s.columns;
  const x = (frame: number) => ix + frameToX(frame, s.window, s.inner.w) * d;
  const lanesTop = iy + (s.layout.lanes[0]?.y ?? 0) * d;
  const lastLane = s.layout.lanes[s.layout.lanes.length - 1];
  const lanesBottom = iy + (lastLane ? lastLane.y + lastLane.h : 0) * d;
  const lanesH = lanesBottom - lanesTop;
  const rulerY = iy + s.layout.ruler.y * d;
  const rulerH = s.layout.ruler.h * d;
  const ovY = iy + s.layout.overview.y * d;
  const ovH = s.layout.overview.h * d;
  const o = s.overlay;
  const c = s.colors;
  const clampX = (v: number) => Math.min(ix + iw, Math.max(ix, v));

  ctx.save();
  ctx.beginPath();
  ctx.rect(ix, iy, iw, Math.max(0, lanesBottom - iy));
  ctx.clip();

  // ループの区間（目盛りとレーンに地、両端に 1px）
  if (o.loop) {
    const a = clampX(x(o.loop.start));
    const b = clampX(x(o.loop.end));
    if (b > a) {
      ctx.fillStyle = c.loop;
      ctx.fillRect(a, rulerY, b - a, rulerH);
      ctx.fillRect(a, lanesTop, b - a, lanesH);
    }
  }

  // 選択（スペクトログラムでは両端に 1px）
  if (o.selection && o.selection.end > o.selection.start) {
    const a = clampX(x(o.selection.start));
    const b = clampX(x(o.selection.end));
    ctx.fillStyle = c.selection;
    ctx.fillRect(a, lanesTop, Math.max(d, b - a), lanesH);
    if (s.spectro) {
      const line = Math.max(1, Math.round(d));
      ctx.fillStyle = c.cursor;
      ctx.fillRect(Math.round(a), lanesTop, line, lanesH);
      ctx.fillRect(Math.round(b) - line, lanesTop, line, lanesH);
    }
  }

  // 圧縮量の重ね（波形の後ろ）
  if (s.gr && !s.spectro) drawGr(ctx, s, ix, iy, d);

  // チャンネルのレーン：波形（スペクトログラムの面では描かない）
  ctx.fillStyle = c.wave;
  const ch = s.channels;
  for (const [i, lane] of s.layout.lanes.entries()) {
    if (s.spectro) break;
    const top = iy + lane.y * d;
    const h = lane.h * d;
    const mid = top + h / 2;
    const half = (h / 2) * WAVE_FILL;
    if (s.points && s.points[i]) {
      continue;
    }
    for (let col = 0; col < s.columns; col++) {
      if (!s.has[col]) continue;
      const at = (col * ch + i) * 2;
      const mn = s.lanes[at] ?? 0;
      const mx = s.lanes[at + 1] ?? 0;
      const y0 = Math.min(mid - mx * half, mid - d * 0.5);
      const y1 = Math.max(mid - mn * half, mid + d * 0.5);
      ctx.fillRect(ix + col, y0, 1, y1 - y0);
    }
  }

  // サンプルの点（拡大して 1 フレームが 8 装置画素を超えたとき）：点を結ぶ線と小さな四角
  if (s.points && !s.spectro) {
    ctx.strokeStyle = c.wave;
    ctx.lineWidth = Math.max(1, d);
    for (const [i, lane] of s.layout.lanes.entries()) {
      const pts = s.points[i];
      if (!pts) continue;
      const top = iy + lane.y * d;
      const h = lane.h * d;
      const mid = top + h / 2;
      const half = (h / 2) * WAVE_FILL;
      ctx.beginPath();
      for (let k = 0; k < pts.length; k++) {
        const px = x(s.pointsStart + k);
        const py = mid - (pts[k] ?? 0) * half;
        if (k === 0) ctx.moveTo(px, py);
        else ctx.lineTo(px, py);
      }
      ctx.stroke();
      const r = 1.5 * d;
      for (let k = 0; k < pts.length; k++) {
        ctx.fillRect(x(s.pointsStart + k) - r, mid - (pts[k] ?? 0) * half - r, r * 2, r * 2);
      }
    }
  }

  // 圧縮量の目盛りとラベル（波形の上。隠れないように）
  if (s.gr && !s.spectro) drawGrScale(ctx, s, ix, iy, iw, d);

  // 圧縮量の最も深い箇所のマーカー（波形の上）
  const marker = s.spectro ? null : grMarkerAt(s);
  if (marker) {
    ctx.beginPath();
    ctx.arc(marker.x * d, marker.y * d, 4 * d, 0, Math.PI * 2);
    ctx.fillStyle = c.accent;
    ctx.fill();
    ctx.strokeStyle = c.markerRing;
    ctx.lineWidth = 1.5 * d;
    ctx.stroke();
  }

  // レーンの区切りと「L」「R」
  ctx.fillStyle = c.separator;
  for (const [i, lane] of s.layout.lanes.entries()) {
    if (i > 0) ctx.fillRect(ix, Math.round(iy + lane.y * d), iw, Math.max(1, Math.round(d)));
  }
  ctx.font = scaledFont(s.metrics.font, d);
  if (s.spectro) {
    drawSpectroBandOverlays(ctx, s, ix, iy, iw, d);
    drawSpectroLabels(ctx, s, ix, iy, iw, d);
  } else {
    ctx.fillStyle = c.label;
    ctx.textBaseline = 'top';
    for (const [i, lane] of s.layout.lanes.entries()) {
      ctx.fillText(t.channelLabel(i, ch), ix + 4 * d, iy + lane.y * d + 3 * d);
    }
  }

  // 切り詰めの枠の外
  if (o.trim) {
    const a = clampX(x(o.trim.start));
    const b = clampX(x(o.trim.end));
    ctx.fillStyle = c.outside;
    if (a > ix) ctx.fillRect(ix, lanesTop, a - ix, lanesH);
    if (b < ix + iw) ctx.fillRect(b, lanesTop, ix + iw - b, lanesH);
    ctx.fillStyle = c.accent;
    ctx.fillRect(a - d, lanesTop, Math.max(1, 2 * d), lanesH);
    ctx.fillRect(b - d, lanesTop, Math.max(1, 2 * d), lanesH);
  }

  // フェードの曲線（レーンの下から上へ。等パワーは正弦）と三角のハンドル。曲線は見かけの始まり・終わりから引き、出力の
  // 範囲で切る（下流で先頭を切られたフェードは先頭のゲインが 0 にならない）。見かけの位置が分からなければ三角だけ
  if (o.fade) {
    ctx.strokeStyle = c.accent;
    ctx.lineWidth = 1.5 * d;
    const { curve } = o.fade;
    const lines = [
      fadeCurvePoints(o.fade.inStart, o.fade.inEnd, true, s.total, curve, CURVE_STEPS),
      fadeCurvePoints(o.fade.outStart, o.fade.outEnd, false, s.total, curve, CURVE_STEPS),
    ];
    for (const pts of lines) {
      if (pts.length < 2) continue;
      ctx.beginPath();
      for (const [k, p] of pts.entries()) {
        const px = x(p.frame);
        const py = lanesBottom - p.gain * lanesH;
        if (k === 0) ctx.moveTo(px, py);
        else ctx.lineTo(px, py);
      }
      ctx.stroke();
    }
    if (o.fade.handles) {
      const size = FADE_HANDLE_PX * d;
      ctx.fillStyle = c.handle;
      const xi = x(o.fade.inEnd);
      ctx.beginPath();
      ctx.moveTo(xi, lanesTop);
      ctx.lineTo(xi + size, lanesTop);
      ctx.lineTo(xi, lanesTop + size);
      ctx.closePath();
      ctx.fill();
      const xo = x(o.fade.outStart);
      ctx.beginPath();
      ctx.moveTo(xo, lanesTop);
      ctx.lineTo(xo - size, lanesTop);
      ctx.lineTo(xo, lanesTop + size);
      ctx.closePath();
      ctx.fill();
    }
  }

  // ループの両端の線（レーンと目盛りを通す）とマーカー
  if (o.loop) {
    ctx.fillStyle = c.accent;
    for (const f of [o.loop.start, o.loop.end]) {
      const px = Math.round(x(f));
      ctx.fillRect(px, rulerY, Math.max(1, Math.round(d)), lanesBottom - rulerY);
    }
    const flag = 6 * d;
    const sx = Math.round(x(o.loop.start));
    const ex = Math.round(x(o.loop.end));
    ctx.beginPath();
    ctx.moveTo(sx, rulerY);
    ctx.lineTo(sx + flag, rulerY + flag / 2);
    ctx.lineTo(sx, rulerY + flag);
    ctx.closePath();
    ctx.fill();
    ctx.beginPath();
    ctx.moveTo(ex, rulerY);
    ctx.lineTo(ex - flag, rulerY + flag / 2);
    ctx.lineTo(ex, rulerY + flag);
    ctx.closePath();
    ctx.fill();
  }

  // カーソル
  if (o.cursor !== null) {
    ctx.fillStyle = c.cursor;
    ctx.fillRect(Math.round(x(o.cursor)), lanesTop, Math.max(1, Math.round(d)), lanesH);
  }
  ctx.restore();

  // 目盛り：刻みと文字、マーカーの刻み
  ctx.fillStyle = c.label;
  ctx.font = scaledFont(s.metrics.font, d);
  ctx.textBaseline = 'middle';
  for (const tick of s.ticks) {
    const px = Math.round(ix + tick.x * d);
    if (px < ix || px > ix + iw) continue;
    ctx.fillRect(px, rulerY + rulerH - 4 * d, Math.max(1, Math.round(d)), 4 * d);
    ctx.fillText(tick.label, px + 3 * d, rulerY + rulerH / 2);
  }
  ctx.fillStyle = c.accent;
  for (const m of o.markers) {
    const px = Math.round(x(m.pos));
    if (px < ix || px > ix + iw) continue;
    ctx.fillRect(px, rulerY + rulerH - 8 * d, Math.max(1, Math.round(d)), 8 * d);
  }

  // 全体図：チャンネルをまとめた最も粗いレベルと、見ている範囲の枠
  ctx.fillStyle = c.wave;
  const ovMid = ovY + ovH / 2;
  const ovHalf = (ovH / 2) * WAVE_FILL;
  for (let col = 0; col < s.overviewColumns; col++) {
    if (!s.overviewHas[col]) continue;
    let mn = 0;
    let mx = 0;
    for (let k = 0; k < ch; k++) {
      mn = Math.min(mn, s.overview[(col * ch + k) * 2] ?? 0);
      mx = Math.max(mx, s.overview[(col * ch + k) * 2 + 1] ?? 0);
    }
    const y0 = Math.min(ovMid - mx * ovHalf, ovMid - d * 0.5);
    const y1 = Math.max(ovMid - mn * ovHalf, ovMid + d * 0.5);
    ctx.fillRect(ix + col, y0, 1, y1 - y0);
  }
  if (s.total > 0) {
    const a = ix + (s.window.start / s.total) * iw;
    const w = Math.max(2 * d, (s.window.span / s.total) * iw);
    ctx.fillStyle = c.overviewWindow;
    ctx.fillRect(a, ovY, w, ovH);
    ctx.strokeStyle = c.overviewFrame;
    ctx.lineWidth = Math.max(1, Math.round(d));
    ctx.strokeRect(a + 0.5, ovY + 0.5, w - 1, ovH - 1);
  }
}

/** レーン `lane` の圧縮量 `db`（0 以下）の y（レーンの上からの CSS px）。 */
function grY(db: number, scale: number, laneH: number): number {
  return Math.min(1, Math.max(0, -db / Math.max(1, scale))) * laneH * GR_HEIGHT;
}

/** 最も深い箇所のマーカーを出す深さ（dB。0.1 dB の表示で −0.0 にならないもの）。 */
const GR_MARK_MIN_DB = 0.05;

/**
 * 見えている範囲の最も深い箇所のマーカーの位置（canvas の中の CSS px。重ねがない・表示で 0.0 dB の深さなら null）。面の吹き出しも
 * ここに置く。
 */
export function grMarkerAt(s: WaveScene): { x: number; y: number } | null {
  const deepest = s.gr?.deepest;
  const lane = deepest ? s.layout.lanes[deepest.lane] : undefined;
  if (!s.gr || !deepest || !lane || deepest.db > -GR_MARK_MIN_DB) return null;
  return {
    x: s.inner.x + (deepest.column + 0.5) / s.dpr,
    y: s.inner.y + lane.y + grY(deepest.db, s.gr.scale, lane.h),
  };
}

/** 吹き出しとマーカーの間・面の端との間（CSS px）。 */
const GR_TIP_GAP = 8;
const GR_TIP_EDGE = 4;

/**
 * 最も深い箇所の吹き出しの左上（CSS px）：マーカー `at` の上の中央に置き、面の幅 `hostW` の中に収める。上に余地がなければマーカーの下。
 */
export function grTipAt(
  at: { x: number; y: number },
  w: number,
  h: number,
  hostW: number,
): { x: number; y: number } {
  const x = Math.max(GR_TIP_EDGE, Math.min(hostW - w - GR_TIP_EDGE, at.x - w / 2));
  const above = at.y - GR_TIP_GAP - h;
  return { x: Math.round(x), y: Math.round(above >= GR_TIP_EDGE ? above : at.y + GR_TIP_GAP) };
}

/** 圧縮量の重ね：レーンごとに上から下への塗りと線（波形の後ろ。目盛りとラベルは `drawGrScale` で波形の上に）。 */
function drawGr(
  ctx: CanvasRenderingContext2D,
  s: WaveScene,
  ix: number,
  iy: number,
  d: number,
): void {
  const gr = s.gr;
  if (!gr) return;
  const n = Math.max(1, s.channels);
  const c = s.colors;
  for (const [i, lane] of s.layout.lanes.entries()) {
    const top = iy + lane.y * d;
    const h = lane.h * d;
    const y = (db: number) => top + grY(db, gr.scale, h);
    ctx.fillStyle = c.grFill;
    for (let col = 0; col < s.columns; col++) {
      if (!gr.has[col]) continue;
      const yv = y(gr.values[col * n + i] ?? 0);
      if (yv > top) ctx.fillRect(ix + col, top, 1, yv - top);
    }
    ctx.strokeStyle = c.accent;
    ctx.lineWidth = 1.5 * d;
    ctx.beginPath();
    let open = false;
    for (let col = 0; col < s.columns; col++) {
      if (!gr.has[col]) {
        open = false;
        continue;
      }
      const yv = y(gr.values[col * n + i] ?? 0);
      if (open) ctx.lineTo(ix + col + 0.5, yv);
      else ctx.moveTo(ix + col + 0.5, yv);
      open = true;
    }
    ctx.stroke();
  }
}

/** 圧縮量の重ねの右端の目盛り（尺の半分と尺）とラベル（レーンごと）。 */
function drawGrScale(
  ctx: CanvasRenderingContext2D,
  s: WaveScene,
  ix: number,
  iy: number,
  iw: number,
  d: number,
): void {
  const gr = s.gr;
  if (!gr) return;
  const c = s.colors;
  for (const lane of s.layout.lanes) {
    const top = iy + lane.y * d;
    const h = lane.h * d;
    const y = (db: number) => top + grY(db, gr.scale, h);
    ctx.font = scaledFont(s.metrics.font, d);
    ctx.textAlign = 'right';
    for (const db of [gr.scale / 2, gr.scale]) {
      const yy = Math.round(y(-db));
      ctx.fillStyle = c.grTick;
      ctx.fillRect(ix + iw - 30 * d, yy, 30 * d, Math.max(1, Math.round(d)));
      ctx.fillStyle = c.label;
      ctx.textBaseline = 'bottom';
      ctx.fillText(td.grTick(db), ix + iw - 4 * d, yy - 2 * d);
    }
    ctx.textBaseline = 'top';
    ctx.fillText(gr.note ? td.grLabelWith(gr.note) : td.grLabel, ix + iw - 4 * d, top + 3 * d);
    ctx.textAlign = 'left';
  }
}

/** スペクトログラム上に既存の `audio.band_edit` 領域とライブ 2D 帯域選択矩形＋バッジを描く（M34a）。 */
function drawSpectroBandOverlays(
  ctx: CanvasRenderingContext2D,
  s: WaveScene,
  ix: number,
  iy: number,
  iw: number,
  d: number,
): void {
  const spectro = s.spectro;
  if (!spectro) return;
  const o = s.overlay;
  const c = s.colors;
  const xOf = (frame: number) => ix + frameToX(frame, s.window, s.inner.w) * d;
  const clampX = (v: number) => Math.min(ix + iw, Math.max(ix, v));
  const mode = o.bandChannelsMode ?? { type: 'one' as const, channel: { type: 'sum' as const } };
  const lanes = s.layout.lanes;

  // 1) 既存の `audio.band_edit` 領域（薄く＋破線枠）
  const regions = o.bandRegions ?? [];
  if (regions.length > 0) {
    ctx.save();
    ctx.fillStyle = c.bandRegionFill;
    ctx.strokeStyle = c.accent;
    ctx.lineWidth = Math.max(1, d);
    ctx.setLineDash([4 * d, 3 * d]);
    for (const r of regions) {
      const a = clampX(xOf(r.startFrame));
      const b = clampX(xOf(r.endFrame));
      if (b <= a) continue;
      const targetLanes = lanesForBandChannel(r.channel, mode, lanes.length);
      for (const li of targetLanes) {
        const lane = lanes[li];
        if (!lane) continue;
        const laneTop = iy + lane.y * d;
        const laneH = lane.h * d;
        const yTop = spectroFreqToY(r.highHz, laneTop, laneH, spectro.bands, spectro.nyquist);
        const yBot = spectroFreqToY(r.lowHz, laneTop, laneH, spectro.bands, spectro.nyquist);
        const h = Math.max(2 * d, yBot - yTop);
        ctx.fillRect(a, yTop, b - a, h);
        ctx.strokeRect(a + 0.5 * d, yTop + 0.5 * d, Math.max(0, b - a - d), Math.max(0, h - d));
      }
    }
    ctx.restore();
  }

  // 2) ライブ 2D 帯域選択矩形＋周波数・時刻バッジ（対象チャンネルの全影響レーンへ描画）
  const sel = o.bandSelection;
  if (!sel || sel.endFrame <= sel.startFrame || sel.highHz <= sel.lowHz) return;
  const a = clampX(xOf(sel.startFrame));
  const b = clampX(xOf(sel.endFrame));
  if (b <= a) return;
  const selLanes = lanesForBandChannel(sel.channel, mode, lanes.length);
  const drawLanes =
    selLanes.length > 0 ? selLanes : [Math.min(sel.lane, Math.max(0, lanes.length - 1))];

  ctx.save();
  let badgeLaneTop = iy;
  let badgeYTop = iy;
  let badgePlaced = false;
  for (const li of drawLanes) {
    const lane = lanes[li];
    if (!lane) continue;
    const laneTop = iy + lane.y * d;
    const laneH = lane.h * d;
    const yTop = spectroFreqToY(sel.highHz, laneTop, laneH, spectro.bands, spectro.nyquist);
    const yBot = spectroFreqToY(sel.lowHz, laneTop, laneH, spectro.bands, spectro.nyquist);
    const h = Math.max(2 * d, yBot - yTop);
    ctx.fillStyle = c.bandSelectionFill;
    ctx.fillRect(a, yTop, b - a, h);
    ctx.strokeStyle = c.accent;
    ctx.lineWidth = Math.max(1.5, 1.5 * d);
    ctx.strokeRect(a, yTop, b - a, h);
    if (!badgePlaced) {
      badgeLaneTop = laneTop;
      badgeYTop = yTop;
      badgePlaced = true;
    }
  }
  if (!badgePlaced) {
    ctx.restore();
    return;
  }

  const baseLabel = bandRegionBadge(sel, s.rate);
  const showAllCh = sel.allChannelsFallback || (lanes.length > 2 && sel.channel === 'all');
  const label = showAllCh
    ? `${baseLabel} · ${editorAudio.bandEdit.allChannelsIndicator}`
    : baseLabel;
  ctx.font = scaledFont(s.metrics.font, d);
  const padX = 6 * d;
  const badgeH = 18 * d;
  const textW = ctx.measureText(label).width;
  const badgeW = textW + padX * 2;
  const bx = Math.max(ix + 4 * d, Math.min(ix + iw - badgeW - 4 * d, a));
  const by =
    badgeYTop - badgeH - 4 * d >= badgeLaneTop ? badgeYTop - badgeH - 4 * d : badgeYTop + 4 * d;
  ctx.fillStyle = c.bandBadgeBg;
  ctx.fillRect(bx, by, badgeW, badgeH);
  ctx.fillStyle = c.bandBadgeText;
  ctx.textAlign = 'left';
  ctx.textBaseline = 'middle';
  ctx.fillText(label, bx + padX, by + badgeH / 2);
  ctx.restore();
}

/** スペクトログラムのレーンの左の周波数と、右上のレーンの名前（メディアの上の文字）。 */
function drawSpectroLabels(
  ctx: CanvasRenderingContext2D,
  s: WaveScene,
  ix: number,
  iy: number,
  iw: number,
  d: number,
): void {
  const spectro = s.spectro;
  if (!spectro) return;
  const ticks = spectroFreqTicks(spectro.bands, spectro.nyquist);
  ctx.save();
  ctx.globalAlpha = MEDIA_TEXT_ALPHA;
  ctx.fillStyle = s.colors.mediaText;
  for (const [i, lane] of s.layout.lanes.entries()) {
    const top = iy + lane.y * d;
    const h = lane.h * d;
    ctx.textAlign = 'left';
    ctx.textBaseline = 'middle';
    for (const tick of ticks) ctx.fillText(tick.label, ix + 6 * d, top + h * (1 - tick.at));
    const name = spectro.names[i] ?? '';
    if (name) {
      ctx.textAlign = 'right';
      ctx.textBaseline = 'top';
      ctx.fillText(name, ix + iw - 8 * d, top + 6 * d);
    }
  }
  ctx.restore();
}

/** 「11px sans-serif」を装置の画素に変換する。 */
function scaledFont(font: string, d: number): string {
  return font.replace(/(\d+(?:\.\d+)?)px/, (_m, n: string) => `${Number(n) * d}px`);
}
