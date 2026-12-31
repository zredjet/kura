# フィクスチャ（他のツールで作ったファイル）

自前のエンコーダでは作れない形（非可逆の WebP、libjpeg のプログレッシブ、ImageMagick の PSD など）を読む確認に使う。
`tests/fixtures.rs` が他の実装の読み取り（参照の PNG）と照合し、`tests/codec_golden.rs` が自前のデコーダの値を凍結する
（`FileGen::Fixture`）。

- **消さない・変えない**（`scripts/check-goldens-append-only.sh` が見る）。足すときは新しい名前で。
- 作ったときのツール：macOS 26.7（sips）、ImageMagick 7.1.2-32 Q16-HDRI、libwebp 1.6.0（cwebp・dwebp・img2webp）、libjpeg-turbo 3.2.0（djpeg）。
- 元の画像：`src-rgb.png` は `magick -seed 7 -size 40x30 plasma:fractal`、`src-rgba.png` は赤→青のグラデーションに、
  白→透明のグラデーションのアルファを付けたもの。どちらも 8 ビットにしてから使う（`src8.png`・`srca8.png`）。

| ファイル | 作り方 | 参照 |
|---|---|---|
| `psd-rgb8.psd` | `magick src-rgb.png -depth 8 psd-rgb8.psd` | `psd-rgb8.sips.png`（`sips -s format png`） |
| `psd-rgb8-raw.psd` | 同上に `-compress None` | `psd-rgb8-raw.sips.png` |
| `psd-rgba8.psd` | `magick src-rgba.png -depth 8 psd-rgba8.psd`（合成は下塗りなし、層の数は −1） | `psd-rgba8.source.png`（元の画像。sips は乗算済みのような値を出すので使わない） |
| `psd-gray8.psd` | `magick src-rgb.png -depth 8 -colorspace Gray` | `psd-gray8.sips.png` |
| `psd-indexed.psd` | `magick src-rgb.png -depth 8 -colors 16 -type Palette`（`-depth 8` がないと Q16 版は 16 ビットの番号を書く壊れたファイルになる） | `psd-indexed.sips.png` |
| `psd-rgb16.psd` | `magick src-rgb.png -depth 16` | `psd-rgb16.magick.png`（`magick 'psd-rgb16.psd[0]' -depth 16`。sips は 16 ビットの PSD を読めなかった） |
| `psb-rgb8.psb` | `magick src8.png -depth 8 psb-rgb8.psb`（拡張子で PSB になる） | `psb-rgb8.sips.png`（`sips -s format png`） |
| `psb-rgba8.psb` | `magick srca8.png -depth 8 psb-rgba8.psb` | `psb-rgba8.source.png`（元の画像 `srca8.png`） |
| `psd-cmyk.psd` | `magick src-rgb.png -colorspace CMYK` | 読めない（`Unsupported`）こと |
| `webp-lossy.webp` | `cwebp -q 75 src8.png` | `webp-lossy.dwebp.png`（`dwebp`） |
| `webp-lossy-alpha.webp` | `cwebp -q 75 -alpha_q 100 srca8.png` | `webp-lossy-alpha.dwebp.png` |
| `webp-anim.webp` | `img2webp -loop 3 -lossless f1.png -d 120 f2.png -d 80 -lossy -q 70 f3.png`（f1：透明に赤い四角、f2：半透明の緑の四角、f3：src8） | `webp-anim.magick-{0,1,2}.png`（`magick webp-anim.webp -coalesce`。最初のフレームの外側は ImageMagick だけが不透明な黒にする） |
| `jpeg-progressive.jpg` | `magick src8.png -quality 85 -interlace Plane` | `jpeg-progressive.djpeg.png`（`djpeg` の PPM を PNG に） |
| `jpeg-gray.jpg` | `magick src8.png -quality 90 -colorspace Gray` | `jpeg-gray.djpeg.png` |
| `jpeg-422.jpg` | `magick src8.png -quality 90 -sampling-factor 2x1` | `jpeg-422.djpeg.png` |
| `jpeg-restart.jpg` | `magick src8.png -quality 90 -define jpeg:restart-interval=1` | `jpeg-restart.djpeg.png` |
| `jpeg-cmyk.jpg` | `magick src8.png -quality 90 -colorspace CMYK` | 読めない（`Unsupported`）こと |

