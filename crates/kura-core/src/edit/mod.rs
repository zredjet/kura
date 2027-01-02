//! 編集（docs/editing.md）のうち、エンジン（kura-engine）を動かす側の部品。文書の部品（[`store`]）・バージョン（[`versions`]）・
//! アンカー（[`anchors`]）・保存のジョブ（[`save`]。上書き・別名・バージョンに戻す。M12 の段 2）・下書き（[`drafts`]）・置き換えたバージョンの
//! ファイルと孤立した部品の片付け（[`gc`]。M12 の段 3）・エディタのセッション（[`editor`]。M12 の段 4）。一括のジョブは M14 で
//! ここに足す。

pub mod anchors;
pub mod audio_source;
pub mod batch;
pub(crate) mod batch_plan;
#[cfg(test)]
mod batch_plan_db_tests;
#[cfg(test)]
mod batch_plan_tests;
#[cfg(test)]
mod batch_tests;
pub mod drafts;
pub mod error;
pub mod export_psd;
#[cfg(test)]
mod fixed_tests;
pub mod gc;
#[cfg(test)]
mod gc_tests;
pub mod host;
pub mod layer_import;
pub mod layer_tree;
pub mod ml_assets;
pub mod recipes;
pub mod retire;
#[cfg(test)]
mod retire_tests;
pub mod runtime;
pub mod save;
#[cfg(test)]
mod save_lend_tests;
#[cfg(test)]
mod save_stream_tests;
#[cfg(test)]
mod save_tests;
#[cfg(test)]
mod save_unit_tests;
pub mod services;
pub mod shared;
pub mod starter_recipes;
pub mod storage;
#[cfg(test)]
mod storage_tests;
pub mod store;
#[cfg(test)]
pub(crate) mod testing;
pub mod versions;
pub mod work_pcm;

pub use error::EditorError;
pub use gc::{GcClock, GcHandler};
pub use runtime::{EngineRuntime, RuntimeConfig, pool_sizes};
pub use save::{Base, EditHandler, SaveAction, SaveRequest, start_save};
pub use services::{
    CodecSet, Durability, ENGINE_WORK_DIR, EngineFactory, EngineServices, FullSync,
    HorizonDetector, HorizonSuggestion,
};

use kura_engine::EngineError;

use crate::CoreError;

pub fn fixed_format_id(ext: &str) -> Option<&'static str> {
    if ext.eq_ignore_ascii_case("cube") {
        Some(kura_engine::codec::cube::FORMAT)
    } else {
        crate::import::format_id(ext)
    }
}

/// エンジンのエラーを kura-core のエラーにする（`what` は何をしようとしたか）。文書・部品のエラーは Invalid、上限は TooLarge、
/// 扱えない形式は Unsupported、記録との食い違いは Mismatch、中止は Invalid（呼び出し側が先に中止を見分ける）。
pub fn from_engine(what: &str, e: EngineError) -> CoreError {
    let message = format!("{what}：{e}");
    match e.root() {
        EngineError::Limit(_) => CoreError::TooLarge(message),
        EngineError::Unsupported(_) | EngineError::CodecMissing { .. } => {
            CoreError::Unsupported(message)
        }
        EngineError::Mismatch(_) => CoreError::Mismatch(message),
        EngineError::Io(_) => CoreError::Io(std::io::Error::other(message)),
        EngineError::Invalid(_)
        | EngineError::Canceled
        | EngineError::Decode { .. }
        | EngineError::Encode { .. }
        | EngineError::Internal(_)
        | EngineError::AtNode { .. } => CoreError::Invalid(message),
    }
}
