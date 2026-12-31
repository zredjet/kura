import { describe, expect, it } from 'vitest';

import type { EditImageNodeInfoDto, EditNodeDto } from '../../../ipc/edit';
import type { EditorDoc } from '../editorStore';
import {
  findFirstWidenNode,
  insertFormatAt,
  isGrayFormat,
  isRgbFormat,
  predictAddWiden,
} from './formatWiden';

function makeDoc(nodes: EditNodeDto[]): EditorDoc {
  return {
    order: nodes.map((n) => n.id),
    nodes: Object.fromEntries(nodes.map((n) => [n.id, n])),
    outputs: [],
  };
}

function node(id: number, op: string, enabled = true): EditNodeDto {
  return { id, op, v: 1, enabled, params: {}, log: null } as EditNodeDto;
}

describe('formatWiden（形式拡張バッジの厳密判定）', () => {
  it('Gray* / Rgb* の形式分類を正しく行う', () => {
    expect(isGrayFormat('gray8')).toBe(true);
    expect(isGrayFormat('grayA16')).toBe(true);
    expect(isGrayFormat('rgb8')).toBe(false);
    expect(isRgbFormat('rgb8')).toBe(true);
    expect(isRgbFormat('rgba16')).toBe(true);
    expect(isRgbFormat('indexed8')).toBe(false);
  });

  it('image.convert と無効ノードを除き、最初に Gray* → Rgb* へ広げる 1 ノードだけを返す', () => {
    const doc = makeDoc([
      node(1, 'adjust.exposure', true),
      node(2, 'adjust.white_balance', false),
      node(3, 'adjust.color_balance', true),
      node(4, 'adjust.curves', true),
    ]);
    const infos: EditImageNodeInfoDto[] = [
      { id: 1, inFormat: 'gray8', outFormat: 'gray8', mappableFromOutput: true },
      { id: 2, inFormat: 'gray8', outFormat: 'rgb8', mappableFromOutput: true },
      { id: 3, inFormat: 'gray8', outFormat: 'rgb8', mappableFromOutput: true },
      { id: 4, inFormat: 'rgb8', outFormat: 'rgb8', mappableFromOutput: true },
    ];
    expect(findFirstWidenNode(doc, infos)).toEqual({
      nodeId: 3,
      kind: 'grayToRgb',
      inFormat: 'gray8',
      outFormat: 'rgb8',
    });

    // image.convert による明示的変換は自動拡張バッジの対象外
    const docConvert = makeDoc([
      node(10, 'image.convert', true),
      node(11, 'adjust.color_balance', true),
    ]);
    const infosConvert: EditImageNodeInfoDto[] = [
      { id: 10, inFormat: 'gray8', outFormat: 'rgb8', mappableFromOutput: true },
      { id: 11, inFormat: 'rgb8', outFormat: 'rgb8', mappableFromOutput: true },
    ];
    expect(findFirstWidenNode(docConvert, infosConvert)).toBeNull();
  });

  it('Indexed8 → Rgba8 へ広げる最初のノードを検出する', () => {
    const doc = makeDoc([node(5, 'image.flip', true), node(6, 'filter.gaussian_blur', true)]);
    const infos: EditImageNodeInfoDto[] = [
      { id: 5, inFormat: 'indexed8', outFormat: 'indexed8', mappableFromOutput: true },
      { id: 6, inFormat: 'indexed8', outFormat: 'rgba8', mappableFromOutput: true },
    ];
    expect(findFirstWidenNode(doc, infos)).toEqual({
      nodeId: 6,
      kind: 'indexedToRgba',
      inFormat: 'indexed8',
      outFormat: 'rgba8',
    });
  });

  it('挿入位置の画素形式から「操作を追加」の事前バッジを予測する', () => {
    const infos: EditImageNodeInfoDto[] = [
      { id: 1, inFormat: 'gray8', outFormat: 'gray8', mappableFromOutput: true },
      { id: 2, inFormat: 'gray8', outFormat: 'rgb8', mappableFromOutput: true },
    ];
    expect(insertFormatAt(1, 'rgb8', infos)).toBe('gray8');
    expect(insertFormatAt(null, 'rgb8', infos)).toBe('rgb8');

    expect(predictAddWiden('adjust.white_balance', 'gray8')).toBe('grayToRgb');
    expect(predictAddWiden('adjust.curves', 'grayA16')).toBe('grayToRgb');
    expect(predictAddWiden('adjust.exposure', 'gray8')).toBeNull();
    expect(predictAddWiden('adjust.white_balance', 'rgb8')).toBeNull();

    expect(predictAddWiden('adjust.local_tone', 'indexed8')).toBe('indexedToRgba');
    expect(predictAddWiden('adjust.dehaze', 'indexed8')).toBe('indexedToRgba');
    expect(predictAddWiden('adjust.local_tone', 'gray8')).toBeNull();
    expect(predictAddWiden('adjust.dehaze', 'gray8')).toBeNull();
    expect(predictAddWiden('adjust.lut_3d', 'gray8')).toBe('grayToRgb');
    expect(predictAddWiden('adjust.lut_3d', 'grayA16')).toBe('grayToRgb');
    expect(predictAddWiden('adjust.lut_3d', 'indexed8')).toBeNull();
    expect(predictAddWiden('filter.gaussian_blur', 'indexed8')).toBe('indexedToRgba');
    expect(predictAddWiden('image.rotate', 'indexed8')).toBe('indexedToRgba');
    expect(predictAddWiden('image.flip', 'indexed8')).toBeNull();
  });
});
