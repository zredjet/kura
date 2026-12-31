/**
 * 伝達の曲線（M18 段 5。右パネルの曲線。design.md §3.1「ダイナミクス」、ADR-247）。純粋な関数。
 *
 * - コンプレッサー（`audio.compress` v1）の静的な曲線はエンジンの `audio::dynamics::Curve` と同じ式（Giannoulis ら 2012 の
 *   滑らかなニー）：入力 x（dB）・しきい値 T・比 R（∞ 可）・ニーの幅 W から圧縮量 = 2(x − T) ≤ −W なら 0、|2(x − T)| < W なら
 *   (1 − 1/R)(x − T + W/2)²/(2W)、上なら (1 − 1/R)(x − T)。range で止める。
 * - パンチ（帰還型）は定常で y = 曲線(x − y) の y（二分法で解く。実効の比は (2R − 1)/R、∞ は 2:1）。オプトはクリーンと同じ。
 * - 出力（dB）= x + 20·log10(mix·G·10^(−y/20) + (1 − mix))（G は出力の利得、mix は 0〜1）。同じ位相の定常の値。
 * - リミッター（`audio.limit` v1）は min(x + 入力の利得, 上限)（トゥルーピークの修正は見せない）。
 * - 軸は入力・出力とも [`CURVE_MIN_DB`, 0] dB。
 */

/** 曲線の軸の下端（dB）。 */
export const CURVE_MIN_DB = -60;
/** 比の上限（引数の範囲。∞ は別のスイッチ）。 */
export const RATIO_MAX = 100;

/** コンプレッサーの曲線に効く引数。 */
export interface CompressCurve {
  style: 'clean' | 'punch' | 'opto';
  thresholdDb: number;
  /** 1 以上の数か ∞。 */
  ratio: number | 'inf';
  kneeDb: number;
  rangeDb: number;
  /** 0〜100（%）。 */
  mix: number;
  gainDb: number;
}

/** リミッターの曲線に効く引数。 */
export interface LimitCurve {
  ceilingDb: number;
  inputGainDb: number;
}

/** 引数の JSON からコンプレッサーの曲線を読む（足りない値はエンジンの既定）。 */
export function readCompress(params: unknown): CompressCurve {
  const p = (params ?? {}) as Record<string, unknown>;
  const num = (k: string, d: number) => {
    const v = p[k];
    return typeof v === 'number' && Number.isFinite(v) ? v : d;
  };
  const style = p.style === 'punch' || p.style === 'opto' ? p.style : 'clean';
  const ratio = p.ratio === 'inf' ? 'inf' : num('ratio', 4);
  return {
    style,
    thresholdDb: num('thresholdDb', -18),
    ratio,
    kneeDb: num('kneeDb', 6),
    rangeDb: num('rangeDb', 60),
    mix: num('mix', 100),
    gainDb: num('gainDb', 0),
  };
}

/** 引数の JSON からリミッターの曲線を読む。 */
export function readLimit(params: unknown): LimitCurve {
  const p = (params ?? {}) as Record<string, unknown>;
  const num = (k: string, d: number) => {
    const v = p[k];
    return typeof v === 'number' && Number.isFinite(v) ? v : d;
  };
  return { ceilingDb: num('ceilingDb', -1), inputGainDb: num('inputGainDb', 0) };
}

/** 1 − 1/R（∞ は 1、1 以下は 0）。 */
function slopeOf(ratio: number | 'inf'): number {
  if (ratio === 'inf') return 1;
  return ratio > 1 ? 1 - 1 / ratio : 0;
}

/** 静的な曲線の圧縮量（dB。0 以上・range 以下）。 */
export function staticReduction(x: number, c: CompressCurve): number {
  const slope = slopeOf(c.ratio);
  const knee = Math.max(0, c.kneeDb);
  const range = Math.max(0, c.rangeDb);
  const d = x - c.thresholdDb;
  let r: number;
  if (2 * d <= -knee) r = 0;
  else if (knee > 0 && 2 * d < knee) {
    const u = d + 0.5 * knee;
    r = (slope * u * u) / (2 * knee);
  } else r = slope * d;
  return Math.min(r, range);
}

