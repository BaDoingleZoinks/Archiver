pub mod cache;
pub mod config;
pub mod history;
pub mod ia_client;
pub mod ledger;
pub mod metadata_io;
pub mod pipeline;
pub mod platform;
pub mod sidecar;
pub mod updater;
pub mod wayback;

pub const APP_VERSION: &str = env!("CARGO_PKG_VERSION");
pub const DEFAULT_GITHUB_REPO: &str = "BaDoingleZoinks/Archiver";

#[derive(Debug, Clone)]
pub enum WaybackPillEvent {
    Dead(String),
    Availability {
        url: String,
        text: String,
        color: StatusColor,
    },
    JobState {
        url: String,
        button_text: String,
        button_enabled: bool,
        avail_text: Option<String>,
        avail_color: Option<StatusColor>,
        archive_url: Option<String>,
    },
    Status(String),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StatusColor {
    Gray,
    Green,
    Red,
    Orange,
}

#[derive(Debug, Clone)]
pub enum AppEvent {
    Log(String),
    HistoryUpdated,
    HistorySyncFinished {
        added: usize,
        enriched: usize,
        total: usize,
        error: Option<String>,
    },
    MetadataCacheUpdated,
    AccountSyncProgress {
        fetched: usize,
        total: usize,
        status: String,
    },
    AccountSyncFinished {
        count: usize,
        app_count: usize,
        legacy_count: usize,
        added_to_ledger: usize,
        ledger_filename: String,
        error: Option<String>,
    },
    UploadTimestampUpdated {
        epoch_secs: f64,
        is_remote: bool,
    },
    WaybackLinksLoaded {
        links: Vec<String>,
        status: String,
        error: Option<String>,
    },
    Wayback(WaybackPillEvent),
    MetaJobProgress {
        done: usize,
        total: usize,
        status: String,
    },
    MetaRowStatus {
        identifier: String,
        status: String,
    },
    MetaRowUpdated {
        identifier: String,
        update_tags: bool,
        new_tags: Vec<String>,
        update_lang: bool,
        new_lang: String,
        update_title: bool,
        new_title: String,
    },
    MetaJobFinished {
        success_count: usize,
        fail_count: usize,
        was_stopped: bool,
    },
    UpdateBadge(String),
    IaStatusUpdated(String),
    PipelineProgress(String),
    AutoDeriveStatus(String),
    PlaylistTitleFetched {
        url: String,
        result: Result<String, String>,
    },
    SidecarDownloadProgress(String),
    SidecarDownloadFinished(Result<String, String>),
    HistoryVerifyProgress(String),
    WarningDialog {
        title: String,
        message: String,
    },
    AlertFlash,
    PipelineFinished,
}
