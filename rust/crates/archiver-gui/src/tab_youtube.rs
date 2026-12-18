use crate::app::{ArchiverApp, ConfirmAction, DialogKind, LogSubTab, PromptAction};
use archiver_core::config::{
    apply_content_type_to_url, extract_lang_code, extract_url_from_preset,
    is_channel_content_type_eligible, CONTENT_TYPES, RESOLUTIONS, TAB1_LANGUAGES,
};
use archiver_core::ledger::ensure_ledger_exists;
use archiver_core::pipeline::{run_archival_pipeline, PipelineConfig, PipelineControl};
use archiver_core::platform::open_path_or_url;
use archiver_core::sidecar::{fetch_playlist_title, precheck_url_has_items};
use archiver_core::AppEvent;
use eframe::egui::{self, Color32, RichText};
use std::path::PathBuf;
use tokio::sync::watch;
use tokio_util::sync::CancellationToken;

impl ArchiverApp {
    pub fn render_youtube_tab(&mut self, ui: &mut egui::Ui) {
        // Helper sidecar banner if yt-dlp or ffmpeg is missing
        if !self.sidecars.ready_for_archiving() {
            let mut missing = Vec::new();
            if self.sidecars.ytdlp.is_none() {
                missing.push("yt-dlp.exe");
            }
            if self.sidecars.ffmpeg.is_none() {
                missing.push("ffmpeg.exe");
            }
            egui::Frame::group(ui.style())
                .fill(if self.settings.dark_mode {
                    Color32::from_rgb(65, 48, 20)
                } else {
                    Color32::from_rgb(255, 243, 205)
                })
                .show(ui, |ui| {
                    ui.horizontal(|ui| {
                        ui.label(
                            RichText::new(format!("Missing helper tool(s): {}", missing.join(", ")))
                                .strong(),
                        );
                        if ui
                            .add_enabled(!self.sidecar_busy, egui::Button::new("Download Missing Helpers"))
                            .clicked()
                        {
                            self.spawn_download_sidecars();
                        }
                        if !self.sidecar_status.is_empty() {
                            ui.label(&self.sidecar_status);
                        }
                    });
                });
            ui.add_space(4.0);
        }

        // Configuration Group
        egui::Frame::group(ui.style()).show(ui, |ui| {
            ui.label(RichText::new("Configuration").strong());
            ui.add_space(4.0);

            egui::Grid::new("yt_config_grid")
                .num_columns(2)
                .spacing([12.0, 6.0])
                .striped(false)
                .show(ui, |ui| {
                    // Row 0: YouTube Playlist URL
                    ui.label("YouTube Playlist URL:");
                    ui.horizontal(|ui| {
                        let avail = (ui.available_width() - 255.0).max(160.0);
                        ui.add(
                            egui::TextEdit::singleline(&mut self.settings.url)
                                .desired_width(avail)
                                .hint_text("Paste playlist/channel URL or pick a preset"),
                        );
                        egui::ComboBox::from_id_salt("url_presets_dd")
                            .selected_text("▾")
                            .width(24.0)
                            .show_ui(ui, |ui| {
                                if self.settings.url_presets.is_empty() {
                                    ui.label("No saved presets");
                                } else {
                                    for p in &self.settings.url_presets.clone() {
                                        if ui.selectable_label(self.settings.url == *p, p).clicked() {
                                            self.settings.url = p.clone();
                                        }
                                    }
                                }
                            });
                        let save_lbl = if self.url_preset_fetching {
                            "Fetching..."
                        } else {
                            "Save Preset"
                        };
                        if ui
                            .add_enabled(!self.url_preset_fetching, egui::Button::new(save_lbl))
                            .clicked()
                        {
                            let val = self.settings.url.trim().to_string();
                            if !val.is_empty() {
                                if let Some(ref ytdlp) = self.sidecars.ytdlp {
                                    self.url_preset_fetching = true;
                                    let ytdlp_p = ytdlp.clone();
                                    let tx = self.tx.clone();
                                    self.rt.spawn(async move {
                                        let res = fetch_playlist_title(&ytdlp_p, &val)
                                            .await
                                            .map_err(|e| e.to_string());
                                        let _ = tx.send(AppEvent::PlaylistTitleFetched { url: val, result: res });
                                    });
                                } else {
                                    self.dialogs.push_back(DialogKind::Error {
                                        title: "yt-dlp Missing".into(),
                                        message: "Please download helper tools first to fetch playlist titles.".into(),
                                    });
                                }
                            }
                        }
                        if ui.button("Rename").clicked() {
                            let val = self.settings.url.trim().to_string();
                            if self.settings.url_presets.contains(&val) {
                                let init = val.split(" (").next().unwrap_or("").to_string();
                                self.dialogs.push_back(DialogKind::Prompt {
                                    title: "Rename Preset".into(),
                                    label: "Enter new name for this playlist:".into(),
                                    value: init,
                                    action: PromptAction::RenameUrlPreset { original: val },
                                });
                            }
                        }
                        if ui.button("Delete").clicked() {
                            let val = self.settings.url.trim().to_string();
                            if let Some(pos) = self.settings.url_presets.iter().position(|x| x == &val) {
                                self.settings.url_presets.remove(pos);
                                self.settings.url.clear();
                                let _ = self.settings.save(&self.paths);
                            }
                        }
                    });
                    ui.end_row();

                    // Row 1: Content Type (Channel only — auto-disabled on playlist/video URLs)
                    ui.label("Content Type (Channel only):");
                    let eligible = is_channel_content_type_eligible(&self.settings.url);
                    if !eligible && self.settings.content_type != "All / Default" {
                        self.settings.content_type = "All / Default".into();
                    }
                    ui.add_enabled_ui(eligible, |ui| {
                        egui::ComboBox::from_id_salt("content_type_combo")
                            .selected_text(&self.settings.content_type)
                            .width(230.0)
                            .show_ui(ui, |ui| {
                                for ct in CONTENT_TYPES {
                                    ui.selectable_value(
                                        &mut self.settings.content_type,
                                        (*ct).to_string(),
                                        *ct,
                                    );
                                }
                            });
                    });
                    ui.end_row();

                    // Row 2: Custom Tags
                    ui.label("Custom Tags (comma-separated):");
                    ui.horizontal(|ui| {
                        let avail = (ui.available_width() - 190.0).max(160.0);
                        ui.add(egui::TextEdit::singleline(&mut self.settings.tags).desired_width(avail));
                        egui::ComboBox::from_id_salt("tags_presets_dd")
                            .selected_text("▾")
                            .width(24.0)
                            .show_ui(ui, |ui| {
                                if self.settings.tags_presets.is_empty() {
                                    ui.label("No saved presets");
                                } else {
                                    for p in &self.settings.tags_presets.clone() {
                                        if ui.selectable_label(self.settings.tags == *p, p).clicked() {
                                            self.settings.tags = p.clone();
                                        }
                                    }
                                }
                            });
                        if ui.button("Save Preset").clicked() {
                            let val = self.settings.tags.trim().to_string();
                            if !val.is_empty() && !self.settings.tags_presets.contains(&val) {
                                self.settings.tags_presets.push(val);
                                let _ = self.settings.save(&self.paths);
                                self.dialogs.push_back(DialogKind::Info {
                                    title: "Preset Saved".into(),
                                    message: "Tags preset saved successfully!".into(),
                                });
                            }
                        }
                        if ui.button("Delete").clicked() {
                            let val = self.settings.tags.trim().to_string();
                            if self.settings.tags_presets.contains(&val) {
                                self.dialogs.push_back(DialogKind::Confirm {
                                    title: "Delete Preset".into(),
                                    message: format!("Are you sure you want to delete this preset?\n\n'{val}'"),
                                    action: ConfirmAction::DeleteTagPreset(val),
                                });
                            }
                        }
                    });
                    ui.end_row();

                    // Row 2: Max Resolution
                    ui.label("Max Resolution:");
                    egui::ComboBox::from_id_salt("max_res_combo")
                        .selected_text(&self.settings.max_resolution)
                        .width(230.0)
                        .show_ui(ui, |ui| {
                            for res in RESOLUTIONS {
                                ui.selectable_value(
                                    &mut self.settings.max_resolution,
                                    (*res).to_string(),
                                    *res,
                                );
                            }
                        });
                    ui.end_row();

                    // Row 3: Metadata Language
                    ui.label("Metadata Language:");
                    egui::ComboBox::from_id_salt("meta_lang_tab1_combo")
                        .selected_text(&self.settings.language)
                        .width(230.0)
                        .show_ui(ui, |ui| {
                            for lang in TAB1_LANGUAGES {
                                ui.selectable_value(
                                    &mut self.settings.language,
                                    (*lang).to_string(),
                                    *lang,
                                );
                            }
                        });
                    ui.end_row();

                    // Row 4: Cookies
                    ui.label("Cookies (Browser or .txt):");
                    ui.horizontal(|ui| {
                        let avail = (ui.available_width() - 90.0).max(160.0);
                        ui.add(
                            egui::TextEdit::singleline(&mut self.settings.cookies_browser)
                                .desired_width(avail)
                                .hint_text("e.g. firefox, chrome, or cookies.txt"),
                        );
                        if ui.button("Browse...").clicked()
                            && let Some(p) = rfd::FileDialog::new()
                                .set_title("Select Cookies File")
                                .add_filter("Cookie / Text Files", &["txt"])
                                .add_filter("All Files", &["*"])
                                .pick_file()
                            {
                                self.settings.cookies_browser = p.to_string_lossy().to_string();
                            }
                    });
                    ui.end_row();

                    // Row 5: Rate Limit Delays (Normal & Rapid Mode)
                    ui.label("Rate Limit Delays:");
                    ui.horizontal(|ui| {
                        ui.label("Normal Mode (min):");
                        ui.add(egui::DragValue::new(&mut self.settings.delay).range(1..=1440));
                        ui.add_space(12.0);
                        ui.label("Rapid Mode (min):");
                        ui.add(egui::DragValue::new(&mut self.settings.rapid_delay).range(1..=1440));
                    });
                    ui.end_row();

                    // Row 6: Download Directory
                    ui.label("Download Directory:");
                    ui.horizontal(|ui| {
                        let avail = (ui.available_width() - 90.0).max(160.0);
                        ui.add(
                            egui::TextEdit::singleline(&mut self.settings.download_dir)
                                .desired_width(avail),
                        );
                        if ui.button("Browse...").clicked()
                            && let Some(dir) = rfd::FileDialog::new()
                                .set_title("Select Download Directory")
                                .set_directory(&self.settings.download_dir)
                                .pick_folder()
                            {
                                self.settings.download_dir = dir.to_string_lossy().to_string();
                            }
                    });
                    ui.end_row();

                    // Row 7: Active Ledger (locked while archiving)
                    ui.label("Active Ledger:");
                    ui.vertical(|ui| {
                        ui.add_enabled_ui(!self.pipeline_running, |ui| {
                            ui.horizontal(|ui| {
                                let keys: Vec<String> =
                                    self.settings.ledger_presets.keys().cloned().collect();
                                egui::ComboBox::from_id_salt("ledger_combo")
                                    .selected_text(&self.settings.ledger_name)
                                    .width((ui.available_width() - 320.0).max(140.0))
                                    .show_ui(ui, |ui| {
                                        for k in keys {
                                            if ui
                                                .selectable_label(self.settings.ledger_name == k, &k)
                                                .clicked()
                                                && let Some(p) =
                                                    self.settings.ledger_presets.get(&k).cloned()
                                                {
                                                    self.settings.ledger_name = k.clone();
                                                    self.settings.ledger_file = p.clone();
                                                    let _ = self.settings.save(&self.paths);
                                                    self.log_append(&format!(
                                                        "Active archive ledger switched to: '{k}' ({p})"
                                                    ));
                                                }
                                        }
                                    });
                                if ui.button("Rename").clicked() {
                                    let orig = self.settings.ledger_name.clone();
                                    self.dialogs.push_back(DialogKind::Prompt {
                                        title: "Rename Ledger".into(),
                                        label: "Enter new display name for this ledger:".into(),
                                        value: orig.clone(),
                                        action: PromptAction::RenameLedger { original: orig },
                                    });
                                }
                                if ui.button("Remove").clicked() {
                                    let curr = self.settings.ledger_name.clone();
                                    if self.settings.ledger_presets.len() == 1
                                        && curr == "Main Archive"
                                        && self
                                            .settings
                                            .ledger_presets
                                            .get("Main Archive")
                                            .map(String::as_str)
                                            == Some("archive.txt")
                                    {
                                        self.dialogs.push_back(DialogKind::Info {
                                            title: "Cannot Remove".into(),
                                            message: "'Main Archive' is the only default ledger and cannot be removed.\n\nUse 'Choose File...' or 'New Ledger...' to switch.".into(),
                                        });
                                    } else {
                                        let path = self.settings.active_ledger_path(&self.paths);
                                        self.dialogs.push_back(DialogKind::Confirm {
                                            title: "Remove Ledger".into(),
                                            message: format!(
                                                "Are you sure you want to remove '{curr}' from your saved ledgers?\n\n(This removes it from the list in the application.)"
                                            ),
                                            action: ConfirmAction::RemoveLedgerStep1 {
                                                name: curr,
                                                path,
                                            },
                                        });
                                    }
                                }
                                if ui.button("Choose File...").clicked()
                                    && let Some(p) = rfd::FileDialog::new()
                                        .set_title("Choose Archive Ledger File")
                                        .add_filter("Text Ledger Files", &["txt"])
                                        .add_filter("All Files", &["*"])
                                        .pick_file()
                                    {
                                        let def_name = p
                                            .file_stem()
                                            .map(|s| s.to_string_lossy().replace('_', " "))
                                            .unwrap_or_else(|| "Custom Ledger".into());
                                        self.dialogs.push_back(DialogKind::Prompt {
                                            title: "Ledger Name".into(),
                                            label: "Enter a friendly display name for this ledger:".into(),
                                            value: def_name,
                                            action: PromptAction::ChooseLedgerFriendlyName { path: p },
                                        });
                                    }
                                if ui.button("New Ledger...").clicked() {
                                    self.dialogs.push_back(DialogKind::Prompt {
                                        title: "New Ledger".into(),
                                        label: "Enter a friendly display name for the new ledger:".into(),
                                        value: "My Archive".into(),
                                        action: PromptAction::NewLedgerFriendlyName,
                                    });
                                }
                            });
                        });
                        let active_path = self.settings.active_ledger_path(&self.paths);
                        ui.label(
                            RichText::new(format!("File: {}", active_path.display()))
                                .small()
                                .color(Color32::GRAY),
                        );
                    });
                    ui.end_row();

                    // Row 8-11: Checkboxes
                    ui.label("");
                    ui.checkbox(
                        &mut self.settings.rapid_mode,
                        "Rapid Upload Mode (Skip IA derivation; remember to queue with Metadata Editor)",
                    );
                    ui.end_row();

                    ui.label("");
                    ui.checkbox(
                        &mut self.settings.keep_files,
                        "Keep video files locally after successful upload",
                    );
                    ui.end_row();

                    ui.label("");
                    ui.checkbox(
                        &mut self.settings.prevent_sleep,
                        "Prevent PC from sleeping while archiving",
                    );
                    ui.end_row();

                    ui.label("");
                    ui.checkbox(
                        &mut self.settings.reverse_playlist,
                        "Download Oldest First (Reverse Playlist)",
                    );
                    ui.end_row();
                });
        });

        ui.add_space(6.0);

        // Action Buttons Row + Elapsed Cooldown Timer
        ui.horizontal(|ui| {
            if ui
                .add_enabled(!self.pipeline_running, egui::Button::new("Start Archiving"))
                .clicked()
            {
                self.start_archiving_pipeline();
            }

            let pause_lbl = if self.pipeline_paused { "Resume" } else { "Pause" };
            if ui
                .add_enabled(self.pipeline_running, egui::Button::new(pause_lbl))
                .clicked()
                && let Some(ref ctrl) = self.pipeline_control {
                    self.pipeline_paused = !self.pipeline_paused;
                    let _ = ctrl.paused_tx.send(self.pipeline_paused);
                    if self.pipeline_paused {
                        self.log_append("\n[PAUSE] Pipeline paused by user. Click 'Resume' to continue.");
                    } else {
                        self.log_append("\n[RESUME] Pipeline resumed.");
                    }
                }

            if ui
                .add_enabled(self.pipeline_running, egui::Button::new("Stop"))
                .clicked()
            {
                self.log_append("\n=== Stop Requested ===");
                self.log_append("Terminating current tasks and stopping pipeline...");
                if let Some(ref ctrl) = self.pipeline_control {
                    ctrl.cancel.cancel();
                    let _ = ctrl.paused_tx.send(false);
                }
                self.pipeline_progress = "-/- for channel/playlist".into();
            }

            if ui.button("Open Active Ledger").clicked() {
                let path = self.settings.active_ledger_path(&self.paths);
                if path.exists() {
                    if let Err(e) = open_path_or_url(&path.to_string_lossy()) {
                        self.log_append(&format!("Warning: Could not open ledger: {e}"));
                    }
                } else {
                    self.dialogs.push_back(DialogKind::Confirm {
                        title: "File Not Found".into(),
                        message: format!(
                            "Ledger file for '{}' does not exist yet:\n\n{}\n\nWould you like to create it now?",
                            self.settings.ledger_name,
                            path.display()
                        ),
                        action: ConfirmAction::CreateMissingLedger {
                            name: self.settings.ledger_name.clone(),
                            path,
                        },
                    });
                }
            }

            if ui.button("Open Settings").clicked() {
                let _ = self.settings.save(&self.paths);
                if let Err(e) = open_path_or_url(&self.paths.settings_path().to_string_lossy()) {
                    self.dialogs.push_back(DialogKind::Error {
                        title: "Error".into(),
                        message: format!("Could not open settings.json: {e}"),
                    });
                }
            }

            ui.add_space(10.0);
            ui.label(RichText::new(&self.pipeline_progress).strong());

            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                let elapsed_txt = self.elapsed_upload_label();
                if ui
                    .add(egui::Label::new(RichText::new(elapsed_txt).strong()).sense(egui::Sense::click()))
                    .on_hover_text("Click to sync latest upload time from Archive.org")
                    .clicked()
                {
                    self.spawn_remote_upload_sync(true);
                }
            });
        });

        ui.add_space(6.0);

        // Nested Log / History Sub-tabs
        ui.horizontal(|ui| {
            ui.selectable_value(&mut self.log_sub_tab, LogSubTab::Activity, "Activity Log");
            ui.selectable_value(&mut self.log_sub_tab, LogSubTab::History, "Archive History");
        });

        let text_bg = if self.settings.dark_mode {
            Color32::from_rgb(30, 30, 30)
        } else {
            Color32::WHITE
        };
        let text_fg = if self.settings.dark_mode {
            Color32::WHITE
        } else {
            Color32::BLACK
        };

        match self.log_sub_tab {
            LogSubTab::Activity => {
                egui::Frame::group(ui.style()).fill(text_bg).show(ui, |ui| {
                    egui::ScrollArea::vertical()
                        .id_salt("activity_log_scroll")
                        .stick_to_bottom(true)
                        .auto_shrink([false, false])
                        .show(ui, |ui| {
                            ui.add(
                                egui::TextEdit::multiline(&mut self.log_text.as_str())
                                    .font(egui::TextStyle::Monospace)
                                    .text_color(text_fg)
                                    .frame(egui::Frame::NONE)
                                    .desired_width(f32::INFINITY),
                            );
                        });
                });
            }
            LogSubTab::History => {
                ui.horizontal(|ui| {
                    if ui
                        .add_enabled(
                            !self.history_syncing,
                            egui::Button::new("Sync & Refresh from Account"),
                        )
                        .clicked()
                    {
                        self.spawn_history_sync();
                    }
                    ui.label(RichText::new(&self.history_status).small().color(Color32::GRAY));
                });
                ui.add_space(3.0);
                egui::Frame::group(ui.style()).fill(text_bg).show(ui, |ui| {
                    egui::ScrollArea::vertical()
                        .id_salt("history_log_scroll")
                        .stick_to_bottom(true)
                        .auto_shrink([false, false])
                        .show(ui, |ui| {
                            ui.add(
                                egui::TextEdit::multiline(&mut self.history_text.as_str())
                                    .font(egui::TextStyle::Monospace)
                                    .text_color(text_fg)
                                    .frame(egui::Frame::NONE)
                                    .desired_width(f32::INFINITY),
                            );
                        });
                });
            }
        }
    }

    pub fn start_archiving_pipeline(&mut self) {
        let raw_url = self.settings.url.trim().to_string();
        if raw_url.is_empty() {
            self.dialogs.push_back(DialogKind::Info {
                title: "Input Error".into(),
                message: "Please enter a YouTube Playlist URL.".into(),
            });
            return;
        }
        let Some(ytdlp_path) = self.sidecars.ytdlp.clone() else {
            self.dialogs.push_back(DialogKind::Error {
                title: "yt-dlp Missing".into(),
                message: "yt-dlp.exe was not found. Click 'Download Missing Helpers' above first.".into(),
            });
            return;
        };
        if !self.creds.has_s3_keys() {
            self.dialogs.push_back(DialogKind::Info {
                title: "IA Account Required".into(),
                message: "Please configure your Internet Archive S3 API keys in 'IA Account Setup' before archiving.".into(),
            });
            return;
        }

        let base_url = extract_url_from_preset(&raw_url);
        let content_type = self.settings.content_type.clone();
        let url = apply_content_type_to_url(&base_url, &content_type);
        let rapid_mode = self.settings.rapid_mode;
        let delay_minutes = if rapid_mode {
            self.settings.rapid_delay
        } else {
            self.settings.delay
        };
        let active_ledger_path = self.settings.active_ledger_path(&self.paths);
        let active_ledger_name = if self.settings.ledger_name.trim().is_empty() {
            "Main Archive".into()
        } else {
            self.settings.ledger_name.trim().to_string()
        };
        let lang_code = extract_lang_code(&self.settings.language);
        let _ = self.settings.save(&self.paths);

        let cancel = CancellationToken::new();
        let (paused_tx, paused_rx) = watch::channel(false);
        self.pipeline_control = Some(PipelineControl {
            cancel: cancel.clone(),
            paused_tx,
        });
        self.pipeline_running = true;
        self.pipeline_paused = false;

        let cfg = PipelineConfig {
            url: url.clone(),
            tags_str: self.settings.tags.trim().to_string(),
            max_resolution: self.settings.max_resolution.clone(),
            base_dir: PathBuf::from(self.settings.download_dir.trim()),
            keep_files: self.settings.keep_files,
            prevent_sleep: self.settings.prevent_sleep,
            delay_minutes,
            rapid_mode,
            content_type_label: content_type.clone(),
            lang_code,
            reverse_playlist: self.settings.reverse_playlist,
            cookies_input: self.settings.cookies_browser.trim().to_string(),
            active_ledger_path,
            active_ledger_name: active_ledger_name.clone(),
            ytdlp_path: ytdlp_path.clone(),
            ffmpeg_path: self.sidecars.ffmpeg.clone(),
            js_runtime: self.sidecars.js_runtime.clone(),
            creds: self.creds.clone(),
            uploader_email: self.settings.ia_uploader_email.clone(),
        };

        let paths = self.paths.clone();
        let ia = self.ia.clone();
        let cache = self.cache_arc.clone();
        let remote = self.remote_ts_arc.clone();
        let tx = self.tx.clone();
        let cookies_pre = self.settings.cookies_browser.trim().to_string();

        // v2.2.1: Pre-check URL for items before starting pipeline
        self.rt.spawn(async move {
            let _ = tx.send(AppEvent::Log(format!("Checking URL for items: {url} ...")));
            let pre_res = tokio::select! {
                _ = cancel.cancelled() => {
                    let _ = tx.send(AppEvent::PipelineFinished);
                    return;
                }
                r = precheck_url_has_items(&ytdlp_path, &url, &cookies_pre) => r,
            };
            match pre_res {
                Ok((false, stderr)) => {
                    let _ = tx.send(AppEvent::Log(format!(
                        "[WARNING] yt-dlp found no items in {content_type} tab. Aborting."
                    )));
                    if !stderr.is_empty() {
                        let _ = tx.send(AppEvent::Log(format!("[yt-dlp Error] {stderr}")));
                    }
                    let _ = tx.send(AppEvent::WarningDialog {
                        title: "Empty Tab".into(),
                        message: format!(
                            "No videos found in the selected {content_type} tab.\nArchive engine will not start."
                        ),
                    });
                    let _ = tx.send(AppEvent::PipelineFinished);
                    return;
                }
                Err(e) => {
                    let _ = tx.send(AppEvent::Log(format!("Pre-check error: {e}")));
                }
                Ok((true, _)) => {}
            }
            if cancel.is_cancelled() {
                let _ = tx.send(AppEvent::PipelineFinished);
                return;
            }
            let mode_str = if rapid_mode { "RAPID" } else { "NORMAL" };
            let _ = tx.send(AppEvent::Log(format!(
                "=== Archival Pipeline Started [{mode_str} MODE] (Max Resolution: {}) ===",
                cfg.max_resolution
            )));
            let ledger_base = cfg
                .active_ledger_path
                .file_name()
                .map(|n| n.to_string_lossy().to_string())
                .unwrap_or_else(|| "archive.txt".into());
            let _ = tx.send(AppEvent::Log(format!(
                "Active Ledger: '{active_ledger_name}' ({ledger_base})"
            )));
            run_archival_pipeline(cfg, paths, ia, cache, remote, paused_rx, cancel, tx).await;
        });
    }

    pub fn create_ledger_at(&mut self, name: String, path: PathBuf) {
        if let Err(e) = ensure_ledger_exists(&path, &name) {
            self.dialogs.push_back(DialogKind::Error {
                title: "Error".into(),
                message: format!("Could not create ledger file: {e}"),
            });
            return;
        }
        let path_str = path.to_string_lossy().to_string();
        self.settings.ledger_presets.insert(name.clone(), path_str.clone());
        self.settings.ledger_name = name.clone();
        self.settings.ledger_file = path_str.clone();
        let _ = self.settings.save(&self.paths);
        self.log_append(&format!("Created new ledger: '{name}' ({path_str})"));
        self.dialogs.push_back(DialogKind::Info {
            title: "New Ledger Created".into(),
            message: format!("New ledger '{name}' created and set as active:\n\n{path_str}"),
        });
    }
}
