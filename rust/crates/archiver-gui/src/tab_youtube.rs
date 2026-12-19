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

/// Lays out a fixed-width label on the left and lets the body fill the EXACT remaining width.
/// Avoids `egui::Grid`'s width-latching behavior when the user shrinks the window.
fn form_row(ui: &mut egui::Ui, label_w: f32, label: &str, add_body: impl FnOnce(&mut egui::Ui)) {
    ui.horizontal(|ui| {
        if label_w > 0.0 {
            ui.allocate_ui_with_layout(
                egui::vec2(label_w, 22.0),
                egui::Layout::left_to_right(egui::Align::Center),
                |ui| {
                    ui.label(label);
                },
            );
        }
        let body_w = ui.available_width().max(80.0);
        ui.allocate_ui_with_layout(
            egui::vec2(body_w, 22.0),
            egui::Layout::top_down(egui::Align::LEFT),
            |ui| {
                ui.set_max_width(body_w);
                add_body(ui);
            },
        );
    });
}

impl ArchiverApp {
    pub fn render_youtube_tab(&mut self, ui: &mut egui::Ui) {
        let total_w = ui.available_width();
        let total_h = ui.available_height();
        let label_w = if total_w < 780.0 { 185.0 } else { 195.0 };

        // Top section scrolls gently ONLY when window height becomes too short,
        // keeping the Log/History area guaranteed usable inside the frame.
        let cfg_max_h = (total_h - 170.0).max(150.0);
        egui::ScrollArea::vertical()
            .id_salt("yt_config_outer_scroll")
            .max_height(cfg_max_h)
            .auto_shrink([false, true])
            .show(ui, |ui| {
                ui.set_max_width(ui.available_width());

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
                            ui.set_min_width(ui.available_width());
                            ui.horizontal_wrapped(|ui| {
                                ui.label(
                                    RichText::new(format!(
                                        "Missing helper tool(s): {}",
                                        missing.join(", ")
                                    ))
                                    .strong(),
                                );
                                if ui
                                    .add_enabled(
                                        !self.sidecar_busy,
                                        egui::Button::new("Download Missing Helpers"),
                                    )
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

                // Configuration Group (zero Grid width-latching; shrinks smoothly with window)
                egui::Frame::group(ui.style()).show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    ui.label(RichText::new("Configuration").strong());
                    ui.add_space(4.0);

                    // Row 0: YouTube Playlist URL (button-first right_to_left so TextEdit fills exact space)
                    form_row(ui, label_w, "YouTube Playlist URL:", |ui| {
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            if ui.button("Delete").clicked() {
                                let val = self.settings.url.trim().to_string();
                                if let Some(pos) =
                                    self.settings.url_presets.iter().position(|x| x == &val)
                                {
                                    self.settings.url_presets.remove(pos);
                                    self.settings.url.clear();
                                    let _ = self.settings.save(&self.paths);
                                }
                            }
                            if ui.button("Rename").clicked() {
                                let val = self.settings.url.trim().to_string();
                                if self.settings.url_presets.contains(&val) {
                                    let init = val
                                        .rsplit_once(" (")
                                        .map(|(t, _)| t)
                                        .unwrap_or(val.as_str())
                                        .to_string();
                                    self.dialogs.push_back(DialogKind::Prompt {
                                        title: "Rename Preset".into(),
                                        label: "Enter new name for this playlist:".into(),
                                        value: init,
                                        action: PromptAction::RenameUrlPreset { original: val },
                                    });
                                }
                            }
                            let save_lbl = if self.url_preset_fetching {
                                "Fetching..."
                            } else {
                                "Save Preset"
                            };
                            if ui
                                .add_enabled(!self.url_preset_fetching, egui::Button::new(save_lbl))
                                .clicked()
                            {
                                let raw = self.settings.url.trim().to_string();
                                let val = extract_url_from_preset(&raw);
                                if !val.is_empty() {
                                    if let Some(ref ytdlp) = self.sidecars.ytdlp {
                                        self.url_preset_fetching = true;
                                        let ytdlp_p = ytdlp.clone();
                                        let tx = self.tx.clone();
                                        self.rt.spawn(async move {
                                            let res = fetch_playlist_title(&ytdlp_p, &val)
                                                .await
                                                .map_err(|e| e.to_string());
                                            let _ = tx.send(AppEvent::PlaylistTitleFetched {
                                                url: val,
                                                result: res,
                                            });
                                        });
                                    } else {
                                        self.dialogs.push_back(DialogKind::Error {
                                            title: "yt-dlp Missing".into(),
                                            message: "Please download helper tools first to fetch playlist titles.".into(),
                                        });
                                    }
                                }
                            }
                            egui::ComboBox::from_id_salt("url_presets_dd")
                                .selected_text("▾")
                                .width(24.0)
                                .show_ui(ui, |ui| {
                                    if self.settings.url_presets.is_empty() {
                                        ui.label("No saved presets");
                                    } else {
                                        for p in &self.settings.url_presets.clone() {
                                            if ui
                                                .selectable_label(self.settings.url == *p, p)
                                                .clicked()
                                            {
                                                self.settings.url = p.clone();
                                            }
                                        }
                                    }
                                });
                            let field_w = ui.available_width().max(80.0);
                            ui.add_sized(
                                [field_w, 22.0],
                                egui::TextEdit::singleline(&mut self.settings.url)
                                    .hint_text("Paste playlist/channel URL or pick a preset"),
                            );
                        });
                    });
                    ui.add_space(4.0);

                    // Row 1: Content Type (Channel only)
                    form_row(ui, label_w, "Content Type (Channel only):", |ui| {
                        let eligible = is_channel_content_type_eligible(&self.settings.url);
                        if !eligible && self.settings.content_type != "All / Default" {
                            self.settings.content_type = "All / Default".into();
                        }
                        ui.add_enabled_ui(eligible, |ui| {
                            let w = ui.available_width().clamp(120.0, 260.0);
                            egui::ComboBox::from_id_salt("content_type_combo")
                                .selected_text(&self.settings.content_type)
                                .width(w)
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
                    });
                    ui.add_space(4.0);

                    // Row 2: Custom Tags
                    form_row(ui, label_w, "Custom Tags (comma-separated):", |ui| {
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            if ui.button("Delete").clicked() {
                                let val = self.settings.tags.trim().to_string();
                                if self.settings.tags_presets.contains(&val) {
                                    self.dialogs.push_back(DialogKind::Confirm {
                                        title: "Delete Preset".into(),
                                        message: format!(
                                            "Are you sure you want to delete this preset?\n\n'{val}'"
                                        ),
                                        action: ConfirmAction::DeleteTagPreset(val),
                                    });
                                }
                            }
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
                            egui::ComboBox::from_id_salt("tags_presets_dd")
                                .selected_text("▾")
                                .width(24.0)
                                .show_ui(ui, |ui| {
                                    if self.settings.tags_presets.is_empty() {
                                        ui.label("No saved presets");
                                    } else {
                                        for p in &self.settings.tags_presets.clone() {
                                            if ui
                                                .selectable_label(self.settings.tags == *p, p)
                                                .clicked()
                                            {
                                                self.settings.tags = p.clone();
                                            }
                                        }
                                    }
                                });
                            let field_w = ui.available_width().max(80.0);
                            ui.add_sized(
                                [field_w, 22.0],
                                egui::TextEdit::singleline(&mut self.settings.tags),
                            );
                        });
                    });
                    ui.add_space(4.0);

                    // Row 3: Max Resolution
                    form_row(ui, label_w, "Max Resolution:", |ui| {
                        let w = ui.available_width().clamp(120.0, 260.0);
                        egui::ComboBox::from_id_salt("max_res_combo")
                            .selected_text(&self.settings.max_resolution)
                            .width(w)
                            .show_ui(ui, |ui| {
                                for res in RESOLUTIONS {
                                    ui.selectable_value(
                                        &mut self.settings.max_resolution,
                                        (*res).to_string(),
                                        *res,
                                    );
                                }
                            });
                    });
                    ui.add_space(4.0);

                    // Row 4: Metadata Language
                    form_row(ui, label_w, "Metadata Language:", |ui| {
                        let w = ui.available_width().clamp(120.0, 260.0);
                        egui::ComboBox::from_id_salt("meta_lang_tab1_combo")
                            .selected_text(&self.settings.language)
                            .width(w)
                            .show_ui(ui, |ui| {
                                for lang in TAB1_LANGUAGES {
                                    ui.selectable_value(
                                        &mut self.settings.language,
                                        (*lang).to_string(),
                                        *lang,
                                    );
                                }
                            });
                    });
                    ui.add_space(4.0);

                    // Row 5: Cookies
                    form_row(ui, label_w, "Cookies (Browser or .txt):", |ui| {
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            if ui.button("Browse...").clicked()
                                && let Some(p) = rfd::FileDialog::new()
                                    .set_title("Select Cookies File")
                                    .add_filter("Cookie / Text Files", &["txt"])
                                    .add_filter("All Files", &["*"])
                                    .pick_file()
                            {
                                self.settings.cookies_browser = p.to_string_lossy().to_string();
                            }
                            let field_w = ui.available_width().max(80.0);
                            ui.add_sized(
                                [field_w, 22.0],
                                egui::TextEdit::singleline(&mut self.settings.cookies_browser)
                                    .hint_text("e.g. firefox, chrome, or cookies.txt"),
                            );
                        });
                    });
                    ui.add_space(4.0);

                    // Row 6: Rate Limit Delays
                    form_row(ui, label_w, "Rate Limit Delays:", |ui| {
                        ui.horizontal_wrapped(|ui| {
                            ui.label("Normal Mode (min):");
                            ui.add(egui::DragValue::new(&mut self.settings.delay).range(1..=1440));
                            ui.add_space(10.0);
                            ui.label("Rapid Mode (min):");
                            ui.add(
                                egui::DragValue::new(&mut self.settings.rapid_delay)
                                    .range(1..=1440),
                            );
                        });
                    });
                    ui.add_space(4.0);

                    // Row 7: Download Directory
                    form_row(ui, label_w, "Download Directory:", |ui| {
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            if ui.button("Browse...").clicked()
                                && let Some(dir) = rfd::FileDialog::new()
                                    .set_title("Select Download Directory")
                                    .set_directory(&self.settings.download_dir)
                                    .pick_folder()
                            {
                                self.settings.download_dir = dir.to_string_lossy().to_string();
                            }
                            let field_w = ui.available_width().max(80.0);
                            ui.add_sized(
                                [field_w, 22.0],
                                egui::TextEdit::singleline(&mut self.settings.download_dir),
                            );
                        });
                    });
                    ui.add_space(4.0);

                    // Row 8: Active Ledger (dropdown + wrapping buttons so narrow windows never clip!)
                    form_row(ui, label_w, "Active Ledger:", |ui| {
                        ui.add_enabled_ui(!self.pipeline_running && !self.meta_syncing, |ui| {
                            ui.horizontal_wrapped(|ui| {
                                let keys: Vec<String> =
                                    self.settings.ledger_presets.keys().cloned().collect();
                                let dd_w = if ui.available_width() > 540.0 {
                                    (ui.available_width() - 310.0).max(150.0)
                                } else {
                                    ui.available_width().max(150.0)
                                };
                                egui::ComboBox::from_id_salt("ledger_combo")
                                    .selected_text(&self.settings.ledger_name)
                                    .width(dd_w)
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
                                        label: "Enter a friendly display name for this ledger:"
                                            .into(),
                                        value: def_name,
                                        action: PromptAction::ChooseLedgerFriendlyName { path: p },
                                    });
                                }
                                if ui.button("New Ledger...").clicked() {
                                    self.dialogs.push_back(DialogKind::Prompt {
                                        title: "New Ledger".into(),
                                        label: "Enter a friendly display name for the new ledger:"
                                            .into(),
                                        value: "My Archive".into(),
                                        action: PromptAction::NewLedgerFriendlyName,
                                    });
                                }
                            });
                        });
                        let active_path = self.settings.active_ledger_path(&self.paths);
                        ui.add(
                            egui::Label::new(
                                RichText::new(format!("File: {}", active_path.display()))
                                    .small()
                                    .color(Color32::GRAY),
                            )
                            .wrap(),
                        );
                    });
                    ui.add_space(4.0);

                    // Checkboxes (indented to align with inputs on normal width)
                    let indent = if total_w < 780.0 { 0.0 } else { label_w + 8.0 };
                    ui.horizontal(|ui| {
                        if indent > 0.0 {
                            ui.add_space(indent);
                        }
                        ui.vertical(|ui| {
                            ui.checkbox(
                                &mut self.settings.rapid_mode,
                                "Rapid Upload Mode (Skip IA derivation; remember to queue with Metadata Editor)",
                            );
                            ui.checkbox(
                                &mut self.settings.keep_files,
                                "Keep video files locally after successful upload",
                            );
                            ui.checkbox(
                                &mut self.settings.prevent_sleep,
                                "Prevent PC from sleeping while archiving",
                            );
                            ui.checkbox(
                                &mut self.settings.reverse_playlist,
                                "Download Oldest First (Reverse Playlist)",
                            );
                        });
                    });
                });

                ui.add_space(6.0);

                // Action Buttons Row (wraps cleanly) + Status Row (progress left, elapsed right)
                ui.horizontal_wrapped(|ui| {
                    if ui
                        .add_enabled(!self.pipeline_running, egui::Button::new("Start Archiving"))
                        .clicked()
                    {
                        self.start_archiving_pipeline();
                    }

                    let pause_lbl = if self.pipeline_paused {
                        "Resume"
                    } else {
                        "Pause"
                    };
                    if ui
                        .add_enabled(
                            self.pipeline_running && !self.pipeline_stopping,
                            egui::Button::new(pause_lbl),
                        )
                        .clicked()
                        && let Some(ref ctrl) = self.pipeline_control
                    {
                        self.pipeline_paused = !self.pipeline_paused;
                        let _ = ctrl.paused_tx.send(self.pipeline_paused);
                        if self.pipeline_paused {
                            self.log_append(
                                "\n[PAUSE] Pipeline paused by user. Click 'Resume' to continue.",
                            );
                        } else {
                            self.log_append("\n[RESUME] Pipeline resumed.");
                        }
                    }

                    if ui
                        .add_enabled(
                            self.pipeline_running && !self.pipeline_stopping,
                            egui::Button::new("Stop"),
                        )
                        .clicked()
                    {
                        self.pipeline_stopping = true;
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
                        if let Err(e) =
                            open_path_or_url(&self.paths.settings_path().to_string_lossy())
                        {
                            self.dialogs.push_back(DialogKind::Error {
                                title: "Error".into(),
                                message: format!("Could not open settings.json: {e}"),
                            });
                        }
                    }
                });

                ui.horizontal_wrapped(|ui| {
                    ui.label(RichText::new(&self.pipeline_progress).strong());
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        let elapsed_txt = self.elapsed_upload_label();
                        if ui
                            .add(
                                egui::Label::new(RichText::new(elapsed_txt).strong())
                                    .sense(egui::Sense::click()),
                            )
                            .on_hover_text("Click to sync latest upload time from Archive.org")
                            .clicked()
                        {
                            self.spawn_remote_upload_sync(true);
                        }
                    });
                });
            });

        ui.add_space(6.0);

        // Nested Log / History Sub-tabs (fills EXACT remaining height inside frame)
        ui.horizontal_wrapped(|ui| {
            ui.selectable_value(&mut self.log_sub_tab, LogSubTab::Activity, "Activity Log");
            ui.selectable_value(&mut self.log_sub_tab, LogSubTab::History, "Archive History");
            if self.log_sub_tab == LogSubTab::History {
                ui.add_space(10.0);
                if ui
                    .add_enabled(
                        !self.history_syncing,
                        egui::Button::new("Sync & Refresh from Account"),
                    )
                    .clicked()
                {
                    self.spawn_history_sync();
                }
                ui.label(
                    RichText::new(&self.history_status)
                        .small()
                        .color(Color32::GRAY),
                );
            }
        });
        ui.add_space(2.0);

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

        let log_rect = ui.available_size();
        ui.allocate_ui(egui::vec2(log_rect.x.max(100.0), log_rect.y.max(80.0)), |ui| {
            egui::Frame::group(ui.style()).fill(text_bg).show(ui, |ui| {
                let inner_w = ui.available_width();
                let inner_h = ui.available_height();
                ui.set_min_size(egui::vec2(inner_w, inner_h));
                match self.log_sub_tab {
                    LogSubTab::Activity => {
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
                                        .desired_width(ui.available_width()),
                                );
                            });
                    }
                    LogSubTab::History => {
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
                                        .desired_width(ui.available_width()),
                                );
                            });
                    }
                }
            });
        });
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
                message: "yt-dlp.exe was not found. Click 'Download Missing Helpers' above first."
                    .into(),
            });
            return;
        };
        if self.sidecars.ffmpeg.is_none() {
            self.dialogs.push_back(DialogKind::Error {
                title: "ffmpeg Missing".into(),
                message: "ffmpeg.exe was not found (required to merge video and audio into MP4). Click 'Download Missing Helpers' above first."
                    .into(),
            });
            return;
        }
        let dl_dir = self.settings.download_dir.trim();
        if dl_dir.is_empty() {
            self.dialogs.push_back(DialogKind::Info {
                title: "Input Error".into(),
                message: "Please choose a valid Download Directory before archiving.".into(),
            });
            return;
        }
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
        self.pipeline_stopping = false;
        self.pipeline_paused = false;

        let cfg = PipelineConfig {
            url: url.clone(),
            tags_str: self.settings.tags.trim().to_string(),
            max_resolution: self.settings.max_resolution.clone(),
            base_dir: PathBuf::from(dl_dir),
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
                    let err_txt = e.to_string();
                    let _ = tx.send(AppEvent::Log(format!("[yt-dlp Pre-check Error] {err_txt}")));
                    if let Some(diag) = archiver_core::sidecar::detect_ytdlp_diagnostic(&err_txt) {
                        let _ = tx.send(AppEvent::Log(format!("\n{diag}\n")));
                    }
                    let _ = tx.send(AppEvent::WarningDialog {
                        title: "Pre-check Failed".into(),
                        message: format!(
                            "Could not check the URL with yt-dlp:\n\n{}\n\nSee Activity Log for details.",
                            err_txt.chars().take(240).collect::<String>()
                        ),
                    });
                    let _ = tx.send(AppEvent::PipelineFinished);
                    return;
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
        self.settings
            .ledger_presets
            .insert(name.clone(), path_str.clone());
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
