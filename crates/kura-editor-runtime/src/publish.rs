//! 公開済みの表示値・波形・試聴・比較タイル・選択マスク・確定マスク・レイヤーサムネイル（`impl Editor`）。

use std::sync::Arc;

use kura_engine::doc::WorkingColorSpace;
use kura_engine::render::region::PartialValue;
use kura_engine::render::view::View;

use super::{Editor, Shown, State, layers, selection, settle};

impl Editor {
    /// 表示した今か直前の表示のうち、rev とレベルが同じものの値（配信用。なければ None）。
    pub fn published_value(&self, rev: u64, level: u8) -> Option<PartialValue> {
        self.published_value_with_wcs(rev, level).map(|(v, _)| v)
    }

    /// 表示した今か直前の表示のうち、rev とレベルが同じものの値と作業色空間（PNG タイル `iCCP` フォールバック用。M26 段 3）。
    pub(super) fn published_value_with_wcs(
        &self,
        rev: u64,
        level: u8,
    ) -> Option<(PartialValue, Option<WorkingColorSpace>)> {
        let p = self.lock_published();
        [p.now.as_ref(), p.before.as_ref()]
            .into_iter()
            .flatten()
            .find(|s| s.rev == rev && s.level == level)
            .map(|s| (s.view.value().clone(), s.working_color_space))
    }

    pub(super) fn publish(
        &self,
        rev: u64,
        level: u8,
        view: View,
        working_color_space: Option<WorkingColorSpace>,
    ) {
        let mut p = self.lock_published();
        p.before = p.now.take();
        p.now = Some(Shown {
            rev,
            level,
            view,
            samples_id: None,
            working_color_space,
        });
    }

    /// 音声の表示を公開する（レベルは 0）。
    pub(super) fn publish_audio(&self, rev: u64, view: View, samples_id: String) {
        let mut p = self.lock_published();
        p.before = p.now.take();
        p.now = Some(Shown {
            rev,
            level: 0,
            view,
            samples_id: Some(samples_id),
            working_color_space: None,
        });
    }

    /// 波形のレベルを世代 `generation` で公開する（今のものは直前になる。世代は公開のたびに新しい番号）。
    pub(super) fn publish_peaks(
        &self,
        generation: u64,
        peaks: Arc<kura_engine::analysis::audio::peaks::Peaks>,
    ) {
        let mut p = self.lock_published();
        p.peaks_before = p.peaks_now.take();
        p.peaks_now = Some((generation, peaks));
    }

    /// 公開した今か直前の波形のレベルのうち、レベルの世代（表示の情報の `peaks.rev`）が同じもの（配信用。なければ None）。
    pub fn published_peaks(
        &self,
        generation: u64,
    ) -> Option<Arc<kura_engine::analysis::audio::peaks::Peaks>> {
        let p = self.lock_published();
        [p.peaks_now.as_ref(), p.peaks_before.as_ref()]
            .into_iter()
            .flatten()
            .find(|(g, _)| *g == generation)
            .map(|(_, peaks)| peaks.clone())
    }

    /// 音声の元（文書の入力の値と、読んだデコーダの識別子。配信用。音声でなければ None）。
    pub fn published_input(&self) -> Option<(kura_engine::Value, String)> {
        self.lock_published().input.clone()
    }

    /// 公開した今か直前の音声の表示のうち、rev が同じものの値と `samplesId`（今を先に。配信用。なければ None）。
    pub fn published_audio(&self, rev: u64) -> Option<(PartialValue, String)> {
        self.published_audio_where(rev, |_| true)
    }

    /// 公開した今か直前の音声の表示のうち、rev が同じで区間 `area` を有効なチャンクで覆うものの値と `samplesId`（今 → 直前の
    /// 順に探す。同じ rev のまま区間を替えて描き直しても、直前の表示が覆う区間は配る。なければ None）。
    pub fn published_audio_covering(
        &self,
        rev: u64,
        area: &kura_engine::render::region::Area,
    ) -> Option<(PartialValue, String)> {
        self.published_audio_where(rev, |v| v.covers(area))
    }

    fn published_audio_where(
        &self,
        rev: u64,
        accept: impl Fn(&PartialValue) -> bool,
    ) -> Option<(PartialValue, String)> {
        let p = self.lock_published();
        [p.now.as_ref(), p.before.as_ref()]
            .into_iter()
            .flatten()
            .filter(|s| s.rev == rev)
            .find_map(|s| {
                let id = s.samples_id.clone()?;
                accept(s.view.value()).then(|| (s.view.value().clone(), id))
            })
    }

    /// 試聴の値を公開する（今のものは直前になる）。
    pub(super) fn publish_audition(&self, id: String, view: View) {
        let mut p = self.lock_published();
        p.audition_before = p.audition_now.take();
        p.audition_now = Some((id, view));
    }