照合した結果（`tests/fixtures.rs`）：PSD・PSB と非可逆の WebP は参照とちょうど同じ、アニメの WebP は描いた範囲で同じ、
JPEG は libjpeg-turbo と IDCT・間引きの戻し方が違うので 1〜7 段の差（値そのものはデコーダのゴールデンで凍結する）。

## 音声（段 6）

自前のエンコーダがない形式（MP3・AAC・ALAC・Vorbis・Opus）と、他の実装が書いた FLAC・AIFF を読む確認に使う。
`tests/fixtures.rs` が、可逆の形式は元の WAV とちょうど同じ値か、非可逆の形式は他のデコーダの読み取り（16 ビットに
丸めて FLAC で保存した参照）と長さがちょうど同じで値が 60 dB 以上の比で近いかを照合する。再現できるデコーダ（FLAC・
ALAC・AIFF・MP3）の値は `tests/codec_golden.rs` で凍結する。

- 作ったときのツール：SoX 14.4.2、flac 1.5.0、LAME 4.0、FFmpeg 9.0.2、macOS 26.7 の afconvert・afinfo、vorbis_rs 0.5.6
  （aoTuV 20110424、libvorbis 1.3.7 ベース。作業用の小さな Rust のプログラムで呼んだ）、lewton 0.10.2（同じく作業用）。
- M16 段 3 の元の音（sox）：`audio-src-mono16.wav` は `sox -n -r 22050 -c 1 -b 16 … synth 0.3 sine 300-5000 gain -4`、
  `audio-src-6ch24.wav` は `sox -n -r 48000 -c 6 -b 24 … synth 0.2 sine 200 sine 400 sine 600 sine 50 sine 800 sine 1000 gain -6`、
  `audio-src-8ch16.wav` は `sox -n -r 48000 -c 8 -b 16 … synth 0.2 sine 220 sine 330 sine 440 sine 60 sine 550 sine 660 sine 770 sine 880 gain -6`、
  `audio-src32.wav` は `sox -n -r 96000 -c 2 -b 32 … synth 0.2 sine 1000-20000 whitenoise gain -3`。
- 元の音：`audio-src16.wav` は `sox -n -r 44100 -c 2 -b 16 audio-src16.wav synth 1.0 sine 100-8000 sine 8000-100 gain -6`
  （左右で逆向きの掃引。44,100 フレーム）、`audio-src24.wav` は
  `sox -n -r 48000 -c 2 -b 24 audio-src24.wav synth 0.5 sine 200-12000 sine 300 gain -3`（24,000 フレーム。拡張形式）。

