/** 音声エディタ（M13）の文言。 */
export const editorAudio = {
  label: '音声エディタ',
  wave: '編集中の音声の波形',
  waveOf: (title: string) => `編集中の音声の波形：${title}`,
  toolNames: { select: '選択', trim: '切り詰め', fade: 'フェード', loop: 'ループ' },
  toolKeys: { select: 'S', trim: 'T', fade: 'F', loop: 'R' },
  /** 上部の一行「48 kHz · 24 ビット · ステレオ · 3:12.500」（ビットは非可逆の形式では出さない）。 */
  meta: (rate: string, bits: string | null, channels: string, duration: string) =>
    [rate, bits, channels, duration].filter(Boolean).join(' · '),
  // 再生
  transport: '再生',
  play: '再生',
  stop: '止める',
  toStart: '先頭へ',
  loopAudition: 'ループを試聴',
  loopAuditionStop: '試聴を止める',
  abLabel: '聞き比べ',
  abSource: '元',
  abEdited: '編集後',
  position: (now: string, total: string) => `${now} / ${total}`,
  rateUnsupported: (n: string) => `このサンプルレート（${n} Hz）は再生できません`,
  abUnavailable: '元との対応が分からないので聞き比べられません',
  bypassUnavailable: 'この操作は外して聞けません',
  /** 音量を合わせて聞く（M17 段 6）。 */
  match: '音量を合わせて聞く',
  matchMeasuring: 'ラウドネスを計測しています…',
  matchEven: '音量はそろっています',
  matchUnmeasured: '計測できない音（無音など）があるので合わせていません',
  matchLowered: (who: string, db: string) => `${who}を ${db} 下げています`,
  matchWho: { source: '元', edited: '編集後', audition: '外した音' },
  playFailed: (reason: string) => `再生できませんでした：${reason}`,
  pcmUnavailable: '音のサンプルを取れませんでした',
  noLoop: 'ループ点がありません',
  // 切り詰め
  trimHint: '端をドラッグして範囲を決め、↵ で切り詰めます',
  trimCancel: 'やめる（esc）',
  trimConfirm: '切り詰める（↵）',
  trimWaiting: '切り詰める前の音声を表示しています…',
  trimUseParams:
    'この切り詰めの後ろに時間を変える操作があるので、枠では修正できません。右の欄で範囲を修正してください',
  start: '開始',
  end: '終了',
  // フェード・ループ
  fadeIn: 'フェードイン',
  fadeOut: 'フェードアウト',
  curve: '曲線',
  loopClear: 'ループ点を消す',
  snapZero: 'ゼロ交差に吸着',
  loopSnap: {
    button: '最適ループ点を探す',
    busy: '探索中…',
    applied: (start: string, end: string, score: string) =>
      `最適ループ点へ吸着しました（${start} – ${end}・一致度 ${score}）`,
    unchanged: '現在の位置が最適です',
    failed: (reason: string) => `最適ループ点の探索に失敗しました：${reason}`,
    stale: '編集状態が更新されたため、もう一度探索してください',
  },
  loopCrossfade: {
    button: 'シームレスループを作成',
    fadeMs: 'クロスフェード長',
    curve: '曲線',
    equalPower: '等パワー',
    linear: '直線',
    hintStartZero: '開始位置を 0 より後ろにするとクロスフェードできます',
    hintShortIntro: '開始位置がフェード長より短いため自動短縮されます',
    hintShortLoop: 'ループ長がフェード長の 2 倍より短いため自動短縮されます',
    hintShortBoth: '開始位置およびループ長が短いためフェード長は自動短縮されます',
    applied: (fadeMs: number, curve: string) =>
      `シームレスループ（${fadeMs} ms・${curve}）を作成しました`,
    updated: (fadeMs: number, curve: string) =>
      `シームレスループ（${fadeMs} ms・${curve}）を更新しました`,
  },
  // 選択
  selectionToTrim: '選択の範囲に切り詰める',
  selectionToLoop: '選択をループにする',
  /** 下のカプセルのボタンに出す短い文（読み上げ・ツールチップは上の長い文）。 */
  selectionToTrimShort: '切り詰める',
  selectionToLoopShort: 'ループにする',
  autoTrimSilence: '無音を自動トリム',
  autoTrimSilenceBusy: '無音を解析中…',
  autoTrimLessThan1Ms: '1 ms 未満',
  autoTrimMillis: (ms: number) => `${ms} ms`,
  autoTrimSeconds: (sec: string) => `${sec} 秒`,
  autoTrimApplied: (trimmed: string) => `前後の無音を ${trimmed} 自動トリムしました`,
  autoTrimAllSilent: '全体が無音のためトリムできませんでした',
  autoTrimNoChange: '前後に削る無音が見つかりませんでした',
  autoTrimFailed: (reason: string) => `無音の自動トリムに失敗しました：${reason}`,
  fadeHint: '上の角の三角をドラッグして長さを決めます',
  loopHint: '目盛りのマーカーをドラッグしてループの区間を決めます',
  // 時刻と状況
  samples: (n: string) => `${n} サンプル`,
  width: (time: string) => `表示 ${time}`,
  cursorAt: (time: string, samples: string) => `${time}（${samples} サンプル）`,
  selectionAt: (from: string, to: string, length: string) => `${from} – ${to}（${length}）`,
  peaksPending: '波形を更新しています…',
  /** 長い音声のストリーミング求解の間（M17 段 3。表示は前の内容のまま、新しい音に替わるまでの進み）。 */
  solving: (percent: string) => `変更を反映しています… ${percent}`,
  peaksBuilding: '波形を作っています…',
  timeField: (label: string) => `${label}（分:秒.ミリ秒）`,
  badTime: '「1:02.345」の形で入れてください',
  // ラウドネス
  loudnessTitle: 'ラウドネス',
  measuring: '計測しています…',
  target: '目標',
  targets: [
    { value: -23, label: '−23 LUFS（放送）' },
    { value: -24, label: '−24 LUFS' },
    { value: -16, label: '−16 LUFS' },
    { value: -14, label: '−14 LUFS（配信）' },
  ],
  diff: (d: string) => `目標との差 ${d} LU`,
  normalizeTarget: '正規化の目標',
  alignToTarget: 'この目標にそろえる',
  measureFailed: (m: string) => `ラウドネスを計測できませんでした：${m}`,
  // 失うもの
  losses: '保存で失うもの',
  lossLoop: (fmt: string) => `${fmt} ではループ点を保存できません`,
  lossMarkers: (fmt: string) => `${fmt} ではマーカーを保存できません`,
  lossLossy: (fmt: string) => `${fmt} は非可逆なので、保存すると音がわずかに変わります`,
  lossBits: (fmt: string) => `${fmt} では 16 ビットより細かいサンプルを保存できません`,
  // 形式を選ぶシートの文言は画像と共通（ja.editor の formatUnavailableTitle など）
  // 素材の設定
  assetSettingsCheckAudio:
    '長さが変わりました。試聴のループが新しい長さに合っているか確認してください',
  /** チャンネルのレーンの左上のラベル（モノラルは出さない。ステレオは L・R、3 つ目からは番号）。 */
  channelLabel: (i: number, channels: number) =>
    channels <= 1 ? '' : i === 0 ? 'L' : i === 1 ? 'R' : String(i + 1),
  zoomIn: '拡大（⌘+）',
  zoomOut: '縮小（⌘−）',
  viewWidth: '表示の幅',
  /** 右パネルの位相の欄の下の一言（直線位相のとき。M17 段 7）。`time` は「0.34 秒」「11 ミリ秒」。 */
  eqPhase: {
    ringing: (time: string) =>
      `直線位相：音の前に最大 ${time}の揺れ（前のリンギング）が出ることがあります。遅れは補っています`,
    capped: '長さの上限に届いたので、低い帯域の形が目標から少しずれます',
    seconds: (s: string) => `${s} 秒`,
    millis: (ms: number) => `${ms} ミリ秒`,
  },
  // スペクトルの面（M17 段 5）
  faces: '表示',
  faceNames: { wave: '波形', spectrum: 'スペクトル', spectrogram: 'スペクトログラム' },
  faceKeys: { wave: '⌘1', spectrum: '⌘2', spectrogram: '⌘3' },
  // スペクトログラムの面（M17 段 8）
  spectrogram: {
    /** 面の読み上げ（`title` はアイテムの名前）。 */
    of: (title: string) => `${title}のスペクトログラム`,
    face: 'スペクトログラム',
    /** 左下：見えている部分のタイルを作っている間。 */
    building: (percent: string) => `スペクトログラムを作っています… ${percent}`,
    /** 面の右上のラベル。 */
    port: '表示対象',
    portOutput: '出力',
    portSide: { input: '前', output: '後' },
    portOf: (name: string, side: 'input' | 'output') =>
      `${name}の${side === 'input' ? '前' : '後'}`,
    /** 同じ操作が 2 つ以上あるときの名前（「イコライザ 2」。`n` が 0 なら番号を付けない）。 */
    nodeName: (name: string, n: number) => (n > 0 ? `${name} ${n}` : name),
    channels: 'チャンネル',
    split: 'チャンネルを分ける',
    floor: '下限',
    floorValue: (v: number) => `下限 ${v < 0 ? '−' : ''}${Math.abs(v)} dB`,
    floorChoice: (v: number) => `${v < 0 ? '−' : ''}${Math.abs(v)} dB`,
    /** 色の凡例（「−90」［色のバー］「0 dB」）。 */
    legendLow: (v: number) => `${v < 0 ? '−' : ''}${Math.abs(v)}`,
    legendHigh: '0 dB',
    legendLabel: (v: number) => `色の凡例：${v < 0 ? '−' : ''}${Math.abs(v)} dB から 0 dB`,
    /** レーンの左の周波数の目盛り（Hz。1000 から k）。 */
    freqLabel: (f: number) => (f >= 1000 ? `${f / 1000}k` : String(f)),
  },
  // ダイナミクス（M18 段 5）
  dynamics: {
    /** 波形のレーンの右上のラベル（圧縮量の重ね）。 */
    grLabel: '圧縮量',
    /** ラベルに添える（どのレーンにも系列の最も深い量を描くとき）。 */
    grLabelWith: (note: 'midSide' | 'channels') =>
      `圧縮量（${note === 'midSide' ? 'M/S の深いほう' : 'チャンネルの深いほう'}）`,
    /** 重ねの目盛り（「−6」）。 */
    grTick: (db: number) => `−${db}`,
    /** 見えている範囲の最も深い箇所の吹き出し（`db` は「4.9」、`time` は時刻）。 */
    grDeepest: (db: string) => `圧縮量 最大 −${db} dB`,
    grVisible: '（見えている範囲）',
    /** 負の数は「−」（dB の値。小数 1 桁）。 */
    db: (v: number) =>
      !Number.isFinite(v)
        ? v < 0
          ? '−∞'
          : '∞'
        : `${v < -0.05 ? '−' : ''}${Math.abs(v).toFixed(1)}`,
    // 伝達の曲線（右パネル）
    curveInput: '入力（dB）',
    curveOutput: '出力',
    curveCompress: (threshold: string, ratio: string, knee: string) =>
      `伝達の曲線：しきい値 ${threshold} dB、比 ${ratio}、ニー ${knee} dB`,
    curveLimit: (ceiling: string, gain: string) =>
      `伝達の曲線：上限 ${ceiling} dBTP、入力の利得 ${gain} dB`,
    // メーター（再生位置、止まっていればカーソル）
    meters: 'メーター',
    meterInput: '入力',
    meterOutput: '出力',
    meterGr: '圧縮量',
    meterNone: '—',
    meterLabel: (input: string, output: string, gr: string) =>
      `入力 ${input} dB、出力 ${output} dB、圧縮量 ${gr} dB`,
    // サイドチェーン（コンプレッサーの検出の経路のフィルタ）
    sidechainNone: 'なし',
    sidechainSummary: (parts: string[]) => parts.join(' · '),
    sidechainEdit: 'スペクトルで直す',
    sidechainLegend: 'サイドチェーン（コンプレッサー）',
  },
  spectrum: {
    face: 'スペクトルの面',
    /** 左下：アナライザが出しているもの。 */
    analyzerPlaying: 'アナライザ：再生位置',
    analyzerAverage: 'アナライザ：選択の平均',
    analyzerCursor: 'アナライザ：カーソルの位置',
    measuring: '平均を計測しています…',
    /** 右下：周波数の範囲。 */
    freqRange: (lo: string, hi: string) => `${lo} – ${hi}`,
    legend: { post: '後', pre: '前', hold: '最大の保持', output: '出力', input: '入力' },
    legendLabel: '凡例',
    settings: '表示の設定',
    /** 今の値を出したボタンの読み上げ（「チャンネル：和」）。 */
    valueLabel: (name: string, value: string) => `${name}：${value}`,
    fall: '落ちる速さ',
    fallValue: (v: number) => `${v} dB/s`,
    tilt: '傾きの補正',
    tiltValue: (v: number) => (v === 0 ? 'なし' : `${v} dB/oct`),
    channel: 'チャンネル',
    channelNames: { sum: '和', mid: 'M', side: 'S' },
    channelIndex: (i: number, channels: number) =>
      channels === 2 ? (i === 0 ? 'L' : 'R') : `チャンネル ${i + 1}`,
    range: 'スペクトルの範囲',
    rangeValue: (v: number) => `${v} dB`,
    eqScale: 'イコライザの目盛り',
    eqScaleValue: (v: number) => `±${v} dB`,
    resetHold: '最大の保持を消す',
    // イコライザの点（右クリックのメニュー・ホバーの吹き出し）
    bandMenu: 'バンド',
    bandType: '型',
    bandTypes: {
      bell: 'ベル',
      lowShelf: 'ローシェルフ',
      highShelf: 'ハイシェルフ',
      lowCut: 'ローカット',
      highCut: 'ハイカット',
      notch: 'ノッチ',
      bandPass: 'バンドパス',
      tilt: 'チルト',
    },
    bandChannel: 'チャンネル',
    bandChannels: { all: 'すべて', left: 'L', right: 'R', mid: 'M', side: 'S' },
    bandOn: 'オンにする',
    bandOff: 'オフにする',
    /** ホバーの吹き出し。 */
    hoverNote: (name: string, cents: number) =>
      `${name} ${cents > 0 ? '+' : cents < 0 ? '−' : '±'}${Math.abs(cents)} セント`,
    hoverSpec: (db: string) => `スペクトル ${db}`,
    hoverCurve: (db: string) => `曲線 ${db}`,
    // バンドの表（右パネル）・カプセルの下の段
    bands: 'バンドの表',
    bandCount: (n: number, on: number) => `${n} バンドのうち ${on} が有効`,
    bandReading: (n: number, detail: string) =>
      detail ? `バンド ${n}` + '　' + detail : `バンド ${n}`,
    bandEnabled: (n: number) => `バンド ${n} を有効にする`,
    addBand: 'バンドを追加',
    bandsFull: (n: number) => `バンドは ${n} までです`,
    removeBand: 'バンドを消す',
    freq: '周波数（Hz）',
    gain: '利得（dB）',
    slope: '傾き',
    slopeValue: (v: number) => `${v} dB/oct`,
    off: 'オフ',
    // 動くバンド（ダイナミック EQ。M18 段 4。ベル・シェルフだけ）
    dynamic: 'ダイナミック',
    dynamicSwitch: '入力の大きさで利得を動かす',
    dynamicLinear: '直線位相では動かせません（最小位相にすると動かせます）',
    dynamicThreshold: 'しきい値（dB）',
    dynamicRange: '動く幅（dB。負は下げる）',
    dynamicAttack: 'アタック（ms）',
    dynamicRelease: 'リリース（ms）',
    dynamicRatio: '比',
    noBand: 'バンドを選んでいません',
    usage:
      '何もない場所をダブルクリックするとベルを追加し、ピークからドラッグするとバンドを作ります。Q を押している間は選んだバンドだけを鳴らします。外して聞いても文書は変えません',
    /** 試聴だけの重ね（M17 段 6）。 */
    bypass: '一時的に外して聞く',
    bypassPreparing: (percent: string) => `外した音を用意しています… ${percent}`,
    bypassPreparingSpoken: '外した音を用意しています。用意できるまでは外していない音を鳴らします',
    solo: 'ソロで聞く',
    soloHint: 'このバンドの帯域だけを鳴らします（面で Q を押している間も）',
    soloSpectrumOnly: 'スペクトルの面で使えます（⌘2）',
  },
  // EQ マッチ（M34a。0 新エンジン操作、`audio.eq` v2 バンドへフィット）
  eqMatch: {
    button: 'EQ マッチ…',
    title: 'EQ マッチ',
    sourceLabel: 'リファレンス音声',
    tabLibrary: 'ライブラリから選択',
    tabFile: 'ファイルを選択',
    searchPlaceholder: '音声アイテムを検索…',
    libraryLoading: '音声アイテムを読み込んでいます…',
    libraryEmpty: 'ライブラリに該当する音声アイテムがありません',
    pickFile: '音声ファイルを選択…',
    pickFileTitle: 'EQ マッチのリファレンス音声を選択',
    pickFileFilter: '音声ファイル',
    noFileSelected: 'ファイルが選択されていません',
    strength: '強さ',
    maxBands: '最大バンド数',
    selectionOnly: '選択範囲のみ解析',
    computing: 'スペクトルを解析しています…',
    previewLabel: 'EQ マッチの応答プレビュー',
    legendDiff: '目標差分',
    legendFitted: 'フィット応答',
    bandsSummary: (bands: number, active: number) => `${bands} バンド生成（有効帯域 ${active}）`,
    ratesSummary: (targetHz: number, refHz: number) =>
      `対象 ${(targetHz / 1000).toFixed(1)} kHz / リファレンス ${(refHz / 1000).toFixed(1)} kHz`,
    emptyHint: 'リファレンス音声を選ぶと、目標差分とフィット曲線を表示します',
    apply: '適用',
    cancel: 'キャンセル',
    retry: '再試行',
    computeFailed: 'EQ マッチの計算に失敗しました',
    staleNotice: '編集状態が更新されたため、EQ マッチを再計算してください',
    applyFailed: 'EQ マッチを適用できませんでした',
    appliedNotice: (bands: number) => `EQ マッチ（${bands} バンド）を適用しました`,
  },
  // スペクトログラム帯域選択・帯域消しゴム（M34a。`audio.band_edit` v1）
  bandEdit: {
    toolLabel: 'スペクトログラムのツール',
    toolTime: '時間選択',
    toolBand: '帯域選択（消しゴム）',
    toolBandShort: '帯域選択',
    toolBandKey: 'E',
    presetErase: '消去 −120 dB',
    presetCut24: '−24 dB',
    presetCut12: '−12 dB',
    gain: '利得',
    featherMs: '時間フェザー',
    featherOct: '周波数フェザー',
    channel: 'チャンネル',
    apply: '帯域を適用',
    clear: '選択解除',
    hint: 'スペクトログラム上をドラッグして時間×周波数帯域を選択（Esc で解除）',
    allChannelsIndicator: '全チャンネル対象',
    aboveFreqMaxNotice: '30 kHz 以下のみ編集できます',
    clampedFreqHint: '上限 30 kHz に収めました',
    shortDurationHint: '選択区間が 1 ホップより短いため、周辺フレームへ広がります',
    regionsLabel: '帯域領域の一覧',
    regionCount: (n: number, max: number) => `${n} / ${max} 領域`,
    regionsFull: (max: number) => `帯域領域は ${max} 個までです`,
    regionsEmpty: 'スペクトログラム面（⌘3）の帯域選択（E）から領域を追加できます',
    removeRegion: '領域を消す',
    appliedNotice: '帯域編集を適用しました',
    channels: { all: 'すべて', left: 'L', right: 'R', mid: 'M', side: 'S' },
  },
} as const;
