use crate::app::{ArchiverApp, DialogKind};
use archiver_core::wayback::{SpnJobRequest, WaybackClient};
use archiver_core::{AppEvent, StatusColor, WaybackPillEvent};
use eframe::egui::{self, Color32, RichText};
use std::sync::Arc;
use tokio::sync::Semaphore;

impl ArchiverApp {
    pub fn render_wayback_tab(&mut self, ui: &mut egui::Ui) {
        // Exact auto-sized bottom status bar (never clipped when resizing)
        egui::Panel::bottom("wayback_status_bar")
            .show_separator_line(false)
            .show(ui, |ui| {
                ui.separator();
                ui.add(egui::Label::new(RichText::new(&self.wayback_status).italics().small()).wrap());
            });

        // Top settings panel (button-first URL row + wrapping SPN controls)
        egui::Panel::top("wayback_top_panel")
            .show_separator_line(false)
            .show(ui, |ui| {
                egui::Frame::group(ui.style()).show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    ui.label(RichText::new("Wikipedia Page Settings").strong());
                    ui.add_space(4.0);
                    ui.horizontal(|ui| {
                        ui.label("Wikipedia URL:");
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            if ui
                                .add_enabled(
                                    !self.wayback_fetching,
                                    egui::Button::new("Fetch References"),
                                )
                                .clicked()
                            {
                                self.start_fetch_wiki_references();
                            }
                            let url_w = ui.available_width().max(80.0);
                            ui.add_sized(
                                [url_w, 22.0],
                                egui::TextEdit::singleline(&mut self.wiki_url)
                                    .hint_text("https://en.wikipedia.org/wiki/..."),
                            );
                        });
                    });
                    ui.add_space(4.0);
                    ui.horizontal_wrapped(|ui| {
                        ui.checkbox(&mut self.settings.spn_screenshot, "Save Screenshot");
                        ui.checkbox(&mut self.settings.spn_outlinks, "Save Outlinks");
                        ui.checkbox(
                            &mut self.settings.spn_personal,
                            "Save to My Web Archive (Requires IA login)",
                        );
                        ui.label("| SPN Cooldown (s):");
                        ui.add(
                            egui::DragValue::new(&mut self.settings.spn_delay).range(1..=300),
                        );
                    });
                });
                ui.add_space(4.0);
            });

        // Remaining space: scrollable pill cards with button-first right_to_left
        egui::ScrollArea::vertical()
            .id_salt("wayback_pills_scroll")
            .auto_shrink([false, false])
            .show(ui, |ui| {
                if self.wayback_pills.is_empty() {
                    ui.add(
                        egui::Label::new(
                            RichText::new(
                                "Enter a Wikipedia article URL above and click 'Fetch References'.",
                            )
                            .italics()
                            .color(Color32::GRAY),
                        )
                        .wrap(),
                    );
                }
                let mut queue_idx = None;
                for (idx, pill) in self.wayback_pills.iter().enumerate() {
                    egui::Frame::group(ui.style()).show(ui, |ui| {
                        ui.set_width(ui.available_width());
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            if ui
                                .add_enabled(
                                    pill.button_enabled,
                                    egui::Button::new(&pill.button_text),
                                )
                                .clicked()
                            {
                                queue_idx = Some(idx);
                            }
                            let inner_w = ui.available_width().max(120.0);
                            ui.allocate_ui_with_layout(
                                egui::vec2(inner_w, 0.0),
                                egui::Layout::top_down(egui::Align::LEFT),
                                |ui| {
                                    ui.set_max_width(inner_w);
                                    ui.horizontal(|ui| {
                                        if pill.is_dead {
                                            ui.label(
                                                RichText::new("[DEAD]")
                                                    .strong()
                                                    .color(Color32::from_rgb(217, 83, 79)),
                                            );
                                        }
                                        let fw = ui.available_width().max(60.0);
                                        ui.add_sized(
                                            [fw, 20.0],
                                            egui::TextEdit::singleline(&mut pill.url.as_str()),
                                        );
                                    });
                                    ui.add(
                                        egui::Label::new(
                                            RichText::new(&pill.avail_text)
                                                .color(self.status_color(pill.avail_color)),
                                        )
                                        .wrap(),
                                    );
                                    if let Some(ref arch_url) = pill.archive_url {
                                        let fw = ui.available_width().max(60.0);
                                        ui.add_sized(
                                            [fw, 20.0],
                                            egui::TextEdit::singleline(&mut arch_url.as_str()),
                                        );
                                    }
                                },
                            );
                        });
                    });
                    ui.add_space(3.0);
                }

                if let Some(idx) = queue_idx {
                    if self.settings.spn_personal && !self.creds.has_s3_keys() {
                        self.dialogs.push_back(DialogKind::Info {
                            title: "IA Account Required".into(),
                            message: "Personal Archive is enabled, but Internet Archive S3 keys are not configured. Set them up in 'IA Account Setup' or uncheck Personal Archive.".into(),
                        });
                    } else {
                        let url = self.wayback_pills[idx].url.clone();
                        if self.spn_queued_urls.insert(url.clone()) {
                            self.wayback_pills[idx].button_enabled = false;
                            self.wayback_pills[idx].button_text = "Queued...".into();
                            self.wayback_status = format!("Queued {url}");
                            if self
                                .spn_job_tx
                                .send(SpnJobRequest {
                                    url: url.clone(),
                                    capture_screenshot: self.settings.spn_screenshot,
                                    capture_outlinks: self.settings.spn_outlinks,
                                    personal_archive: self.settings.spn_personal,
                                    cooldown_secs: self.settings.spn_delay,
                                    creds: self.creds.clone(),
                                })
                                .is_err()
                            {
                                self.spn_queued_urls.remove(&url);
                                self.wayback_pills[idx].button_enabled = true;
                                self.wayback_pills[idx].button_text = "Retry".into();
                                self.wayback_status = "Archive worker is unavailable.".into();
                            }
                        }
                    }
                }
            });
    }

    fn start_fetch_wiki_references(&mut self) {
        let url = self.wiki_url.trim().to_string();
        if url.is_empty() {
            self.dialogs.push_back(DialogKind::Info {
                title: "Warning".into(),
                message: "Please enter a Wikipedia URL.".into(),
            });
            return;
        }
        // Cancel any previous in-flight Wikipedia availability check so old tasks never corrupt new pills.
        self.wayback_fetch_cancel.cancel();
        let cancel = tokio_util::sync::CancellationToken::new();
        self.wayback_fetch_cancel = cancel.clone();

        self.wayback_fetching = true;
        self.wayback_status = "Fetching Wikipedia page...".into();
        self.wayback_pills.clear();

        let tx = self.tx.clone();
        let app_cancel = self.spn_cancel.clone();
        self.rt.spawn(async move {
            let Ok(client) = WaybackClient::new() else {
                if !cancel.is_cancelled() {
                    let _ = tx.send(AppEvent::WaybackLinksLoaded {
                        links: Vec::new(),
                        status: "Error creating HTTP client.".into(),
                        error: Some("HTTP client init failed".into()),
                    });
                }
                return;
            };
            match client.fetch_wikipedia_links(&url).await {
                Ok(links) if links.is_empty() => {
                    if !cancel.is_cancelled() {
                        let _ = tx.send(AppEvent::WaybackLinksLoaded {
                            links: Vec::new(),
                            status: "No external references found.".into(),
                            error: None,
                        });
                    }
                }
                Ok(links) => {
                    if cancel.is_cancelled() || app_cancel.is_cancelled() {
                        return;
                    }
                    let count = links.len();
                    let _ = tx.send(AppEvent::WaybackLinksLoaded {
                        links: links.clone(),
                        status: format!("Found {count} external links. Fetching availability..."),
                        error: None,
                    });
                    // v2.2.1: Up to 5 concurrent checks with 429 retry backoff
                    let sem = Arc::new(Semaphore::new(5));
                    let mut handles = Vec::with_capacity(links.len());
                    for link in links {
                        if cancel.is_cancelled() || app_cancel.is_cancelled() {
                            break;
                        }
                        let permit_sem = sem.clone();
                        let c = client.clone();
                        let tx_i = tx.clone();
                        let cancel_i = cancel.clone();
                        let app_cancel_i = app_cancel.clone();
                        handles.push(tokio::spawn(async move {
                            let Ok(_permit) = permit_sem.acquire_owned().await else {
                                return;
                            };
                            if cancel_i.is_cancelled() || app_cancel_i.is_cancelled() {
                                return;
                            }
                            if !c.check_link_live(&link).await
                                && !cancel_i.is_cancelled()
                                && !app_cancel_i.is_cancelled()
                            {
                                let _ = tx_i.send(AppEvent::Wayback(WaybackPillEvent::Dead(
                                    link.clone(),
                                )));
                            }
                            if cancel_i.is_cancelled() || app_cancel_i.is_cancelled() {
                                return;
                            }
                            let (text, color) =
                                c.check_availability_with_cancel(&link, &cancel_i).await;
                            if !cancel_i.is_cancelled() && !app_cancel_i.is_cancelled() {
                                let _ = tx_i.send(AppEvent::Wayback(WaybackPillEvent::Availability {
                                    url: link,
                                    text,
                                    color,
                                }));
                            }
                        }));
                    }
                    for h in handles {
                        let _ = h.await;
                    }
                    if !cancel.is_cancelled() && !app_cancel.is_cancelled() {
                        let _ = tx.send(AppEvent::Wayback(WaybackPillEvent::Status(
                            "Availability check complete.".into(),
                        )));
                    }
                }
                Err(e) => {
                    if !cancel.is_cancelled() {
                        let _ = tx.send(AppEvent::WaybackLinksLoaded {
                            links: Vec::new(),
                            status: format!("Error: {e}"),
                            error: Some(e.to_string()),
                        });
                    }
                }
            }
        });
    }
}

#[allow(dead_code)]
fn _keep_status_color_used(_: StatusColor) {}