| ファイル | 作り方 | 参照 |
|---|---|---|
| `flac-16.flac` | `flac -8 -o flac-16.flac audio-src16.wav`（SEEKTABLE・PADDING 付き） | 元の WAV とちょうど同じ |
| `flac-24.flac` | `flac -5 -o flac-24.flac audio-src24.wav` | 同上 |
| `alac-16.m4a` | `afconvert -f m4af -d alac audio-src16.wav alac-16.m4a`（iTunSMPB 付き） | 同上 |
| `alac-24.m4a` | `ffmpeg -i audio-src24.wav -c:a alac -sample_fmt s32p alac-24.m4a` | 同上（元の深さ 24 を読む） |
| `alac-mono.m4a` | `afconvert -f m4af -d alac -c 1 audio-src-mono16.wav alac-mono.m4a`（M16 段 3。22,050 Hz・6,615 フレーム） | `audio-src-mono16.wav` とちょうど同じ |
| `alac-20.m4a` | `sox -n -r 44100 -c 2 -b 24 src-20.wav synth 0.25 pinknoise sine 440 gain -2`（元は置かない）を `afconvert -f m4af -d alac/2 src-20.wav alac-20.m4a`（format flags 2 = 20 ビット） | `alac-20.afconvert.wav`（`afconvert -f WAVE -d LEI24 alac-20.m4a`。下位 4 ビットは 0） |
| `alac-32.m4a` | `afconvert -f m4af -d alac audio-src32.wav alac-32.m4a`（96 kHz・19,200 フレーム。要素は sh 16） | `audio-src32.wav` とちょうど同じ |
| `alac-6ch.m4a` | `afconvert -f m4af -d alac -l MPEG_5_1_A audio-src-6ch24.wav alac-6ch.m4a`（5.1・24 ビット） | `audio-src-6ch24.wav` とちょうど同じ（面 i が WAV の i） |
| `alac-8ch.m4a` | `afconvert -f m4af -d alac -l MPEG_7_1_C audio-src-8ch16.wav alac-8ch.m4a`（7.1・16 ビット） | `audio-src-8ch16.wav` の 0〜3・6・7 と同じ。リーダーの並び（前の symphonia の L R C LFE Lc Rc Ls Rs）の面 4・5 は無音（afconvert が WAV の BL・BR を MPEG_7_1_B の Lc・Rc に入れなかった） |
| `alac-frag.m4a` | `ffmpeg -i audio-src-6ch24.wav -c:a alac -sample_fmt s32p -movflags frag_keyframe+empty_moov -frag_duration 50000 alac-frag.m4a`（断片化。moof 3 つ・mfra） | `audio-src-6ch24.wav` とちょうど同じ |
| `alac-tags.m4a` | `ffmpeg -i audio-src-mono16.wav -c:a alac -metadata title="Sweep 掃引" -metadata artist=kura -metadata album="Album ü" -metadata comment=note -metadata date=2026 -metadata genre=Test -metadata copyright="(c) kura" alac-tags.m4a` | `audio-src-mono16.wav` とちょうど同じ。タグ 7 つ |
| `aiff-24.aiff` | `sox audio-src24.wav aiff-24.aiff trim 0 4800s`（COMT 付き） | 元の先頭 4,800 フレーム |
| `aifc-f32.aif` | 元の先頭 4,410 フレームを `afconvert -f AIFC -d BEF32`（FVER・長い圧縮の名前付き） | 元の先頭 4,410 フレーム |
| `mp3-lame.mp3` | `lame -b 128 --tt Sweep --ta kura audio-src16.wav`（ID3v2・LAME タグ） | `mp3-lame.ffmpeg.flac`（gapless で 44,100） |
| `mp3-notag.mp3` | `lame -t -b 128 audio-src16.wav`（Xing・LAME タグなし） | `mp3-notag.ffmpeg.flac`（切らずに 46,080） |
| `mp3-mpeg2-mono.mp3` | `lame -m m --resample 22.05 -b 64 audio-src16.wav`（MPEG-2） | `mp3-mpeg2-mono.ffmpeg.flac`（22,050） |
| `ogg-vorbis-loop.ogg` | vorbis_rs（品質 0.5、serial 1）。コメント `TITLE=Sweep`・`LOOPSTART=4410`・`LOOPLENGTH=22050` | `ogg-vorbis-loop.lewton.flac`（44,100） |
| `ogg-vorbis-ffmpeg.ogg` | `ffmpeg -i audio-src16.wav -c:a vorbis -strict -2 …`（FFmpeg の実験的な Vorbis エンコーダ） | `ogg-vorbis-ffmpeg.lewton.flac`（44,160。最後のグラニュールが詰め物を含む） |
| `aac-lc-afconvert.m4a` | `afconvert -f m4af -d aac -b 128000 audio-src16.wav`（iTunSMPB：priming 2,112） | `aac-lc-afconvert.afconvert.flac`（`afconvert -f WAVE -d LEI16`。44,100） |
| `aac-lc-ffmpeg.m4a` | `ffmpeg -i audio-src16.wav -c:a aac -b:a 128k`（elst：priming 1,024。ASC に SBR なしの明示） | `aac-lc-ffmpeg.ffmpeg.flac`（44,100） |
| `aac-lc.aac` | 同上に `-f adts` | `aac-lc.ffmpeg.flac`（切らずに 46,080） |
| `aac-he.m4a` | `afconvert -f m4af -d aach -b 64000 audio-src16.wav` | 読めない（`Unsupported`）こと |
| `ogg-opus.ogg` | `ffmpeg -i audio-src16.wav -c:a libopus -b:a 96k -f ogg` | Ogg Vorbis のデコーダでは読めない（`Unsupported`）こと |
| `mp3-free.mp3` | `lame -S --freeformat -b 40 audio-src16.wav`（LAME が 16 kHz の MPEG-2 に変える。free format） | `mp3-free.lame.flac`（`lame --decode`。ffmpeg は free format を読めない。16,000） |
| `mp3-info-frames0.mp3` | `mp3-lame.mp3` の Info のフレームの数（`Info` の 8 バイト後ろの 4 バイト）を 0 に書き換えたもの（途中で止まった ffmpeg の出力の形） | `mp3-info-frames0.ffmpeg.flac`（末尾を切らずに 44,975） |
| `mp2-layer2.mp3` | `ffmpeg -i audio-src16.wav -c:a mp2 -b:a 128k -f mp2`（.mp3 の拡張子の MPEG layer II） | MP3 のデコーダでは読めない（`Unsupported`）こと |
| `ogg-vorbis-granule-trim.ogg` | 段 6 の検証で作ったもの（作業用のプログラム）：8 ch・ブロック 8192 の Vorbis で、1 バイトの音声パケットが 2,000 個、最後のグラニュールが 1 | 形は小さいが、切り取る前のデコードの量（約 262 MB）を上限 64 MiB で拒否すること |
| `ogg-vorbis-3ch.ogg` | 段 7：vorbis_rs（品質 0.5、serial 1、コメント `TITLE=Channels`）。作業用のプログラム（`vorbis-enc` のコピーで、チャンネル数を引数で受ける。`vorbis-enc-mc 3 ogg-vorbis-3ch.ogg`）が下の音を作り、f32 のまま 1,024 フレームずつ渡す。2 チャンネル以外なので coupling なし・全チャンネルで residue 1 | `ogg-vorbis-3ch.lewton.flac`（22,050。lewton の出力の並び（Vorbis の並び：L・C・R）のまま保存。比べるときに kura の WAV の並びに変換する） |
| `ogg-vorbis-5ch.ogg` | 同上（`vorbis-enc-mc 5 ogg-vorbis-5ch.ogg`。チャンネル 3 は無音） | `ogg-vorbis-5ch.lewton.flac`（22,050。Vorbis の並び：L・C・R・Ls・Rs のまま） |

