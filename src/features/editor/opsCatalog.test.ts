import { describe, expect, it } from 'vitest';

import { editor } from '../../i18n/ja/editor';
import type { EditNodeDto, ParamSpec } from '../../ipc/edit';
import { EDIT_CATALOG } from '../../ipc/editConstants';
import type { RecipeSummaryDto } from '../../ipc/recipes';
import { isImagePresetRecipe } from './image/PresetPopover';
import {
  canvasDefault,
  makeCanvasLength,
  makeMargin,
  readCanvasLength,
  readMargin,
  readLevels,
  levelsRange,
  readMixerRow,
  mixerRange,
  addableOps,
  changesGeometry,
  controlFor,
  defaultParams,
  enumLabel,
  hasLaterPaint,
  initialValue,
  isParamVisible,
  makeColor,
  makeLength,
  maskableAdjustOps,
  numberRange,
  opCategory,
  opSupportsFrames,
  editableSpec,
  opSpec,
  readColor,
  readLength,
  summarizeNode,
  valueSummary,
  visibleParams,
} from './opsCatalog';

const t = editor;

function spec(id: string): NonNullable<ReturnType<typeof opSpec>> {
  const d = opSpec(id);
  if (!d) throw new Error(`カタログに ${id} がない`);
  return d;
}

function param(id: string, key: string): ParamSpec {
  const p = spec(id).schema.params.find((x) => x.key === key);
  if (!p) throw new Error(`${id} に ${key} がない`);
  return p;
}

function node(
  id: number,
  op: string,
  params: Record<string, unknown>,
  over: Partial<EditNodeDto> = {},
) {
  return { id, op, v: 1, enabled: true, params, log: null, ...over } as EditNodeDto;
}

