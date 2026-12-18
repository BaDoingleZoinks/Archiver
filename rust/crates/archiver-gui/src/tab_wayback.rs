use crate::app::{ArchiverApp, DialogKind};
use archiver_core::wayback::{SpnJobRequest, WaybackClient};
use archiver_core::{AppEvent, StatusColor, WaybackPillEvent};
use eframe::egui::{self, Color32, RichText};
use std::sync::Arc;
use tokio::sync::Semaphore;

impl ArchiverApp {
    pub fn render_wayback_tab(&mut self, ui: &mut egui::Ui) {
        egui::Frame::group(ui.style()).show(ui, |ui| {
            ui.label(RichText::new("Wikipedia Page Settings").strong());
            ui.add_space(4.0);
            ui.horizontal(|ui| {
                ui.label("Wikipedia URL:");
                let avail = (ui.available_width() - 140.0).max(160.0);
                ui.add(egui::TextEdit::singleline(&mut self.wiki_url).desired_width(avail));
                if ui
                    .add_enabled(!self.wayback_fetching, egui::Button::new("Fetch References"))
                    .clicked()
                {
                    self.start_fetch_wiki_references();
                }
            });
            ui.add_space(4.0);
            ui.horizontal(|ui| {
                ui.checkbox(&mut self.settings.spn_screenshot, "Save Screenshot");
                ui.checkbox(&mut self.settings.spn_outlinks, "Save Outlinks");
                ui.checkbox(
                    &mut self.settings.spn_personal,
                    "Save to My Web Archive (Requires IA login)",
                );
                ui.label("| SPN Cooldown (s):");
                ui.add(egui::DragValue::new(&mut self.settings.spn_delay).range(1..=300));
            });
        });

        ui.add_space(6.0);

        let bottom_height = 24.0;
        let list_height = (ui.available_height() - bottom_height).max(120.0);
        ui.allocate_ui(egui::vec2(ui.available_width(), list_height), |ui| {
            egui::ScrollArea::vertical()
                .id_salt("wayback_pills_scroll")
                .auto_shrink([false, false])
                .show(ui, |ui| {
                    if self.wayback_pills.is_empty() {
                        ui.label(
                            RichText::new("Enter a Wikipedia article URL above and click 'Fetch References'.")
                                .italics()
                                .color(Color32::GRAY),
                        );
                    }
                    let mut queue_idx = None;
                    for (idx, pill) in self.wayback_pills.iter().enumerate() {
                        egui::Frame::group(ui.style()).show(ui, |ui| {
                            ui.horizontal(|ui| {
                                ui.vertical(|ui| {
                                    ui.set_width((ui.available_width() - 120.0).max(200.0));
                                    ui.horizontal(|ui| {
                                        if pill.is_dead {
                                            ui.label(
                                                RichText::new("[DEAD]")
                                                    .strong()
                                                    .color(Color32::from_rgb(217, 83, 79)),
                                            );
                                        }
                                        let mut url_copy = pill.url.clone();
                                        ui.add(
                                            egui::TextEdit::singleline(&mut url_copy)
                                                .desired_width(ui.available_width()),
                                        );
                                    });
                                    ui.label(
                                        RichText::new(&pill.avail_text)
                                            .color(self.status_color(pill.avail_color)),
                                    );
                                    if let Some(ref arch_url) = pill.archive_url {
                                        let mut a_copy = arch_url.clone();
                                        ui.add(
                                            egui::TextEdit::singleline(&mut a_copy)
                                                .desired_width(ui.available_width()),
                                        );
                                    }
                                });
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
                                });
                            });
                        });
                        ui.add_space(3.0);
                    }

                    if let Some(idx) = queue_idx {
                        let url = self.wayback_pills[idx].url.clone();
                        self.wayback_pills[idx].button_enabled = false;
                        self.wayback_pills[idx].button_text = "Queued...".into();
                        self.wayback_status = format!("Queued {url}");
                        let _ = self.spn_job_tx.send(SpnJobRequest {
                            url,
                            capture_screenshot: self.settings.spn_screenshot,
                            capture_outlinks: self.settings.spn_outlinks,
                            personal_archive: self.settings.spn_personal,
                            cooldown_secs: self.settings.spn_delay,
                            creds: self.creds.clone(),
                        });
                    }
                });
        });

        ui.separator();
        ui.label(RichText::new(&self.wayback_status).italics().small());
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
        self.wayback_fetching = true;
        self.wayback_status = "Fetching Wikipedia page...".into();
        self.wayback_pills.clear();

        let tx = self.tx.clone();
        let cancel = self.spn_cancel.clone();
        self.rt.spawn(async move {
            let Ok(client) = WaybackClient::new() else {
                let _ = tx.send(AppEvent::WaybackLinksLoaded {
                    links: Vec::new(),
                    status: "Error creating HTTP client.".into(),
                    error: Some("HTTP client init failed".into()),
                });
                return;
            };
            match client.fetch_wikipedia_links(&url).await {
                Ok(links) if links.is_empty() => {
                    let _ = tx.send(AppEvent::WaybackLinksLoaded {
                        links: Vec::new(),
                        status: "No external references found.".into(),
                        error: None,
                    });
                }
                Ok(links) => {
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
                        if cancel.is_cancelled() {
                            break;
                        }
                        let permit_sem = sem.clone();
                        let c = client.clone();
                        let tx_i = tx.clone();
                        let cancel_i = cancel.clone();
                        handles.push(tokio::spawn(async move {
                            let Ok(_permit) = permit_sem.acquire_owned().await else {
                                return;
                            };
                            if cancel_i.is_cancelled() {
                                return;
                            }
                            if !c.check_link_live(&link).await {
                                let _ = tx_i.send(AppEvent::Wayback(WaybackPillEvent::Dead(link.clone())));
                            }
                            let (text, color) = c.check_availability_with_cancel(&link, &cancel_i).await;
                            let _ = tx_i.send(AppEvent::Wayback(WaybackPillEvent::Availability {
                                url: link,
                                text,
                                color,
                            }));
                        }));
                    }
                    for h in handles {
                        let _ = h.await;
                    }
                    let _ = tx.send(AppEvent::Wayback(WaybackPillEvent::Status(
                        "Availability check complete.".into(),
                    )));
                }
                Err(e) => {
                    let _ = tx.send(AppEvent::WaybackLinksLoaded {
                        links: Vec::new(),
                        status: format!("Error: {e}"),
                        error: Some(e.to_string()),
                    });
                }
            }
        });
    }
}

#[allow(dead_code)]
fn _keep_status_color_used(_: StatusColor) {}
