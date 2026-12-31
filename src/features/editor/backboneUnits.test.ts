import { describe, expect, it } from 'vitest';

import type { EditImageNodeInfoDto, EditNodeDto, OutputSpec, PortRef } from '../../ipc/edit';
import { recipeRows } from '../recipes/recipeModel';
import {
  backboneRepIds,
  findUnitForNode,
  hasDownstreamGeometry,
  insertionBackboneIndex,
  parseBackboneUnits,
  unclaimedNodeIds,
  unitDisplayName,
  unitSummary,
} from './backboneUnits';
import type { EditorDoc } from './editorStore';
import { findFirstWidenNode, insertFormatAt } from './image/formatWiden';
import { opName } from './opsCatalog';

function mkNode(
  id: number,
  op: string,
  inputs: PortRef[],
  params: Record<string, unknown> = {},
  enabled = true,
): EditNodeDto {
  return { id, op, v: 1, enabled, inputs, params, log: null } as EditNodeDto;
}

function mkDoc(nodes: EditNodeDto[], outFrom: PortRef): EditorDoc {
  return {
    order: nodes.map((n) => n.id),
    nodes: Object.fromEntries(nodes.map((n) => [n.id, n])),
    outputs: [
      { id: 0, from: outFrom, format: { type: 'keep' }, expand: { type: 'one' } },
    ] as unknown as OutputSpec[],
  };
}

/** `Input(0)` → `mask.shape(1)` → `mask.refine(2)` ＋ `adjust.exposure(3)` → `layer.blend(4)` の標準マスク付き調整文書。 */
function maskedExposureDoc(opacity = 1): EditorDoc {
  return mkDoc(
    [
      mkNode(1, 'mask.shape', [{ from: 'input', id: 0 }], { kind: 'rect' }),
      mkNode(2, 'mask.refine', [{ from: 'node', id: 1 }], { morph: 0, feather: 4, invert: false }),
      mkNode(3, 'adjust.exposure', [{ from: 'input', id: 0 }], { ev: 1.2 }),
      mkNode(
        4,
        'layer.blend',
        [
          { from: 'input', id: 0 },
          { from: 'node', id: 3 },
          { from: 'node', id: 2 },
        ],
        { mode: 'normal', opacity, offset: { x: 0, y: 0 } },
      ),
    ],
    { from: 'node', id: 4 },
  );
}