- 参照の `*.ffmpeg.flac`・`*.lewton.flac`・`*.afconvert.flac` は、そのデコーダの出力を 16 ビットに（ディザなしで）丸め、
  `flac -8` で保存したもの。端（±1）に張り付いたサンプルは比べない。
- 段 7 の `ogg-vorbis-3ch.ogg`・`ogg-vorbis-5ch.ogg`（symphonia-codec-vorbis 0.6.1 の 3 ch 以上の不具合の回帰の試験。
  M16 段 10 で外したコピーの `third_party/symphonia-codec-vorbis/KURA.md`。今は自作のリーダーの 3 ch 以上の試験）：
  - 音（0.5 秒・44.1 kHz。t = n / 44100、n = 0〜22,049。チャンネル k は Vorbis の並びで 0 始まり）：k = 0 は 0.4·sin(2π·300·t)、
    k = 1 は 0.2·sin(2π·1000·t) + 0.1·雑音、k = 2 は 0.3·sin(2π·(200·t + 3900·t²))（200 Hz → 8,000 Hz の掃引）、k = 3 は無音、
    k = 4 は 0.3·雑音。雑音は 32 ビットの LCG（x ← 1664525·x + 1013904223、シード 1。上位 24 ビットを −1〜1 に）の 1 本の列から、
    フレームごとにチャンネルの順に引く。sin は作業用のプログラムの f64（OS の libm）。
  - 参照：lewton 0.10.2 の `OggStreamReader`（作業用の `lewton-probe`。最後のグラニュールで切って 22,050 フレーム）の f32 を、
    `round(x·32768)`（偶数への丸め、−32768〜32767。端に張り付いたサンプルはなし）で 16 ビットにし、
    `flac -8 --force-raw-format --endian=little --sign=signed --channels=N --bps=16 --sample-rate=44100` で保存した。
  - 照合した結果（`tests/fixtures.rs` の `multichannel_vorbis_matches_lewton`）：長さはちょうど同じ、信号と誤差の比はチャンネルごとに
    3.0×10⁸〜1.0×10⁹（無音のチャンネルは無音）。修正する前の symphonia-codec-vorbis 0.6.1 では失敗する。
