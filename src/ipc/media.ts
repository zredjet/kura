/**
 * `kura://localhost/...` の URL（docs/architecture.md §4）。メディアとその派生は IPC で送らず、この URL で読む。
 * `kura://` の文字列はこのファイルの外に書かない（media.test.ts が監視する。.claude/rules/frontend.md）。
 */

import type { EditSpecChannelDto } from './generated/edit';

const BASE = 'kura://localhost';

/** アニメのストリップの並べ方のバージョン（Rust の `asset::anim::ANIM_V`。並べ方を変えたら上げる）。 */
const ANIM_V = 1;

/** グリッドの実波形の形のバージョン（Rust の `asset::wave::WAVE_V`。棒の数・大きさ・描き方を変えたら上げる）。 */
const WAVE_V = 1;

/** `?r=`（`rev` が 0 より大きいときだけ。作り直したものを WebKit のメモリのキャッシュから出さないため）。 */
function revQuery(rev: number): string {
  return Number.isSafeInteger(rev) && rev > 0 ? `?r=${rev}` : '';
}

/**
 * サムネイル（s：長辺 512、l：長辺 1600。PNG か JPEG）。`rev` はアイテムの概要・表紙の `thumbRev`（省けない。
 * 渡し忘れると作り直した画像が出ない）。表示は `components/MediaImage` を通す（市松模様・最近傍・フォントの mask）。
 */
export function thumbUrl(hash: string, size: 's' | 'l', rev: number): string {
  return `${BASE}/thumb/${hash}/${size}${revQuery(rev)}`;
}

/** サムネイルがあるか（`ready`、または作り直すまで今の画像を出す `stale`）。 */
export function hasThumb(thumbState: string | undefined | null): boolean {
  return thumbState === 'ready' || thumbState === 'stale';
}

/** 音楽のジャケット。 */
export function artUrl(hash: string): string {
  return `${BASE}/art/${hash}`;
}

/** 元ファイル。 */
export function fileUrl(hash: string): string {
  return `${BASE}/file/${hash}`;
}

/** 再生用（プロキシがあればプロキシ）。Range に対応している。 */
export function playUrl(hash: string): string {
  return `${BASE}/play/${hash}`;
}

/** 波形のレベル（`kura-peaks`。immutable）。`fetch` して `src/lib/asset/peaks.ts` の `parsePeaks` で読む。 */
export function peaksUrl(hash: string): string {
  return `${BASE}/peaks/${hash}`;
}

/**
 * ジャケットのない音声のタイルの実波形（48 本の棒のアルファの PNG。波形のレベルから Rust がその場で作る。immutable）。
 * CSS の `mask-image` にして tokens の色を付ける（`features/library/TileWave`）。レベルのファイルがなければ 404。
 */
export function waveUrl(hash: string): string {
  return `${BASE}/wave/${hash}/${WAVE_V}`;
}

/**
 * 試聴の PCM（フレームの半開区間 [start, end) の WAV。キャッシュしない）。`fetch` して `src/lib/asset/wav.ts` の
 * `readPcmWav` で読む。区間は 0 以上の整数で `start < end`（そうでなければ RangeError。Rust は 404 を返す）。
 */
export function pcmUrl(hash: string, start: number, end: number): string {
  if (!Number.isSafeInteger(start) || !Number.isSafeInteger(end) || start < 0 || start >= end) {
    throw new RangeError(`PCM の区間が正しくありません：${start}-${end}`);
  }
  return `${BASE}/pcm/${hash}/${start}-${end}`;
}

/**
 * アニメのストリップの PNG（immutable）。`rev` は `item_anim_get` の `AnimDto.rev`（格子のストリップは格子ごとに変わる。ファイルのコマなら 0）。
 */
export function animUrl(hash: string, rev: number): string {
  return `${BASE}/anim/${hash}/${ANIM_V}${revQuery(rev)}`;
}

/** エディタのタイルの内容：行を詰めた非圧縮の RGBA8（拡張子なし）か PNG（`.png`）。 */
export type EditTileFormat = 'rgba' | 'png';

/** セッションの ID（小文字の 16 進。Rust の `editor::is_session_id`）。 */
const SESSION_ID = /^[0-9a-f]{1,64}$/;

/**
 * エディタの表示のタイル（docs/editing.md §12.13。immutable）：`/edit/{session}/{rev}/{level}/{frame}/{tx}/{ty}`。
 * タイルは 1 辺 256・フレームの画像の座標（右端・下端は小さい）。`rev` はそのタイルが最後に変わった番号（変わらない
 * タイルは同じ URL のまま）。Rust が応答するのは、エディタが表示した今か直前の表示の rev・レベルで、そのタイルが有効なときだけ。
 * 数は 0 以上の整数、レベルは 0〜3、セッションは小文字の 16 進（そうでなければ RangeError）。
 */
