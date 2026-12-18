use crate::app::{ArchiverApp, ConfirmAction, DialogKind};
use archiver_core::cache::{SortColumn, SourceFilter};
use archiver_core::config::TAB3_LANGUAGES;
use archiver_core::metadata_io::{
    ensure_metadata_log_exists, export_metadata, parse_import_plan, ExportFormat,
};
use archiver_core::platform::open_path_or_url;
use chrono::Local;
use eframe::egui::{self, Color32, RichText};
use egui_extras::{Column, TableBuilder};

impl ArchiverApp {
    pub fn render_metadata_tab(&mut self, ui: &mut egui::Ui) {
        let meta_busy = self.meta_job_guard.is_running();

        // 1. Auto-sized TOP Panel (Search & Item Selection — zero clipping when wrapping)
        egui::Panel::top("meta_top_panel")
            .show_separator_line(false)
            .show(ui, |ui| {
                egui::Frame::group(ui.style()).show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    ui.label(RichText::new("Search & Item Selection").strong());
                    ui.add_space(3.0);

                    // Search bar: button-first right_to_left + wrapping status line
                    ui.horizontal_wrapped(|ui| {
                        ui.label("Search Videos:");
                        let search_w = (ui.available_width() - 360.0).clamp(140.0, 480.0);
                        let search_resp = ui.add_sized(
                            [search_w, 22.0],
                            egui::TextEdit::singleline(&mut self.meta_search),
                        );
                        if search_resp.changed() {
                            self.refilter_metadata_items();
                        }
                        if ui.button("Clear").clicked() {
                            self.meta_search.clear();
                            self.refilter_metadata_items();
                        }
                        ui.label("Source:");
                        let src_label = match self.meta_source_filter {
                            SourceFilter::All => "All",
                            SourceFilter::AppUploads => "App Uploads",
                            SourceFilter::Legacy => "Legacy / Pre-App",
                        };
                        let prev = self.meta_source_filter;
                        egui::ComboBox::from_id_salt("meta_source_combo")
                            .selected_text(src_label)
                            .width(120.0)
                            .show_ui(ui, |ui| {
                                ui.selectable_value(
                                    &mut self.meta_source_filter,
                                    SourceFilter::All,
                                    "All",
                                );
                                ui.selectable_value(
                                    &mut self.meta_source_filter,
                                    SourceFilter::AppUploads,
                                    "App Uploads",
                                );
                                ui.selectable_value(
                                    &mut self.meta_source_filter,
                                    SourceFilter::Legacy,
                                    "Legacy / Pre-App",
                                );
                            });
                        if self.meta_source_filter != prev {
                            self.refilter_metadata_items();
                        }
                        if ui
                            .add_enabled(
                                !self.meta_syncing && !meta_busy,
                                egui::Button::new("Sync with Account"),
                            )
                            .clicked()
                        {
                            self.spawn_account_sync();
                        }
                        if !self.meta_sync_status.is_empty() {
                            ui.label(RichText::new(&self.meta_sync_status).italics().small());
                        }
                    });

                    ui.add_space(3.0);

                    // Selection controls (wrapped cleanly so nothing overflows at 720–850px!)
                    ui.horizontal_wrapped(|ui| {
                        if ui.button("Select Filtered").clicked() {
                            for it in &self.meta_filtered_items {
                                self.meta_selected_ids.insert(it.identifier.clone());
                            }
                        }
                        if ui.button("Select All").clicked() {
                            for it in &self.meta_all_items {
                                self.meta_selected_ids.insert(it.identifier.clone());
                            }
                        }
                        if ui.button("Deselect All").clicked() {
                            self.meta_selected_ids.clear();
                        }
                        if ui.button("Invert Selection").clicked() {
                            for it in &self.meta_filtered_items {
                                if !self.meta_selected_ids.remove(&it.identifier) {
                                    self.meta_selected_ids.insert(it.identifier.clone());
                                }
                            }
                        }
                        ui.separator();
                        if ui
                            .add_enabled(!meta_busy, egui::Button::new("Export Table"))
                            .clicked()
                        {
                            self.handle_export_table();
                        }
                        if ui
                            .add_enabled(!meta_busy, egui::Button::new("Import Table (Batch)"))
                            .clicked()
                        {
                            self.handle_import_table();
                        }
                    });

                    // Selection & Derivation counts cleanly on their own wrapping line
                    ui.horizontal_wrapped(|ui| {
                        let sel = self.meta_selected_ids.len();
                        let total = self.meta_all_items.len();
                        let filt = self.meta_filtered_items.len();
                        let count_txt = if filt < total {
                            format!("Selected: {sel} / Total: {total} (Showing: {filt})")
                        } else {
                            format!("Selected: {sel} / Total: {total}")
                        };
                        ui.label(RichText::new(count_txt).strong());
                        let deriv_n = self.awaiting_derivation_count();
                        if deriv_n > 0 {
                            ui.label(
                                RichText::new(format!(" | Awaiting Derivation: {deriv_n}"))
                                    .strong()
                                    .color(Color32::from_rgb(245, 124, 0)),
                            );
                        }
                    });
                });
                ui.add_space(4.0);
            });

        // 2. Auto-sized BOTTOM Panel (ZERO hardcoded bottom_reserve — progress bar NEVER clips!)
        egui::Panel::bottom("meta_bottom_panel")
            .show_separator_line(false)
            .show(ui, |ui| {
                ui.add_space(4.0);
                egui::Frame::group(ui.style()).show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    ui.label(RichText::new("Bulk Metadata Overwrite").strong());
                    ui.add_space(2.0);

                    // Tags input row (button-first right_to_left so TextEdit fills exact width)
                    ui.horizontal(|ui| {
                        ui.checkbox(&mut self.meta_apply_tags, "Update Tags:");
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            if ui.button("Delete Preset").clicked() {
                                let val = self.meta_tags_input.trim().to_string();
                                if self.settings.tags_presets.contains(&val) {
                                    self.dialogs.push_back(DialogKind::Confirm {
                                        title: "Delete Preset".into(),
                                        message: format!(
                                            "Are you sure you want to delete this preset?\n\n'{val}'"
                                        ),
                                        action: ConfirmAction::DeleteTagPreset(val),
                                    });
                                } else {
                                    self.dialogs.push_back(DialogKind::Info {
                                        title: "Not Found".into(),
                                        message: "The current tags do not match any saved preset."
                                            .into(),
                                    });
                                }
                            }
                            if ui.button("Save Preset").clicked() {
                                let val = self.meta_tags_input.trim().to_string();
                                if !val.is_empty() && !self.settings.tags_presets.contains(&val) {
                                    self.settings.tags_presets.push(val);
                                    let _ = self.settings.save(&self.paths);
                                    self.dialogs.push_back(DialogKind::Info {
                                        title: "Preset Saved".into(),
                                        message: "Tags preset saved successfully!".into(),
                                    });
                                }
                            }
                            egui::ComboBox::from_id_salt("meta_tags_presets_dd")
                                .selected_text("▾")
                                .width(24.0)
                                .show_ui(ui, |ui| {
                                    for p in &self.settings.tags_presets.clone() {
                                        if ui
                                            .selectable_label(self.meta_tags_input == *p, p)
                                            .clicked()
                                        {
                                            self.meta_tags_input = p.clone();
                                        }
                                    }
                                });
                            let field_w = ui.available_width().max(80.0);
                            ui.add_sized(
                                [field_w, 22.0],
                                egui::TextEdit::singleline(&mut self.meta_tags_input),
                            );
                        });
                    });

                    // Language row (wraps cleanly)
                    ui.horizontal_wrapped(|ui| {
                        ui.checkbox(&mut self.meta_apply_lang, "Update Language:");
                        ui.add(
                            egui::TextEdit::singleline(&mut self.meta_lang_input)
                                .desired_width(175.0),
                        );
                        egui::ComboBox::from_id_salt("meta_lang_tab3_dd")
                            .selected_text("▾")
                            .width(24.0)
                            .show_ui(ui, |ui| {
                                for l in TAB3_LANGUAGES {
                                    if ui
                                        .selectable_label(self.meta_lang_input == *l, *l)
                                        .clicked()
                                    {
                                        self.meta_lang_input = (*l).to_string();
                                    }
                                }
                            });
                        ui.label(
                            RichText::new("(Tip: Check the boxes for the fields you want to update)")
                                .italics()
                                .small()
                                .color(Color32::GRAY),
                        );
                    });

                    // Auto-Derivation Engine row (wraps cleanly)
                    ui.add_space(2.0);
                    ui.horizontal_wrapped(|ui| {
                        if ui
                            .checkbox(
                                &mut self.settings.auto_derive,
                                "Enable Auto-Derivation Engine",
                            )
                            .changed()
                        {
                            self.toggle_auto_derive_engine();
                        }
                        ui.label("Sweep Every (min):");
                        if ui
                            .add(
                                egui::DragValue::new(&mut self.settings.auto_derive_interval)
                                    .range(1..=1440),
                            )
                            .changed()
                        {
                            *self.auto_derive_interval_arc.lock().unwrap() =
                                self.settings.auto_derive_interval.max(1);
                        }
                        let st_color = if self.settings.auto_derive {
                            Color32::from_rgb(40, 167, 69)
                        } else {
                            Color32::GRAY
                        };
                        ui.label(
                            RichText::new(&self.auto_derive_status)
                                .italics()
                                .small()
                                .color(st_color),
                        );
                    });

                    // Action buttons row (wraps cleanly)
                    ui.horizontal_wrapped(|ui| {
                        if ui
                            .add_enabled(
                                !meta_busy,
                                egui::Button::new("Overwrite Metadata for Selected Items"),
                            )
                            .clicked()
                        {
                            self.start_bulk_update_prompt();
                        }
                        if ui
                            .add_enabled(meta_busy, egui::Button::new("Cancel"))
                            .clicked()
                        {
                            if let Some(ref c) = self.meta_cancel {
                                c.cancel();
                            }
                            self.meta_status = "Stopping bulk update... please wait.".into();
                        }
                        if ui
                            .add_enabled(
                                !meta_busy,
                                egui::Button::new("Queue Derivation for Selected"),
                            )
                            .clicked()
                        {
                            let selected_idents: Vec<String> = self
                                .meta_all_items
                                .iter()
                                .filter(|it| self.meta_selected_ids.contains(&it.identifier))
                                .map(|it| it.identifier.clone())
                                .collect();
                            if selected_idents.is_empty() {
                                self.dialogs.push_back(DialogKind::Info {
                                    title: "No Items Selected".into(),
                                    message: "Please select at least one video to derive using the checkboxes.".into(),
                                });
                            } else {
                                self.dialogs.push_back(DialogKind::Confirm {
                                    title: "Confirm Bulk Derivation".into(),
                                    message: format!(
                                        "You are about to submit derivation tasks for {} item(s) on Internet Archive.\n\n\
                                         This will command Archive.org to process the original videos into streamable MP4s \
                                         and generate thumbnails in the background.\n\n\
                                         Do you want to proceed?",
                                        selected_idents.len()
                                    ),
                                    action: ConfirmAction::ConfirmBulkDerivation(selected_idents),
                                });
                            }
                        }
                        if ui.button("Open Log").clicked() {
                            let log_path = self.paths.metadata_edits_log_path();
                            ensure_metadata_log_exists(&log_path);
                            if let Err(e) = open_path_or_url(&log_path.to_string_lossy()) {
                                self.dialogs.push_back(DialogKind::Error {
                                    title: "Error".into(),
                                    message: format!("Could not open log: {e}"),
                                });
                            }
                        }
                    });

                    ui.add(
                        egui::Label::new(RichText::new(&self.meta_status).italics().small()).wrap(),
                    );
                    let progress = if self.meta_prog_total > 0 {
                        (self.meta_prog_done as f32 / self.meta_prog_total as f32).clamp(0.0, 1.0)
                    } else {
                        0.0
                    };
                    ui.add(egui::ProgressBar::new(progress).desired_width(ui.available_width()));
                });
            });

        // Keyboard Spacebar toggles checked state of highlighted rows
        if ui.input(|i| i.key_pressed(egui::Key::Space)) && !ui.ctx().egui_wants_keyboard_input() {
            let highlighted: Vec<String> = self.meta_highlighted_ids.iter().cloned().collect();
            if !highlighted.is_empty() {
                let all_checked = highlighted
                    .iter()
                    .all(|id| self.meta_selected_ids.contains(id));
                for id in highlighted {
                    if all_checked {
                        self.meta_selected_ids.remove(&id);
                    } else {
                        self.meta_selected_ids.insert(id);
                    }
                }
            }
        }

        // 3. Center 8-Column Sortable Table fills EXACT remaining space!
        let mut clicked_sort: Option<SortColumn> = None;
        let mut toggle_all_filtered = false;
        let mut double_clicked_idx: Option<usize> = None;
        let mut row_clicked: Option<(usize, bool, bool)> = None;
        let mods = ui.input(|i| i.modifiers);
        let mut checkbox_toggled: Option<String> = None;

        egui::Frame::group(ui.style())
            .inner_margin(egui::Margin::same(2))
            .show(ui, |ui| {
                let avail_w = ui.available_width();
                let avail_h = ui.available_height().max(80.0);
                ui.set_min_size(egui::vec2(avail_w, avail_h));
                egui::ScrollArea::horizontal()
                    .id_salt("meta_table_hscroll")
                    .auto_shrink([false, false])
                    .show(ui, |ui| {
                        let sort_indicator = |col: SortColumn, active: SortColumn, rev: bool| {
                            if col == active {
                                if rev { " ▼" } else { " ▲" }
                            } else {
                                ""
                            }
                        };
                        let active_col = self.meta_sort_col;
                        let active_rev = self.meta_sort_reverse;

                        TableBuilder::new(ui)
                            .striped(true)
                            .resizable(true)
                            .max_scroll_height(avail_h)
                            .sense(egui::Sense::click())
                            .column(Column::exact(42.0)) // sel
                            .column(Column::initial(130.0).at_least(90.0)) // date
                            .column(Column::initial(135.0).at_least(90.0)) // id
                            .column(Column::initial(260.0).at_least(140.0)) // title
                            .column(Column::initial(60.0).at_least(45.0)) // lang
                            .column(Column::initial(220.0).at_least(120.0)) // tags
                            .column(Column::initial(125.0).at_least(85.0)) // status
                            .column(Column::initial(145.0).at_least(90.0)) // creator
                            .header(24.0, |mut header| {
                                header.col(|ui| {
                                    if ui.button("[✓]").clicked() {
                                        toggle_all_filtered = true;
                                    }
                                });
                                for (label, col) in [
                                    ("Archive Date", SortColumn::Date),
                                    ("Identifier / ID", SortColumn::Id),
                                    ("Title", SortColumn::Title),
                                    ("Lang", SortColumn::Lang),
                                    ("Current Subject Tags", SortColumn::Tags),
                                    ("Status", SortColumn::Status),
                                    ("Creator", SortColumn::Creator),
                                ] {
                                    header.col(|ui| {
                                        let txt = format!(
                                            "{label}{}",
                                            sort_indicator(col, active_col, active_rev)
                                        );
                                        if ui
                                            .add(
                                                egui::Label::new(RichText::new(txt).strong())
                                                    .sense(egui::Sense::click()),
                                            )
                                            .clicked()
                                        {
                                            clicked_sort = Some(col);
                                        }
                                    });
                                }
                            })
                            .body(|body| {
                                let row_count = self.meta_filtered_items.len();
                                body.rows(24.0, row_count, |mut row| {
                                    let idx = row.index();
                                    let item = &self.meta_filtered_items[idx];
                                    let ident = item.identifier.clone();
                                    let is_checked = self.meta_selected_ids.contains(&ident);
                                    let is_hl = self.meta_highlighted_ids.contains(&ident);
                                    row.set_selected(is_hl);

                                    row.col(|ui| {
                                        let mut chk = is_checked;
                                        if ui.checkbox(&mut chk, "").changed() {
                                            checkbox_toggled = Some(ident.clone());
                                        }
                                    });
                                    row.col(|ui| {
                                        ui.label(&item.date);
                                    });
                                    row.col(|ui| {
                                        let disp_id = if item.video_id.is_empty() {
                                            &item.identifier
                                        } else {
                                            &item.video_id
                                        };
                                        ui.label(disp_id);
                                    });
                                    row.col(|ui| {
                                        ui.label(&item.title);
                                    });
                                    row.col(|ui| {
                                        ui.label(if item.language.is_empty() {
                                            "—"
                                        } else {
                                            &item.language
                                        });
                                    });
                                    row.col(|ui| {
                                        let tags_s = if item.tags.is_empty() {
                                            "—".to_string()
                                        } else {
                                            item.tags.join(", ")
                                        };
                                        ui.label(tags_s);
                                    });
                                    row.col(|ui| {
                                        ui.label(&item.status);
                                    });
                                    row.col(|ui| {
                                        ui.label(&item.creator);
                                    });

                                    let resp = row.response();
                                    if resp.double_clicked() {
                                        double_clicked_idx = Some(idx);
                                    } else if resp.clicked() {
                                        row_clicked =
                                            Some((idx, mods.ctrl || mods.command, mods.shift));
                                    }
                                });
                            });
                    });
            });

        if toggle_all_filtered {
            let any_unchecked = self
                .meta_filtered_items
                .iter()
                .any(|it| !self.meta_selected_ids.contains(&it.identifier));
            if any_unchecked {
                for it in &self.meta_filtered_items {
                    self.meta_selected_ids.insert(it.identifier.clone());
                }
            } else {
                self.meta_selected_ids.clear();
            }
        }
        if let Some(col) = clicked_sort {
            self.resort_metadata_items(col);
        }
        if let Some(id) = checkbox_toggled {
            // v2.2.1: Shift-click range selection directly on checkboxes
            if mods.shift
                && let Some(ref anchor_id) = self.meta_last_checkbox_ident.clone()
                && let (Some(i1), Some(i2)) = (
                    self.meta_filtered_items
                        .iter()
                        .position(|x| &x.identifier == anchor_id),
                    self.meta_filtered_items
                        .iter()
                        .position(|x| x.identifier == id),
                )
            {
                let (lo, hi) = if i1 <= i2 { (i1, i2) } else { (i2, i1) };
                let target_state = self.meta_selected_ids.contains(anchor_id);
                for row_it in &self.meta_filtered_items[lo..=hi] {
                    if target_state {
                        self.meta_selected_ids.insert(row_it.identifier.clone());
                    } else {
                        self.meta_selected_ids.remove(&row_it.identifier);
                    }
                }
            } else if !self.meta_selected_ids.remove(&id) {
                self.meta_selected_ids.insert(id.clone());
            }
            self.meta_last_checkbox_ident = Some(id);
        }
        if let Some((idx, ctrl, shift)) = row_clicked {
            let ident = self.meta_filtered_items[idx].identifier.clone();
            if shift {
                if let Some(anchor) = self.meta_last_clicked_idx {
                    let (lo, hi) = if anchor <= idx {
                        (anchor, idx)
                    } else {
                        (idx, anchor)
                    };
                    if !ctrl {
                        self.meta_highlighted_ids.clear();
                    }
                    for i in lo..=hi {
                        if let Some(it) = self.meta_filtered_items.get(i) {
                            self.meta_highlighted_ids.insert(it.identifier.clone());
                        }
                    }
                }
            } else if ctrl {
                if !self.meta_highlighted_ids.remove(&ident) {
                    self.meta_highlighted_ids.insert(ident);
                }
                self.meta_last_clicked_idx = Some(idx);
            } else {
                self.meta_highlighted_ids.clear();
                self.meta_highlighted_ids.insert(ident);
                self.meta_last_clicked_idx = Some(idx);
            }
        }
        if let Some(idx) = double_clicked_idx {
            let item = self.meta_filtered_items[idx].clone();
            self.meta_tags_input = item.tags.join(", ");
            if !item.language.is_empty() {
                let matched = TAB3_LANGUAGES.iter().find(|v| {
                    let vl = v.to_lowercase();
                    let ll = item.language.to_lowercase();
                    vl.contains(&format!("({ll})")) || vl.starts_with(&ll)
                });
                self.meta_lang_input = matched
                    .map(|s| (*s).to_string())
                    .unwrap_or_else(|| item.language.clone());
            } else {
                self.meta_lang_input = "None (Clear Language)".into();
            }
            let preview_t: String = item.title.chars().take(35).collect();
            self.meta_status = format!("Loaded metadata from '{preview_t}...'");
        }
    }

    fn handle_export_table(&mut self) {
        if self.meta_filtered_items.is_empty() {
            self.dialogs.push_back(DialogKind::Info {
                title: "Export".into(),
                message: "Table is empty. Nothing to export.".into(),
            });
            return;
        }
        let ts = Local::now().format("%Y%m%d_%H%M%S");
        let default_name = format!("content_snapshot_{ts}.csv");
        if let Some(path) = rfd::FileDialog::new()
            .set_title("Export Metadata Table Snapshot")
            .set_file_name(&default_name)
            .add_filter("CSV files", &["csv"])
            .add_filter("JSON files", &["json"])
            .add_filter("Text files", &["txt"])
            .save_file()
        {
            let fmt = ExportFormat::from_path(&path);
            match export_metadata(&path, &self.meta_filtered_items, fmt) {
                Ok(_) => {
                    self.dialogs.push_back(DialogKind::Info {
                        title: "Export Successful".into(),
                        message: format!(
                            "Exported {} items to {}",
                            self.meta_filtered_items.len(),
                            path.file_name().unwrap_or_default().to_string_lossy()
                        ),
                    });
                }
                Err(e) => {
                    self.dialogs.push_back(DialogKind::Error {
                        title: "Export Error".into(),
                        message: format!("Failed to export table:\n{e}"),
                    });
                }
            }
        }
    }

    fn handle_import_table(&mut self) {
        if self.meta_job_guard.is_running() {
            self.dialogs.push_back(DialogKind::Info {
                title: "Busy".into(),
                message:
                    "A metadata update is currently running. Please cancel it or wait for it to finish."
                        .into(),
            });
            return;
        }
        if let Some(path) = rfd::FileDialog::new()
            .set_title("Import Metadata Table Snapshot")
            .add_filter("CSV & JSON files", &["csv", "json"])
            .add_filter("CSV files", &["csv"])
            .add_filter("JSON files", &["json"])
            .add_filter("All files", &["*"])
            .pick_file()
        {
            let cache = self.cache_arc.lock().unwrap().clone();
            match parse_import_plan(&path, &cache) {
                Ok(plan) if plan.jobs.is_empty() => {
                    self.dialogs.push_back(DialogKind::Info {
                        title: "Import".into(),
                        message: "No metadata differences found. Everything is up to date.".into(),
                    });
                }
                Ok(plan) => {
                    let idents: Vec<String> =
                        plan.jobs.iter().map(|j| j.identifier.clone()).collect();
                    let queued_n = self.count_derivation_queued(&idents);
                    if queued_n > 0 {
                        self.dialogs.push_back(DialogKind::Confirm {
                            title: "Derivation Locked Warning".into(),
                            message: format!(
                                "{queued_n} of the items to be updated were recently queued for derivation.\n\n\
                                 The Internet Archive typically locks items while they are processing, which means \
                                 metadata edits for these items will likely fail and return an error.\n\n\
                                 Do you want to proceed anyway?"
                            ),
                            action: ConfirmAction::DerivationLockedThenImport(plan),
                        });
                    } else {
                        self.import_preview = Some(plan);
                    }
                }
                Err(e) => {
                    self.dialogs.push_back(DialogKind::Error {
                        title: "Import Error".into(),
                        message: format!("Failed to process file:\n{e}"),
                    });
                }
            }
        }
    }
}