- `ogg-vorbis-ffmpeg.ogg` は、FFmpeg 自身のデコーダだけが右のチャンネルを違う値に読む（symphonia と lewton は一致する）。
  そのため Vorbis の参照は lewton にした。
- 照合した結果（`tests/fixtures.rs`）：FLAC・ALAC・AIFF はちょうど同じ。信号と誤差の比は MP3 が 3.4〜7.4×10⁸（free format は
  1.4×10⁹）、Vorbis が 1.6×10⁹、AAC が 3.9×10⁸〜1.6×10⁹（どれも参照の 16 ビットの丸めの大きさ）。

## アンカー（段 9）

アンカーは消えない（ライブラリに残り続ける）ので、バージョン 1 のコンテナを今のリーダーが読み続けることを、Kura 自身の書き出し
（`anchor-kura-enc/1`）で作って凍結したファイルで確認する（`tests/anchor.rs` の `frozen_v1_anchors_still_read`。
値の作り方は同じファイルの `frozen_values`。ないときだけ `KURA_BLESS=1` で作る）。他のツールでは作れない形式なので、
ここだけは自前の書き出しの出力を置く。

| ファイル | 内容 | 照合するもの |
|---|---|---|
| `anchor-v1-image.png` | Rgba16 の 9×5（ICC 256 バイト・向き 6 の EXIF（`kuEx`）・DPI・日本語のテキスト・ピボット） | 値のダイジェストが作り方の値と同じ。固定の PNG のリーダーでも開ける |
| `anchor-v1-frames.png` | Indexed8 の 12×9 × 3 フレームの APNG（表示時間 0・70,001・100 ms、繰り返し 3） | 同上（表示時間はヘッダの正確な値） |
| `anchor-v1-audio.wav` | 44.1 kHz・3 チャンネル（拡張形式）・500 フレームの f32 の WAV（-0・NaN・ループ点・マーカー・source・`vorbis:` のタグ） | 同上。固定の WAV のリーダーでも開ける |

段 9 の検証で、コーデックのゴールデン（`goldens-codecs/anchor-kura-dec@1.jsonl`）の例の形と、まだ凍結していなかったコンテナの
形を足した（値の作り方は `tests/anchor.rs` の `frozen_values_golden_shapes`）。ゴールデンの行は、その場のライターで書いて
読み直すので値が必ず作り方の値のダイジェストと同じになり、リーダーを固定しない。こちらは決まったバイト列から読めることを守る。
元の読み取りの記録はどれも `fake-platform-dec/1`（環境 `fake 1.0`・`build=F1`）、コンテキストは元のハッシュ `01…01`・形式 `heic`。
`frozen_v1_anchors_still_read` が、値のダイジェスト・ヘッダの記録・中のデコーダの識別子、アンカーのデコーダ
（`decode_with(anchor-kura-dec/1)`）の値、固定の PNG・WAV のリーダーで読んだ画素・ICC・サンプルが作り方の値と同じことを照合する。
`rich` はゴールデンと同じメタデータ（DPI 1×300、空のキーと NUL を含むテキスト、逆順の ICC 256 バイト、向き 6 の EXIF
（`kuEx`）、中央とピボットつきのスライス）。