export function editTileUrl(
  session: string,
  rev: number,
  level: number,
  frame: number,
  tx: number,
  ty: number,
  format: EditTileFormat,
): string {
  const counts = [rev, frame, tx, ty];
  if (
    !SESSION_ID.test(session) ||
    !counts.every((n) => Number.isSafeInteger(n) && n >= 0) ||
    !Number.isInteger(level) ||
    level < 0 ||
    level > 3
  ) {
    throw new RangeError(
      `タイルの指定が正しくありません：${session}/${rev}/${level}/${frame}/${tx}/${ty}`,
    );
  }
  const ext = format === 'png' ? '.png' : '';
  return `${BASE}/edit/${session}/${rev}/${level}/${frame}/${tx}/${ty}${ext}`;
}

/**
 * 画像エディタの比較表示タイル（M19 段 7。immutable）：`/edit/{session}/compare/{key}/{level}/{frame}/{tx}/{ty}`。
 * `key` は `EditImageCompareViewDto.key`（小文字の 16 進 16 文字）。Display P3 時は `.png` で `iCCP` 付き PNG を受け取る。
 */
export function editCompareTileUrl(
  session: string,
  key: string,
  level: number,
  frame: number,
  tx: number,
  ty: number,
  format: EditTileFormat,
): string {
  const counts = [frame, tx, ty];
  if (
    !SESSION_ID.test(session) ||
    !AUDITION_ID.test(key) ||
    !counts.every((n) => Number.isSafeInteger(n) && n >= 0) ||
    !Number.isInteger(level) ||
    level < 0 ||
    level > 3
  ) {
    throw new RangeError(
      `比較タイルの指定が正しくありません：${session}/${key}/${level}/${frame}/${tx}/${ty}`,
    );
  }
  const ext = format === 'png' ? '.png' : '';
  return `${BASE}/edit/${session}/compare/${key}/${level}/${frame}/${tx}/${ty}${ext}`;
}

/**
 * 画像エディタの選択範囲マスクタイル（M21 段 4。immutable）：`/edit/{session}/selection/{gen}/{level}/{tx}/{ty}`。
 * 生 `Gray8`（1 辺 256・最大 64 KiB）。`Tile::Zero` の空タイル・古い世代は 404。
 */
export function editSelectionTileUrl(
  session: string,
  gen: number,
  level: number,
  tx: number,
  ty: number,
): string {
  const counts = [tx, ty];
  if (
    !SESSION_ID.test(session) ||
    !Number.isSafeInteger(gen) ||
    gen < 1 ||
    !counts.every((n) => Number.isSafeInteger(n) && n >= 0) ||
    !Number.isInteger(level) ||
    level < 0 ||
    level > 3
  ) {
    throw new RangeError(
      `選択範囲タイルの指定が正しくありません：${session}/${gen}/${level}/${tx}/${ty}`,
    );
  }
  return `${BASE}/edit/${session}/selection/${gen}/${level}/${tx}/${ty}`;
}

/**
 * 画像エディタの確定済みマスクブランチタイル（M21 段 4・段 6。immutable）：`/edit/{session}/mask/{key}/{level}/{tx}/{ty}`。
 * `key` は `EditMaskViewDto.key`（小文字の 16 進 16 文字）。生 `Gray8`。
 */
export function editMaskTileUrl(
  session: string,
  key: string,
  level: number,
  tx: number,
  ty: number,
): string {
  const counts = [tx, ty];
  if (
    !SESSION_ID.test(session) ||
    !AUDITION_ID.test(key) ||
    !counts.every((n) => Number.isSafeInteger(n) && n >= 0) ||
    !Number.isInteger(level) ||
    level < 0 ||
    level > 3
  ) {
    throw new RangeError(
      `マスクタイルの指定が正しくありません：${session}/${key}/${level}/${tx}/${ty}`,
    );
  }
  return `${BASE}/edit/${session}/mask/${key}/${level}/${tx}/${ty}`;
}

/**
 * 画像エディタのレイヤーサムネイルタイル（M22 段 2。immutable）：`/edit/{session}/layer/{key}/{level}/{tx}/{ty}`。
 * `key` は `EditLayerThumbDto.key`（小文字の 16 進 16 文字）。生 RGBA8。
 */
export function editLayerTileUrl(
  session: string,
  key: string,
  level: number,
  tx: number,
  ty: number,
): string {
  const counts = [tx, ty];
  if (
    !SESSION_ID.test(session) ||
    !AUDITION_ID.test(key) ||
    !counts.every((n) => Number.isSafeInteger(n) && n >= 0) ||
    !Number.isInteger(level) ||
    level < 0 ||
    level > 3
  ) {
    throw new RangeError(
      `レイヤータイルの指定が正しくありません：${session}/${key}/${level}/${tx}/${ty}`,
    );
  }
  return `${BASE}/edit/${session}/layer/${key}/${level}/${tx}/${ty}`;
}

