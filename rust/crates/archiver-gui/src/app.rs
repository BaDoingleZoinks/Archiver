use archiver_core::cache::{
    build_table_items, filter_table_items, load_metadata_cache, save_metadata_cache,
    sort_table_items, CachedItem, MetaTableItem, MetadataCache, SortColumn, SourceFilter,
};
use archiver_core::config::{
    extract_lang_code, load_ia_credentials, AppPaths, AppSettings, IaCredentials,
};
use archiver_core::history::{
    last_local_upload_time, load_history_lines, load_history_map_dedup, merge_remote_history,
    save_history_map,
};
use archiver_core::ia_client::IaClient;
use archiver_core::ledger::append_ledger_entry;
use archiver_core::metadata_io::ImportPlan;
use archiver_core::pipeline::{
    fetch_latest_remote_upload_ts, run_auto_derive_daemon, run_bulk_derivation, run_metadata_jobs,
    MetaJobGuard, PipelineControl,
};
use archiver_core::sidecar::{discover_sidecars, download_missing_sidecars, SidecarStatus};
use archiver_core::updater::{
    apply_binary_swap_with_history, list_local_builds, UpdateTarget, UpdaterClient,
};
use archiver_core::{AppEvent, StatusColor, WaybackPillEvent, APP_VERSION};
use chrono::Utc;
use eframe::egui::{self, Color32, RichText};
use serde_json::Value;
use std::collections::{HashSet, VecDeque};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MainTab {
    YouTube,
    Wayback,
    Metadata,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LogSubTab {
    Activity,
    History,
}

#[derive(Debug, Clone)]
pub struct WaybackPill {
    pub url: String,
    pub is_dead: bool,
    pub avail_text: String,
    pub avail_color: StatusColor,
    pub button_text: String,
    pub button_enabled: bool,
    pub archive_url: Option<String>,
}

#[derive(Debug, Clone)]
pub enum DialogKind {
    Info { title: String, message: String },
    Error { title: String, message: String },
    Confirm { title: String, message: String, action: ConfirmAction },
    Prompt { title: String, label: String, value: String, action: PromptAction },
}

#[derive(Debug, Clone)]
pub enum ConfirmAction {
    FirstRunIaPrompt,
    DeleteTagPreset(String),
    RemoveLedgerStep1 { name: String, path: PathBuf },
    RemoveLedgerStep2DeleteFile { path: PathBuf },
    CreateMissingLedger { name: String, path: PathBuf },
    ConfirmClearTagsThenBulk {
        idents: Vec<String>,
        update_tags: bool,
        new_tags: Vec<String>,
        update_lang: bool,
        new_lang: String,
    },
    ConfirmBulkOverwrite {
        idents: Vec<String>,
        update_tags: bool,
        new_tags: Vec<String>,
        update_lang: bool,
        new_lang: String,
    },
    DerivationLockedThenBulk {
        idents: Vec<String>,
        update_tags: bool,
        new_tags: Vec<String>,
        update_lang: bool,
        new_lang: String,
    },
    DerivationLockedThenImport(ImportPlan),
    ConfirmBulkDerivation(Vec<String>),
    ConfirmApplyUpdate(UpdateTarget),
    ConfirmRestoreLocalBuild(PathBuf),
    RestartAfterUpdate(String),
}

#[derive(Debug, Clone)]
pub enum PromptAction {
    RenameUrlPreset { original: String },
    RenameLedger { original: String },
    ChooseLedgerFriendlyName { path: PathBuf },
    NewLedgerFriendlyName,
}

#[derive(Default)]
pub struct IaSetupState {
    pub open: bool,
    pub tab: usize, // 0 = S3 Keys, 1 = Email/Password Login
    pub s3_access: String,
    pub s3_secret: String,
    pub show_secret: bool,
    pub s3_email: String,
    pub login_email: String,
    pub login_password: String,
    pub show_password: bool,
    pub status: String,
    pub busy: bool,
}

#[derive(Default)]
pub struct UpdaterState {
    pub open: bool,
    pub repo_input: String,
    pub branch_input: String,
    pub branches: Vec<String>,
    pub targets: Vec<UpdateTarget>,
    pub selected_idx: usize,
    pub show_commits: bool,
    pub status: String,
    pub busy: bool,
}

#[derive(Debug)]
pub enum InternalUiMsg {
    IaSaveFinished(Result<(IaCredentials, String), String>),
    UpdaterBranchesLoaded(Vec<String>),
    UpdaterTargetsLoaded(Result<Vec<UpdateTarget>, String>),
    UpdaterStatus(String),
    UpdaterStaged(Result<(PathBuf, String), String>),
}

pub struct ArchiverApp {
    pub rt: tokio::runtime::Handle,
    pub paths: AppPaths,
    pub settings: AppSettings,
    pub creds: IaCredentials,
    pub ia: IaClient,
    pub sidecars: SidecarStatus,
    pub sidecar_busy: bool,
    pub sidecar_status: String,

    pub tx: mpsc::UnboundedSender<AppEvent>,
    pub rx: mpsc::UnboundedReceiver<AppEvent>,
    pub ui_tx: mpsc::UnboundedSender<InternalUiMsg>,
    pub ui_rx: mpsc::UnboundedReceiver<InternalUiMsg>,

    pub active_tab: MainTab,
    pub log_sub_tab: LogSubTab,
    pub update_btn_text: String,
    pub ia_status_text: String,
    pub last_ia_status_check: Instant,
    pub dark_applied: Option<bool>,
    pub first_frame: bool,
    pub flash_requested: bool,

    // Tab 1 state
    pub url_preset_fetching: bool,
    pub pipeline_running: bool,
    pub pipeline_stopping: bool,
    pub pipeline_paused: bool,
    pub ia_status_checking: bool,
    pub remote_check_in_flight: bool,
    pub pipeline_progress: String,
    pub pipeline_control: Option<PipelineControl>,
    pub log_text: String,
    pub history_text: String,
    pub history_status: String,
    pub history_syncing: bool,
    pub cache_arc: Arc<Mutex<MetadataCache>>,
    pub remote_ts_arc: Arc<Mutex<f64>>,
    pub last_remote_check: Instant,
    pub last_local_log_ts: f64,

    // Tab 2 state
    pub wiki_url: String,
    pub wayback_fetching: bool,
    pub wayback_fetch_cancel: CancellationToken,
    pub wayback_status: String,
    pub wayback_pills: Vec<WaybackPill>,
    pub spn_queued_urls: HashSet<String>,
    pub spn_cancel: CancellationToken,
    pub spn_job_tx: mpsc::UnboundedSender<archiver_core::wayback::SpnJobRequest>,

    // Tab 3 state
    pub meta_search: String,
    pub meta_source_filter: SourceFilter,
    pub meta_sync_status: String,
    pub meta_syncing: bool,
    pub meta_all_items: Vec<MetaTableItem>,
    pub meta_filtered_items: Vec<MetaTableItem>,
    pub meta_selected_ids: HashSet<String>,
    pub meta_highlighted_ids: HashSet<String>,
    pub meta_last_clicked_idx: Option<usize>,
    pub meta_last_checkbox_ident: Option<String>,
    pub meta_sort_col: SortColumn,
    pub meta_sort_reverse: bool,
    pub meta_apply_tags: bool,
    pub meta_tags_input: String,
    pub meta_apply_lang: bool,
    pub meta_lang_input: String,
    pub meta_status: String,
    pub meta_prog_done: usize,
    pub meta_prog_total: usize,
    pub meta_job_guard: MetaJobGuard,
    pub meta_job_label: &'static str,
    pub meta_cancel: Option<CancellationToken>,
    pub auto_derive_status: String,
    pub auto_derive_cancel: Option<CancellationToken>,
    pub auto_derive_interval_arc: Arc<Mutex<u64>>,

    // Modals
    pub ia_setup: IaSetupState,
    pub updater: UpdaterState,
    pub import_preview: Option<ImportPlan>,
    pub dialogs: VecDeque<DialogKind>,
}

impl ArchiverApp {
    pub fn new(cc: &eframe::CreationContext<'_>, rt: tokio::runtime::Handle) -> Self {
        let paths = AppPaths::resolve();
        let settings = AppSettings::load(&paths);
        let creds = load_ia_credentials();
        let ia = IaClient::new().expect("Failed to initialize HTTP client");
        let sidecars = discover_sidecars(&paths);
        let (tx, rx) = mpsc::unbounded_channel();
        let (ui_tx, ui_rx) = mpsc::unbounded_channel();

        let cache = load_metadata_cache(&paths.metadata_cache_path());
        let cache_arc = Arc::new(Mutex::new(cache));
        let remote_ts_arc = Arc::new(Mutex::new(0.0));
        let history_text = load_history_lines(&paths.history_log_path());
        let last_local_log_ts = last_local_upload_time(&paths.history_log_path());

        // Spawn single sequential SPN worker loop
        let spn_cancel = CancellationToken::new();
        let (spn_job_tx, mut spn_job_rx) =
            mpsc::unbounded_channel::<archiver_core::wayback::SpnJobRequest>();
        let spn_tx = tx.clone();
        let spn_cancel_bg = spn_cancel.clone();
        rt.spawn(async move {
            let Ok(wb) = archiver_core::wayback::WaybackClient::new() else {
                let _ = spn_tx.send(AppEvent::Wayback(WaybackPillEvent::Status(
                    "Error: Could not initialize Wayback client.".into(),
                )));
                return;
            };
            while let Some(job) = spn_job_rx.recv().await {
                if spn_cancel_bg.is_cancelled() {
                    break;
                }
                let delay = job.cooldown_secs;
                wb.process_spn_job(&job, &spn_tx, &spn_cancel_bg).await;
                if spn_cancel_bg.is_cancelled() {
                    break;
                }
                let has_more = !spn_job_rx.is_empty();
                if delay > 0 && (has_more || job.personal_archive) {
                    let _ = spn_tx.send(AppEvent::Wayback(WaybackPillEvent::Status(format!(
                        "Waiting {delay}s cooldown..."
                    ))));
                    tokio::select! {
                        _ = spn_cancel_bg.cancelled() => break,
                        _ = tokio::time::sleep(Duration::from_secs(delay)) => {}
                    }
                }
                if spn_job_rx.is_empty() {
                    let _ = spn_tx.send(AppEvent::Wayback(WaybackPillEvent::Status("Ready.".into())));
                }
            }
        });

        let mut app = Self {
            rt,
            paths,
            updater: UpdaterState {
                repo_input: settings.github_repo.clone(),
                branch_input: settings.update_branch.clone(),
                branches: vec![settings.update_branch.clone()],
                ..Default::default()
            },
            settings,
            creds,
            ia,
            sidecars,
            sidecar_busy: false,
            sidecar_status: String::new(),
            tx,
            rx,
            ui_tx,
            ui_rx,
            active_tab: MainTab::YouTube,
            log_sub_tab: LogSubTab::Activity,
            update_btn_text: "Check for Updates / Sync".into(),
            ia_status_text: "IA Status: Unknown".into(),
            last_ia_status_check: Instant::now()
                .checked_sub(Duration::from_secs(310))
                .unwrap_or_else(Instant::now),
            dark_applied: None,
            first_frame: true,
            flash_requested: false,
            url_preset_fetching: false,
            pipeline_running: false,
            pipeline_stopping: false,
            pipeline_paused: false,
            ia_status_checking: false,
            remote_check_in_flight: false,
            pipeline_progress: "-/- for channel/playlist".into(),
            pipeline_control: None,
            log_text: String::new(),
            history_text,
            history_status: String::new(),
            history_syncing: false,
            cache_arc,
            remote_ts_arc,
            last_remote_check: Instant::now()
                .checked_sub(Duration::from_secs(130))
                .unwrap_or_else(Instant::now),
            last_local_log_ts,
            wiki_url: String::new(),
            wayback_fetching: false,
            wayback_fetch_cancel: CancellationToken::new(),
            wayback_status: "Ready.".into(),
            wayback_pills: Vec::new(),
            spn_queued_urls: HashSet::new(),
            spn_cancel,
            spn_job_tx,
            meta_search: String::new(),
            meta_source_filter: SourceFilter::All,
            meta_sync_status: String::new(),
            meta_syncing: false,
            meta_all_items: Vec::new(),
            meta_filtered_items: Vec::new(),
            meta_selected_ids: HashSet::new(),
            meta_highlighted_ids: HashSet::new(),
            meta_last_clicked_idx: None,
            meta_last_checkbox_ident: None,
            meta_sort_col: SortColumn::Date,
            meta_sort_reverse: true,
            meta_apply_tags: true,
            meta_tags_input: String::new(),
            meta_apply_lang: false,
            meta_lang_input: "Spanish (spa)".into(),
            meta_status: "Ready. Double-click a row to load its metadata.".into(),
            meta_prog_done: 0,
            meta_prog_total: 0,
            meta_job_guard: MetaJobGuard::default(),
            meta_job_label: "Bulk Update",
            meta_cancel: None,
            auto_derive_status: "Engine Stopped".into(),
            auto_derive_cancel: None,
            auto_derive_interval_arc: Arc::new(Mutex::new(15)),
            ia_setup: IaSetupState::default(),
            import_preview: None,
            dialogs: VecDeque::new(),
        };

        *app.auto_derive_interval_arc.lock().unwrap() = app.settings.auto_derive_interval.max(1);
        app.apply_theme(&cc.egui_ctx);
        app.reload_metadata_items();
        app.spawn_startup_update_check();
        if app.settings.auto_derive {
            app.toggle_auto_derive_engine();
        }

        if !app.creds.has_s3_keys() {
            app.dialogs.push_back(DialogKind::Confirm {
                title: "Internet Archive Setup Required".into(),
                message: "Welcome to The Archiver!\n\n\
                    No Internet Archive credentials were found on this computer.\n\n\
                    To upload videos and use archive features, you need to configure your Internet Archive account.\n\n\
                    Would you like to configure your credentials now?"
                    .into(),
                action: ConfirmAction::FirstRunIaPrompt,
            });
        }

        app
    }

    pub fn apply_theme(&mut self, ctx: &egui::Context) {
        if self.dark_applied == Some(self.settings.dark_mode) {
            return;
        }
        self.dark_applied = Some(self.settings.dark_mode);
        let mut visuals = if self.settings.dark_mode {
            egui::Visuals::dark()
        } else {
            egui::Visuals::light()
        };
        visuals.window_corner_radius = egui::CornerRadius::same(6);
        ctx.set_visuals(visuals);
    }

    pub fn log_append(&mut self, line: &str) {
        self.log_text.push_str(line);
        self.log_text.push('\n');
    }

    pub fn refresh_history(&mut self) {
        self.history_text = load_history_lines(&self.paths.history_log_path());
        self.last_local_log_ts = last_local_upload_time(&self.paths.history_log_path());
    }

    pub fn reload_metadata_items(&mut self) {
        let mut items = {
            let cache = self.cache_arc.lock().unwrap();
            build_table_items(&cache, &self.paths.history_log_path())
        };
        sort_table_items(
            &mut items,
            self.meta_sort_col,
            self.meta_sort_reverse,
            &self.meta_selected_ids,
        );
        self.meta_all_items = items;
        let valid_ids: HashSet<String> = self
            .meta_all_items
            .iter()
            .map(|it| it.identifier.clone())
            .collect();
        self.meta_selected_ids.retain(|id| valid_ids.contains(id));
        self.meta_highlighted_ids
            .retain(|id| valid_ids.contains(id));
        self.refilter_metadata_items();
    }

    pub fn refilter_metadata_items(&mut self) {
        self.meta_filtered_items = filter_table_items(
            &self.meta_all_items,
            &self.meta_search,
            self.meta_source_filter,
        );
        self.meta_last_clicked_idx = None;
    }

    pub fn resort_metadata_items(&mut self, col: SortColumn) {
        if self.meta_sort_col == col {
            self.meta_sort_reverse = !self.meta_sort_reverse;
        } else {
            self.meta_sort_col = col;
            self.meta_sort_reverse = false;
        }
        sort_table_items(
            &mut self.meta_all_items,
            self.meta_sort_col,
            self.meta_sort_reverse,
            &self.meta_selected_ids,
        );
        self.refilter_metadata_items();
    }

    pub fn open_ia_setup(&mut self) {
        self.ia_setup = IaSetupState {
            open: true,
            tab: 0,
            s3_access: String::new(),
            s3_secret: String::new(),
            show_secret: false,
            s3_email: self.settings.ia_uploader_email.clone(),
            login_email: self.settings.ia_uploader_email.clone(),
            login_password: String::new(),
            show_password: false,
            status: String::new(),
            busy: false,
        };
    }

    pub fn open_updater(&mut self) {
        self.updater.open = true;
        self.updater.repo_input = self.settings.github_repo.clone();
        self.updater.branch_input = self.settings.update_branch.clone();
        if self.updater.targets.is_empty() && !self.updater.busy {
            self.spawn_fetch_update_targets();
        }
    }

    pub fn spawn_startup_update_check(&self) {
        let repo = self.settings.github_repo.clone();
        let branch = self.settings.update_branch.clone();
        let tx = self.tx.clone();
        self.rt.spawn(async move {
            tokio::time::sleep(Duration::from_millis(1800)).await;
            let Ok(client) = UpdaterClient::new() else {
                return;
            };
            if let Ok(Some(tag)) = client.fetch_latest_release_tag(&repo, &branch).await
                && archiver_core::updater::is_newer_version(&tag, APP_VERSION)
            {
                let _ = tx.send(AppEvent::UpdateBadge(format!("Update Available ({tag})")));
            }
        });
    }

    pub fn spawn_ia_status_check(&mut self) {
        if self.ia_status_checking {
            return;
        }
        self.ia_status_checking = true;
        self.last_ia_status_check = Instant::now();
        self.ia_status_text = "Checking IA...".into();
        let ia = self.ia.clone();
        let tx = self.tx.clone();
        self.rt.spawn(async move {
            let status = ia.check_site_status().await;
            let _ = tx.send(AppEvent::IaStatusUpdated(status));
        });
    }

    pub fn spawn_remote_upload_sync(&mut self, force: bool) {
        if self.remote_check_in_flight {
            return;
        }
        if !force && self.last_remote_check.elapsed() < Duration::from_secs(120) {
            return;
        }
        self.remote_check_in_flight = true;
        self.last_remote_check = Instant::now();
        let ia = self.ia.clone();
        let creds = self.creds.clone();
        let hint = self.settings.ia_uploader_email.clone();
        let remote_arc = self.remote_ts_arc.clone();
        let tx = self.tx.clone();
        self.rt.spawn(async move {
            let ts_opt = fetch_latest_remote_upload_ts(&ia, &creds, &hint).await;
            if let Some(ts) = ts_opt {
                let mut r = remote_arc.lock().unwrap();
                if ts > *r {
                    *r = ts;
                }
            }
            let _ = tx.send(AppEvent::UploadTimestampUpdated {
                epoch_secs: ts_opt.unwrap_or(0.0),
                is_remote: true,
            });
        });
    }

    pub fn spawn_history_sync(&mut self) {
        if self.history_syncing {
            self.dialogs.push_back(DialogKind::Info {
                title: "Sync in Progress".into(),
                message: "History sync is already running.".into(),
            });
            return;
        }
        self.history_syncing = true;
        self.history_status = "Connecting to Archive.org account...".into();
        let ia = self.ia.clone();
        let creds = self.creds.clone();
        let hint = self.settings.ia_uploader_email.clone();
        let paths = self.paths.clone();
        let remote_arc = self.remote_ts_arc.clone();
        let tx = self.tx.clone();

        self.rt.spawn(async move {
            let username = if !hint.trim().is_empty() {
                hint.trim().to_string()
            } else if creds.has_s3_keys() {
                match ia.get_username(&creds).await {
                    Ok(u) if !u.is_empty() => u,
                    _ => creds.fallback_username().unwrap_or_default(),
                }
            } else {
                creds.fallback_username().unwrap_or_default()
            };

            if username.is_empty() {
                let _ = tx.send(AppEvent::HistorySyncFinished {
                    added: 0,
                    enriched: 0,
                    total: 0,
                    error: Some(
                        "No Internet Archive account or S3 keys found. Please set them up in 'IA Account Setup'.".into(),
                    ),
                });
                return;
            }

            let escaped_user = username.replace('\\', "\\\\").replace('"', "\\\"");
            let query = format!("uploader:\"{escaped_user}\"");
            match ia
                .search_items_scrape(
                    &query,
                    &["identifier", "title", "publicdate", "addeddate", "date", "ledger"],
                    &[],
                    None,
                    Some(&creds),
                    |_, _| {},
                )
                .await
            {
                Ok((total, items)) => {
                    match merge_remote_history(&paths.history_log_path(), &items) {
                        Ok((added, enriched, _count, mut newest, search_vid_keys)) => {
                            // v2.2.1: Verify unindexed local history entries and prune deleted ones
                            let map = load_history_map_dedup(&paths.history_log_path());
                            let missing: Vec<String> = map
                                .keys()
                                .filter(|k| !search_vid_keys.contains(*k))
                                .cloned()
                                .collect();
                            if !missing.is_empty() {
                                let _ = tx.send(AppEvent::HistoryVerifyProgress(
                                    "Verifying local history...".into(),
                                ));
                                let tot_m = missing.len();
                                let now_ts = chrono::Utc::now().timestamp() as f64;
                                let mut deleted_keys = Vec::new();
                                for (i, vk) in missing.iter().enumerate() {
                                    if i % 10 == 0 {
                                        let _ = tx.send(AppEvent::HistoryVerifyProgress(format!(
                                            "Verifying {i}/{tot_m} unindexed history items..."
                                        )));
                                    }
                                    if let Some(entry) = map.get(vk) {
                                        // Skip uploads newer than 1 hour so unindexed items are never pruned.
                                        if entry.ts > 0.0 && (now_ts - entry.ts) < 3600.0 {
                                            continue;
                                        }
                                        let ident = archiver_core::ledger::sanitize_identifier(&entry.vid);
                                        if matches!(ia.item_exists(&ident).await, Ok(false)) {
                                            deleted_keys.push(vk.clone());
                                        }
                                    }
                                }
                                if !deleted_keys.is_empty() {
                                    // Re-read before saving so concurrent uploads appended during checks are preserved.
                                    let mut fresh_map = load_history_map_dedup(&paths.history_log_path());
                                    let mut removed_any = false;
                                    for k in &deleted_keys {
                                        if fresh_map.remove(k).is_some() {
                                            removed_any = true;
                                        }
                                    }
                                    if removed_any
                                        && let Ok(new_newest) =
                                            save_history_map(&paths.history_log_path(), &fresh_map)
                                    {
                                        newest = new_newest;
                                        let mut r = remote_arc.lock().unwrap();
                                        *r = new_newest;
                                    }
                                }
                            }
                            if newest > 0.0 {
                                let mut r = remote_arc.lock().unwrap();
                                if newest > *r {
                                    *r = newest;
                                }
                            }
                            let _ = tx.send(AppEvent::HistorySyncFinished {
                                added,
                                enriched,
                                total,
                                error: None,
                            });
                        }
                        Err(e) => {
                            let _ = tx.send(AppEvent::HistorySyncFinished {
                                added: 0,
                                enriched: 0,
                                total: 0,
                                error: Some(e.to_string()),
                            });
                        }
                    }
                }
                Err(e) => {
                    let _ = tx.send(AppEvent::HistorySyncFinished {
                        added: 0,
                        enriched: 0,
                        total: 0,
                        error: Some(e.to_string()),
                    });
                }
            }
        });
    }

    pub fn spawn_account_sync(&mut self) {
        if self.meta_syncing || !self.meta_job_guard.try_acquire() {
            self.dialogs.push_back(DialogKind::Info {
                title: "Busy".into(),
                message: "A sync, metadata edit, or derivation job is already running.".into(),
            });
            return;
        }
        self.meta_syncing = true;
        self.meta_sync_status = "Connecting to Archive.org account...".into();

        let ia = self.ia.clone();
        let creds = self.creds.clone();
        let hint = self.settings.ia_uploader_email.clone();
        let paths = self.paths.clone();
        let ledger_path = self.settings.active_ledger_path(&paths);
        let ledger_filename = ledger_path
            .file_name()
            .map(|n| n.to_string_lossy().to_string())
            .unwrap_or_else(|| "archive.txt".into());
        let cache_arc = self.cache_arc.clone();
        let guard = self.meta_job_guard.clone();
        let tx = self.tx.clone();

        self.rt.spawn(async move {
            let _lease = guard.lease();
            let username = if !hint.trim().is_empty() {
                hint.trim().to_string()
            } else if creds.has_s3_keys() {
                match ia.get_username(&creds).await {
                    Ok(u) if !u.is_empty() => u,
                    _ => creds.fallback_username().unwrap_or_default(),
                }
            } else {
                creds.fallback_username().unwrap_or_default()
            };

            if username.is_empty() {
                let _ = tx.send(AppEvent::AccountSyncFinished {
                    count: 0,
                    app_count: 0,
                    legacy_count: 0,
                    added_to_ledger: 0,
                    ledger_filename,
                    error: Some("No IA account credentials configured.".into()),
                });
                return;
            }

            let escaped_user = username.replace('\\', "\\\\").replace('"', "\\\"");
            let query = format!("uploader:\"{escaped_user}\"");
            let tx_prog = tx.clone();
            match ia
                .search_items_scrape(
                    &query,
                    &[
                        "identifier",
                        "title",
                        "subject",
                        "language",
                        "publicdate",
                        "addeddate",
                        "date",
                        "creator",
                        "mediatype",
                    ],
                    &[],
                    None,
                    Some(&creds),
                    move |fetched, total| {
                        if fetched % 50 == 0 || fetched == total {
                            let _ = tx_prog.send(AppEvent::AccountSyncProgress {
                                fetched,
                                total,
                                status: format!("Fetched {fetched}/{total} items..."),
                            });
                        }
                    },
                )
                .await
            {
                Ok((_total, items)) => {
                    let mut existing_sanitized: HashSet<String> =
                        archiver_core::ledger::read_ledger_ids(&ledger_path)
                            .into_iter()
                            .map(|id| archiver_core::ledger::sanitize_identifier(&id))
                            .collect();
                    let mut app_count = 0usize;
                    let mut legacy_count = 0usize;
                    let mut new_entries = Vec::new();
                    let mut count = 0usize;

                    let mut search_idents = HashSet::new();

                    {
                        let mut cache = cache_arc.lock().unwrap();
                        for item in &items {
                            let ident = item.get("identifier").and_then(Value::as_str).unwrap_or("");
                            if ident.is_empty() {
                                continue;
                            }
                            search_idents.insert(ident.to_string());
                            let raw_title =
                                archiver_core::cache::value_to_single_string(item.get("title"));
                            let title = if raw_title.is_empty() {
                                "Unknown Title".to_string()
                            } else {
                                raw_title
                            };
                            let tags: Vec<String> = match item.get("subject") {
                                Some(Value::Array(arr)) => arr
                                    .iter()
                                    .map(|v| archiver_core::cache::value_to_single_string(Some(v)))
                                    .filter(|s| !s.is_empty())
                                    .collect(),
                                Some(Value::String(s)) if !s.trim().is_empty() => {
                                    vec![s.trim().to_string()]
                                }
                                _ => Vec::new(),
                            };
                            let mut date = archiver_core::cache::value_to_single_string(
                                item.get("publicdate")
                                    .or_else(|| item.get("addeddate"))
                                    .or_else(|| item.get("date")),
                            );
                            if date.contains('T') {
                                date = date.replace('T', " ").replace('Z', "");
                            }
                            let lang = archiver_core::cache::value_to_single_string(item.get("language"));
                            let creator =
                                archiver_core::cache::value_to_joined_string(item.get("creator"));
                            let is_app = ident.to_lowercase().starts_with("yt-archive-");
                            let (vid, source) = if is_app {
                                app_count += 1;
                                let v = ident[11..].to_string();
                                let ident_key = ident.to_lowercase();
                                if !v.is_empty() && !existing_sanitized.contains(&ident_key) {
                                    new_entries.push((v.clone(), title.clone()));
                                    existing_sanitized.insert(ident_key);
                                }
                                (v, "app".to_string())
                            } else {
                                legacy_count += 1;
                                (String::new(), "legacy".to_string())
                            };
                            let (existing_pending, existing_state, existing_ledger, existing_updated) =
                                cache
                                    .get(ident)
                                    .map(|c| {
                                        (
                                            c.derivation_pending,
                                            c.derivation_state.clone(),
                                            c.ledger.clone(),
                                            c.last_updated.clone(),
                                        )
                                    })
                                    .unwrap_or((false, None, String::new(), String::new()));
                            cache.insert(
                                ident.to_string(),
                                CachedItem {
                                    identifier: ident.to_string(),
                                    video_id: vid,
                                    title,
                                    tags,
                                    language: lang,
                                    date,
                                    source,
                                    ledger: existing_ledger,
                                    creator,
                                    derivation_pending: existing_pending,
                                    derivation_state: existing_state,
                                    last_updated: existing_updated,
                                },
                            );
                            count += 1;
                        }
                    }

                    // v2.2.1: Verify unindexed local cache items and prune deleted ones
                    let missing_idents: Vec<String> = {
                        let cache = cache_arc.lock().unwrap();
                        cache
                            .keys()
                            .filter(|k| !search_idents.contains(*k))
                            .cloned()
                            .collect()
                    };
                    if !missing_idents.is_empty() {
                        let tot_m = missing_idents.len();
                        let _ = tx.send(AppEvent::AccountSyncProgress {
                            fetched: count,
                            total: count,
                            status: "Verifying local cache items...".into(),
                        });
                        let mut deleted = Vec::new();
                        for (i, ident) in missing_idents.iter().enumerate() {
                            if i % 10 == 0 {
                                let _ = tx.send(AppEvent::AccountSyncProgress {
                                    fetched: count,
                                    total: count,
                                    status: format!("Verifying {i}/{tot_m} unindexed cache items..."),
                                });
                            }
                            if matches!(ia.item_exists(ident).await, Ok(false)) {
                                deleted.push(ident.clone());
                            }
                        }
                        if !deleted.is_empty() {
                            let mut cache = cache_arc.lock().unwrap();
                            for d in deleted {
                                cache.remove(&d);
                            }
                        }
                    }

                    {
                        let cache = cache_arc.lock().unwrap();
                        let _ = save_metadata_cache(&paths.metadata_cache_path(), &cache);
                    }

                    for (vid, title) in &new_entries {
                        let _ = append_ledger_entry(&ledger_path, title, vid, "Synced from Account");
                    }

                    let _ = tx.send(AppEvent::AccountSyncFinished {
                        count,
                        app_count,
                        legacy_count,
                        added_to_ledger: new_entries.len(),
                        ledger_filename,
                        error: None,
                    });
                }
                Err(e) => {
                    let _ = tx.send(AppEvent::AccountSyncFinished {
                        count: 0,
                        app_count: 0,
                        legacy_count: 0,
                        added_to_ledger: 0,
                        ledger_filename,
                        error: Some(e.to_string()),
                    });
                }
            }
        });
    }

    pub fn spawn_metadata_jobs(
        &mut self,
        jobs: Vec<archiver_core::metadata_io::ImportJob>,
        audit_label: &'static str,
    ) {
        if !self.creds.has_s3_keys() {
            self.dialogs.push_back(DialogKind::Info {
                title: "IA Account Required".into(),
                message: "Please configure your Internet Archive S3 API keys in 'IA Account Setup' first.".into(),
            });
            return;
        }
        if !self.meta_job_guard.try_acquire() {
            self.dialogs.push_back(DialogKind::Info {
                title: "Busy".into(),
                message: "A metadata update is already running. Cancel it or wait for it to finish.".into(),
            });
            return;
        }
        let cancel = CancellationToken::new();
        self.meta_cancel = Some(cancel.clone());
        self.meta_job_label = if audit_label == "IMPORT" {
            "Batch Import"
        } else {
            "Bulk Update"
        };
        self.meta_prog_done = 0;
        self.meta_prog_total = jobs.len();
        self.meta_status = format!("Starting {} for {} item(s)...", self.meta_job_label, jobs.len());

        let paths = self.paths.clone();
        let ia = self.ia.clone();
        let creds = self.creds.clone();
        let cache = self.cache_arc.clone();
        let guard = self.meta_job_guard.clone();
        let tx = self.tx.clone();

        self.rt.spawn(async move {
            run_metadata_jobs(jobs, audit_label, paths, ia, creds, cache, guard, cancel, tx).await;
        });
    }

    pub fn spawn_bulk_derivation(&mut self, idents: Vec<String>) {
        if !self.creds.has_s3_keys() {
            self.dialogs.push_back(DialogKind::Info {
                title: "IA Account Required".into(),
                message: "Please configure your Internet Archive S3 API keys in 'IA Account Setup' before queuing derivations.".into(),
            });
            return;
        }
        if !self.meta_job_guard.try_acquire() {
            self.dialogs.push_back(DialogKind::Info {
                title: "Busy".into(),
                message: "A metadata or derivation job is already running.".into(),
            });
            return;
        }
        let cancel = CancellationToken::new();
        self.meta_cancel = Some(cancel.clone());
        self.meta_job_label = "Bulk Derivation";
        self.meta_prog_done = 0;
        self.meta_prog_total = idents.len();
        self.meta_status = format!("Starting bulk derivation for {} item(s)...", idents.len());

        let paths = self.paths.clone();
        let ia = self.ia.clone();
        let creds = self.creds.clone();
        let cache = self.cache_arc.clone();
        let guard = self.meta_job_guard.clone();
        let tx = self.tx.clone();
        self.rt.spawn(async move {
            run_bulk_derivation(idents, paths, ia, creds, cache, guard, cancel, tx).await;
        });
    }

    pub fn toggle_auto_derive_engine(&mut self) {
        if self.settings.auto_derive && !self.creds.has_s3_keys() {
            self.settings.auto_derive = false;
            let _ = self.settings.save(&self.paths);
            self.auto_derive_status = "Engine Stopped (IA Keys Required)".into();
            self.dialogs.push_back(DialogKind::Info {
                title: "IA Account Required".into(),
                message: "Please configure your Internet Archive S3 API keys before enabling the Auto-Derivation Engine.".into(),
            });
            return;
        }
        let _ = self.settings.save(&self.paths);
        *self.auto_derive_interval_arc.lock().unwrap() = self.settings.auto_derive_interval.max(1);
        if self.settings.auto_derive {
            if let Some(old) = self.auto_derive_cancel.take() {
                old.cancel();
            }
            let cancel = CancellationToken::new();
            self.auto_derive_cancel = Some(cancel.clone());
            self.auto_derive_status = "Engine Running...".into();
            let paths = self.paths.clone();
            let ia = self.ia.clone();
            let creds = self.creds.clone();
            let cache = self.cache_arc.clone();
            let guard = self.meta_job_guard.clone();
            let interval_arc = self.auto_derive_interval_arc.clone();
            let tx = self.tx.clone();
            self.rt.spawn(async move {
                run_auto_derive_daemon(paths, ia, creds, cache, guard, interval_arc, cancel, tx)
                    .await;
            });
        } else {
            if let Some(old) = self.auto_derive_cancel.take() {
                old.cancel();
            }
            self.auto_derive_status = "Engine Stopped".into();
        }
    }

    /// Counts items awaiting derivation (v2.2.1 orange badge counter).
    pub fn awaiting_derivation_count(&self) -> usize {
        let cache = self.cache_arc.lock().unwrap();
        self.meta_all_items
            .iter()
            .filter(|it| {
                it.status == "⚠ Needs Derivation"
                    || cache
                        .get(&it.identifier)
                        .is_some_and(|c| c.effective_derivation_state() == Some("needs_derivation"))
            })
            .count()
    }

    /// Counts items in `idents` currently queued for derivation (fixes Python v2.2.1 emoji mismatch bug!).
    pub fn count_derivation_queued(&self, idents: &[String]) -> usize {
        let cache = self.cache_arc.lock().unwrap();
        idents
            .iter()
            .filter(|id| {
                cache
                    .get(*id)
                    .is_some_and(|c| c.effective_derivation_state() == Some("queued"))
                    || self
                        .meta_all_items
                        .iter()
                        .any(|it| &it.identifier == *id && it.status.contains("Deriv Queued"))
            })
            .count()
    }

    pub fn spawn_download_sidecars(&mut self) {
        if self.sidecar_busy {
            return;
        }
        self.sidecar_busy = true;
        self.sidecar_status = "Preparing download...".into();
        let paths = self.paths.clone();
        let tx = self.tx.clone();
        self.rt.spawn(async move {
            let res = download_missing_sidecars(&paths, |msg| {
                let _ = tx.send(AppEvent::SidecarDownloadProgress(msg.to_string()));
            })
            .await
            .map_err(|e| e.to_string());
            let _ = tx.send(AppEvent::SidecarDownloadFinished(res));
        });
    }

    pub fn spawn_fetch_update_targets(&mut self) {
        if self.updater.busy {
            return;
        }
        let repo = self.updater.repo_input.trim().to_string();
        if !repo.contains('/') {
            self.updater.status = "Please enter a valid GitHub repository (owner/repo).".into();
            return;
        }
        let branch = if self.updater.branch_input.trim().is_empty() {
            archiver_core::updater::DEFAULT_UPDATE_BRANCH.to_string()
        } else {
            self.updater.branch_input.trim().to_string()
        };
        self.updater.branch_input = branch.clone();
        self.updater.busy = true;
        self.updater.status = format!("Connecting to GitHub ({repo} @ {branch})...");
        let ui_tx = self.ui_tx.clone();
        self.rt.spawn(async move {
            match UpdaterClient::new() {
                Ok(client) => {
                    if let Ok(branches) = client.fetch_branches(&repo).await {
                        let _ = ui_tx.send(InternalUiMsg::UpdaterBranchesLoaded(branches));
                    }
                    let res = client
                        .fetch_targets_for_branch(&repo, &branch)
                        .await
                        .map_err(|e| e.to_string());
                    let _ = ui_tx.send(InternalUiMsg::UpdaterTargetsLoaded(res));
                }
                Err(e) => {
                    let _ = ui_tx.send(InternalUiMsg::UpdaterTargetsLoaded(Err(e.to_string())));
                }
            }
        });
    }

    pub fn drain_events(&mut self, ctx: &egui::Context) {
        while let Ok(ev) = self.rx.try_recv() {
            match ev {
                AppEvent::Log(line) => self.log_append(&line),
                AppEvent::HistoryUpdated => self.refresh_history(),
                AppEvent::HistorySyncFinished {
                    added,
                    enriched,
                    total,
                    error,
                } => {
                    self.history_syncing = false;
                    if let Some(err) = error {
                        self.history_status = "Sync failed".into();
                        self.dialogs.push_back(DialogKind::Error {
                            title: "Sync Error".into(),
                            message: format!("Could not sync history: {err}"),
                        });
                    } else {
                        self.refresh_history();
                        self.reload_metadata_items();
                        let extra = if enriched > 0 {
                            format!(", {enriched} enriched")
                        } else {
                            String::new()
                        };
                        self.history_status = format!("✓ Synced ({added} new{extra})");
                        self.dialogs.push_back(DialogKind::Info {
                            title: "History Synced".into(),
                            message: format!(
                                "Successfully synchronized upload history from Archive.org!\n\n\
                                 • Account items fetched: {total}\n\
                                 • New items added to history log: {added}\n\n\
                                 (Note: Your local download ledgers remain unchanged.)"
                            ),
                        });
                    }
                }
                AppEvent::MetadataCacheUpdated => self.reload_metadata_items(),
                AppEvent::AccountSyncProgress { status, .. } => {
                    self.meta_sync_status = status;
                }
                AppEvent::AccountSyncFinished {
                    count,
                    app_count,
                    legacy_count,
                    added_to_ledger,
                    ledger_filename,
                    error,
                } => {
                    self.meta_syncing = false;
                    if let Some(err) = error {
                        self.meta_sync_status = "Sync failed".into();
                        self.dialogs.push_back(DialogKind::Error {
                            title: "Sync Error".into(),
                            message: format!("Could not sync from Archive.org: {err}"),
                        });
                    } else {
                        self.meta_sync_status = format!("✓ Synced {count} items");
                        self.reload_metadata_items();
                        let ledger_line = if added_to_ledger > 0 {
                            format!("• Consolidated {added_to_ledger} missing item(s) into {ledger_filename}.")
                        } else {
                            format!("• Local {ledger_filename} ledger is fully up to date.")
                        };
                        self.dialogs.push_back(DialogKind::Info {
                            title: "Account Sync Complete".into(),
                            message: format!(
                                "Successfully synced {count} total items from your Archive.org account!\n\n\
                                 • App Uploads: {app_count}\n\
                                 • Legacy / Pre-App Uploads: {legacy_count}\n\
                                 {ledger_line}"
                            ),
                        });
                    }
                }
                AppEvent::UploadTimestampUpdated { .. } => {
                    self.remote_check_in_flight = false;
                }
                AppEvent::WaybackLinksLoaded { links, status, error } => {
                    self.wayback_status = status;
                    if let Some(err) = error {
                        self.wayback_fetching = false;
                        self.wayback_status = format!("Error: {err}");
                    } else {
                        if links.is_empty() {
                            self.wayback_fetching = false;
                        }
                        self.wayback_pills = links
                            .into_iter()
                            .map(|url| {
                                let already_queued = self.spn_queued_urls.contains(&url);
                                WaybackPill {
                                    url,
                                    is_dead: false,
                                    avail_text: if already_queued {
                                        "Archive job already queued...".into()
                                    } else {
                                        "Checking Wayback Machine...".into()
                                    },
                                    avail_color: StatusColor::Gray,
                                    button_text: if already_queued {
                                        "Queued...".into()
                                    } else {
                                        "Archive Now".into()
                                    },
                                    button_enabled: !already_queued,
                                    archive_url: None,
                                }
                            })
                            .collect();
                    }
                }
                AppEvent::Wayback(wb_ev) => match wb_ev {
                    WaybackPillEvent::Dead(url) => {
                        if let Some(p) = self.wayback_pills.iter_mut().find(|p| p.url == url) {
                            p.is_dead = true;
                        }
                    }
                    WaybackPillEvent::Availability { url, text, color } => {
                        if let Some(p) = self.wayback_pills.iter_mut().find(|p| p.url == url) {
                            p.avail_text = text;
                            p.avail_color = color;
                        }
                    }
                    WaybackPillEvent::JobState {
                        url,
                        button_text,
                        button_enabled,
                        avail_text,
                        avail_color,
                        archive_url,
                    } => {
                        if button_enabled || button_text == "Saved!" {
                            self.spn_queued_urls.remove(&url);
                        }
                        if let Some(p) = self.wayback_pills.iter_mut().find(|p| p.url == url) {
                            p.button_text = button_text;
                            p.button_enabled = button_enabled;
                            if let Some(t) = avail_text {
                                p.avail_text = t;
                            }
                            if let Some(c) = avail_color {
                                p.avail_color = c;
                            }
                            if archive_url.is_some() {
                                p.archive_url = archive_url;
                            }
                        }
                    }
                    WaybackPillEvent::Status(s) => {
                        if s == "Availability check complete." {
                            self.wayback_fetching = false;
                        }
                        self.wayback_status = s;
                    }
                },
                AppEvent::MetaJobProgress { done, total, status } => {
                    self.meta_prog_done = done;
                    self.meta_prog_total = total;
                    self.meta_status = status;
                }
                AppEvent::MetaRowStatus { identifier, status } => {
                    for list in [&mut self.meta_all_items, &mut self.meta_filtered_items] {
                        if let Some(it) = list.iter_mut().find(|x| x.identifier == identifier) {
                            it.status = status.clone();
                        }
                    }
                }
                AppEvent::MetaRowUpdated {
                    identifier,
                    update_tags,
                    new_tags,
                    update_lang,
                    new_lang,
                    update_title,
                    new_title,
                } => {
                    for list in [&mut self.meta_all_items, &mut self.meta_filtered_items] {
                        if let Some(it) = list.iter_mut().find(|x| x.identifier == identifier) {
                            if update_tags {
                                it.tags = new_tags.clone();
                            }
                            if update_lang {
                                it.language = new_lang.clone();
                            }
                            if update_title {
                                it.title = new_title.clone();
                            }
                            it.status = "✔ Updated".into();
                        }
                    }
                }
                AppEvent::MetaJobFinished {
                    success_count,
                    fail_count,
                    was_stopped,
                } => {
                    self.meta_cancel = None;
                    let label = self.meta_job_label;
                    let mut st = format!("{label} completed: {success_count} succeeded");
                    if fail_count > 0 {
                        st.push_str(&format!(", {fail_count} failed"));
                    }
                    if was_stopped {
                        st.push_str(" (Stopped by user)");
                    }
                    self.meta_status = st;
                    let mut detail = format!(
                        "{label} finished!\n\nSucceeded: {success_count}\nFailed: {fail_count}"
                    );
                    if was_stopped {
                        detail.push_str("\n\nThe process was stopped early by user request.");
                    }
                    self.dialogs.push_back(DialogKind::Info {
                        title: format!("{label} Complete"),
                        message: detail,
                    });
                }
                AppEvent::UpdateBadge(text) => self.update_btn_text = text,
                AppEvent::IaStatusUpdated(text) => {
                    self.ia_status_checking = false;
                    self.ia_status_text = text;
                }
                AppEvent::PipelineProgress(text) => self.pipeline_progress = text,
                AppEvent::AutoDeriveStatus(text) => self.auto_derive_status = text,
                AppEvent::HistoryVerifyProgress(text) => self.history_status = text,
                AppEvent::WarningDialog { title, message } => {
                    self.dialogs.push_back(DialogKind::Info { title, message });
                }
                AppEvent::PlaylistTitleFetched { url, result } => {
                    self.url_preset_fetching = false;
                    match result {
                        Ok(title) => {
                            let entry = format!("{title} ({url})");
                            if !self.settings.url_presets.contains(&entry) {
                                self.settings.url_presets.push(entry.clone());
                                if self.settings.url.trim() == url {
                                    self.settings.url = entry;
                                }
                                let _ = self.settings.save(&self.paths);
                                self.dialogs.push_back(DialogKind::Info {
                                    title: "Preset Saved".into(),
                                    message: format!("Saved: {title}"),
                                });
                            } else {
                                self.dialogs.push_back(DialogKind::Info {
                                    title: "Preset Exists".into(),
                                    message: format!("Already saved: {title}"),
                                });
                            }
                        }
                        Err(e) => {
                            self.dialogs.push_back(DialogKind::Error {
                                title: "Error".into(),
                                message: format!("Could not fetch title: {e}"),
                            });
                        }
                    }
                }
                AppEvent::SidecarDownloadProgress(s) => self.sidecar_status = s,
                AppEvent::SidecarDownloadFinished(res) => {
                    self.sidecar_busy = false;
                    self.sidecars = discover_sidecars(&self.paths);
                    match res {
                        Ok(msg) => {
                            self.sidecar_status = msg.clone();
                            self.dialogs.push_back(DialogKind::Info {
                                title: "Helper Tools Ready".into(),
                                message: msg,
                            });
                        }
                        Err(e) => {
                            self.sidecar_status = format!("Download failed: {e}");
                            self.dialogs.push_back(DialogKind::Error {
                                title: "Helper Download Failed".into(),
                                message: e,
                            });
                        }
                    }
                }
                AppEvent::AlertFlash => self.flash_requested = true,
                AppEvent::PipelineFinished => {
                    self.pipeline_running = false;
                    self.pipeline_stopping = false;
                    self.pipeline_paused = false;
                    self.pipeline_control = None;
                    self.pipeline_progress = "-/- for channel/playlist".into();
                }
            }
            ctx.request_repaint();
        }

        while let Ok(msg) = self.ui_rx.try_recv() {
            match msg {
                InternalUiMsg::IaSaveFinished(res) => {
                    self.ia_setup.busy = false;
                    match res {
                        Ok((new_creds, email)) => {
                            self.creds = new_creds;
                            // Always sync uploader email (empty clears stale previous account hint).
                            self.settings.ia_uploader_email = email;
                            let _ = self.settings.save(&self.paths);
                            if self.settings.auto_derive {
                                self.toggle_auto_derive_engine();
                            }
                            self.ia_setup.open = false;
                            self.dialogs.push_back(DialogKind::Info {
                                title: "Success".into(),
                                message: "Internet Archive credentials configured successfully!\n\n\
                                          Your keys are saved to your local user profile (ia.ini) and will never be shared."
                                    .into(),
                            });
                        }
                        Err(e) => {
                            self.ia_setup.status = "Authentication / Save error.".into();
                            self.dialogs.push_back(DialogKind::Error {
                                title: "Configuration Error".into(),
                                message: format!("Could not save credentials:\n{e}"),
                            });
                        }
                    }
                }
                InternalUiMsg::UpdaterBranchesLoaded(branches) => {
                    self.updater.branches = branches;
                    if !self
                        .updater
                        .branches
                        .iter()
                        .any(|b| b == &self.updater.branch_input)
                    {
                        self.updater.branches.push(self.updater.branch_input.clone());
                    }
                }
                InternalUiMsg::UpdaterTargetsLoaded(res) => {
                    self.updater.busy = false;
                    match res {
                        Ok(targets) => {
                            self.updater.selected_idx = 0;
                            self.updater.status = format!("Loaded {} target(s).", targets.len());
                            self.updater.targets = targets;
                        }
                        Err(e) => {
                            self.updater.targets.clear();
                            self.updater.selected_idx = 0;
                            self.updater.status = format!("Notice: GitHub check: {e}");
                        }
                    }
                }
                InternalUiMsg::UpdaterStatus(s) => self.updater.status = s,
                InternalUiMsg::UpdaterStaged(res) => {
                    self.updater.busy = false;
                    match res {
                        Ok((staged_exe, label)) => {
                            match std::env::current_exe() {
                                Ok(cur_exe) => {
                                    match apply_binary_swap_with_history(
                                        &staged_exe,
                                        &cur_exe,
                                        &self.paths.local_builds_dir(),
                                    ) {
                                        Ok(_) => {
                                            self.updater.status = "Update installed! Restart required.".into();
                                            self.dialogs.push_back(DialogKind::Confirm {
                                                title: "Update Complete".into(),
                                                message: format!(
                                                    "Successfully updated The Archiver to {label}!\n\n\
                                                     A backup of the previous build was safely archived in the 'local_builds' folder.\n\n\
                                                     Would you like to restart the application now?"
                                                ),
                                                action: ConfirmAction::RestartAfterUpdate(
                                                    cur_exe.to_string_lossy().to_string(),
                                                ),
                                            });
                                        }
                                        Err(e) => {
                                            self.updater.status = "Update swap failed.".into();
                                            self.dialogs.push_back(DialogKind::Error {
                                                title: "Update Failed".into(),
                                                message: format!("Could not replace executable:\n{e}"),
                                            });
                                        }
                                    }
                                }
                                Err(e) => {
                                    self.dialogs.push_back(DialogKind::Error {
                                        title: "Update Failed".into(),
                                        message: format!("Could not locate current executable: {e}"),
                                    });
                                }
                            }
                        }
                        Err(e) => {
                            self.updater.status = "Update failed.".into();
                            self.dialogs.push_back(DialogKind::Error {
                                title: "Update Failed".into(),
                                message: format!("Could not complete update:\n{e}"),
                            });
                        }
                    }
                }
            }
            ctx.request_repaint();
        }
    }

    pub fn elapsed_upload_label(&self) -> String {
        let remote = *self.remote_ts_arc.lock().unwrap();
        let last = self.last_local_log_ts.max(remote);
        if last <= 0.0 {
            return "Time since last upload: No uploads yet".into();
        }
        let now = Utc::now().timestamp() as f64;
        let elapsed = (now - last).max(0.0) as u64;
        let h = elapsed / 3600;
        let m = (elapsed % 3600) / 60;
        let s = elapsed % 60;
        let time_str = if h > 0 {
            format!("{h}h {m}m {s}s")
        } else {
            format!("{m}m {s}s")
        };
        if remote > 0.0 && remote > self.last_local_log_ts {
            format!("Time since last upload: {time_str} [Cloud]")
        } else {
            format!("Time since last upload: {time_str}")
        }
    }

    pub fn backup_status_text(&self) -> (String, bool) {
        let builds = list_local_builds(&self.paths.local_builds_dir());
        if !builds.is_empty() {
            (format!("{} local builds available to restore", builds.len()), true)
        } else {
            ("No previous local builds found".into(), false)
        }
    }

    pub fn status_color(&self, c: StatusColor) -> Color32 {
        match c {
            StatusColor::Gray => Color32::GRAY,
            StatusColor::Green => Color32::from_rgb(40, 167, 69),
            StatusColor::Red => Color32::from_rgb(220, 53, 69),
            StatusColor::Orange => Color32::from_rgb(230, 126, 34),
        }
    }

    pub fn build_bulk_jobs(
        &self,
        idents: Vec<String>,
        update_tags: bool,
        new_tags: Vec<String>,
        update_lang: bool,
        new_lang: String,
    ) -> Vec<archiver_core::metadata_io::ImportJob> {
        idents
            .into_iter()
            .map(|identifier| archiver_core::metadata_io::ImportJob {
                identifier,
                update_tags,
                new_tags: new_tags.clone(),
                update_lang,
                new_lang: new_lang.clone(),
                update_title: false,
                new_title: String::new(),
            })
            .collect()
    }

    pub fn start_bulk_update_prompt(&mut self) {
        let selected_idents: Vec<String> = self
            .meta_all_items
            .iter()
            .filter(|it| self.meta_selected_ids.contains(&it.identifier))
            .map(|it| it.identifier.clone())
            .collect();
        if selected_idents.is_empty() {
            self.dialogs.push_back(DialogKind::Info {
                title: "No Items Selected".into(),
                message: "Please select at least one video to update using the checkboxes.".into(),
            });
            return;
        }
        if !self.meta_apply_tags && !self.meta_apply_lang {
            self.dialogs.push_back(DialogKind::Info {
                title: "No Fields Selected".into(),
                message: "Please check at least one field to update ('Update Tags' or 'Update Language').".into(),
            });
            return;
        }
        let new_tags: Vec<String> = if self.meta_apply_tags {
            self.meta_tags_input
                .split(',')
                .map(|t| t.trim().to_string())
                .filter(|t| !t.is_empty())
                .collect()
        } else {
            Vec::new()
        };
        let target_lang = if self.meta_apply_lang {
            extract_lang_code(&self.meta_lang_input).unwrap_or_default()
        } else {
            String::new()
        };

        // v2.2.1 Derivation Locked Warning (works consistently for manual AND daemon-queued items)
        let queued_n = self.count_derivation_queued(&selected_idents);
        if queued_n > 0 {
            self.dialogs.push_back(DialogKind::Confirm {
                title: "Derivation Locked Warning".into(),
                message: format!(
                    "{queued_n} of the selected items were recently queued for derivation.\n\n\
                     The Internet Archive typically locks items while they are processing, which means \
                     metadata edits for these items will likely fail and return an error.\n\n\
                     Do you want to proceed anyway?"
                ),
                action: ConfirmAction::DerivationLockedThenBulk {
                    idents: selected_idents,
                    update_tags: self.meta_apply_tags,
                    new_tags,
                    update_lang: self.meta_apply_lang,
                    new_lang: target_lang,
                },
            });
            return;
        }
        self.continue_bulk_update_after_deriv_check(selected_idents, self.meta_apply_tags, new_tags, self.meta_apply_lang, target_lang);
    }

    pub fn continue_bulk_update_after_deriv_check(
        &mut self,
        selected_idents: Vec<String>,
        update_tags: bool,
        new_tags: Vec<String>,
        update_lang: bool,
        target_lang: String,
    ) {
        if update_tags && new_tags.is_empty() {
            self.dialogs.push_back(DialogKind::Confirm {
                title: "Confirm Clear Tags".into(),
                message: "You checked 'Update Tags' but did not enter any tags.\n\n\
                    This will REMOVE/CLEAR all subject tags for the selected items.\n\n\
                    Are you sure you want to proceed?"
                    .into(),
                action: ConfirmAction::ConfirmClearTagsThenBulk {
                    idents: selected_idents,
                    update_tags,
                    new_tags,
                    update_lang,
                    new_lang: target_lang,
                },
            });
            return;
        }
        self.queue_bulk_final_confirm(selected_idents, update_tags, new_tags, update_lang, target_lang);
    }

    pub fn queue_bulk_final_confirm(
        &mut self,
        idents: Vec<String>,
        update_tags: bool,
        new_tags: Vec<String>,
        update_lang: bool,
        new_lang: String,
    ) {
        let mut preview: Vec<String> = idents
            .iter()
            .take(3)
            .map(|id| {
                let t = self
                    .meta_all_items
                    .iter()
                    .find(|x| &x.identifier == id)
                    .map(|x| x.title.as_str())
                    .unwrap_or(id.as_str());
                format!("• {t}")
            })
            .collect();
        if idents.len() > 3 {
            preview.push(format!("...and {} more", idents.len() - 3));
        }
        let tags_line = if update_tags {
            if new_tags.is_empty() {
                "• Tags: [CLEAR ALL TAGS]".to_string()
            } else {
                format!("• Tags: {}", new_tags.join(", "))
            }
        } else {
            "• Tags: (Keep Existing)".to_string()
        };
        let lang_line = if update_lang {
            if new_lang.is_empty() {
                "• Language: [CLEAR LANGUAGE]".to_string()
            } else {
                format!("• Language: {new_lang}")
            }
        } else {
            "• Language: (Keep Existing)".to_string()
        };

        self.dialogs.push_back(DialogKind::Confirm {
            title: "Confirm Bulk Metadata Overwrite".into(),
            message: format!(
                "You are about to overwrite metadata for {} item(s) on Internet Archive:\n\n\
                 {tags_line}\n{lang_line}\n\nTarget Items:\n{}\n\nDo you want to proceed?",
                idents.len(),
                preview.join("\n")
            ),
            action: ConfirmAction::ConfirmBulkOverwrite {
                idents,
                update_tags,
                new_tags,
                update_lang,
                new_lang,
            },
        });
    }

    #[cfg(windows)]
    fn try_flash_frame(&mut self, frame: &eframe::Frame) {
        if !self.flash_requested {
            return;
        }
        self.flash_requested = false;
        use raw_window_handle::{HasWindowHandle, RawWindowHandle};
        if let Ok(wh) = frame.window_handle()
            && let RawWindowHandle::Win32(w) = wh.as_raw() {
                archiver_core::platform::flash_window_hwnd(w.hwnd.get());
            }
    }

    #[cfg(not(windows))]
    fn try_flash_frame(&mut self, _frame: &eframe::Frame) {
        self.flash_requested = false;
    }
}

impl eframe::App for ArchiverApp {
    fn ui(&mut self, ui: &mut egui::Ui, frame: &mut eframe::Frame) {
        let ctx = ui.ctx().clone();
        self.drain_events(&ctx);
        self.apply_theme(&ctx);
        self.try_flash_frame(frame);

        if self.first_frame {
            self.first_frame = false;
            self.spawn_remote_upload_sync(true);
            self.spawn_ia_status_check();
        } else {
            if self.last_remote_check.elapsed() >= Duration::from_secs(120) {
                self.spawn_remote_upload_sync(false);
            }
            if self.last_ia_status_check.elapsed() >= Duration::from_secs(300) {
                self.spawn_ia_status_check();
            }
        }

        // Low-overhead periodic repaint: 200ms while work is running, 1s otherwise for elapsed timer.
        if self.pipeline_running
            || self.meta_job_guard.is_running()
            || self.meta_syncing
            || self.history_syncing
            || self.wayback_fetching
            || self.sidecar_busy
            || self.ia_setup.busy
            || self.updater.busy
        {
            ctx.request_repaint_after(Duration::from_millis(200));
        } else {
            ctx.request_repaint_after(Duration::from_secs(1));
        }

        // Top Header Bar (matches Tkinter header toolbar; wraps cleanly when narrowed)
        egui::Panel::top("header_bar").show(ui, |ui| {
            ui.add_space(4.0);
            let compact = ui.available_width() < 780.0;
            let ia_btn_text = if self.creds.has_s3_keys() {
                format!("IA: {}", self.creds.masked_access())
            } else {
                "IA Account Setup".into()
            };

            if compact {
                ui.horizontal_wrapped(|ui| {
                    ui.label(RichText::new(format!("The Archiver (v{APP_VERSION})")).strong().size(14.5));
                    ui.add_space(8.0);
                    let mut dark = self.settings.dark_mode;
                    if ui.checkbox(&mut dark, "Dark Mode").changed() {
                        self.settings.dark_mode = dark;
                        self.apply_theme(&ctx);
                        let _ = self.settings.save(&self.paths);
                    }
                });
                ui.horizontal_wrapped(|ui| {
                    if ui.button(self.ia_status_text.as_str()).clicked() {
                        self.spawn_ia_status_check();
                    }
                    if ui.button(ia_btn_text).clicked() {
                        self.open_ia_setup();
                    }
                    if ui.button(self.update_btn_text.as_str()).clicked() {
                        self.open_updater();
                    }
                });
            } else {
                ui.horizontal(|ui| {
                    ui.label(RichText::new(format!("The Archiver (v{APP_VERSION})")).strong().size(14.5));
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if ui.button(self.update_btn_text.as_str()).clicked() {
                            self.open_updater();
                        }
                        if ui.button(ia_btn_text).clicked() {
                            self.open_ia_setup();
                        }
                        let mut dark = self.settings.dark_mode;
                        if ui.checkbox(&mut dark, "Dark Mode").changed() {
                            self.settings.dark_mode = dark;
                            self.apply_theme(&ctx);
                            let _ = self.settings.save(&self.paths);
                        }
                        if ui.button(self.ia_status_text.as_str()).clicked() {
                            self.spawn_ia_status_check();
                        }
                    });
                });
            }
            ui.add_space(2.0);
            ui.separator();
            // Main 3-Tab Strip
            ui.horizontal_wrapped(|ui| {
                ui.selectable_value(&mut self.active_tab, MainTab::YouTube, "YouTube Video Archiver");
                ui.selectable_value(&mut self.active_tab, MainTab::Wayback, "Wayback Page Archiver");
                ui.selectable_value(&mut self.active_tab, MainTab::Metadata, "Metadata Editor");
            });
            ui.add_space(2.0);
        });

        // Main Central Tab Content
        egui::CentralPanel::default_margins().show(ui, |ui| match self.active_tab {
            MainTab::YouTube => self.render_youtube_tab(ui),
            MainTab::Wayback => self.render_wayback_tab(ui),
            MainTab::Metadata => self.render_metadata_tab(ui),
        });

        // Modal Dialogs
        self.render_modals(&ctx);
    }

    fn on_exit(&mut self) {
        let _ = self.settings.save(&self.paths);
        if let Some(ref ctrl) = self.pipeline_control {
            ctrl.cancel.cancel();
            let _ = ctrl.paused_tx.send(false);
        }
        if let Some(ref c) = self.meta_cancel {
            c.cancel();
        }
        if let Some(ref c) = self.auto_derive_cancel {
            c.cancel();
        }
        self.wayback_fetch_cancel.cancel();
        self.spn_cancel.cancel();
    }
}