| ファイル | 内容 |
|---|---|
| `anchor-v1-gray8.png` | Gray8 の 19×70（`rich`。ゴールデンの `anchor-gray8` と同じ値） |
| `anchor-v1-rgba8.png` | Rgba8 の 19×70（`rich`。`anchor-rgba8`） |
| `anchor-v1-rgb16.png` | Rgb16 の 19×70（`rich`。`anchor-rgb16`） |
| `anchor-v1-indexed8.png` | Indexed8 の静止画 19×70（PLTE＋tRNS。`rich`。`anchor-indexed8`） |
| `anchor-v1-graya8.png` | GrayA8 の 5×3（メタデータなし：iCCP・`kuEx` なし） |
| `anchor-v1-rgb8.png` | Rgb8 の 4×6（メタデータなし） |
| `anchor-v1-gray16.png` | Gray16 の 3×3（メタデータなし） |
| `anchor-v1-graya16.png` | GrayA16 の 6×2（ICC 256 バイトだけ。EXIF なし） |
| `anchor-v1-sheet.png` | Rgba8 のスプライトシート 3×2 マス（格子つき。`anchor-sheet`） |
| `anchor-v1-frames-rgba16.png` | Rgba16 の 7×5 × 2 フレームの APNG（`rich`：ICC・EXIF つきのフレームの列。`anchor-frames-rgba16`） |
| `anchor-v1-frames-rgba8.png` | Rgba8 の 6×4 × 4 フレームの APNG（メタデータなし） |
| `anchor-v1-audio-stereo.wav` | 44.1 kHz・2 チャンネル・3,000 フレームの f32 の WAV（拡張形式でない。ループ点・マーカー・タグ。`anchor-audio-meta`） |
| `anchor-v1-audio-6ch.wav` | 48 kHz・6 チャンネル（拡張形式、マスク 0x3F）・1,000 フレームの正弦波（`anchor-audio-6ch`） |
| `anchor-v1-audio-mono.wav` | 8 kHz・1 チャンネル・64 フレーム（拡張形式でない。NaN・+∞・−∞。`anchor-audio-nonfinite`） |

凍結する前に、外の実装で値を直接確認した：静止画は ImageMagick 7.1.2-32（16 ビットの RGBA に展開）、フレームの列は
FFmpeg 9.0.2 の APNG のデコーダ（8 ビットは `rgba`、16 ビットは `rgba64be`。`-fps_mode passthrough`）で読んだ画素が、
作り方の値（パレットは RGBA に広げたもの）とすべて同じ。WAV は data チャンクの f32 を直接読んで、作り方のサンプルとビット
まで同じ（NaN は NaN どうし）。SoX は浮動小数を整数を通して読む（25 ビットの精度に丸め、NaN・±∞ を 0・±1 にする）ので、
ビットまでの比較には使えない。ImageMagick は ICC が本物のプロファイルでないことを警告するが、画素は読む。

## symphonia のコピーの確認（段 9 の検証）

段 9〜M16 段 9 は `tests/symphonia_copies.rs` が使った（M16 段 10 で symphonia と一緒に外し、自作のリーダーにかかわる確認は
`tests/audio_tiers.rs` に移した。フィクスチャは残す）。`tests/fixtures.rs` の `unsupported_audio_variants_fall_through` も HE-AAC の
2 本を使う。
作ったときのツール：macOS 26.7 の afconvert・afinfo、FFmpeg 9.0.2。元の音は上の `audio-src16.wav`。

