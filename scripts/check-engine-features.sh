#!/bin/sh
# kura-engine の結果に効く依存で、ターゲットや実装で値・バイト列を変えうる feature が有効になっていないかを確認する
# （docs/editing.md §8.2）。エンジンを動かすバイナリ（kura-devtools・アプリ）でも、ワークスペースの他のクレートと
# feature が合わさって解決されるので、パッケージごとに見る。
# - zune-jpeg の neon・x86・portable_simd（既定の feature に入っている）、jpeg-encoder の simd（SIMD の経路）
# - flate2 の zlib 系（miniz_oxide より優先されて、PNG の書くバイト列が変わる）、png の zlib-rs
# - nanomp3 の SIMD（wide）（symphonia-core の opt-simd・symphonia-metadata の id3 系は、M16 段 10 で symphonia を外した）
# 複数バージョン（例: png 0.17 と 0.18）が共存しても `-i` の曖昧さで取りこぼさないよう、パッケージ全体の
# `cargo tree -e features,normal,dev --target all` を 1 回取得して走査する（ADR-297）。
set -eu

DISALLOWED_REGEX='(zune-jpeg feature "(default|neon|x86|portable_simd)"|jpeg-encoder feature "simd"|flate2 feature "(zlib|zlib-default|zlib-ng|zlib-ng-compat|zlib-rs|cloudflare_zlib|any_zlib|any_c_zlib)"|png feature "zlib-rs"|nanomp3 feature "(default|wide)")'

bad=""
checked=""
skipped=""
for pkg in kura-engine kura-test-support kura-engine-tests kura-edit-contract kura-ml-models kura-core kura-core-test-support kura-editor-runtime kura-devtools kura-app; do
  if ! cargo tree -p "$pkg" --depth 0 >/dev/null 2>&1; then
    case "$pkg" in
      kura-engine|kura-test-support|kura-engine-tests|kura-edit-contract|kura-ml-models|kura-core|kura-core-test-support|kura-editor-runtime)
        echo "必須パッケージの依存グラフを解決できません: $pkg" >&2
        exit 1
        ;;
      *)
        # Linux CI では macOS 専用クレート（kura-devtools / kura-app）を解決できない場合がある
        skipped="$skipped $pkg"
        continue
        ;;
    esac
  fi
  tree=$(cargo tree -p "$pkg" -e features,normal,dev --target all)
  hits=$(printf '%s\n' "$tree" | grep -E "$DISALLOWED_REGEX" | sed "s/^/[$pkg] /" || true)
  if [ -n "$hits" ]; then
    bad="${bad}${hits}
"
  fi
  checked="$checked $pkg"
done

if [ -n "$bad" ]; then
  echo "kura-engine の結果を変えうる feature が有効になっています:"
  printf '%s' "$bad"
  exit 1
fi
if [ -n "$skipped" ]; then
  echo "kura-engine の依存：SIMD・別の圧縮の実装の feature なし（検査済:${checked} / スキップ:${skipped}）"
else
  echo "kura-engine の依存：SIMD・別の圧縮の実装の feature なし（検査済:${checked}）"
fi