    /// 公開した試聴の値を片付ける（試聴をやめた）。
    pub(super) fn clear_audition(&self) {
        let mut p = self.lock_published();
        p.audition_now = None;
        p.audition_before = None;
    }

    /// 公開した今か直前の試聴の値のうち、`auditionId` が同じで区間 `area` を有効なチャンクで覆うもの（今を先に。配信用。
    /// なければ None）。
    pub fn published_audition_covering(
        &self,
        id: &str,
        area: &kura_engine::render::region::Area,
    ) -> Option<PartialValue> {
        let p = self.lock_published();
        [p.audition_now.as_ref(), p.audition_before.as_ref()]
            .into_iter()
            .flatten()
            .filter(|(i, _)| i == id)
            .map(|(_, v)| v.value())
            .find(|v| v.covers(area))
            .cloned()
    }

    /// 比較表示を公開する（今のものは直前になる。通常の `now`/`before` には触らない）。
    pub(super) fn publish_compare(
        &self,
        key: String,
        level: u8,
        view: View,
        working_color_space: Option<WorkingColorSpace>,
    ) {
        let mut p = self.lock_published();
        p.compare_before = p.compare_now.take();
        p.compare_now = Some((key, level, view, working_color_space));
    }

    /// 公開した今か直前の比較表示のうち、`(key, level)` が一致し指定タイル `(frame, tx, ty)` が有効な値（M1：パン中の 404 を防ぐ）。
    pub fn published_compare_tile(
        &self,
        key: &str,
        level: u8,
        frame: u32,
        tx: u32,
        ty: u32,
    ) -> Option<PartialValue> {
        self.published_compare_tile_with_wcs(key, level, frame, tx, ty)
            .map(|(v, _)| v)
    }

    /// 公開した今か直前の比較表示のうち、`(key, level)` が一致し指定タイルが有効な値と作業色空間（M26 段 3）。
    pub(super) fn published_compare_tile_with_wcs(
        &self,
        key: &str,
        level: u8,
        frame: u32,
        tx: u32,
        ty: u32,
    ) -> Option<(PartialValue, Option<WorkingColorSpace>)> {
        let p = self.lock_published();
        [p.compare_now.as_ref(), p.compare_before.as_ref()]
            .into_iter()
            .flatten()
            .filter(|(k, l, _, _)| k == key && *l == level)
            .find(|(_, _, v, _)| v.value().valid(frame).is_some_and(|t| t.contains(tx, ty)))
            .map(|(_, _, v, wcs)| (v.value().clone(), *wcs))
    }

    /// 公開中の選択範囲・確定マスクのうち `Origin::Scaled`（`exact()` が None）の常駐バイトを `lease.extra` へ反映する（画像のみ）。
    pub(super) fn sync_published_mask_extra(&self, st: &mut State) {
        if st.audio.is_some() {
            return;
        }
        let extra = {
            let p = self.lock_published();
            let sel = [p.selection_now.as_ref(), p.selection_before.as_ref()]
                .into_iter()
                .flatten()
                .filter(|s| s.value.exact().is_none())
                .map(|s| s.value.resident_bytes())
                .fold(0u64, u64::saturating_add);
            let masks = p
                .masks
                .iter()
                .filter(|m| m.value.exact().is_none())
                .map(|m| m.bytes)
                .fold(0u64, u64::saturating_add);
            let layer_thumbs = p
                .layer_thumbs
                .iter()
                .filter(|t| t.value.exact().is_none())
                .map(|t| t.bytes)
                .fold(0u64, u64::saturating_add);
            sel.saturating_add(masks).saturating_add(layer_thumbs)
        };
        st.lease.set_extra(extra);
    }

    /// 選択範囲マスクを公開する（今のものは直前になる。通常の `now`/`before` には触らない）。
    /// `exact()` 値は `st.cache.register_external` / `unregister_external`、`Scaled` 値は `lease.extra` で対話予算へ計上する。
    pub(super) fn publish_selection(&self, st: &mut State, next: selection::PublishedSelection) {
        let next_exact = next.value.exact().cloned();
        let evicted = {
            let mut p = self.lock_published();
            let old_before = p.selection_before.take();
            p.selection_before = p.selection_now.take();
            p.selection_now = Some(next);
            old_before
        };
        if let Some(v) = next_exact.as_ref() {
            st.cache.register_external(v);
        }
        if let Some(old) = evicted
            && let Some(v) = old.value.exact()
        {
            st.cache.unregister_external(v);
        }
        self.sync_published_mask_extra(st);
        settle(st);
    }