/** 帰還型の定常の圧縮量：y = 曲線(x − y) の y（二分法。y は 0〜曲線(x)）。 */
export function punchReduction(x: number, c: CompressCurve): number {
  let lo = 0;
  let hi = staticReduction(x, c);
  if (hi <= 0) return 0;
  for (let i = 0; i < 60; i++) {
    const mid = (lo + hi) / 2;
    if (staticReduction(x - mid, c) - mid > 0) lo = mid;
    else hi = mid;
  }
  return (lo + hi) / 2;
}

/** スタイルごとの定常の圧縮量（dB）。 */
export function compressReduction(x: number, c: CompressCurve): number {
  return c.style === 'punch' ? punchReduction(x, c) : staticReduction(x, c);
}

/** コンプレッサーの出力（dB）。 */
export function compressOut(x: number, c: CompressCurve): number {
  const mix = Math.min(1, Math.max(0, c.mix / 100));
  const g = 10 ** ((c.gainDb - compressReduction(x, c)) / 20);
  const sum = mix * g + (1 - mix);
  return sum > 0 ? x + 20 * Math.log10(sum) : Number.NEGATIVE_INFINITY;
}

/** リミッターの出力（dB）。 */
export function limitOut(x: number, c: LimitCurve): number {
  return Math.min(x + c.inputGainDb, c.ceilingDb);
}

/** 軸の dB を 0〜`size` の座標に（左・下が `CURVE_MIN_DB`）。範囲の外もコピーする。 */
export function axisOf(db: number, size: number): number {
  return ((db - CURVE_MIN_DB) / -CURVE_MIN_DB) * size;
}

/** 座標（左・下からの距離）を dB に。 */
export function dbOfAxis(at: number, size: number): number {
  return CURVE_MIN_DB + (at / Math.max(1, size)) * -CURVE_MIN_DB;
}

/** 曲線の SVG の path（`out(x)` を [`CURVE_MIN_DB`, 0] で `steps` 分割。y は上が 0 dB）。 */
export function curvePath(out: (x: number) => number, size: number, steps = 120): string {
  const parts: string[] = [];
  for (let i = 0; i <= steps; i++) {
    const x = CURVE_MIN_DB + (i / steps) * -CURVE_MIN_DB;
    const y = out(x);
    const py = Number.isFinite(y) ? size - axisOf(y, size) : size * 2;
    parts.push(`${i === 0 ? 'M' : 'L'}${axisOf(x, size).toFixed(2)},${py.toFixed(2)}`);
  }
  return parts.join(' ');
}

/**
 * しきい値より上の線を上下にドラッグした先の比：曲線が点（入力 x・出力 y。dB。出力の利得を除いたもの）を通る比。
 * クリーン・オプトは R = (x − T)/(y − T)（y がしきい値以下なら上限、x 以上なら 1）。パンチ（帰還）は定常の圧縮量
 * x − y = s(x − T)/(1 + s)（s = 1 − 1/R）から s を解く（圧縮量が (x − T)/2 以上なら上限）。[1, `RATIO_MAX`] に収め、0.1 に
 * 丸める。x がしきい値以下なら null（決められない）。ニーと range は見ない（しきい値から離れた箇所で合う）。
 */
export function ratioThrough(
  x: number,
  y: number,
  thresholdDb: number,
  style: CompressCurve['style'] = 'clean',
): number | null {
  const dx = x - thresholdDb;
  if (!(dx > 0)) return null;
  let r: number;
  if (style === 'punch') {
    const q = (x - y) / dx;
    if (q <= 0) r = 1;
    else if (q >= 0.5) r = RATIO_MAX;
    else r = 1 / (1 - q / (1 - q));
  } else {
    const dy = y - thresholdDb;
    r = dy <= 0 ? RATIO_MAX : dx / dy;
  }
  return Math.round(Math.min(RATIO_MAX, Math.max(1, r)) * 10) / 10;
}

/** 範囲に収めて刻みに丸める。 */
export function clampStep(v: number, min: number, max: number, step: number): number {
  const c = Math.min(max, Math.max(min, v));
  return Math.round(c / step) * step;
}