/** 数が 0 以上の安全な整数か。 */
function isCount(n: number): boolean {
  return Number.isSafeInteger(n) && n >= 0;
}

/** フレームの半開区間 `[start, end)` が正しいか（0 以上の整数で `start < end`）。 */
function isSpan(start: number, end: number): boolean {
  return isCount(start) && isCount(end) && start < end;
}

/**
 * 音声エディタの出力の PCM（M13。docs/editing.md §12.13）：`/edit/{session}/{rev}/pcm/{start}-{end}`。出力のフレームの
 * 半開区間の WAV（kura チャンクのデコーダは `kura-edit/1:{samplesId}`。キャッシュしない）。Rust が応答するのは、エディタが
 * 公開した今か直前の表示の rev で、表示の結果の `valid` に覆われる区間だけ。`fetch` して `src/lib/asset/wav.ts` の
 * `readPcmWav` で読む。セッションは小文字の 16 進、rev は 0 以上の整数、区間は 0 以上の整数で `start < end`（そうでなければ
 * RangeError）。
 */
export function editPcmUrl(session: string, rev: number, start: number, end: number): string {
  if (!SESSION_ID.test(session) || !isCount(rev) || !isSpan(start, end)) {
    throw new RangeError(
      `エディタの PCM の指定が正しくありません：${session}/${rev}/${start}-${end}`,
    );
  }
  return `${BASE}/edit/${session}/${rev}/pcm/${start}-${end}`;
}

/**
 * 音声エディタの元（文書の入力）の PCM：`/edit/{session}/input/pcm/{start}-{end}`（聞き比べの「元」。キャッシュしない）。
 * 区間は元のフレーム。形が合わなければ RangeError。
 */
export function editInputPcmUrl(session: string, start: number, end: number): string {
  if (!SESSION_ID.test(session) || !isSpan(start, end)) {
    throw new RangeError(`エディタの元の PCM の指定が正しくありません：${session}/${start}-${end}`);
  }
  return `${BASE}/edit/${session}/input/pcm/${start}-${end}`;
}

/** 試聴の id（`auditionId`：出力の指紋の先頭 8 バイトの小文字の 16 進）。 */
const AUDITION_ID = /^[0-9a-f]{16}$/;

/**
 * 音声エディタの試聴の PCM（M17 段 6。一時的に外して聞く音）：`/edit/{session}/audition/{auditionId}/pcm/{start}-{end}`
 * （キャッシュしない）。区間は出力のフレーム。形が合わなければ RangeError。
 */
export function editAuditionPcmUrl(
  session: string,
  auditionId: string,
  start: number,
  end: number,
): string {
  if (!SESSION_ID.test(session) || !AUDITION_ID.test(auditionId) || !isSpan(start, end)) {
    throw new RangeError(
      `エディタの試聴の PCM の指定が正しくありません：${session}/${auditionId}/${start}-${end}`,
    );
  }
  return `${BASE}/edit/${session}/audition/${auditionId}/pcm/${start}-${end}`;
}

/**
 * 音声エディタの波形のレベルのタイル：`/edit/{session}/{rev}/peaks/{bin}/{tile}`（immutable）。`rev` は表示の結果の
 * `peaks.rev`、`bin` はレベルのビンのフレーム数（`peaks.bins` のどれか）、`tile` はタイルの番号（1 枚 `peaks.tileBins` ビン）。
 * 並びは `src/features/editor/audio/peakTiles.ts` の `parseEditPeaksTile`。形が合わなければ RangeError。
 */
export function editPeaksUrl(session: string, rev: number, bin: number, tile: number): string {
  if (!SESSION_ID.test(session) || !isCount(rev) || !isCount(tile) || !isCount(bin) || bin < 1) {
    throw new RangeError(
      `波形のレベルのタイルの指定が正しくありません：${session}/${rev}/${bin}/${tile}`,
    );
  }
  return `${BASE}/edit/${session}/${rev}/peaks/${bin}/${tile}`;
}

/** スペクトルのポートのキー（32 文字の小文字の 16 進）。 */
const SPEC_KEY = /^[0-9a-f]{32}$/;
/** チャンネルの番号の上限（Rust の `chan_code` の 0xFFFC）。 */
const MAX_SPEC_INDEX = 0xfffc;