    /// 公開した選択範囲マスクを片付ける（選択解除・寸法変更・適用後）。
    pub(super) fn clear_published_selection(&self, st: &mut State) {
        let (now, before) = {
            let mut p = self.lock_published();
            (p.selection_now.take(), p.selection_before.take())
        };
        for item in [now, before].into_iter().flatten() {
            if let Some(v) = item.value.exact() {
                st.cache.unregister_external(v);
            }
        }
        self.sync_published_mask_extra(st);
        settle(st);
    }

    /// 公開した今か直前の選択範囲マスクのうち `(generation, level)` が一致する値（配信用。描画のロックを待たない）。
    pub fn published_selection_value(&self, generation: u64, level: u8) -> Option<PartialValue> {
        let p = self.lock_published();
        [p.selection_now.as_ref(), p.selection_before.as_ref()]
            .into_iter()
            .flatten()
            .find(|s| s.generation == generation && s.level == level)
            .map(|s| s.value.clone())
    }

    /// 確定済みマスクブランチプレビューを公開 LRU へ追加する（段 6 用。同一 `(node, level)` は置換し、件数・32 MiB 上限で古いものから追い出す）。
    pub(super) fn publish_mask(&self, st: &mut State, item: selection::PublishedMask) {
        let new_exact = item.value.exact().cloned();
        let mut evicted: Vec<PartialValue> = Vec::new();
        {
            let mut p = self.lock_published();
            let mut i = 0;
            while i < p.masks.len() {
                let m = &p.masks[i];
                if (m.key == item.key && m.level == item.level)
                    || (m.node == item.node && m.level == item.level)
                {
                    evicted.push(p.masks.remove(i).value);
                } else {
                    i += 1;
                }
            }
            p.masks.push(item);
            let mut total_bytes: u64 = p
                .masks
                .iter()
                .map(|m| m.bytes)
                .fold(0u64, u64::saturating_add);
            while p.masks.len() > selection::PUBLISHED_MASK_LRU
                || (p.masks.len() > 1 && total_bytes > selection::PUBLISHED_MASK_MAX_BYTES)
            {
                let removed = p.masks.remove(0);
                total_bytes = total_bytes.saturating_sub(removed.bytes);
                evicted.push(removed.value);
            }
        }
        if let Some(v) = new_exact.as_ref() {
            st.cache.register_external(v);
        }
        for old in evicted {
            if let Some(v) = old.exact() {
                st.cache.unregister_external(v);
            }
        }
        self.sync_published_mask_extra(st);
        settle(st);
    }

    /// 公開した確定済みマスクブランチプレビューのうち `(key, level)` が一致する値（配信用。描画のロックを待たない）。
    pub fn published_mask_value(&self, key: &str, level: u8) -> Option<PartialValue> {
        let p = self.lock_published();
        p.masks
            .iter()
            .rev()
            .find(|m| m.key == key && m.level == level)
            .map(|m| m.value.clone())
    }

    /// レイヤーサムネイルを公開 LRU へ追加する（M22 段 2。同一 `(node, level)` は置換し、件数・32 MiB 上限で追い出す）。
    pub(super) fn publish_layer_thumb(&self, st: &mut State, item: layers::PublishedLayerThumb) {
        let new_exact = item.value.exact().cloned();
        let mut evicted: Vec<PartialValue> = Vec::new();
        {
            let mut p = self.lock_published();
            let mut i = 0;
            while i < p.layer_thumbs.len() {
                let t = &p.layer_thumbs[i];
                if (t.key == item.key && t.level == item.level)
                    || (t.node == item.node && t.level == item.level)
                {
                    evicted.push(p.layer_thumbs.remove(i).value);
                } else {
                    i += 1;
                }
            }
            p.layer_thumbs.push(item);
            let mut total_bytes: u64 = p
                .layer_thumbs
                .iter()
                .map(|t| t.bytes)
                .fold(0u64, u64::saturating_add);
            while p.layer_thumbs.len() > layers::PUBLISHED_LAYER_THUMB_LRU
                || (p.layer_thumbs.len() > 1
                    && total_bytes > layers::PUBLISHED_LAYER_THUMB_MAX_BYTES)
            {
                let removed = p.layer_thumbs.remove(0);
                total_bytes = total_bytes.saturating_sub(removed.bytes);
                evicted.push(removed.value);
            }
        }
        if let Some(v) = new_exact.as_ref() {
            st.cache.register_external(v);
        }
        for old in evicted {
            if let Some(v) = old.exact() {
                st.cache.unregister_external(v);
            }
        }
        self.sync_published_mask_extra(st);
        settle(st);
    }

    /// 公開したレイヤーサムネイルのうち `(key, level)` が一致する値（配信用。描画のロックを待たない）。
    pub fn published_layer_thumb_value(&self, key: &str, level: u8) -> Option<PartialValue> {
        let p = self.lock_published();
        p.layer_thumbs
            .iter()
            .rev()
            .find(|t| t.key == key && t.level == level)
            .map(|t| t.value.clone())
    }
}