describe('引数の欄の種類', () => {
  it('列挙は 4 個以下ならセグメント、多ければ選択。数・真偽・矩形・長さ・色・格子・描いたもの', () => {
    expect(controlFor(param('image.flip', 'axis'))).toBe('segmented');
    expect(controlFor(param('image.resize', 'filter'))).toBe('segmented');
    expect(controlFor(param('image.convert', 'format'))).toBe('select');
    expect(controlFor(param('image.convert', 'colors'))).toBe('number');
    expect(controlFor(param('sprite.split_grid', 'skipEmpty'))).toBe('switch');
    expect(controlFor(param('image.crop', 'rect'))).toBe('rect');
    expect(controlFor(param('image.resize', 'width'))).toBe('length');
    expect(controlFor(param('image.convert', 'matte'))).toBe('color');
    expect(controlFor(param('sprite.split_grid', 'grid'))).toBe('grid');
    expect(controlFor(param('meta.set_pivot', 'pivot'))).toBe('point');
    expect(controlFor(param('paint.actions', 'actions'))).toBe('count');
    expect(controlFor(param('palette.replace', 'entries'))).toBe('count');
    expect(controlFor(param('audio.eq', 'bands'))).toBe('count');
    expect(controlFor(param('audio.compress', 'sidechain'))).toBe('count');
  });

  it('調整（M19 段 1）：レベルは 5 つの数の欄（ない項目は既定値）、カーブは点の数、露出は EV', () => {
    const master = param('adjust.levels', 'master');
    expect(controlFor(master)).toBe('levels');
    expect(readLevels({ inWhite: 0.6 }, master.default)).toEqual({
      inBlack: 0,
      inWhite: 0.6,
      gamma: 1,
      outBlack: 0,
      outWhite: 1,
    });
    expect(readLevels(null, null).gamma).toBe(1);
    expect(levelsRange('gamma')).toEqual({ min: 0.1, max: 10, step: 0.01 });
    expect(levelsRange('inBlack').max).toBe(1);
    expect(valueSummary('adjust.levels', master, { inBlack: 0.1, gamma: 1.5 })).toBe(
      t.levelsSummary('0.1', '1', '1.5'),
    );
    const curve = param('adjust.curves', 'red');
    expect(controlFor(curve)).toBe('count');
    expect(
      valueSummary('adjust.curves', curve, [
        [0, 0],
        [0.5, 0.7],
        [1, 1],
      ]),
    ).toBe(t.pointCount('3'));
    expect(valueSummary('adjust.exposure', param('adjust.exposure', 'ev'), 1.5)).toBe('1.5 EV');
  });

  it('色の調整（M19 段 2）：ミキサーの行は 4 つの % の欄（ない項目は既定値）、モードで出す引数が変わる', () => {
    const red = param('adjust.channel_mixer', 'red');
    expect(controlFor(red)).toBe('mixerRow');
    expect(readMixerRow({ g: 30 }, red.default)).toEqual({ r: 100, g: 30, b: 0, constant: 0 });
    expect(readMixerRow(null, null)).toEqual({ r: 0, g: 0, b: 0, constant: 0 });
    expect(mixerRange('r')).toEqual({ min: -200, max: 200, step: 1 });
    expect(mixerRange('constant').max).toBe(100);
    expect(valueSummary('adjust.channel_mixer', red, { r: 80, g: 20, b: 0, constant: -5 })).toBe(
      t.mixerSummary('80', '20', '0', '-5'),
    );
    const keys = (op: string, mode: string) =>
      visibleParams(spec(op), { mode }).basic.map((p) => p.key);
    expect(keys('adjust.channel_mixer', 'color')).toEqual(['mode', 'red', 'green', 'blue']);
    expect(keys('adjust.channel_mixer', 'monochrome')).toEqual(['mode', 'gray']);
    expect(keys('adjust.hsl', 'adjust')).toEqual(['mode', 'hue', 'saturation', 'lightness']);
    expect(keys('adjust.hsl', 'colorize')).toEqual([
      'mode',
      'colorHue',
      'colorSaturation',
      'lightness',
    ]);
    expect(valueSummary('adjust.hsl', param('adjust.hsl', 'hue'), 30)).toBe('30 °');
    expect(opCategory('adjust.white_balance')).toBe('adjust');
  });

  it('自動補正（M19 段 5）：auto_levels・auto_white_balance が調整分類とカタログに載り文言がある', () => {
    expect(opCategory('adjust.auto_levels')).toBe('adjust');
    expect(opCategory('adjust.auto_white_balance')).toBe('adjust');
    expect(controlFor(param('adjust.auto_levels', 'clip'))).toBe('number');
    expect(controlFor(param('adjust.auto_levels', 'perChannel'))).toBe('switch');
    expect(controlFor(param('adjust.auto_white_balance', 'amount'))).toBe('number');
    expect(valueSummary('adjust.auto_levels', param('adjust.auto_levels', 'clip'), 0.1)).toBe(
      '0.1 %',
    );
    expect(
      valueSummary('adjust.auto_white_balance', param('adjust.auto_white_balance', 'amount'), 100),
    ).toBe('100 %');
    expect(t.ops['adjust.auto_levels']?.name).toBe('自動レベル補正');
    expect(t.ops['adjust.auto_white_balance']?.name).toBe('自動ホワイトバランス');
  });

  it('局所トーン・かすみの除去（M33a）：調整分類・追加メニュー・マスク付き調整に載り文言とスライダー設定が揃う', () => {
    expect(opCategory('adjust.local_tone')).toBe('adjust');
    expect(opCategory('adjust.dehaze')).toBe('adjust');
    const imageIds = addableOps('image').flatMap((g) => g.ops.map((o) => o.id));
    expect(imageIds).toContain('adjust.local_tone');
    expect(imageIds).toContain('adjust.dehaze');
    const maskIds = maskableAdjustOps().flatMap((g) => g.ops.map((o) => o.id));
    expect(maskIds).toContain('adjust.local_tone');
    expect(maskIds).toContain('adjust.dehaze');
    for (const key of ['clarity', 'shadows', 'highlights', 'radius']) {
      expect(controlFor(param('adjust.local_tone', key))).toBe('number');
      expect(numberRange(param('adjust.local_tone', key)).slider).toBe(true);
    }
    for (const key of ['amount', 'radius']) {
      expect(controlFor(param('adjust.dehaze', key))).toBe('number');
      expect(numberRange(param('adjust.dehaze', key)).slider).toBe(true);
    }
    expect(valueSummary('adjust.local_tone', param('adjust.local_tone', 'radius'), 16)).toBe(
      '16 px',
    );
    expect(valueSummary('adjust.dehaze', param('adjust.dehaze', 'radius'), 16)).toBe('16 px');
    expect(t.ops['adjust.local_tone']?.name).toBe('局所トーン');
    expect(t.ops['adjust.dehaze']?.name).toBe('かすみの除去');
  });

  it('コンプレッサーの比は数か ∞ の欄（「4:1」「∞:1」）。パンチでは先読みを出さない', () => {
    const ratio = param('audio.compress', 'ratio');
    expect(controlFor(ratio)).toBe('compressionRatio');
    expect(valueSummary('audio.compress', ratio, 4)).toBe(t.compressionRatio('4'));
    expect(valueSummary('audio.compress', ratio, 2.5)).toBe(t.compressionRatio('2.5'));
    expect(valueSummary('audio.compress', ratio, 'inf')).toBe(t.compressionRatioInfinite);
    const keys = (style: string) =>
      visibleParams(spec('audio.compress'), { style }).basic.map((p) => p.key);
    expect(keys('clean')).toContain('lookaheadMs');
    expect(keys('opto')).toContain('lookaheadMs');
    expect(keys('punch')).not.toContain('lookaheadMs');
  });

  it('音声の区間は始め・終わりの欄（指定すると全体）、サンプルの引数は入力の長さを初めの値にする', () => {
    expect(controlFor(param('audio.set_loop', 'loop'))).toBe('frameRange');
    expect(initialValue(param('audio.set_loop', 'loop'), null, 500)).toEqual({
      start: 0,
      end: 500,
    });
    expect(initialValue(param('audio.trim', 'end'), null, 500)).toBe(500);
    expect(initialValue(param('audio.trim', 'end'), null)).toBe(1);
    expect(
      valueSummary('audio.set_loop', param('audio.set_loop', 'loop'), { start: 0, end: 48000 }),
    ).toBe('0 – 48,000');
  });
});

