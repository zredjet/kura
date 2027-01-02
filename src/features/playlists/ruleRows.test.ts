import { describe, expect, it } from 'vitest';

import { QUERY_FIELD_NAMES } from '../../ipc/queryConstants';
import { fromClause, newRow, type RuleRow, toClause } from './ruleRows';

const rows: [RuleRow, string][] = [
  [{ field: 'rating', op: 'ge', value: 4 }, '評価>=4'],
  [{ field: 'rating', op: 'eq', value: 0 }, '評価=0'],
  [{ field: 'kind', op: 'has', value: ['image', 'video'] }, '種類:画像,動画'],
  [{ field: 'kind', op: 'only', value: ['video'] }, '種類=動画'],
  [{ field: 'tags', op: 'all', value: ['夕景', '作者:もりの'] }, '夕景 作者:もりの'],
  [{ field: 'tags', op: 'any', value: ['海', '夜 景'] }, '(海 | "夜 景")'],
  [{ field: 'tags', op: 'none', value: ['未整理', 'ラフ'] }, '-未整理 -ラフ'],
  [{ field: 'duration', op: 'gt', minutes: 20 }, '長さ>20分'],
  [{ field: 'played', op: 'before', days: 7 }, '(再生:7日以上前 | 再生:未)'],
  [{ field: 'played', op: 'within', days: 3 }, '再生:3日以内'],
  [{ field: 'added', op: 'within', days: 30 }, '追加:30日以内'],
  [{ field: 'folder', op: 'out', path: '写真/2026 旅行' }, '-フォルダ:"写真/2026 旅行"'],
  [{ field: 'name', op: 'has', text: 'IMG_' }, '名前:IMG_'],
  [{ field: 'query', text: '撮影:2026-10 向き:縦' }, '撮影:2026-10 向き:縦'],
];

describe('ルールの行と検索の文字列', () => {
  it.each(rows)('%o ⇄ %s', (row, clause) => {
    expect(toClause(row)).toBe(clause);
    expect(fromClause(clause)).toEqual(row);
  });

  it('未再生だけの行', () => {
    expect(toClause({ field: 'played', op: 'never', days: 7 })).toBe('再生:未');
    expect(fromClause('再生:未')).toMatchObject({ field: 'played', op: 'never' });
  });

  it('内容が空なら空の文字列', () => {
    expect(toClause(newRow('tags'))).toBe('');
    expect(toClause({ field: 'kind', op: 'has', value: [] })).toBe('');
    expect(toClause(newRow('folder'))).toBe('');
  });

  it('実フォルダ「なし」「none」を強制引用し、未引用は検索式行に残す（M28-1）', () => {
    expect(toClause({ field: 'folder', op: 'in', path: 'なし' })).toBe('フォルダ:"なし"');
    expect(toClause({ field: 'folder', op: 'out', path: 'なし' })).toBe('-フォルダ:"なし"');
    expect(toClause({ field: 'folder', op: 'in', path: 'none' })).toBe('フォルダ:"none"');
    expect(toClause({ field: 'folder', op: 'out', path: 'NONE' })).toBe('-フォルダ:"NONE"');

    // 引用符付きは実フォルダ行として往復復元される
    expect(fromClause('フォルダ:"なし"')).toEqual({ field: 'folder', op: 'in', path: 'なし' });
    expect(fromClause('-フォルダ:"なし"')).toEqual({ field: 'folder', op: 'out', path: 'なし' });
    expect(fromClause('folder:"none"')).toEqual({ field: 'folder', op: 'in', path: 'none' });
    expect(fromClause('-folder:"NONE"')).toEqual({ field: 'folder', op: 'out', path: 'NONE' });

    // 未引用の なし / none は FolderSpec::None のため検索式行へフォールスルーする
    for (const raw of [
      'フォルダ:なし',
      '-フォルダ:なし',
      'folder:none',
      'folder:NONE',
      '-folder:none',
    ]) {
      expect(fromClause(raw), raw).toEqual({ field: 'query', text: raw });
    }

    // 複合クエリ・|・空引用・全角引用符は単一フォルダ行に破壊しない
    for (const raw of [
      'フォルダ:なし 評価>=4',
      'folder:none 種類:動画',
      'フォルダ:なし | タグ数:0',
      'folder:"a" | folder:"b"',
      'フォルダ:""',
      'フォルダ:”なし”',
    ]) {
      expect(fromClause(raw), raw).toEqual({ field: 'query', text: raw });
    }
  });

  it('種類の行は再生できる種類（画像・動画・音楽）だけで、並びは種類の表の順', () => {
    expect(toClause(newRow('kind'))).toBe('種類:画像,動画,音楽');
    // 前のバージョンで保存した並びも行に戻る
    expect(fromClause('種類:画像,音楽,動画')).toEqual({
      field: 'kind',
      op: 'has',
      value: ['image', 'video', 'audio'],
    });
    // フォント・3D はスマートの候補にならないので、行にせず検索式のまま
    expect(fromClause('種類:フォント')).toEqual({ field: 'query', text: '種類:フォント' });
    expect(fromClause('種類=画像,3D')).toEqual({ field: 'query', text: '種類=画像,3D' });
  });

  it('決まった形でない条件は検索式の行', () => {
    expect(fromClause('評価>=4 海')).toEqual({ field: 'query', text: '評価>=4 海' });
    expect(fromClause('(海 | 評価>=3)')).toEqual({ field: 'query', text: '(海 | 評価>=3)' });
    expect(fromClause('-種類:動画')).toEqual({ field: 'query', text: '-種類:動画' });
  });

  it('素材のフィールド（M11）はタグの行にしない', () => {
    // フィールドの名前は Rust の表（bindings の QUERY_FIELD_NAMES）で見分ける
    expect(fromClause('透過:あり')).toEqual({ field: 'query', text: '透過:あり' });
    expect(fromClause('ループ:あり ドット絵:あり')).toEqual({
      field: 'query',
      text: 'ループ:あり ドット絵:あり',
    });
    expect(fromClause('-透過:あり')).toEqual({ field: 'query', text: '-透過:あり' });
    expect(fromClause('(海 | アニメ:あり)')).toEqual({
      field: 'query',
      text: '(海 | アニメ:あり)',
    });
    // どのフィールドの名前も、名前空間付きのタグとしては読まない（フォルダ・名前などは専用の行になる）
    for (const { names } of QUERY_FIELD_NAMES) {
      for (const name of names) {
        expect(fromClause(`${name}:x`).field, name).not.toBe('tags');
        expect(fromClause(`海 ${name}:x`).field, name).not.toBe('tags');
      }
    }
    // 名前空間付きのタグは今までどおりタグの行
    expect(fromClause('作者:もりの 透過')).toEqual({
      field: 'tags',
      op: 'all',
      value: ['作者:もりの', '透過'],
    });
  });
});
