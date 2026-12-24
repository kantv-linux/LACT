use crate::app::pages::PageId;
use lact_schema::DeviceStats;
use std::sync::Arc;

#[derive(Debug, Clone)]
pub enum AppMsg {
    Error(Arc<anyhow::Error>),
    SelectGpu(String),
    ReloadData {
        full: bool,
    },
    ReloadApiInfo,
    Stats(Arc<DeviceStats>),
    SelectPage(PageId),
    DebugSnapshot,
    ShowPreferencesDialog,
    ExperimentalFeaturesChanged,
    ShowAboutDialog,
    FetchProcessList,
    Crash(String),
    Quit,
}
