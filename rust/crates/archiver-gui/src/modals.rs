use crate::app::{ArchiverApp, ConfirmAction, DialogKind, InternalUiMsg, PromptAction};
use archiver_core::config::{rename_url_preset_entry, write_ia_credentials, IaCredentials};
use archiver_core::ledger::safe_ledger_filename;
use archiver_core::platform::open_path_or_url;
use archiver_core::updater::{restore_local_build, UpdaterClient};
use archiver_core::APP_VERSION;
use eframe::egui::{self, Color32, RichText};
use egui_extras::{Column, TableBuilder};

impl ArchiverApp {
    pub fn render_modals(&mut self, ctx: &egui::Context) {
        self.render_ia_setup_modal(ctx);
        self.render_import_preview_modal(ctx);
        self.render_updater_modal(ctx);
        self.render_dialog_queue(ctx);
    }

    fn render_ia_setup_modal(&mut self, ctx: &egui::Context) {
        if !self.ia_setup.open {
            return;
        }
        let mut close = false;
        let mut trigger_save = false;

        let content = ctx.content_rect();
        let modal_w = (content.width() - 48.0).clamp(320.0, 520.0);

        egui::Modal::new(egui::Id::unique("ia_setup_modal")).show(ctx, |ui| {
            ui.set_width(modal_w);
            ui.heading("Internet Archive Account Setup");
            ui.add_space(4.0);

            // Connection Status
            egui::Frame::group(ui.style()).show(ui, |ui| {
                if self.creds.has_s3_keys() {
                    ui.label(
                        RichText::new(format!(
                            "✓ Configured & Active (Access Key: {})",
                            self.creds.masked_access()
                        ))
                        .strong()
                        .color(Color32::from_rgb(40, 167, 69)),
                    );
                } else {
                    ui.label(
                        RichText::new("⚠ Not Configured - Credentials Missing")
                            .strong()
                            .color(Color32::from_rgb(220, 53, 69)),
                    );
                }
            });

            ui.add_space(6.0);
            ui.horizontal(|ui| {
                ui.selectable_value(&mut self.ia_setup.tab, 0, "S3 API Keys (Recommended)");
                ui.selectable_value(&mut self.ia_setup.tab, 1, "Log In with Email & Password");
            });
            ui.separator();

            if self.ia_setup.tab == 0 {
                ui.label("You can generate or view your free S3 API keys on Archive.org:");
                if ui.button("Open https://archive.org/account/s3.php").clicked() {
                    let _ = open_path_or_url("https://archive.org/account/s3.php");
                }
                ui.add_space(6.0);
                ui.label("S3 Access Key:");
                ui.add_sized([ui.available_width(), 22.0], egui::TextEdit::singleline(&mut self.ia_setup.s3_access));
                ui.label("S3 Secret Key:");
                ui.add_sized(
                    [ui.available_width(), 22.0],
                    egui::TextEdit::singleline(&mut self.ia_setup.s3_secret)
                        .password(!self.ia_setup.show_secret),
                );
                ui.checkbox(&mut self.ia_setup.show_secret, "Show secret key");
                ui.label("Account Email / Screenname (Optional, for account search):");
                ui.add_sized([ui.available_width(), 22.0], egui::TextEdit::singleline(&mut self.ia_setup.s3_email));
            } else {
                ui.label("Log in with your Archive.org credentials to fetch and save your keys:");
                ui.add_space(6.0);
                ui.label("Archive.org Email:");
                ui.add_sized([ui.available_width(), 22.0], egui::TextEdit::singleline(&mut self.ia_setup.login_email));
                ui.label("Archive.org Password:");
                ui.add_sized(
                    [ui.available_width(), 22.0],
                    egui::TextEdit::singleline(&mut self.ia_setup.login_password)
                        .password(!self.ia_setup.show_password),
                );
                ui.checkbox(&mut self.ia_setup.show_password, "Show password");
                ui.label(
                    RichText::new(
                        "Note: If your account uses Two-Factor Authentication (2FA), please use the S3 API Keys tab instead.",
                    )
                    .small()
                    .color(Color32::GRAY),
                );
            }

            if !self.ia_setup.status.is_empty() {
                ui.add_space(4.0);
                ui.label(RichText::new(&self.ia_setup.status).color(Color32::GRAY));
            }

            ui.add_space(8.0);
            ui.horizontal(|ui| {
                if ui
                    .add_enabled(!self.ia_setup.busy, egui::Button::new("Save Credentials"))
                    .clicked()
                {
                    trigger_save = true;
                }
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if ui.button("Close").clicked() {
                        close = true;
                    }
                });
            });
        });

        if close {
            self.ia_setup.open = false;
            return;
        }

        if trigger_save {
            if self.ia_setup.tab == 0 {
                let acc = self.ia_setup.s3_access.trim().to_string();
                let sec = self.ia_setup.s3_secret.trim().to_string();
                let em = self.ia_setup.s3_email.trim().to_string();
                if acc.is_empty() || sec.is_empty() {
                    self.dialogs.push_back(DialogKind::Error {
                        title: "Missing Keys".into(),
                        message: "Please enter both S3 Access Key and Secret Key.".into(),
                    });
                    return;
                }
                let new_creds = IaCredentials {
                    access: acc,
                    secret: sec,
                    logged_in_user: em.clone(),
                    logged_in_sig: String::new(),
                    screenname: em.clone(),
                };
                self.ia_setup.busy = true;
                self.ia_setup.status = "Saving credentials to local profile...".into();
                let ui_tx = self.ui_tx.clone();
                self.rt.spawn(async move {
                    let res = write_ia_credentials(&new_creds)
                        .map(|_| (new_creds, em))
                        .map_err(|e| e.to_string());
                    let _ = ui_tx.send(InternalUiMsg::IaSaveFinished(res));
                });
            } else {
                let em = self.ia_setup.login_email.trim().to_string();
                let pwd = self.ia_setup.login_password.trim().to_string();
                if em.is_empty() || pwd.is_empty() {
                    self.dialogs.push_back(DialogKind::Error {
                        title: "Missing Fields".into(),
                        message: "Please enter your email and password.".into(),
                    });
                    return;
                }
                self.ia_setup.busy = true;
                self.ia_setup.status = "Authenticating with Archive.org...".into();
                let ia = self.ia.clone();
                let ui_tx = self.ui_tx.clone();
                self.rt.spawn(async move {
                    let res = match ia.login_xauthn(&em, &pwd).await {
                        Ok(c) => write_ia_credentials(&c)
                            .map(|_| (c, em))
                            .map_err(|e| e.to_string()),
                        Err(e) => Err(e.to_string()),
                    };
                    let _ = ui_tx.send(InternalUiMsg::IaSaveFinished(res));
                });
            }
        }
    }

    fn render_import_preview_modal(&mut self, ctx: &egui::Context) {
        let Some(plan) = self.import_preview.take() else {
            return;
        };
        let mut apply = false;
        let mut cancel = false;

        let diff_rows: Vec<(String, String, &'static str, String, String)> = {
            let cache = self.cache_arc.lock().unwrap();
            let mut rows = Vec::new();
            for job in &plan.jobs {
                let cur = cache.get(&job.identifier);
                let title = cur.map(|c| c.title.clone()).unwrap_or_else(|| "Unknown Title".into());
                if job.update_tags {
                    let old = cur
                        .map(|c| c.tags.join(", "))
                        .filter(|s| !s.is_empty())
                        .unwrap_or_else(|| "[None]".into());
                    let new = if job.new_tags.is_empty() {
                        "[None]".into()
                    } else {
                        job.new_tags.join(", ")
                    };
                    rows.push((job.identifier.clone(), title.clone(), "Tags", old, new));
                }
                if job.update_lang {
                    let old = cur
                        .map(|c| c.language.clone())
                        .filter(|s| !s.is_empty())
                        .unwrap_or_else(|| "[None]".into());
                    let new = if job.new_lang.is_empty() {
                        "[None]".into()
                    } else {
                        job.new_lang.clone()
                    };
                    rows.push((job.identifier.clone(), title.clone(), "Language", old, new));
                }
                if job.update_title {
                    let old = cur
                        .map(|c| c.title.clone())
                        .filter(|s| !s.is_empty())
                        .unwrap_or_else(|| "[None]".into());
                    let new = if job.new_title.is_empty() {
                        "[None]".into()
                    } else {
                        job.new_title.clone()
                    };
                    rows.push((job.identifier.clone(), title, "Title", old, new));
                }
            }
            rows
        };

        let content = ctx.content_rect();
        let modal_w = (content.width() - 48.0).clamp(360.0, 900.0);
        let table_h = (content.height() - 220.0).clamp(140.0, 380.0);

        egui::Modal::new(egui::Id::unique("import_preview_modal")).show(ctx, |ui| {
            ui.set_width(modal_w);
            ui.heading("Preview Batch Import Changes");
            ui.add_space(4.0);
            ui.label(
                RichText::new(format!(
                    "Scanned {} items. Found {} item(s) with changed metadata.",
                    plan.scanned,
                    plan.jobs.len()
                ))
                .strong(),
            );
            if plan.skipped_missing_local > 0 {
                ui.label(
                    RichText::new(format!(
                        "⚠ Ignored {} unknown item(s) from the file (ID not found in local archive).",
                        plan.skipped_missing_local
                    ))
                    .color(Color32::from_rgb(211, 47, 47)),
                );
            }
            if plan.missing_from_file > 0 {
                ui.label(
                    RichText::new(format!(
                        "⚠ Ignored {} local item(s) not present in the file.",
                        plan.missing_from_file
                    ))
                    .color(Color32::from_rgb(245, 124, 0)),
                );
            }

            ui.add_space(6.0);
            egui::ScrollArea::horizontal()
                .id_salt("preview_table_hscroll")
                .auto_shrink([false, false])
                .show(ui, |ui| {
                    TableBuilder::new(ui)
                        .striped(true)
                        .resizable(true)
                        .max_scroll_height(table_h)
                        .column(Column::initial(130.0))
                        .column(Column::initial(190.0))
                        .column(Column::exact(70.0))
                        .column(Column::initial(220.0))
                        .column(Column::initial(220.0))
                        .header(22.0, |mut h| {
                            for title in ["Identifier", "Title", "Field", "Old Value", "New Value"] {
                                h.col(|ui| {
                                    ui.strong(title);
                                });
                            }
                        })
                        .body(|body| {
                            body.rows(22.0, diff_rows.len(), |mut row| {
                                let (id, title, field, old, new) = &diff_rows[row.index()];
                                row.col(|ui| { ui.label(id); });
                                row.col(|ui| { ui.label(title); });
                                row.col(|ui| { ui.label(*field); });
                                row.col(|ui| { ui.label(old); });
                                row.col(|ui| { ui.label(new); });
                            });
                        });
                });

            ui.add_space(8.0);
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if ui.button("Cancel").clicked() || ui.input(|i| i.key_pressed(egui::Key::Escape)) {
                    cancel = true;
                }
                if ui.button("Apply Changes to Archive.org").clicked() {
                    apply = true;
                }
            });
        });

        if apply {
            self.spawn_metadata_jobs(plan.jobs, "IMPORT");
        } else if !cancel {
            self.import_preview = Some(plan);
        }
    }

    fn render_updater_modal(&mut self, ctx: &egui::Context) {
        if !self.updater.open {
            return;
        }
        let mut close = false;
        let mut save_repo = false;
        let mut fetch_now = false;
        let mut branch_changed = false;
        let mut apply_target: Option<archiver_core::updater::UpdateTarget> = None;
        let mut rollback_now = false;

        let (backup_info, has_backup) = self.backup_status_text();

        let content = ctx.content_rect();
        let modal_w = (content.width() - 48.0).clamp(360.0, 640.0);
        let notes_max_h = (content.height() - 360.0).clamp(90.0, 180.0);

        egui::Modal::new(egui::Id::unique("updater_modal")).show(ctx, |ui| {
            ui.set_width(modal_w);
            ui.heading("Version & Update Manager");
            ui.add_space(4.0);

            egui::Frame::group(ui.style()).show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.label(RichText::new("GitHub Repository Configuration").strong());
                ui.horizontal(|ui| {
                    ui.label("GitHub Repo (user/repo):");
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if ui
                            .add_enabled(!self.updater.busy, egui::Button::new("Save & Connect"))
                            .clicked()
                        {
                            save_repo = true;
                        }
                        let fw = ui.available_width().max(80.0);
                        ui.add_sized(
                            [fw, 22.0],
                            egui::TextEdit::singleline(&mut self.updater.repo_input),
                        );
                    });
                });
                ui.add_space(3.0);
                ui.horizontal_wrapped(|ui| {
                    ui.label("Update Branch:");
                    let prev_branch = self.updater.branch_input.clone();
                    let cur_label = self.updater.branch_input.clone();
                    ui.add_enabled_ui(!self.updater.busy, |ui| {
                        egui::ComboBox::from_id_salt("updater_branch_dd")
                            .selected_text(cur_label)
                            .width(150.0)
                            .show_ui(ui, |ui| {
                                let mut options = self.updater.branches.clone();
                                if !options.iter().any(|b| b == "rust") {
                                    options.insert(0, "rust".to_string());
                                }
                                for b in options {
                                    let label = if b == "rust" {
                                        "rust (Rust App)".to_string()
                                    } else if b == "main" {
                                        "main (Python App)".to_string()
                                    } else {
                                        b.clone()
                                    };
                                    ui.selectable_value(&mut self.updater.branch_input, b, label);
                                }
                            });
                    });
                    if self.updater.branch_input != prev_branch {
                        branch_changed = true;
                    }
                    let (hint, hint_color) = if self.updater.branch_input.eq_ignore_ascii_case("rust") {
                        ("✓ Matching branch for this Rust app", Color32::from_rgb(40, 167, 69))
                    } else if self.updater.branch_input.eq_ignore_ascii_case("main") {
                        ("Python branch", Color32::from_rgb(230, 126, 34))
                    } else {
                        ("Custom branch", Color32::from_rgb(230, 126, 34))
                    };
                    ui.label(RichText::new(hint).small().color(hint_color));
                });
                if !self.updater.branch_input.eq_ignore_ascii_case("rust") {
                    let warn_msg = if self.updater.branch_input.eq_ignore_ascii_case("main") {
                        "⚠ Wrong branch for this app: 'main' is the Python version. Switch back to 'rust' to update this Rust app."
                            .to_string()
                    } else {
                        format!(
                            "⚠ Warning: '{}' is not the 'rust' branch. Only use it if it publishes Windows Rust binaries.",
                            self.updater.branch_input
                        )
                    };
                    ui.add_space(3.0);
                    egui::Frame::group(ui.style())
                        .fill(if self.settings.dark_mode {
                            Color32::from_rgb(65, 42, 16)
                        } else {
                            Color32::from_rgb(255, 243, 205)
                        })
                        .show(ui, |ui| {
                            ui.set_width(ui.available_width());
                            ui.add(
                                egui::Label::new(
                                    RichText::new(warn_msg)
                                        .small()
                                        .strong()
                                        .color(if self.settings.dark_mode {
                                            Color32::from_rgb(255, 193, 7)
                                        } else {
                                            Color32::from_rgb(133, 100, 4)
                                        }),
                                )
                                .wrap(),
                            );
                        });
                }
            });

            ui.add_space(4.0);
            egui::Frame::group(ui.style()).show(ui, |ui| {
                ui.label(RichText::new("Installed Build Status").strong());
                ui.label(RichText::new(format!("Installed Version: v{APP_VERSION} (Current)")).strong());
                ui.label(
                    RichText::new(format!("Local Rollbacks: {backup_info}")).color(if has_backup {
                        Color32::from_rgb(0, 122, 204)
                    } else {
                        Color32::GRAY
                    }),
                );
            });

            ui.add_space(4.0);
            egui::Frame::group(ui.style()).show(ui, |ui| {
                ui.label(RichText::new("Target Version / Build Selection").strong());
                let visible_indices: Vec<usize> = self
                    .updater
                    .targets
                    .iter()
                    .enumerate()
                    .filter(|(_, t)| self.updater.show_commits || !t.is_commit)
                    .map(|(i, _)| i)
                    .collect();
                if !visible_indices.contains(&self.updater.selected_idx)
                    && let Some(&first) = visible_indices.first() {
                        self.updater.selected_idx = first;
                    }
                let selected_label = self
                    .updater
                    .targets
                    .get(self.updater.selected_idx)
                    .map(|t| t.display_key.as_str())
                    .unwrap_or("(None loaded)");

                ui.horizontal_wrapped(|ui| {
                    ui.label("Select Target Version:");
                    let dd_w = (ui.available_width() - 120.0).clamp(160.0, 320.0);
                    egui::ComboBox::from_id_salt("updater_target_dd")
                        .selected_text(selected_label)
                        .width(dd_w)
                        .show_ui(ui, |ui| {
                            for i in &visible_indices {
                                let t = &self.updater.targets[*i];
                                ui.selectable_value(&mut self.updater.selected_idx, *i, &t.display_key);
                            }
                        });
                    if ui
                        .add_enabled(!self.updater.busy, egui::Button::new("Fetch Versions"))
                        .clicked()
                    {
                        fetch_now = true;
                    }
                });

                ui.checkbox(
                    &mut self.updater.show_commits,
                    "Show individual Git commits (Advanced)",
                );
                ui.label("Version Notes & Details:");
                let notes = if let Some(t) = self.updater.targets.get(self.updater.selected_idx) {
                    let mut s = format!("Selected Target: {}\nType: {}\n", t.display_key, t.kind);
                    if !t.date.is_empty() {
                        s.push_str(&format!("Date: {}\n", t.date));
                    }
                    if !t.sha.is_empty() {
                        s.push_str(&format!("Commit SHA: {}\n", t.sha));
                    }
                    if let Some(ref an) = t.asset_name {
                        s.push_str(&format!("Windows Binary: {an}\n"));
                    }
                    s.push_str(&format!("\n{}\n\n{}", "-".repeat(45), t.body));
                    s
                } else {
                    String::new()
                };
                egui::ScrollArea::vertical()
                    .id_salt("updater_notes_scroll")
                    .max_height(notes_max_h)
                    .show(ui, |ui| {
                        ui.add(
                            egui::TextEdit::multiline(&mut notes.as_str())
                                .desired_width(f32::INFINITY)
                                .frame(egui::Frame::NONE),
                        );
                    });
            });

            if !self.updater.status.is_empty() {
                ui.label(RichText::new(&self.updater.status).color(Color32::GRAY));
            }

            ui.add_space(6.0);
            ui.horizontal(|ui| {
                let can_apply = !self.updater.busy
                    && self
                        .updater
                        .targets
                        .get(self.updater.selected_idx)
                        .is_some_and(|t| t.asset_url.is_some());
                if ui
                    .add_enabled(can_apply, egui::Button::new("Update / Switch to Selected Version"))
                    .clicked()
                    && let Some(t) = self.updater.targets.get(self.updater.selected_idx) {
                        apply_target = Some(t.clone());
                    }
                if ui
                    .add_enabled(!self.updater.busy && has_backup, egui::Button::new("Restore Local Build"))
                    .clicked()
                {
                    rollback_now = true;
                }
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if ui.button("Close").clicked() {
                        close = true;
                    }
                });
            });
        });

        if close {
            self.updater.open = false;
            return;
        }
        if save_repo {
            let val = self.updater.repo_input.trim().to_string();
            if !val.contains('/') {
                self.dialogs.push_back(DialogKind::Error {
                    title: "Invalid Format".into(),
                    message: "Please enter the repository in the format: owner/repository\nExample: BaDoingleZoinks/Archiver".into(),
                });
            } else {
                self.settings.github_repo = val;
                self.settings.update_branch = self.updater.branch_input.trim().to_string();
                let _ = self.settings.save(&self.paths);
                self.spawn_fetch_update_targets();
            }
        }
        if branch_changed {
            self.settings.update_branch = self.updater.branch_input.trim().to_string();
            let _ = self.settings.save(&self.paths);
            self.spawn_fetch_update_targets();
        }
        if fetch_now {
            self.spawn_fetch_update_targets();
        }
        if let Some(target) = apply_target {
            self.dialogs.push_back(DialogKind::Confirm {
                title: "Confirm Update".into(),
                message: format!(
                    "Switch / Update The Archiver to:\n\n{}\n\n\
                     Your current binary will be verified by SHA-256 and backed up inside local_builds/ so you can roll back anytime.\n\nProceed?",
                    target.display_key
                ),
                action: ConfirmAction::ConfirmApplyUpdate(target),
            });
        }
        if rollback_now {
            let builds_dir = self.paths.local_builds_dir();
            let _ = std::fs::create_dir_all(&builds_dir);
            if let Some(bak_file) = rfd::FileDialog::new()
                .set_title("Select Local Build to Restore")
                .set_directory(&builds_dir)
                .add_filter("Backup Files", &["bak"])
                .add_filter("Executable Files", &["exe"])
                .add_filter("All Files", &["*"])
                .pick_file()
            {
                let name = bak_file.file_name().unwrap_or_default().to_string_lossy().to_string();
                self.dialogs.push_back(DialogKind::Confirm {
                    title: "Confirm Rollback".into(),
                    message: format!(
                        "Restore selected local build?\n\n{name}\n\n\
                         Your current executable will be safely archived in local_builds and the app will restart."
                    ),
                    action: ConfirmAction::ConfirmRestoreLocalBuild(bak_file),
                });
            }
        }
    }

    fn render_dialog_queue(&mut self, ctx: &egui::Context) {
        let Some(mut dialog) = self.dialogs.pop_front() else {
            return;
        };
        let mut keep = true;
        let mut confirmed_action: Option<ConfirmAction> = None;
        let mut submitted_prompt: Option<(PromptAction, String)> = None;

        let content = ctx.content_rect();
        let dlg_w = (content.width() - 48.0).clamp(280.0, 480.0);

        egui::Modal::new(egui::Id::unique("generic_dialog_modal")).show(ctx, |ui| {
            ui.set_width(dlg_w);
            match &mut dialog {
                DialogKind::Info { title, message } | DialogKind::Error { title, message } => {
                    ui.heading(title.as_str());
                    ui.add_space(6.0);
                    ui.label(message.as_str());
                    ui.add_space(10.0);
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if ui.button("OK").clicked()
                            || ui.input(|i| i.key_pressed(egui::Key::Enter) || i.key_pressed(egui::Key::Escape))
                        {
                            keep = false;
                        }
                    });
                }
                DialogKind::Confirm { title, message, action } => {
                    ui.heading(title.as_str());
                    ui.add_space(6.0);
                    ui.label(message.as_str());
                    ui.add_space(10.0);
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if ui.button("No / Cancel").clicked() || ui.input(|i| i.key_pressed(egui::Key::Escape)) {
                            keep = false;
                        }
                        if ui.button("Yes").clicked() {
                            confirmed_action = Some(action.clone());
                            keep = false;
                        }
                    });
                }
                DialogKind::Prompt { title, label, value, action } => {
                    ui.heading(title.as_str());
                    ui.add_space(6.0);
                    ui.label(label.as_str());
                    ui.add_space(4.0);
                    ui.add(egui::TextEdit::singleline(value).desired_width(ui.available_width()));
                    ui.add_space(10.0);
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if ui.button("Cancel").clicked() || ui.input(|i| i.key_pressed(egui::Key::Escape)) {
                            keep = false;
                        }
                        if ui.button("OK").clicked() || ui.input(|i| i.key_pressed(egui::Key::Enter)) {
                            submitted_prompt = Some((action.clone(), value.clone()));
                            keep = false;
                        }
                    });
                }
            }
        });

        if keep {
            self.dialogs.push_front(dialog);
        }
        if let Some(act) = confirmed_action {
            self.execute_confirm_action(act);
        }
        if let Some((act, val)) = submitted_prompt {
            self.execute_prompt_action(act, val);
        }
    }

    fn execute_confirm_action(&mut self, action: ConfirmAction) {
        match action {
            ConfirmAction::FirstRunIaPrompt => self.open_ia_setup(),
            ConfirmAction::DeleteTagPreset(val) => {
                if let Some(pos) = self.settings.tags_presets.iter().position(|x| x == &val) {
                    self.settings.tags_presets.remove(pos);
                    if self.settings.tags == val {
                        self.settings.tags.clear();
                    }
                    if self.meta_tags_input == val {
                        self.meta_tags_input.clear();
                    }
                    let _ = self.settings.save(&self.paths);
                    self.dialogs.push_back(DialogKind::Info {
                        title: "Preset Deleted".into(),
                        message: "Tags preset deleted successfully!".into(),
                    });
                }
            }
            ConfirmAction::RemoveLedgerStep1 { name, path } => {
                self.settings.ledger_presets.remove(&name);
                if self.settings.ledger_presets.is_empty() {
                    self.settings
                        .ledger_presets
                        .insert("Main Archive".into(), "archive.txt".into());
                }
                if let Some((k, v)) = self.settings.ledger_presets.iter().next() {
                    self.settings.ledger_name = k.clone();
                    self.settings.ledger_file = v.clone();
                }
                let _ = self.settings.save(&self.paths);
                self.log_append(&format!(
                    "Removed ledger '{name}'. Active ledger is now: '{}' ({})",
                    self.settings.ledger_name, self.settings.ledger_file
                ));
                if path.is_file() {
                    self.dialogs.push_back(DialogKind::Confirm {
                        title: "Delete Physical File?".into(),
                        message: format!(
                            "Would you also like to permanently delete the physical text file from your computer?\n\n\
                             File: {}\n\n• Click 'Yes' to permanently delete the file.\n• Click 'No' to keep the file safe.",
                            path.display()
                        ),
                        action: ConfirmAction::RemoveLedgerStep2DeleteFile { path },
                    });
                }
            }
            ConfirmAction::RemoveLedgerStep2DeleteFile { path } => match std::fs::remove_file(&path) {
                Ok(_) => self.log_append(&format!("Deleted physical ledger file: {}", path.display())),
                Err(e) => self.dialogs.push_back(DialogKind::Error {
                    title: "Error".into(),
                    message: format!("Could not delete physical ledger file:\n{e}"),
                }),
            },
            ConfirmAction::CreateMissingLedger { name, path } => {
                self.create_ledger_at(name, path.clone());
                let _ = open_path_or_url(&path.to_string_lossy());
            }
            ConfirmAction::ConfirmClearTagsThenBulk {
                idents,
                update_tags,
                new_tags,
                update_lang,
                new_lang,
            } => {
                self.queue_bulk_final_confirm(idents, update_tags, new_tags, update_lang, new_lang);
            }
            ConfirmAction::ConfirmBulkOverwrite {
                idents,
                update_tags,
                new_tags,
                update_lang,
                new_lang,
            } => {
                let jobs = self.build_bulk_jobs(idents, update_tags, new_tags, update_lang, new_lang);
                self.spawn_metadata_jobs(jobs, "BULK");
            }
            ConfirmAction::DerivationLockedThenBulk {
                idents,
                update_tags,
                new_tags,
                update_lang,
                new_lang,
            } => {
                self.continue_bulk_update_after_deriv_check(
                    idents,
                    update_tags,
                    new_tags,
                    update_lang,
                    new_lang,
                );
            }
            ConfirmAction::DerivationLockedThenImport(plan) => {
                self.import_preview = Some(plan);
            }
            ConfirmAction::ConfirmBulkDerivation(idents) => {
                self.spawn_bulk_derivation(idents);
            }
            ConfirmAction::ConfirmApplyUpdate(target) => {
                self.updater.busy = true;
                self.updater.status = format!("Downloading {}...", target.display_key);
                let staging = self.paths.data_dir.join(".update_stage");
                let ui_tx = self.ui_tx.clone();
                self.rt.spawn(async move {
                    let res = match UpdaterClient::new() {
                        Ok(client) => {
                            let label = target.display_key.clone();
                            client
                                .download_and_stage_update(&target, &staging, |msg| {
                                    let _ = ui_tx.send(InternalUiMsg::UpdaterStatus(msg.into()));
                                })
                                .await
                                .map(|p| (p, label))
                                .map_err(|e| e.to_string())
                        }
                        Err(e) => Err(e.to_string()),
                    };
                    let _ = ui_tx.send(InternalUiMsg::UpdaterStaged(res));
                });
            }
            ConfirmAction::ConfirmRestoreLocalBuild(bak_file) => {
                if let Ok(exe) = std::env::current_exe() {
                    match restore_local_build(&bak_file, &exe, &self.paths.local_builds_dir()) {
                        Ok(_) => {
                            self.dialogs.push_back(DialogKind::Confirm {
                                title: "Rollback Complete".into(),
                                message: "Successfully restored local build!\n\nRestart now?".into(),
                                action: ConfirmAction::RestartAfterUpdate(
                                    exe.to_string_lossy().to_string(),
                                ),
                            });
                        }
                        Err(e) => self.dialogs.push_back(DialogKind::Error {
                            title: "Rollback Failed".into(),
                            message: format!("Failed to restore build: {e}"),
                        }),
                    }
                }
            }
            ConfirmAction::RestartAfterUpdate(exe_path) => {
                let _ = self.settings.save(&self.paths);
                let _ = std::process::Command::new(&exe_path).spawn();
                std::process::exit(0);
            }
        }
    }

    fn execute_prompt_action(&mut self, action: PromptAction, val: String) {
        let clean = val.trim().to_string();
        if clean.is_empty() {
            return;
        }
        match action {
            PromptAction::RenameUrlPreset { original } => {
                if let Some(new_entry) = rename_url_preset_entry(&original, &clean) {
                    if let Some(pos) = self.settings.url_presets.iter().position(|x| x == &original) {
                        self.settings.url_presets[pos] = new_entry.clone();
                        self.settings.url = new_entry;
                        let _ = self.settings.save(&self.paths);
                    }
                } else {
                    self.dialogs.push_back(DialogKind::Error {
                        title: "Warning".into(),
                        message: "Cannot rename a preset without a URL in parentheses.".into(),
                    });
                }
            }
            PromptAction::RenameLedger { original } => {
                if clean != original
                    && let Some(path) = self.settings.ledger_presets.remove(&original) {
                        self.settings.ledger_presets.insert(clean.clone(), path);
                        self.settings.ledger_name = clean.clone();
                        let _ = self.settings.save(&self.paths);
                        self.log_append(&format!("Ledger '{original}' renamed to: '{clean}'"));
                    }
            }
            PromptAction::ChooseLedgerFriendlyName { path } => {
                let p_str = path.to_string_lossy().to_string();
                self.settings.ledger_presets.insert(clean.clone(), p_str.clone());
                self.settings.ledger_name = clean.clone();
                self.settings.ledger_file = p_str.clone();
                let _ = self.settings.save(&self.paths);
                self.log_append(&format!("Added and selected ledger: '{clean}' ({p_str})"));
            }
            PromptAction::NewLedgerFriendlyName => {
                let safe_name = safe_ledger_filename(&clean);
                if let Some(save_path) = rfd::FileDialog::new()
                    .set_title("Save New Ledger File")
                    .set_file_name(&safe_name)
                    .add_filter("Text Ledger Files", &["txt"])
                    .add_filter("All Files", &["*"])
                    .save_file()
                {
                    self.create_ledger_at(clean, save_path);
                }
            }
        }
    }
}
