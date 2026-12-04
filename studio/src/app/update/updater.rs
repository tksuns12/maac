//! Application-level message handlers for MaaC Studio's GitHub Releases self-updater.

use super::*;

impl StudioApp {
    pub(super) fn update_updater(&mut self, message: Message) -> Task<Message> {
        match message {
            Message::CheckForUpdates { manual } => {
                if matches!(self.update_status, UpdateStatus::Installing(_)) {
                    return Task::none();
                }
                if manual && self.available_update.is_some() && self.update_banner_dismissed {
                    // Clicking the update pill re-opens the dismissed update banner immediately.
                    self.update_banner_dismissed = false;
                    return Task::none();
                }
                self.update_status = UpdateStatus::Checking;
                if manual {
                    self.update_banner_dismissed = false;
                }
                Task::perform(
                    async {
                        let handle = std::thread::spawn(check_for_updates);
                        handle
                            .join()
                            .unwrap_or_else(|_| Err("update check thread panicked".into()))
                    },
                    move |result| Message::UpdateCheckFinished { manual, result },
                )
            }
            Message::UpdateCheckFinished { manual, result } => {
                match result {
                    Ok(UpdateCheckOutcome::Available(info)) => {
                        self.available_update = Some(*info);
                        self.update_status = UpdateStatus::Available;
                        self.update_banner_dismissed = false;
                    }
                    Ok(UpdateCheckOutcome::UpToDate { .. }) => {
                        self.available_update = None;
                        self.update_status = if manual {
                            UpdateStatus::UpToDate
                        } else {
                            UpdateStatus::Idle
                        };
                    }
                    Err(err) => {
                        if manual {
                            self.update_status = UpdateStatus::Error(err);
                            self.update_banner_dismissed = false;
                        } else {
                            // Keep startup completely quiet when offline or rate-limited.
                            self.update_status = UpdateStatus::Idle;
                        }
                    }
                }
                Task::none()
            }
            Message::InstallAvailableUpdate => {
                if matches!(self.update_status, UpdateStatus::Installing(_)) {
                    return Task::none();
                }
                if self.is_dirty() {
                    self.update_status = UpdateStatus::Error(
                        "Save your unsaved .maac changes before installing the update.".into(),
                    );
                    self.update_banner_dismissed = false;
                    return Task::none();
                }
                let Some(info) = self.available_update.clone() else {
                    return Task::none();
                };
                if info.archive_url.is_none() || info.sha256_url.is_none() {
                    let url = info.release_url.clone();
                    return self.update_updater(Message::OpenUpdateReleasePage(url));
                }
                let reopen_path = self.project.as_ref().map(|p| p.entry_path.clone());
                self.update_status = UpdateStatus::Installing(format!(
                    "Downloading & verifying v{} (SHA-256)…",
                    info.version
                ));
                self.update_banner_dismissed = false;
                Task::perform(
                    async move {
                        let handle = std::thread::spawn(move || {
                            download_and_schedule_update(&info, reopen_path.as_deref())
                        });
                        handle
                            .join()
                            .unwrap_or_else(|_| Err("update installer thread panicked".into()))
                    },
                    Message::UpdateInstallFinished,
                )
            }
            Message::UpdateInstallFinished(result) => match result {
                Ok(msg) => {
                    self.last_reload_note = Some(msg);
                    self.audio.set_playing(false);
                    self.audio.set_playback(None, 48_000, 2);
                    self.playback = None;
                    self.session = None;
                    iced::exit()
                }
                Err(err) => {
                    self.update_status = UpdateStatus::Error(err);
                    self.update_banner_dismissed = false;
                    Task::none()
                }
            },
            Message::OpenUpdateReleasePage(url) => {
                if let Err(err) = open_release_url(&url) {
                    self.update_status = UpdateStatus::Error(err);
                    self.update_banner_dismissed = false;
                }
                Task::none()
            }
            Message::DismissUpdateBanner => {
                self.update_banner_dismissed = true;
                if matches!(self.update_status, UpdateStatus::Error(_)) {
                    self.update_status = if self.available_update.is_some() {
                        UpdateStatus::Available
                    } else {
                        UpdateStatus::Idle
                    };
                }
                Task::none()
            }
            _ => Task::none(),
        }
    }
}