describe('表示の条件', () => {
  const convert = spec('image.convert');
  const shown = (format: string) =>
    visibleParams(convert, {
      format,
      colors: 256,
      dither: 'none',
      matte: [255, 255, 255],
    }).basic.map((p) => p.key);

  it('色の数・ディザはパレット（indexed8）のときだけ、下地の色はアルファを外す形式のときだけ', () => {
    expect(shown('indexed8')).toEqual(['format', 'colors', 'dither']);
    expect(shown('rgba8')).toEqual(['format']);
    expect(shown('rgb8')).toEqual(['format', 'matte']);
    expect(shown('gray16')).toEqual(['format', 'matte']);
  });

  it('条件の引数がノードになければ既定値で決める（既定は rgba8）', () => {
    expect(isParamVisible(param('image.convert', 'colors'), {}, convert.schema.params)).toBe(false);
    expect(isParamVisible(param('image.convert', 'format'), {}, convert.schema.params)).toBe(true);
  });

  it('カタログの表示の条件は、どれも同じ操作の列挙の引数を指し、hidden は条件を持たず条件先にもされない', () => {
    for (const op of EDIT_CATALOG) {
      for (const p of op.schema.params) {
        if (p.hidden) {
          expect(p.visible, `${op.id}.${p.key}`).toBeNull();
        }
        if (!p.visible) continue;
        const target = op.schema.params.find((x) => x.key === p.visible?.key);
        expect(target?.kind.type, `${op.id}.${p.key}`).toBe('enum');
        expect(target?.hidden, `${op.id}.${p.key}`).toBe(false);
      }
    }
  });

  it('任意の角度の回転（M19 段 4）：size は hidden で画面にも要約にも出ず、angle はスライダー付きの角度', () => {
    const rot = spec('image.rotate');
    expect(opCategory('image.rotate')).toBe('geometry');
    expect(changesGeometry('image.rotate')).toBe(true);
    const angle = param('image.rotate', 'angle');
    expect(controlFor(angle)).toBe('number');
    expect(numberRange(angle)).toEqual({
      min: -180,
      max: 180,
      step: 0.01,
      slider: true,
      integer: false,
    });
    expect(controlFor(param('image.rotate', 'canvas'))).toBe('segmented');
    expect(controlFor(param('image.rotate', 'filter'))).toBe('segmented');
    const size = param('image.rotate', 'size');
    expect(size.hidden).toBe(true);
    expect(size.advanced).toBe(true);
    expect(size.origin).toBe('source');
    const shown = visibleParams(rot, {
      angle: 12.5,
      canvas: 'crop',
      filter: 'lanczos3',
      size: { w: 400, h: 300 },
    });
    expect(shown.basic.map((p) => p.key)).toEqual(['angle', 'canvas', 'filter']);
    expect(shown.advanced).toEqual([]);
    expect(
      summarizeNode(
        node(8, 'image.rotate', {
          angle: 12.5,
          canvas: 'crop',
          filter: 'lanczos3',
          size: { w: 400, h: 300 },
        }),
      ),
    ).toBe('12.5 ° · 切り抜く');
  });

  it('自由変形と遠近の補正（M24 段 1）：Quad は点数表示、hidden 引数は出ず、モード別に表示条件が切り替わる', () => {
    expect(opCategory('image.transform')).toBe('geometry');
    expect(opCategory('image.perspective')).toBe('geometry');
    expect(changesGeometry('image.transform')).toBe(true);
    expect(changesGeometry('image.perspective')).toBe(true);
    expect(controlFor(param('image.transform', 'corners'))).toBe('count');
    expect(controlFor(param('image.perspective', 'quad'))).toBe('count');
    expect(
      valueSummary('image.transform', param('image.transform', 'corners'), [
        [0, 0],
        [1, 0],
        [1, 1],
        [0, 1],
      ]),
    ).toBe(t.pointCount('4'));
    const pb = param('image.transform', 'previewBounds');
    expect(pb.hidden).toBe(true);
    expect(pb.advanced).toBe(true);
    expect(pb.origin).toBe('source');
    const pSize = param('image.perspective', 'size');
    expect(pSize.hidden).toBe(true);
    expect(pSize.advanced).toBe(true);
    expect(pSize.origin).toBe('source');
    const persp = spec('image.perspective');
    expect(visibleParams(persp, { mode: 'sliders' }).basic.map((p) => p.key)).toEqual([
      'mode',
      'vertical',
      'horizontal',
      'aspect',
      'canvas',
      'filter',
    ]);
    expect(visibleParams(persp, { mode: 'quad' }).basic.map((p) => p.key)).toEqual([
      'mode',
      'quad',
      'filter',
    ]);
  });

  it('ワープ（M24 段 2）：WarpGrid は点数表示、hidden 引数 2 種は出ず、既定表示項目が揃う', () => {
    expect(opCategory('image.warp')).toBe('geometry');
    expect(changesGeometry('image.warp')).toBe(true);
    expect(controlFor(param('image.warp', 'points'))).toBe('count');
    expect(
      valueSummary('image.warp', param('image.warp', 'points'), [
        [0, 0],
        [1, 0],
        [0, 1],
        [1, 1],
      ]),
    ).toBe(t.pointCount('4'));
    for (const hiddenKey of ['previewBounds', 'previewLevel']) {
      const h = param('image.warp', hiddenKey);
      expect(h.hidden).toBe(true);
      expect(h.advanced).toBe(true);
      expect(h.origin).toBe('source');
    }
    const warp = spec('image.warp');
    expect(visibleParams(warp, {}).basic.map((p) => p.key)).toEqual([
      'cols',
      'rows',
      'points',
      'canvas',
      'outside',
      'filter',
    ]);
  });

  it('ゆがみ（M24 段 3）：LiquifyStrokes は本数表示、scaleLevel は hidden、既定表示項目が揃う', () => {
    expect(opCategory('image.liquify')).toBe('geometry');
    expect(changesGeometry('image.liquify')).toBe(true);
    expect(controlFor(param('image.liquify', 'strokes'))).toBe('count');
    expect(valueSummary('image.liquify', param('image.liquify', 'strokes'), [{}, {}])).toBe(
      t.strokeCount('2'),
    );
    const scaleLvl = param('image.liquify', 'scaleLevel');
    expect(scaleLvl.hidden).toBe(true);
    expect(scaleLvl.advanced).toBe(true);
    expect(scaleLvl.origin).toBe('source');
    const liquify = spec('image.liquify');
    expect(visibleParams(liquify, {}).basic.map((p) => p.key)).toEqual([
      'strokes',
      'filter',
      'edge',
    ]);
  });

  it('文字（M25 段 1）：text.render は線形追加メニューに出ず、hidden scaleLevel は非表示、layout=box で boxExtent が現れる', () => {
    const tr = spec('text.render');
    expect(tr.version).toBe(1);
    expect(addableOps('image').flatMap((g) => g.ops.map((o) => o.id))).not.toContain('text.render');
    expect(addableOps('audio').flatMap((g) => g.ops.map((o) => o.id))).not.toContain('text.render');
    const scaleLvl = param('text.render', 'scaleLevel');
    expect(scaleLvl.hidden).toBe(true);
    expect(scaleLvl.advanced).toBe(true);
    expect(scaleLvl.origin).toBe('source');
    expect(controlFor(param('text.render', 'writingMode'))).toBe('segmented');
    expect(controlFor(param('text.render', 'layout'))).toBe('segmented');
    expect(controlFor(param('text.render', 'align'))).toBe('segmented');
    expect(controlFor(param('text.render', 'fallbackFaceIndices'))).toBe('count');
    expect(controlFor(param('text.render', 'variations'))).toBe('count');
    expect(visibleParams(tr, { layout: 'point' }).basic.map((p) => p.key)).not.toContain(
      'boxExtent',
    );
    expect(visibleParams(tr, { layout: 'box' }).basic.map((p) => p.key)).toContain('boxExtent');
    expect(valueSummary('text.render', param('text.render', 'text'), '見本\n2行目')).toBe('見本');
    expect(t.ops['text.render']?.name).toBe('文字');
  });

  it('図形（M25 段 2）：shape.render は線形追加メニューに出ず、hidden scaleLevel は非表示、図形種と線幅を要約できる', () => {
    const sr = spec('shape.render');
    expect(sr.version).toBe(1);
    expect(sr.signature.inputs).toEqual([]);
    expect(addableOps('image').flatMap((g) => g.ops.map((o) => o.id))).not.toContain(
      'shape.render',
    );
    expect(addableOps('audio').flatMap((g) => g.ops.map((o) => o.id))).not.toContain(
      'shape.render',
    );
    const scaleLvl = param('shape.render', 'scaleLevel');
    expect(scaleLvl.hidden).toBe(true);
    expect(scaleLvl.advanced).toBe(true);
    expect(scaleLvl.origin).toBe('source');
    expect(visibleParams(sr, {}).basic.map((p) => p.key)).toEqual(['shape', 'fill', 'stroke']);
    expect(
      valueSummary('shape.render', param('shape.render', 'shape'), {
        kind: 'star',
        width: 100,
        height: 100,
        points: 5,
        innerRatio: 0.4,
      }),
    ).toBe('星');
    expect(
      valueSummary('shape.render', param('shape.render', 'stroke'), {
        color: [0, 0, 0, 255],
        width: 4,
      }),
    ).toBe('4 px');
    expect(t.ops['shape.render']?.name).toBe('図形');
  });

  it('レイヤー効果（M25 段 3）：layer.effects は線形追加メニューに出ず、hidden previewPad は非表示、有効な効果を要約できる', () => {
    const fx = spec('layer.effects');
    expect(fx.version).toBe(1);
    expect(fx.signature.inputs.map((i) => i.name)).toEqual(['image']);
    expect(addableOps('image').flatMap((g) => g.ops.map((o) => o.id))).not.toContain(
      'layer.effects',
    );
    expect(addableOps('audio').flatMap((g) => g.ops.map((o) => o.id))).not.toContain(
      'layer.effects',
    );
    const pad = param('layer.effects', 'previewPad');
    expect(pad.hidden).toBe(true);
    expect(pad.advanced).toBe(true);
    expect(pad.origin).toBe('source');
    expect(visibleParams(fx, {}).basic.map((p) => p.key)).toEqual([
      'stroke',
      'dropShadow',
      'outerGlow',
      'innerGlow',
    ]);
    expect(
      valueSummary('layer.effects', param('layer.effects', 'stroke'), {
        enabled: true,
        position: 'outside',
        width: 4,
        color: [255, 0, 0, 255],
        opacity: 100,
      }),
    ).toBe('境界線');
    expect(
      valueSummary('layer.effects', param('layer.effects', 'dropShadow'), {
        enabled: false,
        offsetX: 4,
        offsetY: 4,
        blur: 6,
        spread: 0,
        color: [0, 0, 0, 255],
        opacity: 60,
      }),
    ).toBeNull();
    expect(t.ops['layer.effects']?.name).toBe('レイヤー効果');
  });
});