| ファイル | 作り方 | 照合するもの |
|---|---|---|
| `aac-he.aac` | `afconvert -f adts -d aach -b 64000 audio-src16.wav aac-he.aac`（HE-AAC の ADTS。見出しは LC・22,050 Hz・2 チャンネルで、SBR は帯域の中（各フレームの fill 要素）にだけある。ffprobe は HE-AAC・44,100 Hz） | コピーのデコーダが最初のパケットから SBR の拡張を通知する。固定の段は形の段階で拒否し（`Unsupported`）、後の段へ回す（修正する前は `aac-adts-symphonia-dec/2` が 22,050 Hz・25,600 フレームで読んでいた） |
| `aac-he-implicit.m4a` | `ffmpeg -i aac-he.aac -c copy -f mp4 aac-he-implicit.m4a`（ASC は `13 90`：LC・22,050 Hz・2 チャンネルだけで、SBR のフラグがない。コンテナは 44,100 Hz と書く） | 同上（`m4a-aac-symphonia-dec/2`。ASC の明示のフラグでは見分けられない。修正する前はコンテナの 44,100 Hz を名乗って、芯の 25,600 フレームを読んでいた（長さが半分）） |
| `aac-lc-then-he.aac` | `afconvert -f adts -d aac@22050 -b 64000 audio-src16.wav lc22.aac`（AAC-LC・22,050 Hz・24 パケット）のあとに `aac-he.aac` をつないだもの（`cat lc22.aac aac-he.aac > aac-lc-then-he.aac`） | SBR の拡張は 24 パケット目から。形を決めるときに見る先頭の 16 パケットにはないので、形は固定の段が LC（22,050 Hz）として応答するが、読むときに全部のパケットを見て拒否する |
| `ogg-vorbis-3ch-nan.ogg` | `ogg-vorbis-3ch.ogg` の 4 バイトを変え（`cmp -l` の位置（1 始まり）・元・後（8 進）：2817 34→36、3829 7→207 は setup ヘッダのページ、5221 230→330、7065 316→314 は音声のページ）、変わったページの CRC（81〜84、3976〜3979）を修正したもの（段 9 の検証で崩した 3,500 個の Ogg のうちの #215） | 壊れた入力で NaN を 34,628 個出す。NaN のビット列は修正する前は CPU で違った（arm64 は正 27,874・負 6,754、x86_64 は正 10,116・負 24,512）。読み取りが `0x7fc00000` にそろえるので、生のビット・f32 の WAV のバイト列が arm64 と x86_64 で同じ（凍結した値と照合する） |
| `ogg-vorbis-ffmpeg-nan.ogg` | `ogg-vorbis-ffmpeg.ogg` の 2 バイトを変え（2570 140→160、8506 242→243）、変わったページの CRC（81〜84、3481〜3484）を修正したもの（同じく #227） | 同上（NaN 22,784 個。修正する前は arm64 が正 16,192・負 6,592、x86_64 が正 7,408・負 15,376） |

- 崩した Ogg は、変えたあと全部のページの CRC が正しいことを確認してある（リーダーが CRC で拒否せずにデコーダまで届く）。
  どちらも `ogg-vorbis-symphonia-dec/3` で読め、値のダイジェストは修正する前の arm64・x86_64 と同じ（`5f884da6…`・`58cc551e…`）。
- 後の段のツールで読むと：ffmpeg（`ffmpeg -i … -f wav`）は `aac-he.aac`・`aac-he-implicit.m4a` を 44,100 Hz・1.16 秒で読む。
  afconvert（`afconvert -f WAVE -d LEI16`。AudioToolbox）は `aac-he.aac` を 44,100 Hz で読むが、`aac-he-implicit.m4a` は
  22,050 Hz で書き出す（m4a では ASC のレートに従う）。

## 多チャンネルの AAC（段 9 の確認）

`tests/fixtures.rs` の `unsupported_audio_variants_fall_through`（M16 段 4 からは `multichannel_aac_matches_ffmpeg_and_audiotoolbox`）が使う。作ったときのツール：FFmpeg 9.0.2。

| ファイル | 作り方 | 照合するもの |
|---|---|---|
| `aac-lc-6ch.aac` | `ffmpeg -f lavfi -i sine=frequency=440:duration=0.5:sample_rate=48000 -ac 6 -c:a aac -b:a 192k -f adts aac-lc-6ch.aac`（AAC-LC の ADTS・48 kHz・5.1） | symphonia の AAC は 1・2 チャンネルだけ（"aac too complex"）。チャンネルの構成があるので開けるが、固定の段は形の段階で拒否し（`Unsupported`）、形も読みも後の段へ回す（修正する前は `aac-adts-symphonia-dec/2` が形を返し、読みで拒否していた）。M16 段 4 から自作の `aac-adts-kura-dec/1` が読む（元は 1 チャンネルを広げたもので、音は FC の面だけ。ほかの面は 0） |
| `aac-lc-5ch.m4a` | `ffmpeg -f lavfi -i sine=frequency=440:duration=0.5:sample_rate=48000 -ac 5 -c:a aac -b:a 160k -f mp4 aac-lc-5ch.m4a`（AAC-LC の m4a・48 kHz・5.0） | 同上（`m4a-aac-symphonia-dec/2`）。M16 段 4 から自作の `m4a-aac-kura-dec/1` が読む（音は FC の面だけ） |

## 多チャンネルの AAC-LC（M16 段 4）