/** スペクトルのチャンネルの URL の綴り（番号の 10 進・`m`・`s`・`sum`）。範囲の外は null。 */
export function specChannelToken(channel: EditSpecChannelDto): string | null {
  switch (channel.type) {
    case 'index':
      return Number.isSafeInteger(channel.index) &&
        channel.index >= 0 &&
        channel.index <= MAX_SPEC_INDEX
        ? String(channel.index)
        : null;
    case 'mid':
      return 'm';
    case 'side':
      return 's';
    case 'sum':
      return 'sum';
  }
}

/** スペクトルのタイルのレベルの上限（Rust の `serve::MAX_SPEC_LEVEL`）。 */
const MAX_SPEC_LEVEL = 15;

/**
 * 音声エディタのスペクトルのタイル：`/edit/{session}/spec/{key}/{channel}/{level}/{tile}`（immutable。M17 段 4・8）。`key` は
 * 表示の結果のポートのキー（ポートの指紋の先頭。32 文字の小文字の 16 進）、`channel` はそのポートのチャンネル、`level` は時間の
 * 縮小のレベル（アナライザは 0）、`tile` はレベルのタイルの番号（レベル 0 はポートのチャンク（65,536 フレーム）の番号）。並びは
 * `src/features/editor/audio/specTiles.ts` の `parseEditSpecTile`。ストアから追い出されたタイルは 404 なので、表示を
 * 再要求する。形が合わなければ RangeError。
 */
export function editSpecUrl(
  session: string,
  key: string,
  channel: EditSpecChannelDto,
  level: number,
  tile: number,
): string {
  const token = specChannelToken(channel);
  if (
    !SESSION_ID.test(session) ||
    !SPEC_KEY.test(key) ||
    token === null ||
    !isCount(level) ||
    level > MAX_SPEC_LEVEL ||
    !isCount(tile)
  ) {
    throw new RangeError(
      `スペクトルのタイルの指定が正しくありません：${session}/${key}/${token ?? '?'}/${level}/${tile}`,
    );
  }
  return `${BASE}/edit/${session}/spec/${key}/${token}/${level}/${tile}`;
}

/** 圧縮量のレベルのビン（Rust の `dynamics::DYN_BINS`。波形のレベルと同じ）。 */
const DYN_BINS: readonly number[] = [256, 1_024, 4_096, 16_384, 65_536];

/**
 * 音声エディタの圧縮量のレベルのタイル：`/edit/{session}/dyn/{key}/{bin}/{tile}`（immutable。M18 段 5）。`key` は表示の結果の
 * `dynamics.key`（ノードの出力のポートのキー。32 文字の小文字の 16 進）、`bin` はレベルのビン（256・1,024・4,096・16,384・65,536）、
 * `tile` はレベルのタイルの番号（1 枚 1,024 列）。並びは `src/features/editor/audio/dynTiles.ts` の `parseEditDynTile`。ストアから
 * 追い出されたタイルは 404 なので、表示を再要求する。形が合わなければ RangeError。
 */
export function editDynUrl(session: string, key: string, bin: number, tile: number): string {
  if (
    !SESSION_ID.test(session) ||
    !SPEC_KEY.test(key) ||
    !DYN_BINS.includes(bin) ||
    !isCount(tile)
  ) {
    throw new RangeError(
      `圧縮量のタイルの指定が正しくありません：${session}/${key}/${bin}/${tile}`,
    );
  }
  return `${BASE}/edit/${session}/dyn/${key}/${bin}/${tile}`;
}

/** 64 桁の小文字 16 進ハッシュ（Rust の `serve::is_hash`）。 */
const HASH_HEX = /^[0-9a-f]{64}$/;

/**
 * 3D モデルの対話表示バイナリパック（M29-3：`KMSH` v1）。上限超過時はサーバーが 413 を返す。
 */
export function modelMeshUrl(hash: string): string {
  if (!HASH_HEX.test(hash)) {
    throw new RangeError(`3D モデルのハッシュが正しくありません：${hash}`);
  }
  return `${BASE}/model/${hash}/mesh`;
}

/**
 * 3D モデルのソフトウェア回転描画 PNG（M29-3：Option A フォールバック）。
 * `yaw` は [-180, 180]、`pitch` は [-85, 85] に丸め、`width` は [128, 768]（既定 512）に収める。
 */
export function modelOrbitUrl(hash: string, yaw: number, pitch: number, width = 512): string {
  if (!HASH_HEX.test(hash)) {
    throw new RangeError(`3D モデルのハッシュが正しくありません：${hash}`);
  }
  const y = Number.isFinite(yaw) ? Math.max(-180, Math.min(180, Math.round(yaw))) : 30;
  const p = Number.isFinite(pitch) ? Math.max(-85, Math.min(85, Math.round(pitch))) : 20;
  const w = Number.isFinite(width) ? Math.max(128, Math.min(768, Math.round(width))) : 512;
  return `${BASE}/model/${hash}/orbit?yaw=${y}&pitch=${p}&w=${w}`;
}