describe('足す操作', () => {
  it('分類ごとに並べ、音声の操作・0 入力・複数必須入力の操作は出さない（M20 段 1）', () => {
    const groups = addableOps('image');
    const ids = groups.flatMap((g) => g.ops.map((o) => o.id));
    expect(ids).toContain('image.crop');
    expect(ids).toContain('sprite.split_grid');
    expect(ids).not.toContain('image.blank');
    expect(ids).not.toContain('layer.blend');
    expect(ids).not.toContain('color.convert');
    // M22 段 1：layer.blend は v2（migrated=[1]・20 モード・composite 3 種）でカタログに載り、全列挙に日本語ラベルがある
    const blend = spec('layer.blend');
    expect(blend.version).toBe(2);
    expect(blend.migrated).toEqual([1]);
    const modeParam = blend.schema.params.find((p) => p.key === 'mode');
    expect(modeParam?.kind.type).toBe('enum');
    if (modeParam?.kind.type === 'enum') {
      expect(modeParam.kind.values).toHaveLength(20);
      for (const v of modeParam.kind.values) {
        expect(enumLabel('layer.blend', 'mode', v)).not.toBe(v);
      }
    }
    const compParam = blend.schema.params.find((p) => p.key === 'composite');
    expect(compParam?.advanced).toBe(true);
    expect(compParam?.kind.type).toBe('enum');
    if (compParam?.kind.type === 'enum') {
      expect(compParam.kind.values).toEqual(['over', 'atop', 'mix']);
      for (const v of compParam.kind.values) {
        expect(enumLabel('layer.blend', 'composite', v)).not.toBe(v);
      }
    }
    expect(ids).not.toContain('mask.shape');
    expect(ids).not.toContain('mask.paint');
    expect(ids).not.toContain('mask.combine');
    expect(ids).not.toContain('mask.refine');
    expect(ids).not.toContain('mask.wand');
    expect(ids).not.toContain('mask.color_range');
    expect(ids).not.toContain('mask.fill');
    expect(ids).not.toContain('mask.erase');
    expect(opCategory('color.convert')).toBe('convert');
    expect(ids.some((id) => id.startsWith('audio.'))).toBe(false);
    // 必須 1 入力＋任意 1 入力の操作は線形追加メニューに通る
    const synthetic = [
      {
        ...spec('image.flip'),
        id: 'image.with_optional_mask',
        signature: {
          ...spec('image.flip').signature,
          inputs: [
            { name: 'image', accepts: ['image' as const], optional: false },
            { name: 'mask', accepts: ['image' as const], optional: true },
          ],
        },
      },
    ];
    expect(addableOps('image', synthetic).flatMap((g) => g.ops.map((o) => o.id))).toEqual([
      'image.with_optional_mask',
    ]);
    expect(groups.map((g) => g.category)).toEqual([
      'geometry',
      'convert',
      'adjust',
      'filter',
      'sprite',
      'paint',
      'meta',
    ]);
    expect(opCategory('palette.replace')).toBe('convert');
    expect(opCategory('audio.trim')).toBe('audioTime');
    expect(opCategory('audio.set_loop')).toBe('audioTime');
    expect(opCategory('audio.gain')).toBe('audioSignal');
    expect(opCategory('audio.resample')).toBe('audioSignal');
    expect(opCategory('image.rotate90')).toBe('geometry');
    expect(opCategory('adjust.levels')).toBe('adjust');
    expect(opCategory('filter.gaussian_blur')).toBe('filter');
  });

  it('相対の指定の操作（余白・キャンバスを合わせる・9 点のピボット）は画像のエディタで足せ、専用の欄で出す（M14 段 7）', () => {
    const ids = addableOps('image').flatMap((g) => g.ops.map((o) => o.id));
    for (const id of ['image.pad', 'image.fit_canvas', 'meta.anchor_pivot']) {
      expect(ids, id).toContain(id);
    }
    expect(controlFor(param('image.pad', 'top'))).toBe('margin');
    expect(controlFor(param('image.fit_canvas', 'width'))).toBe('canvasLength');
    expect(controlFor(param('image.fit_canvas', 'anchor'))).toBe('anchor');
    expect(controlFor(param('meta.anchor_pivot', 'anchor'))).toBe('anchor');
    expect(controlFor(param('meta.anchor_pivot', 'offset'))).toBe('point');
    expect(opCategory('image.pad')).toBe('geometry');
    expect(opCategory('meta.anchor_pivot')).toBe('meta');
  });

  it('余白とキャンバスの長さの値を読み書きする（% は比、負の余白は削る）', () => {
    expect(readMargin({ px: -3 })).toEqual({ mode: 'px', n: -3 });
    expect(readMargin({ scale: { num: 1, den: 4 } })).toEqual({ mode: 'percent', n: 25 });
    expect(makeMargin('px', 2.6)).toEqual({ px: 3 });
    expect(makeMargin('percent', 12.5)).toEqual({ scale: { num: 1, den: 8 } });
    // 約分して項を 2^16 に収める（700.5% は 1401/200）
    expect(makeMargin('percent', 700.5)).toEqual({ scale: { num: 1401, den: 200 } });
    expect(makeMargin('percent', -5)).toEqual({ scale: { num: 0, den: 1 } });
    for (const v of ['keep', 'pow2', 'longest'] as const) {
      expect(readCanvasLength(v)).toEqual({ mode: v, n: 0 });
      expect(makeCanvasLength(v, 9)).toBe(v);
    }
    expect(readCanvasLength({ multipleOf: 16 })).toEqual({ mode: 'multipleOf', n: 16 });
    expect(readCanvasLength({ px: 64 })).toEqual({ mode: 'px', n: 64 });
    expect(readCanvasLength({ scale: { num: 2, den: 1 } })).toEqual({ mode: 'percent', n: 200 });
    expect(makeCanvasLength('px', 0)).toEqual({ px: 1 });
    expect(makeCanvasLength('multipleOf', 8)).toEqual({ multipleOf: 8 });
    expect(makeCanvasLength('percent', 150)).toEqual({ scale: { num: 3, den: 2 } });
    expect(canvasDefault('px', 48)).toBe(48);
    expect(canvasDefault('multipleOf', null)).toBe(8);
    const pad = param('image.pad', 'top');
    expect(valueSummary('image.pad', pad, { px: 4 })).toBe('4 px');
    const width = param('image.fit_canvas', 'width');
    expect(valueSummary('image.fit_canvas', width, 'pow2')).toBe(editor.canvasModes.pow2);
    expect(valueSummary('image.fit_canvas', width, { multipleOf: 16 })).toBe(
      editor.canvasMultiple('16'),
    );
  });

  it('音声のエディタは音声の操作だけを「時間」「音量・チャンネル・レート」に分ける', () => {
    const groups = addableOps('audio');
    expect(groups.map((g) => [g.category, g.ops.map((o) => o.id).sort()])).toEqual([
      ['audioTime', ['audio.fade', 'audio.loop_crossfade', 'audio.set_loop', 'audio.trim']],
      [
        'audioSignal',
        [
          'audio.band_edit',
          'audio.compress',
          'audio.eq',
          'audio.gain',
          'audio.limit',
          'audio.mono',
          'audio.normalize',
          'audio.resample',
        ],
      ],
    ]);
  });

  it('既定の引数：切り抜き・キャンバスは今の出力の全体、大きさを変えるは今の幅', () => {
    const size = { w: 64, h: 32 };
    expect(defaultParams(spec('image.crop'), size)).toEqual({ rect: { x: 0, y: 0, w: 64, h: 32 } });
    expect(defaultParams(spec('image.canvas'), size)).toEqual({
      rect: { x: 0, y: 0, w: 64, h: 32 },
      fill: null,
    });
    expect(defaultParams(spec('image.resize'), size)).toEqual({
      width: { px: 64 },
      height: 'auto',
      filter: 'nearest',
    });
    // 大きさが分からなければカタログの既定値
    expect(defaultParams(spec('image.flip'), null)).toEqual({ axis: 'horizontal' });
  });
});

