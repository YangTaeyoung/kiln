//! Kiln 전 크레이트가 공유하는 테마, 백그라운드 작업, 경로, 설정 저장 유틸리티.

pub mod agents;
pub mod font_catalog;
pub mod fonts;
pub mod icons;
pub mod paths;
pub mod access;
pub mod process;
pub mod store;
pub mod safe_file;
pub mod task;
pub mod theme;
pub mod widgets;

pub use task::Task;
pub use theme::Theme;

extern crate self as kiln_common;
pub mod i18n;
pub use kiln_i18n_macros::trf;