`tests/fixtures.rs` の `multichannel_aac_matches_ffmpeg_and_audiotoolbox` が使う。作ったときのツール：FFmpeg 9.0.2、macOS 26.7 の
afconvert。元の音は置かない：`ffmpeg -f lavfi -i "aevalsrc='E0|E1|…':s=48000:d=0.3:c=<配置>" -c:a pcm_s24le src.wav`
（48 kHz・0.3 秒・14,400 フレーム）で、チャンネル k（0 始まり）の式 Ek は
`0.2*sin(2*PI*(330+170k)*t)+0.15*exp(-60*(t-0.15-0.01k))*gte(t,0.15+0.01k)*sin(2*PI*(2000+500k)*t)`（チャンネルごとに違う
高さの音と、ずらした減衰する高い音。短い窓も出る）。参照は 24 ビットの FLAC（`ffmpeg -i X.m4a -c:a flac -sample_fmt s32
-bits_per_raw_sample 24 X.ffmpeg.flac`。ffmpeg の読み取りの f32 を 24 ビットに丸めたもの）。

| ファイル | 作り方 | 照合するもの |
|---|---|---|
| `aac-lc-mono.m4a` | 配置 `mono` の元を `ffmpeg -i src.wav -c:a aac -b:a 64k -aac_pns 0`（channel_configuration 1） | `aac-lc-mono.ffmpeg.flac` と 100 dB 以上の比で近い |
| `aac-lc-3ch.m4a` | 配置 `3.0` で `-b:a 192k -aac_pns 0`（配置 3：SCE・CPE） | `aac-lc-3ch.ffmpeg.flac` とチャンネルごとに 100 dB 以上（面の並びは FL FR FC） |
| `aac-lc-4ch.m4a` | 配置 `4.0` で `-b:a 256k -aac_pns 0`（配置 4：SCE・CPE・SCE） | `aac-lc-4ch.ffmpeg.flac` とチャンネルごとに 100 dB 以上（FL FR FC BC） |
| `aac-lc-5ch-tones.m4a` | 配置 `5.0` で `-b:a 320k -aac_pns 0`（配置 5：SCE・CPE・CPE） | `aac-lc-5ch-tones.ffmpeg.flac` とチャンネルごとに 100 dB 以上（FL FR FC BL BR） |
| `aac-lc-6ch-afconvert.m4a` | 配置 `5.1` の元を `afconvert -f m4af -d aac -b 288000 -l MPEG_5_1_D src.wav`（AudioToolbox のエンコーダ。配置 6：SCE・CPE・CPE・LFE） | `aac-lc-6ch-afconvert.ffmpeg.flac` とチャンネルごとに 100 dB 以上（FL FR FC LFE BL BR） |
| `aac-lc-8ch-afconvert.m4a` | 配置 `7.1(wide-side)`（FL FR FC LFE FLC FRC SL SR）の元を `afconvert -f m4af -d aac -b 384000 -l MPEG_7_1_B src.wav`（配置 7：SCE・CPE・CPE・CPE・LFE。afconvert は元の SL・SR を Ls・Rs に入れる） | `aac-lc-8ch-afconvert.afconvert.flac`（`afconvert -f WAVE -d LEI24` を ffmpeg で FLAC にしたもの。並びは AAC の C Lc Rc L R Ls Rs LFE のまま）と、並びを修正してチャンネルごとに 100 dB 以上。kura の面は FL FR FC LFE BL BR FLC FRC で、最初の CPE（Lc・Rc）が FLC・FRC、2 つ目（L・R）が FL・FR、3 つ目（Ls・Rs）が BL・BR（ISO と AudioToolbox の読み。ffmpeg 9.0.2 は最初の CPE を FL・FR、2 つ目を SL・SR に置く） |
| `aac-lc-8ch-pce.m4a` | 配置 `7.1(wide)` の元を `ffmpeg -i src.wav -c:a aac -b:a 512k -aac_pns 0`（ffmpeg は 7.1 を channel_configuration 0 と PCE で書く） | PCE で決める配置は自作のリーダーでは読まない（`Unsupported`。後の段の AudioToolbox・ffmpeg へ） |