describe('値の形', () => {
  it('長さは px・%・自動', () => {
    expect(readLength({ px: 32 })).toEqual({ mode: 'px', n: 32 });
    expect(readLength({ scale: { num: 1, den: 2 } })).toEqual({ mode: 'percent', n: 50 });
    expect(readLength('auto')).toEqual({ mode: 'auto', n: 0 });
    expect(makeLength('px', 12.4)).toEqual({ px: 12 });
    expect(makeLength('percent', 50)).toEqual({ scale: { num: 50, den: 100 } });
    expect(makeLength('percent', 33.33)).toEqual({ scale: { num: 3333, den: 10_000 } });
    expect(makeLength('auto', 1)).toBe('auto');
  });

  it('色は 3 つ（アルファなし）か 4 つ', () => {
    expect(readColor([255, 0, 0])).toEqual([255, 0, 0, 255]);
    expect(readColor([1, 2, 3, 4])).toEqual([1, 2, 3, 4]);
    expect(readColor(null)).toBeNull();
    expect(makeColor([1, 2, 3, 4], false)).toEqual([1, 2, 3]);
    expect(makeColor([1, 2, 3, 4], true)).toEqual([1, 2, 3, 4]);
  });
});

describe('スタックの行の要約', () => {
  it('描画は本数、ほかはふだんの引数を 2 つまで', () => {
    expect(
      summarizeNode(
        node(1, 'paint.actions', { actions: [] }, { log: { field: 'actions', count: 12 } }),
      ),
    ).toBe(t.strokeCount('12'));
    expect(summarizeNode(node(2, 'image.crop', { rect: { x: 1, y: 2, w: 30, h: 20 } }))).toBe(
      t.size('30', '20'),
    );
    expect(summarizeNode(node(3, 'image.flip', { axis: 'vertical' }))).toBe('上下');
    expect(
      summarizeNode(
        node(4, 'image.convert', {
          format: 'indexed8',
          colors: 16,
          dither: 'ordered',
          matte: [0, 0, 0],
        }),
      ),
    ).toBe('パレット（256 色まで） · 16');
  });

  it('リミッターは上限（dBTP）と入力の利得。リンクは詳細に畳む', () => {
    expect(summarizeNode(node(5, 'audio.limit', { ceilingDb: -1, inputGainDb: 6 }))).toBe(
      '-1 dBTP · 6 dB',
    );
    // 書いていない引数は既定値（上限 −1 dBTP・入力の利得 0 dB）
    expect(summarizeNode(node(6, 'audio.limit', {}))).toBe('-1 dBTP · 0 dB');
    const { basic, advanced } = visibleParams(spec('audio.limit'), {});
    expect(basic.map((p) => p.key)).toEqual([
      'ceilingDb',
      'inputGainDb',
      'lookaheadMs',
      'releaseMs',
    ]);
    expect(advanced.map((p) => p.key)).toEqual(['link']);
  });
});

