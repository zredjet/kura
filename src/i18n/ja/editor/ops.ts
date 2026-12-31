/** 9 点の基準の名前（`image.fit_canvas`・`meta.anchor_pivot` の `anchor`。bindings の値の名前がキー）。 */
const ANCHOR_LABELS = {
  topLeft: '左上',
  top: '上',
  topRight: '右上',
  left: '左',
  center: '中央',
  right: '右',
  bottomLeft: '左下',
  bottom: '下',
  bottomRight: '右下',
};

/** エディタの操作カタログ・分類・単位の文言。 */
export const editorOps = {
  opsEmpty: 'まだ操作はありません',
  /**
   * 操作の文言（キーは bindings の `EDIT_OPS` の ID）：名前・引数の名前（`params`。キーは引数の `key`）・列挙の値の名前
   * （`values[key][value]`）。カタログのすべての操作・引数・列挙の値に文言があることを Editor.test.tsx が確認する。
   */
  ops: {
    'adjust.auto_levels': {
      name: '自動レベル補正',
      params: { clip: 'クリップ', perChannel: 'チャンネルごと' },
    },
    'adjust.auto_white_balance': {
      name: '自動ホワイトバランス',
      params: { amount: '強さ' },
    },
    'adjust.channel_mixer': {
      name: 'チャンネルミキサー',
      params: {
        mode: 'モード',
        red: 'レッドの出力',
        green: 'グリーンの出力',
        blue: 'ブルーの出力',
        gray: 'グレーの出力',
      },
      values: { mode: { color: 'カラー', monochrome: 'モノクロ' } },
    },
    'adjust.color_balance': {
      name: 'カラーバランス',
      params: {
        shadowsCyanRed: 'シャドウ：シアン–レッド',
        shadowsMagentaGreen: 'シャドウ：マゼンタ–グリーン',
        shadowsYellowBlue: 'シャドウ：イエロー–ブルー',
        midtonesCyanRed: '中間：シアン–レッド',
        midtonesMagentaGreen: '中間：マゼンタ–グリーン',
        midtonesYellowBlue: '中間：イエロー–ブルー',
        highlightsCyanRed: 'ハイライト：シアン–レッド',
        highlightsMagentaGreen: 'ハイライト：マゼンタ–グリーン',
        highlightsYellowBlue: 'ハイライト：イエロー–ブルー',
        preserveLuminosity: '輝度を保つ',
      },
    },
    'adjust.curves': {
      name: 'トーンカーブ',
      params: { master: '全体', red: 'レッド', green: 'グリーン', blue: 'ブルー' },
    },
    'adjust.dehaze': {
      name: 'かすみの除去',
      params: { amount: '強さ', radius: '半径' },
    },
    'adjust.exposure': { name: '露出', params: { ev: '露出' } },
    'adjust.hsl': {
      name: '色相・彩度・明度',
      params: {
        mode: 'モード',
        hue: '色相',
        saturation: '彩度',
        colorHue: '色付けの色相',
        colorSaturation: '色付けの彩度',
        lightness: '明度',
      },
      values: { mode: { adjust: '調整', colorize: '色付け' } },
    },
    'adjust.invert': { name: '階調の反転', params: {} },
    'adjust.levels': {
      name: 'レベル補正',
      params: { master: '全体', red: 'レッド', green: 'グリーン', blue: 'ブルー' },
    },
    'adjust.local_tone': {
      name: '局所トーン',
      params: {
        clarity: '明瞭度',
        shadows: 'シャドウ',
        highlights: 'ハイライト',
        radius: '半径',
      },
    },
    'adjust.lut_3d': {
      name: '3D LUT',
      params: {
        intensity: '強さ',
        colorSpace: '色空間',
      },
      values: {
        colorSpace: {
          working: '作業色空間',
          srgb: 'sRGB',
          displayP3: 'Display P3',
        },
      },
    },
    'adjust.posterize': { name: 'ポスタリゼーション', params: { levels: '階調の数' } },
    'adjust.threshold': { name: '2 値化', params: { level: 'しきい値' } },
    'adjust.tone': {
      name: 'トーン',
      params: {
        brightness: '明るさ',
        contrast: 'コントラスト',
        highlights: 'ハイライト',
        shadows: 'シャドウ',
        whites: '白レベル',
        blacks: '黒レベル',
      },
    },
    'adjust.vibrance': {
      name: '自然な彩度',
      params: { vibrance: '自然な彩度', saturation: '彩度' },
    },
    'adjust.white_balance': {
      name: 'ホワイトバランス',
      params: { temperature: '色温度', tint: '色かぶり' },
    },
    'audio.band_edit': {
      name: '帯域編集',
      params: { fftSize: 'FFT サイズ', regions: '帯域領域' },
    },
    'audio.compress': {
      name: 'コンプレッサー',
      params: {
        style: 'スタイル',
        detection: '検出',
        thresholdDb: 'しきい値',
        ratio: '比',
        kneeDb: 'ニー',
        rangeDb: '圧縮量の上限',
        attackMs: 'アタック',
        releaseMs: 'リリース',
        holdMs: 'ホールド',
        lookaheadMs: '先読み',
        link: 'チャンネルのリンク',
        midSide: 'M・S で処理',
        sidechain: 'サイドチェーンのフィルタ',
        mix: '混ぜる割合',
        gainDb: '出力の利得',
      },
      values: {
        style: { clean: 'クリーン', punch: 'パンチ', opto: 'オプト' },
        detection: { peak: 'ピーク', rms: '実効値' },
      },
    },
    'audio.eq': {
      name: 'イコライザ',
      params: { bands: 'バンド', phase: '位相', gainDb: '出力の利得' },
      values: { phase: { minimum: '最小位相', linear: '直線位相' } },
    },
    'audio.fade': {
      name: 'フェード',
      params: { fadeIn: 'フェードイン', fadeOut: 'フェードアウト', curve: '曲線' },
      values: { curve: { linear: '直線', equalPower: '等パワー' } },
    },
    'audio.gain': { name: '音量', params: { db: '利得' } },
    'audio.limit': {
      name: 'リミッター',
      params: {
        ceilingDb: '上限',
        inputGainDb: '入力の利得',
        lookaheadMs: '先読み',
        releaseMs: 'リリース',
        link: 'チャンネルのリンク',
      },
    },
    'audio.loop_crossfade': {
      name: 'ループクロスフェード',
      params: {
        loop: 'ループの区間',
        fadeMs: 'クロスフェード長',
        curve: '曲線',
      },
      values: { curve: { equalPower: '等パワー', linear: '直線' } },
    },
    'audio.mono': { name: 'モノラル', params: {} },
    'audio.normalize': {
      name: 'ラウドネスをそろえる',
      params: { target: '目標', peakLimit: 'ピークの上限' },
    },
    'audio.resample': { name: 'サンプルレートを変える', params: { rate: 'サンプルレート' } },
    'audio.set_loop': { name: 'ループ点', params: { loop: 'ループの区間' } },
    'audio.trim': { name: '切り詰め', params: { start: '開始', end: '終了' } },
    'color.convert': {
      name: '色空間の変換',
      params: { target: '変換先' },
      values: {
        target: {
          srgb: 'sRGB',
          displayP3: 'Display P3',
          adobeRgb: 'Adobe RGB (1998)',
          proPhoto: 'ProPhoto RGB',
        },
      },
    },
    'filter.gaussian_blur': { name: 'ガウスぼかし', params: { radius: '半径' } },
    'filter.noise': { name: 'ノイズ', params: { amount: '量', monochrome: 'モノクロ' } },
    'filter.unsharp_mask': {
      name: 'アンシャープマスク',
      params: { amount: '量', radius: '半径', threshold: 'しきい値' },
    },
    'filter.vignette': {
      name: 'ビネット',
      params: { amount: '強さ', midpoint: '中間点', roundness: '丸さ', feather: 'ぼかし幅' },
    },
    'image.blank': {
      name: '空白の画像',
      params: { width: '幅', height: '高さ', format: '形式', color: '色' },
      values: {
        format: {
          gray8: 'グレー 8 ビット',
          grayA8: 'グレー＋アルファ 8 ビット',
          rgb8: 'RGB 8 ビット',
          rgba8: 'RGBA 8 ビット',
          gray16: 'グレー 16 ビット',
          grayA16: 'グレー＋アルファ 16 ビット',
          rgb16: 'RGB 16 ビット',
          rgba16: 'RGBA 16 ビット',
        },
      },
    },
    'image.canvas': {
      name: 'キャンバスの大きさ',
      params: { rect: '新しいキャンバス', fill: '広げた部分の色' },
    },
    'image.convert': {
      name: '画素の形式',
      params: { format: '形式', colors: '色の数', dither: 'ディザ', matte: '下地の色' },
      values: {
        format: {
          gray8: 'グレー 8 ビット',
          grayA8: 'グレー＋アルファ 8 ビット',
          rgb8: 'RGB 8 ビット',
          rgba8: 'RGBA 8 ビット',
          gray16: 'グレー 16 ビット',
          grayA16: 'グレー＋アルファ 16 ビット',
          rgb16: 'RGB 16 ビット',
          rgba16: 'RGBA 16 ビット',
          indexed8: 'パレット（256 色まで）',
        },
        dither: { none: 'なし', ordered: '規則的', errorDiffusion: '誤差拡散' },
      },
    },
    'image.crop': { name: '切り抜き', params: { rect: '範囲' } },
    'image.fit_canvas': {
      name: 'キャンバスを合わせる',
      params: {
        width: '幅',
        height: '高さ',
        anchor: '基準',
        fill: '広げた部分の色',
        allowCrop: '画像より小さければ切る',
      },
      values: { anchor: ANCHOR_LABELS },
    },
    'image.flip': {
      name: '反転',
      params: { axis: '向き' },
      values: { axis: { horizontal: '左右', vertical: '上下' } },
    },
    'image.pad': {
      name: '余白',
      params: { top: '上', right: '右', bottom: '下', left: '左', fill: '足した部分の色' },
    },
    'image.liquify': {
      name: 'ゆがみ',
      params: {
        strokes: 'ストローク',
        filter: '補間',
        edge: '端の扱い',
        scaleLevel: 'プレビューレベル',
      },
      values: {
        filter: { nearest: '最近傍', bilinear: 'バイリニア', lanczos3: 'Lanczos3' },
        edge: { clamp: '端を延ばす', transparent: '透明' },
      },
    },
    'image.perspective': {
      name: '遠近の補正',
      params: {
        mode: '補正方法',
        vertical: '垂直',
        horizontal: '水平',
        aspect: '縦横比',
        quad: '4 点',
        canvas: 'キャンバス',
        filter: '補間',
        size: '大きさ',
      },
      values: {
        mode: { sliders: 'スライダー', quad: '4 点指定' },
        canvas: { crop: '切り抜く', keep: '大きさを保つ', expand: '広げる' },
        filter: { nearest: '最近傍', bilinear: 'バイリニア', lanczos3: 'Lanczos3' },
      },
    },
    'image.resize': {
      name: '大きさを変える',
      params: { width: '幅', height: '高さ', filter: '補間' },
      values: {
        filter: {
          nearest: '最近傍',
          box: 'ボックス',
          bilinear: 'バイリニア',
          lanczos3: 'Lanczos3',
        },
      },
    },
    'image.rotate': {
      name: '傾き・回転',
      params: { angle: '角度', canvas: 'キャンバス', filter: '補間', size: '大きさ' },
      values: {
        canvas: { crop: '切り抜く', keep: '大きさを保つ', expand: '広げる' },
        filter: { nearest: '最近傍', bilinear: 'バイリニア', lanczos3: 'Lanczos3' },
      },
    },
    'image.rotate90': {
      name: '90° 回転',
      params: { turn: '向き' },
      values: { turn: { cw: '右に 90°', ccw: '左に 90°', half: '180°' } },
    },
    'image.transform': {
      name: '自由変形',
      params: {
        corners: '4 隅',
        canvas: 'キャンバス',
        outside: '外側の扱い',
        filter: '補間',
        previewBounds: 'プレビュー範囲',
      },
      values: {
        canvas: { expand: '広げる', keep: '大きさを保つ' },
        outside: { transparent: '透明', clamp: '端を延ばす', mask: 'マスク' },
        filter: { nearest: '最近傍', bilinear: 'バイリニア', lanczos3: 'Lanczos3' },
      },
    },
    'image.trim_alpha': {
      name: '透明な余白を切る',
      params: { threshold: 'しきい値', mode: 'コマの扱い' },
      values: { mode: { union: 'まとめて切る', perFrame: 'コマごとに切る' } },
    },
    'image.warp': {
      name: 'ワープ',
      params: {
        cols: '横の分割数',
        rows: '縦の分割数',
        points: '制御点',
        canvas: 'キャンバス',
        outside: '外側の扱い',
        filter: '補間',
        previewBounds: 'プレビュー範囲',
        previewLevel: 'プレビューレベル',
      },
      values: {
        canvas: { expand: '広げる', keep: '大きさを保つ' },
        outside: { transparent: '透明', clamp: '端を延ばす', mask: 'マスク' },
        filter: { nearest: '最近傍', bilinear: 'バイリニア', lanczos3: 'Lanczos3' },
      },
    },
    'layer.blend': {
      name: '合成',
      params: {
        mode: '合成モード',
        opacity: '不透明度',
        offset: '位置',
        composite: '合成方式',
      },
      values: {
        mode: {
          normal: '通常',
          darken: '比較（暗）',
          multiply: '乗算',
          colorBurn: '焼き込みカラー',
          linearBurn: '焼き込み（リニア）',
          lighten: '比較（明）',
          screen: 'スクリーン',
          colorDodge: '覆い焼きカラー',
          linearDodge: '覆い焼き（リニア・加算）',
          overlay: 'オーバーレイ',
          softLight: 'ソフトライト',
          hardLight: 'ハードライト',
          difference: '差の絶対値',
          exclusion: '除外',
          subtract: '減算',
          divide: '除算',
          hue: '色相',
          saturation: '彩度',
          color: 'カラー',
          luminosity: '輝度',
        },
        composite: {
          over: '重ねる',
          atop: 'クリッピング',
          mix: '補間',
        },
      },
    },
    'layer.effects': {
      name: 'レイヤー効果',
      params: {
        stroke: '境界線',
        dropShadow: 'ドロップシャドウ',
        outerGlow: '外側光彩',
        innerGlow: '内側光彩',
        previewPad: 'プレビュー余白',
      },
    },
    'mask.color_range': {
      name: '色域マスク',
      params: {
        color: '基準色',
        tolerance: '許容差',
        softness: '滑らかさ',
        format: '形式',
      },
      values: { format: { gray8: 'グレー 8 ビット', gray16: 'グレー 16 ビット' } },
    },
    'mask.combine': {
      name: 'マスクを組み合わせる',
      params: { mode: '組み合わせ' },
      values: { mode: { add: '足す', subtract: '引く', intersect: '重なり' } },
    },
    'mask.erase': {
      name: '選択範囲を消す',
      params: { opacity: '不透明度' },
    },
    'mask.fill': {
      name: '選択範囲を塗る',
      params: { color: '色', opacity: '不透明度', blend: '塗り方' },
      values: { blend: { over: '重ねる', replace: '置き換え' } },
    },
    'mask.paint': {
      name: 'マスクをブラシで描く',
      params: { actions: '描いたもの' },
    },
    'mask.refine': {
      name: 'マスクを整える',
      params: { morph: '広げる／狭める', feather: '境界のぼかし', invert: '反転' },
    },
    'mask.shape': {
      name: '図形マスク',
      params: {
        kind: '形',
        rect: '範囲',
        path: 'パス',
        fillRule: '塗り規則',
        antialias: 'アンチエイリアス',
        format: '形式',
      },
      values: {
        kind: { empty: '空', rect: '矩形', ellipse: '楕円', path: 'パス' },
        fillRule: { nonzero: '非ゼロ', evenodd: '偶奇' },
        format: { gray8: 'グレー 8 ビット', gray16: 'グレー 16 ビット' },
      },
    },
    'mask.wand': {
      name: '自動選択マスク',
      params: {
        at: '起点',
        tolerance: '許容差',
        connectivity: 'つながり',
        contiguous: '隣接のみ',
        format: '形式',
      },
      values: {
        connectivity: { four: '4 方向', eight: '8 方向' },
        format: { gray8: 'グレー 8 ビット', gray16: 'グレー 16 ビット' },
      },
    },
    'meta.anchor_pivot': {
      name: 'ピボット（基準）',
      params: { anchor: '基準', offset: 'ずれ' },
      values: { anchor: ANCHOR_LABELS },
    },
    'meta.set_grid': { name: '格子', params: { grid: '格子' } },
    'meta.set_pivot': { name: 'ピボット', params: { pivot: 'ピボット' } },
    'paint.actions': { name: '描画', params: { actions: '描いたもの' } },
    'palette.replace': { name: 'パレットの色を替える', params: { entries: '置き換える色' } },
    'sprite.pack_grid': {
      name: 'コマを並べる',
      params: { columns: '列の数', gapX: '間隔 X', gapY: '間隔 Y', fill: '空きの色' },
    },
    'sprite.split_grid': {
      name: 'コマに分ける',
      params: { grid: '格子', durationMs: 'コマの長さ', skipEmpty: '空のセルを除く' },
    },
    'shape.render': {
      name: '図形',
      params: {
        shape: '図形',
        fill: '塗り',
        stroke: '線',
        scaleLevel: 'プレビューレベル',
      },
      values: {
        shape: {
          rect: '矩形',
          roundedRect: '角丸矩形',
          ellipse: '楕円',
          polygon: '多角形',
          star: '星',
          line: '線',
          arrow: '矢印',
          path: 'パス',
        },
      },
    },
    'text.render': {
      name: '文字',
      params: {
        text: '文字',
        faceIndex: '書体番号',
        fallbackFaceIndices: '補助書体番号',
        fontSize: '大きさ',
        writingMode: '書字方向',
        layout: '配置',
        boxExtent: 'ボックス幅',
        align: '揃え',
        lineHeight: '行間',
        letterSpacing: '字間',
        underline: '下線',
        strikethrough: '打消し線',
        variations: '可変フォント軸',
        fill: '塗り',
        stroke: '縁取り',
        scaleLevel: 'プレビューレベル',
      },
      values: {
        writingMode: { horizontal: '横書き', vertical: '縦書き' },
        layout: { point: 'ポイント', box: 'ボックス' },
        align: { start: '先頭揃え', center: '中央揃え', end: '末尾揃え' },
      },
    },
  } as Record<
    string,
    {
      name: string;
      params: Record<string, string>;
      values?: Record<string, Record<string, string>>;
    }
  >,
  /** 「操作を追加」の分類。 */
  opCategories: {
    geometry: '画像の幾何',
    convert: '画像の変換',
    adjust: '画像の調整',
    filter: '画像の効果',
    sprite: 'スプライト',
    paint: '描画',
    audioTime: '時間',
    audioSignal: '音量・チャンネル・レート',
    meta: 'メタデータ',
    other: 'その他',
  },
  /** 引数の単位（bindings の `Unit`）。 */
  units: {
    none: '',
    px: 'px',
    percent: '%',
    degrees: '°',
    db: 'dB',
    dbTp: 'dBTP',
    lufs: 'LUFS',
    ms: 'ms',
    samples: 'サンプル',
    hz: 'Hz',
    times: '倍',
    ev: 'EV',
  } as Record<string, string>,
} as const;
