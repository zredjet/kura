//! 再生可否・再生報告・再生設定・外部プレイヤー関連の DTO（M5）。

use serde::{Deserialize, Serialize};
use specta::Type;

use kura_core::playback::{Container, PlayReport, SupportEntry};
use kura_mac::ExternalPlayer;

use crate::config::PlayerPrefs;

/// コンテナ（`kura_core::playback::Container`）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Type)]
#[serde(rename_all = "lowercase")]
pub enum ContainerDto {
    Mp4,
    Webm,
    Ogg,
    Mp3,
    Flac,
    Wav,
    Aiff,
    Aac,
    Other,
}

impl From<ContainerDto> for Container {
    fn from(c: ContainerDto) -> Self {
        match c {
            ContainerDto::Mp4 => Self::Mp4,
            ContainerDto::Webm => Self::Webm,
            ContainerDto::Ogg => Self::Ogg,
            ContainerDto::Mp3 => Self::Mp3,
            ContainerDto::Flac => Self::Flac,
            ContainerDto::Wav => Self::Wav,
            ContainerDto::Aiff => Self::Aiff,
            ContainerDto::Aac => Self::Aac,
            ContainerDto::Other => Self::Other,
        }
    }
}

/// 再生可否の表の 1 行（フロントの `canPlayType` の結果）。
#[derive(Debug, Clone, Deserialize, Type)]
#[serde(rename_all = "camelCase")]
pub struct SupportEntryDto {
    pub container: ContainerDto,
    /// ffprobe のコーデック名。
    pub codec: String,
    pub playable: bool,
}

impl From<SupportEntryDto> for SupportEntry {
    fn from(e: SupportEntryDto) -> Self {
        Self {
            container: e.container.into(),
            codec: e.codec,
            playable: e.playable,
        }
    }
}

/// 1 スロット分の再生の報告（docs/playlists.md §6.4）。
#[derive(Debug, Clone, Deserialize, Type)]
#[serde(rename_all = "camelCase")]
pub struct PlayReportDto {
    pub item_id: i64,
    pub unit_id: Option<i64>,
    pub unit_start: bool,
    pub played_ms: i64,
    pub completed: bool,
    pub duration_ms: Option<i64>,
    /// プレイリストから再生したとき。
    pub playlist_id: Option<i64>,
}

impl From<PlayReportDto> for PlayReport {
    fn from(r: PlayReportDto) -> Self {
        Self {
            item_id: r.item_id,
            unit_id: r.unit_id,
            unit_start: r.unit_start,
            playlist_id: r.playlist_id,
            played_ms: r.played_ms,
            completed: r.completed,
            duration_ms: r.duration_ms,
        }
    }
}

/// 再生の設定。
#[derive(Debug, Clone, Serialize, Deserialize, Type)]
#[serde(rename_all = "camelCase")]
pub struct PlayerPrefsDto {
    /// 音量（0〜100）。
    pub volume: u32,
    pub bgm_through_images: bool,
    pub bgm_loop: bool,
    pub image_duration_ms: i64,
    /// 選んだ短い音声をすぐ鳴らす（M11。既定でオン）。
    pub sfx_audition: bool,
}

impl From<PlayerPrefs> for PlayerPrefsDto {
    fn from(p: PlayerPrefs) -> Self {
        Self {
            volume: p.volume,
            bgm_through_images: p.bgm_through_images,
            bgm_loop: p.bgm_loop,
            image_duration_ms: p.image_duration_ms,
            sfx_audition: p.sfx_audition,
        }
    }
}

impl From<PlayerPrefsDto> for PlayerPrefs {
    fn from(p: PlayerPrefsDto) -> Self {
        Self {
            volume: p.volume,
            bgm_through_images: p.bgm_through_images,
            bgm_loop: p.bgm_loop,
            image_duration_ms: p.image_duration_ms,
            sfx_audition: p.sfx_audition,
        }
    }
}

/// 外部プレイヤー。
#[derive(Debug, Clone, Copy, Serialize, Type)]
#[serde(rename_all = "camelCase")]
pub enum ExternalPlayerDto {
    Mpv,
    QuickTime,
}

impl From<ExternalPlayer> for ExternalPlayerDto {
    fn from(p: ExternalPlayer) -> Self {
        match p {
            ExternalPlayer::Mpv => Self::Mpv,
            ExternalPlayer::QuickTime => Self::QuickTime,
        }
    }
}