describe('後ろの描画', () => {
  it('選んだ操作より後ろに描画があれば真', () => {
    const doc = {
      order: [1, 2, 3],
      nodes: {
        1: node(1, 'image.crop', {}),
        2: node(2, 'paint.actions', {}),
        3: node(3, 'image.flip', {}),
      },
      outputs: [],
    };
    expect(hasLaterPaint(doc, 1)).toBe(true);
    expect(hasLaterPaint(doc, 3)).toBe(false);
    expect(hasLaterPaint(doc, 9)).toBe(false);
  });
});

describe('移せる古いバージョン（M18 段 4）', () => {
  it('今のバージョンと、今のバージョンへ値を変えずに移せる古いバージョン（`audio.eq` v1）は今のバージョンの欄で直す。ほかのバージョンは欄を出さない', () => {
    const eq = spec('audio.eq');
    expect(eq.version).toBe(2);
    expect(eq.migrated).toEqual([1]);
    expect(editableSpec('audio.eq', 2)).toBe(eq);
    expect(editableSpec('audio.eq', 1)).toBe(eq);
    // `opSpec` はバージョンをそのまま比べる（レシピの結び付けは今のバージョンだけ）
    expect(opSpec('audio.eq', 1)).toBeNull();
    // 新しすぎるバージョン・移せないバージョン・未対応の操作
    expect(editableSpec('audio.eq', 3)).toBeNull();
    expect(editableSpec('audio.gain', 0)).toBeNull();
    expect(editableSpec('no.such', 1)).toBeNull();
  });
});