describe('backboneUnits（メインチェーン単位の構造認識）', () => {
  it('標準のマスク付き調整ダイヤモンドを 1 単位に集約する', () => {
    const doc = maskedExposureDoc(0.75);
    const units = parseBackboneUnits(doc);

    expect(units).toHaveLength(1);
    const u = units[0]!;
    expect(u).toEqual({
      index: 0,
      repId: 4,
      kind: 'maskedAdjust',
      primaryId: 3,
      blendId: 4,
      maskPortNodeId: 2,
      refineId: 2,
      memberIds: [1, 2, 3, 4],
      hasMask: true,
    });
    expect(unitDisplayName(u, doc)).toBe(opName('adjust.exposure'));
    expect(unitSummary(u, doc)).toContain('75%');
    expect(unclaimedNodeIds(doc, units)).toEqual([]);
    expect(findUnitForNode(units, 1)?.repId).toBe(4);
    expect(findUnitForNode(units, 3)?.repId).toBe(4);
    expect(findUnitForNode(units, 4)?.repId).toBe(4);
  });

  it('不透明度が 100% のときは要約末尾に % を付けない', () => {
    const doc = maskedExposureDoc(1);
    const units = parseBackboneUnits(doc);
    expect(unitSummary(units[0]!, doc)).not.toContain('%');
  });

  it('線形・マスク付き調整・mask.fill・mask.erase が混在してもメインチェーン単位インデックスが Rust と一致する', () => {
    const doc = mkDoc(
      [
        mkNode(1, 'image.flip', [{ from: 'input', id: 0 }], { axis: 'horizontal' }),
        // マスク付き調整（露出）
        mkNode(2, 'mask.shape', [{ from: 'node', id: 1 }], { kind: 'ellipse' }),
        mkNode(3, 'mask.paint', [{ from: 'node', id: 2 }], { actions: [] }),
        mkNode(4, 'mask.refine', [{ from: 'node', id: 3 }], { morph: 2, feather: 0, invert: true }),
        mkNode(5, 'adjust.exposure', [{ from: 'node', id: 1 }], { ev: 0.5 }),
        mkNode(
          6,
          'layer.blend',
          [
            { from: 'node', id: 1 },
            { from: 'node', id: 5 },
            { from: 'node', id: 4 },
          ],
          { mode: 'normal', opacity: 1, offset: { x: 0, y: 0 } },
        ),
        // mask.fill
        mkNode(7, 'mask.shape', [{ from: 'node', id: 6 }], { kind: 'rect' }),
        mkNode(8, 'mask.refine', [{ from: 'node', id: 7 }], {
          morph: 0,
          feather: 0,
          invert: false,
        }),
        mkNode(
          9,
          'mask.fill',
          [
            { from: 'node', id: 6 },
            { from: 'node', id: 8 },
          ],
          { color: [255, 0, 0, 255], opacity: 0.8, blend: 'over' },
        ),
        // mask.erase
        mkNode(10, 'mask.shape', [{ from: 'node', id: 9 }], { kind: 'rect' }),
        mkNode(
          11,
          'mask.erase',
          [
            { from: 'node', id: 9 },
            { from: 'node', id: 10 },
          ],
          { opacity: 1 },
        ),
      ],
      { from: 'node', id: 11 },
    );

    const units = parseBackboneUnits(doc);
    expect(units.map((u) => [u.index, u.repId, u.kind, u.primaryId, u.refineId])).toEqual([
      [0, 1, 'plain', 1, null],
      [1, 6, 'maskedAdjust', 5, 4],
      [2, 9, 'maskFill', 9, 8],
      [3, 11, 'maskErase', 11, null],
    ]);
    expect(backboneRepIds(units)).toEqual([1, 6, 9, 11]);
    expect(insertionBackboneIndex(units, null)).toBe(4);
    expect(insertionBackboneIndex(units, 5)).toBe(2);
    expect(insertionBackboneIndex(units, 6)).toBe(2);
    expect(insertionBackboneIndex(units, 9)).toBe(3);
    expect(unclaimedNodeIds(doc, units)).toEqual([]);
  });

  it('非ゼロ offset の layer.blend や固定素材合成はマスク付き調整と誤認せず plain として扱う', () => {
    const offsetBlend = mkDoc(
      [
        mkNode(1, 'mask.shape', [{ from: 'input', id: 0 }]),
        mkNode(2, 'adjust.exposure', [{ from: 'input', id: 0 }]),
        mkNode(
          3,
          'layer.blend',
          [
            { from: 'input', id: 0 },
            { from: 'node', id: 2 },
            { from: 'node', id: 1 },
          ],
          { mode: 'normal', opacity: 1, offset: { x: 10, y: 0 } },
        ),
      ],
      { from: 'node', id: 3 },
    );
    const uOffset = parseBackboneUnits(offsetBlend);
    expect(uOffset).toHaveLength(1);
    expect(uOffset[0]?.kind).toBe('plain');
    expect(uOffset[0]?.hasMask).toBe(false);

    const fixedBlend = mkDoc(
      [
        mkNode(
          1,
          'layer.blend',
          [
            { from: 'input', id: 0 },
            { from: 'input', id: 1 },
          ],
          { mode: 'normal', composite: 'over', opacity: 0.5, offset: { x: 0, y: 0 } },
        ),
      ],
      { from: 'node', id: 1 },
    );
    const uFixed = parseBackboneUnits(fixedBlend);
    expect(uFixed).toHaveLength(1);
    expect(uFixed[0]?.kind).toBe('plain');
    expect(uFixed[0]?.hasMask).toBe(false);

    // M22 段 1：composite が over 以外（atop / mix）の layer.blend v2 はマスク付き調整と誤認しない
    for (const composite of ['atop', 'mix'] as const) {
      const nonOverBlend = mkDoc(
        [
          mkNode(1, 'mask.shape', [{ from: 'input', id: 0 }]),
          mkNode(2, 'adjust.exposure', [{ from: 'input', id: 0 }]),
          mkNode(
            3,
            'layer.blend',
            [
              { from: 'input', id: 0 },
              { from: 'node', id: 2 },
              { from: 'node', id: 1 },
            ],
            { mode: 'normal', composite, opacity: 1, offset: { x: 0, y: 0 } },
          ),
        ],
        { from: 'node', id: 3 },
      );
      const uNonOver = parseBackboneUnits(nonOverBlend);
      expect(uNonOver).toHaveLength(1);
      expect(uNonOver[0]?.kind).toBe('plain');
      expect(uNonOver[0]?.hasMask).toBe(false);
    }
  });

  it('共有参照されたマスクブランチはプライベート単位として誤集約せず unclaimedNodeIds で取りこぼさない', () => {
    const doc = mkDoc(
      [
        mkNode(1, 'mask.shape', [{ from: 'input', id: 0 }]),
        mkNode(2, 'adjust.exposure', [{ from: 'input', id: 0 }]),
        mkNode(
          3,
          'layer.blend',
          [
            { from: 'input', id: 0 },
            { from: 'node', id: 2 },
            { from: 'node', id: 1 },
          ],
          { mode: 'normal', opacity: 1, offset: { x: 0, y: 0 } },
        ),
        // 別の下流ノードも node 1 を共有参照している
        mkNode(
          4,
          'mask.fill',
          [
            { from: 'node', id: 3 },
            { from: 'node', id: 1 },
          ],
          { color: [0, 0, 0, 255], opacity: 1, blend: 'over' },
        ),
      ],
      { from: 'node', id: 4 },
    );
    const units = parseBackboneUnits(doc);
    expect(units.map((u) => [u.repId, u.kind])).toEqual([
      [3, 'plain'],
      [4, 'plain'],
    ]);
    expect(unclaimedNodeIds(doc, units)).toEqual([1, 2]);
  });

  it('inputs 未設定の旧線形モック文書でも線形単位へ安全にフォールバックする', () => {
    const legacyDoc = {
      order: [1, 2],
      nodes: {
        1: { id: 1, op: 'image.flip', v: 1, enabled: true, params: {} },
        2: { id: 2, op: 'adjust.exposure', v: 1, enabled: true, params: {} },
      },
      outputs: [{ from: { from: 'input' as const, id: 0 } }],
    };
    const units = parseBackboneUnits(legacyDoc);
    expect(units.map((u) => [u.index, u.repId, u.kind])).toEqual([
      [0, 1, 'plain'],
      [1, 2, 'plain'],
    ]);
  });

  it('hasDownstreamGeometry は有効な幾何・スプライト操作だけを下流幾何として検出する', () => {
    const doc = mkDoc(
      [
        mkNode(1, 'adjust.exposure', [{ from: 'input', id: 0 }]),
        mkNode(2, 'image.crop', [{ from: 'node', id: 1 }], {}, false), // 無効
        mkNode(3, 'adjust.tone', [{ from: 'node', id: 2 }]),
        mkNode(4, 'image.resize', [{ from: 'node', id: 3 }]), // 有効
      ],
      { from: 'node', id: 4 },
    );
    const units = parseBackboneUnits(doc);
    expect(hasDownstreamGeometry(units, doc, 0)).toBe(true);
    expect(hasDownstreamGeometry(units, doc, 3)).toBe(true);
    expect(hasDownstreamGeometry(units, doc, 4)).toBe(false);

    // node 4 を無効にすれば幾何操作なし
    doc.nodes[4] = { ...doc.nodes[4]!, enabled: false };
    expect(hasDownstreamGeometry(units, doc, 0)).toBe(false);
  });

  it('formatWiden はマスク付き調整ダイヤモンドで代表 blendId と outFormat を正しく返す', () => {
    const doc = maskedExposureDoc();
    const viewNodes: EditImageNodeInfoDto[] = [
      { id: 1, inFormat: 'gray8', outFormat: 'gray8', mappableFromOutput: true },
      { id: 2, inFormat: 'gray8', outFormat: 'gray8', mappableFromOutput: true },
      { id: 3, inFormat: 'gray8', outFormat: 'rgb8', mappableFromOutput: true },
      { id: 4, inFormat: 'gray8', outFormat: 'rgb8', mappableFromOutput: true },
    ];
    const widen = findFirstWidenNode(doc, viewNodes);
    expect(widen).toEqual({
      nodeId: 4,
      inFormat: 'gray8',
      outFormat: 'rgb8',
      kind: 'grayToRgb',
    });
    // selected が調整本体 (3) でも代表 (4) の outFormat を取得する
    expect(insertFormatAt(3, 'gray8', viewNodes, doc)).toBe('rgb8');
  });

  it('recipeRows は outputs を渡すとマスク付き調整を 1 行に集約し masked=true を付ける', () => {
    const doc = maskedExposureDoc(0.6);
    const nodes = doc.order.map((id) => doc.nodes[id]!);
    const rows = recipeRows(nodes, [], doc.outputs);
    expect(rows).toHaveLength(1);
    expect(rows[0]).toMatchObject({
      id: 4,
      op: 'adjust.exposure',
      name: opName('adjust.exposure'),
      enabled: true,
      masked: true,
    });
    expect(rows[0]?.summary).toContain('60%');
  });

  it('0 入力 image.blank 起点の展開済みレイヤー文書でもメインチェーン単位列を正しく抽出する（M22 段 3）', () => {
    const doc = mkDoc(
      [
        mkNode(1, 'image.blank', [], { width: 20, height: 16, format: 'rgba8' }),
        mkNode(
          2,
          'layer.blend',
          [
            { from: 'node', id: 1 },
            { from: 'input', id: 0 },
          ],
          { mode: 'normal', opacity: 1, offset: { x: 0, y: 0 }, composite: 'over' },
        ),
        mkNode(3, 'mask.shape', [{ from: 'node', id: 2 }], { kind: 'rect' }),
        mkNode(4, 'mask.refine', [{ from: 'node', id: 3 }], {
          morph: 0,
          feather: 2,
          invert: false,
        }),
        mkNode(5, 'adjust.exposure', [{ from: 'node', id: 2 }], { ev: 0.8 }),
        mkNode(
          6,
          'layer.blend',
          [
            { from: 'node', id: 2 },
            { from: 'node', id: 5 },
            { from: 'node', id: 4 },
          ],
          { mode: 'normal', opacity: 1, offset: { x: 0, y: 0 }, composite: 'over' },
        ),
        mkNode(7, 'image.crop', [{ from: 'node', id: 6 }], { x: 0, y: 0, width: 10, height: 10 }),
      ],
      { from: 'node', id: 7 },
    );

    const units = parseBackboneUnits(doc);
    // 0 入力 image.blank (id=1) はメインチェーン起点のため units には投入されない
    expect(units.map((u) => [u.index, u.repId, u.kind, u.primaryId])).toEqual([
      [0, 2, 'plain', 2],
      [1, 6, 'maskedAdjust', 5],
      [2, 7, 'plain', 7],
    ]);
    expect(backboneRepIds(units)).toEqual([2, 6, 7]);
    expect(findUnitForNode(units, 5)?.repId).toBe(6);
    expect(findUnitForNode(units, 4)?.repId).toBe(6);
    expect(hasDownstreamGeometry(units, doc, 1)).toBe(true);
    expect(hasDownstreamGeometry(units, doc, 2)).toBe(true);
    expect(unclaimedNodeIds(doc, units)).toEqual([1]);
  });

  it('M22 段 6 M4：マスクなし 2 入力調整レイヤー（通常／乗算）を hasMask=false の調整単位として集約認識する', () => {
    for (const mode of ['normal', 'multiply'] as const) {
      const doc = mkDoc(
        [
          mkNode(1, 'adjust.exposure', [{ from: 'input', id: 0 }], { ev: 1.0 }),
          mkNode(
            2,
            'layer.blend',
            [
              { from: 'input', id: 0 },
              { from: 'node', id: 1 },
            ],
            { mode, composite: 'over', opacity: 0.6, offset: { x: 0, y: 0 } },
          ),
        ],
        { from: 'node', id: 2 },
      );
      const units = parseBackboneUnits(doc);
      expect(units).toHaveLength(1);
      expect(units[0]).toEqual({
        index: 0,
        repId: 2,
        kind: 'maskedAdjust',
        primaryId: 1,
        blendId: 2,
        maskPortNodeId: null,
        refineId: null,
        memberIds: [1, 2],
        hasMask: false,
      });
      expect(unitDisplayName(units[0]!, doc)).toBe(opName('adjust.exposure'));
      expect(unitSummary(units[0]!, doc)).toContain('60%');
      expect(unclaimedNodeIds(doc, units)).toEqual([]);
    }
  });

  it('M24 段 4：選択部分の変形（外殻 mix＋role=selectionTransform 1 単位ダイヤモンド）を 1 行へ集約する', () => {
    const prev: PortRef = { from: 'input', id: 0 };
    const doc = mkDoc(
      [
        mkNode(1, 'mask.shape', [prev], { kind: 'rect' }),
        mkNode(2, 'mask.refine', [{ from: 'node', id: 1 }], {
          morph: 0,
          feather: 0,
          invert: false,
        }),
        mkNode(3, 'mask.refine', [{ from: 'node', id: 2 }], { morph: 0, feather: 0, invert: true }),
        mkNode(4, 'mask.erase', [prev, { from: 'node', id: 2 }], { opacity: 1 }),
        mkNode(5, 'mask.erase', [prev, { from: 'node', id: 3 }], { opacity: 1 }),
        mkNode(6, 'image.transform', [{ from: 'node', id: 5 }], {
          corners: [
            [0.1, 0.1],
            [0.9, 0.1],
            [0.9, 0.9],
            [0.1, 0.9],
          ],
          canvas: 'keep',
          outside: 'transparent',
          filter: 'lanczos3',
        }),
        mkNode(
          7,
          'layer.blend',
          [
            { from: 'node', id: 4 },
            { from: 'node', id: 6 },
          ],
          { mode: 'normal', composite: 'over', opacity: 1, offset: { x: 0, y: 0 } },
        ),
        {
          ...mkNode(8, 'layer.blend', [prev, { from: 'node', id: 7 }], {
            mode: 'normal',
            composite: 'mix',
            opacity: 1,
            offset: { x: 0, y: 0 },
          }),
          meta: { locked: false, role: 'selectionTransform' },
        },
      ],
      { from: 'node', id: 8 },
    );

    const units = parseBackboneUnits(doc);
    expect(units).toHaveLength(1);
    expect(units[0]).toEqual({
      index: 0,
      repId: 8,
      kind: 'selectionTransform',
      primaryId: 6,
      blendId: 8,
      maskPortNodeId: null,
      refineId: null,
      memberIds: [1, 2, 3, 4, 5, 6, 7, 8],
      hasMask: false,
    });
    expect(unitDisplayName(units[0]!, doc)).toBe('選択部分の変形');
    expect(hasDownstreamGeometry(units, doc, 0)).toBe(false);
    expect(unclaimedNodeIds(doc, units)).toEqual([]);
  });
});