describe('アニメーション（Frames）での Lift::None 画像専用操作の除外（M33a）', () => {
  it('静止画では局所トーンとかすみの除去の両方を出し、アニメーションでは adjust.dehaze 等の Lift::None 画像専用操作を除外する', () => {
    expect(opSupportsFrames(spec('adjust.local_tone'))).toBe(true);
    expect(opSupportsFrames(spec('adjust.dehaze'))).toBe(false);
    expect(opSupportsFrames(spec('adjust.auto_levels'))).toBe(false);
    expect(opSupportsFrames(spec('adjust.auto_white_balance'))).toBe(false);
    expect(opSupportsFrames(spec('image.rotate'))).toBe(false);
    expect(opSupportsFrames(spec('sprite.split_grid'))).toBe(false);
    expect(opSupportsFrames(spec('sprite.pack_grid'))).toBe(true);
    expect(opSupportsFrames(spec('image.convert'))).toBe(true);

    const stillIds = addableOps('image').flatMap((g) => g.ops.map((o) => o.id));
    expect(stillIds).toContain('adjust.local_tone');
    expect(stillIds).toContain('adjust.dehaze');

    const framesIds = addableOps('image', undefined, { frames: true }).flatMap((g) =>
      g.ops.map((o) => o.id),
    );
    expect(framesIds).toContain('adjust.local_tone');
    expect(framesIds).toContain('sprite.pack_grid');
    expect(framesIds).not.toContain('adjust.dehaze');
    expect(framesIds).not.toContain('adjust.auto_levels');
    expect(framesIds).not.toContain('adjust.auto_white_balance');
    expect(framesIds).not.toContain('image.rotate');
    expect(framesIds).not.toContain('sprite.split_grid');

    const baseRecipe: RecipeSummaryDto = {
      id: 1,
      name: 'テスト',
      description: '',
      kind: 'each',
      nodes: 2,
      ops: ['adjust.local_tone'],
      bindings: 0,
      mlInputs: [],
      preSteps: [],
      createdAt: 0,
      updatedAt: 0,
    };
    const dehazeRecipe: RecipeSummaryDto = {
      ...baseRecipe,
      id: 2,
      ops: ['adjust.local_tone', 'adjust.dehaze'],
    };
    expect(isImagePresetRecipe(baseRecipe, { frames: false })).toBe(true);
    expect(isImagePresetRecipe(baseRecipe, { frames: true })).toBe(true);
    expect(isImagePresetRecipe(dehazeRecipe, { frames: false })).toBe(true);
    expect(isImagePresetRecipe(dehazeRecipe, { frames: true })).toBe(false);
  });
});
