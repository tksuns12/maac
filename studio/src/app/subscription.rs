//! Global iced event subscriptions (adaptive tick, keyboard shortcuts, musical typing, file drag-and-drop).

use super::*;

impl StudioApp {
    pub fn subscription(&self) -> Subscription<Message> {
        let tick = iced::time::every(self.tick_interval()).map(|_| Message::Tick);
        let text_input_open =
            self.show_collab || self.plugin_picker.is_some() || self.bpm_edit_draft.is_some();
        let keys = if text_input_open {
            iced::event::listen_with(|event, status, _id| {
                if status == iced::event::Status::Captured {
                    return None;
                }
                let iced::Event::Keyboard(keyboard::Event::KeyPressed { key, modifiers, .. }) =
                    event
                else {
                    return None;
                };
                if modifiers.command() || modifiers.control() {
                    return match key {
                        Key::Character(ref c) if c.eq_ignore_ascii_case("z") => {
                            if modifiers.shift() {
                                Some(Message::Redo)
                            } else {
                                Some(Message::Undo)
                            }
                        }
                        Key::Character(ref c) if c.eq_ignore_ascii_case("y") => Some(Message::Redo),
                        Key::Character(ref c) if c.eq_ignore_ascii_case("s") => {
                            Some(Message::SaveToDisk)
                        }
                        Key::Character(ref c) if c.eq_ignore_ascii_case("g") => {
                            Some(Message::ToggleCollabPanel)
                        }
                        _ => None,
                    };
                }
                match key {
                    Key::Named(Named::Escape) => Some(Message::ClearSelection),
                    _ => None,
                }
            })
        } else if self.musical_typing {
            iced::event::listen_with(|event, status, _id| {
                if status == iced::event::Status::Captured {
                    return None;
                }
                match event {
                    iced::Event::Keyboard(keyboard::Event::KeyPressed {
                        key, modifiers, ..
                    }) => {
                        if modifiers.alt() {
                            return None;
                        }
                        if modifiers.command() || modifiers.control() {
                            return match key {
                                Key::Character(ref c) if c.eq_ignore_ascii_case("z") => {
                                    if modifiers.shift() {
                                        Some(Message::Redo)
                                    } else {
                                        Some(Message::Undo)
                                    }
                                }
                                Key::Character(ref c) if c.eq_ignore_ascii_case("y") => {
                                    Some(Message::Redo)
                                }
                                Key::Character(ref c) if c.eq_ignore_ascii_case("s") => {
                                    Some(Message::SaveToDisk)
                                }
                                Key::Character(ref c) if c.eq_ignore_ascii_case("c") => {
                                    Some(Message::CopySelectedNotes)
                                }
                                Key::Character(ref c) if c.eq_ignore_ascii_case("v") => {
                                    Some(Message::PasteNotesAtPlayhead)
                                }
                                Key::Character(ref c) if c.eq_ignore_ascii_case("g") => {
                                    Some(Message::ToggleCollabPanel)
                                }
                                _ => None,
                            };
                        }
                        match key {
                            Key::Named(Named::Space) => Some(Message::TogglePlay),
                            Key::Named(Named::Home) => Some(Message::StopToStart),
                            Key::Named(Named::Escape) => Some(Message::ToggleMusicalTyping),
                            Key::Character(ref c) => {
                                let ch = c.chars().next()?;
                                match ch.to_ascii_lowercase() {
                                    'z' => Some(Message::ShiftTypingOctave(-1)),
                                    'x' => Some(Message::ShiftTypingOctave(1)),
                                    other if musical_typing_key_to_midi(other, 4).is_some() => {
                                        Some(Message::MusicalKeyDown(other))
                                    }
                                    _ => None,
                                }
                            }
                            _ => None,
                        }
                    }
                    iced::Event::Keyboard(keyboard::Event::KeyReleased { key, .. }) => {
                        let Key::Character(ref c) = key else {
                            return None;
                        };
                        let ch = c.chars().next()?.to_ascii_lowercase();
                        musical_typing_key_to_midi(ch, 4).map(|_| Message::MusicalKeyUp(ch))
                    }
                    _ => None,
                }
            })
        } else {
            iced::event::listen_with(|event, status, _id| {
                if status == iced::event::Status::Captured {
                    return None;
                }
                let iced::Event::Keyboard(keyboard::Event::KeyPressed { key, modifiers, .. }) =
                    event
                else {
                    return None;
                };
                if modifiers.alt() {
                    return None;
                }
                if modifiers.command() || modifiers.control() {
                    return match key {
                        Key::Character(ref c) if c.eq_ignore_ascii_case("z") => {
                            if modifiers.shift() {
                                Some(Message::Redo)
                            } else {
                                Some(Message::Undo)
                            }
                        }
                        Key::Character(ref c) if c.eq_ignore_ascii_case("y") => Some(Message::Redo),
                        Key::Character(ref c) if c.eq_ignore_ascii_case("s") => {
                            Some(Message::SaveToDisk)
                        }
                        Key::Character(ref c) if c.eq_ignore_ascii_case("c") => {
                            Some(Message::CopySelectedNotes)
                        }
                        Key::Character(ref c) if c.eq_ignore_ascii_case("v") => {
                            Some(Message::PasteNotesAtPlayhead)
                        }
                        Key::Character(ref c) if c.eq_ignore_ascii_case("d") => {
                            Some(Message::KeyboardDuplicateNote)
                        }
                        Key::Character(ref c) if c.eq_ignore_ascii_case("g") => {
                            Some(Message::ToggleCollabPanel)
                        }
                        _ => None,
                    };
                }
                match key {
                    Key::Named(Named::Space) => Some(Message::TogglePlay),
                    Key::Named(Named::Home) => Some(Message::StopToStart),
                    Key::Named(Named::Escape) => Some(Message::ClearSelection),
                    Key::Named(Named::Delete | Named::Backspace) => {
                        Some(Message::KeyboardDeleteNote)
                    }
                    Key::Named(Named::ArrowUp) => Some(Message::KeyboardNoteNudge {
                        pitch_semis: if modifiers.shift() { 12 } else { 1 },
                        at_q16: 0,
                    }),
                    Key::Named(Named::ArrowDown) => Some(Message::KeyboardNoteNudge {
                        pitch_semis: if modifiers.shift() { -12 } else { -1 },
                        at_q16: 0,
                    }),
                    Key::Named(Named::ArrowRight) => Some(Message::KeyboardNoteNudge {
                        pitch_semis: 0,
                        at_q16: if modifiers.shift() { 4 } else { 1 },
                    }),
                    Key::Named(Named::ArrowLeft) => Some(Message::KeyboardNoteNudge {
                        pitch_semis: 0,
                        at_q16: if modifiers.shift() { -4 } else { -1 },
                    }),
                    Key::Character(ref c) if c.eq_ignore_ascii_case("q") => {
                        Some(Message::QuantizeSelectedNotes)
                    }
                    Key::Character(ref c) if c.eq_ignore_ascii_case("l") => {
                        Some(Message::ToggleLoop)
                    }
                    Key::Character(ref c) if c.eq_ignore_ascii_case("m") => {
                        Some(Message::ToggleMixer)
                    }
                    Key::Character(ref c) if c.eq_ignore_ascii_case("c") => {
                        Some(Message::ToggleCodePanel)
                    }
                    Key::Character(ref c) if c.eq_ignore_ascii_case("g") => {
                        Some(Message::ToggleCollabPanel)
                    }
                    Key::Character(ref c) if c.eq_ignore_ascii_case("s") => {
                        Some(Message::ToggleSnap)
                    }
                    Key::Character(ref c) if c.eq_ignore_ascii_case("f") => {
                        Some(Message::ToggleFollow)
                    }
                    Key::Character(ref c) if c.eq_ignore_ascii_case("r") => {
                        Some(Message::RecompileNow)
                    }
                    Key::Character(ref c) if c.eq_ignore_ascii_case("a") => {
                        Some(Message::RunAnalysis)
                    }
                    Key::Character(ref c) if c.eq_ignore_ascii_case("k") => {
                        Some(Message::ToggleMetronome)
                    }
                    Key::Character(ref c) if c.eq_ignore_ascii_case("v") => {
                        Some(Message::ToggleVelocityLane)
                    }
                    _ => None,
                }
            })
        };
        let file_drop = iced::event::listen_with(|event, _status, _id| match event {
            iced::Event::Window(window::Event::FileHovered(path)) => {
                Some(Message::FileDragHovered(path))
            }
            iced::Event::Window(window::Event::FilesHoveredLeft) => Some(Message::FileDragLeft),
            iced::Event::Window(window::Event::FileDropped(path)) => {
                Some(Message::FileDropped(path))
            }
            _ => None,
        });
        Subscription::batch([tick, keys, file_drop])
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::plugins::{
        PluginDescriptor, PluginFormat, PluginKind, PluginSlotSummary, SlotTarget,
    };

    #[test]
    fn adaptive_tick_interval_idles_when_stopped_and_accelerates_when_active() {
        let (mut app, _) = StudioApp::new(None);
        // Welcome / idle state drops to low-CPU idle cadence (200 ms).
        assert_eq!(app.tick_interval(), StudioApp::IDLE_TICK_INTERVAL);

        // Active playback runs at 60 Hz (16 ms).
        app.audio.set_playing(true);
        assert_eq!(app.tick_interval(), StudioApp::ACTIVE_TICK_INTERVAL);
        app.audio.set_playing(false);
        assert_eq!(app.tick_interval(), StudioApp::IDLE_TICK_INTERVAL);

        // Active count-in runs at 60 Hz.
        app.count_in = Some(CountInState {
            beats_fired: 1,
            beats_total: 4,
            next_beat_at: Instant::now(),
            beat_duration: Duration::from_millis(500),
        });
        assert_eq!(app.tick_interval(), StudioApp::ACTIVE_TICK_INTERVAL);
        app.count_in = None;
        assert_eq!(app.tick_interval(), StudioApp::IDLE_TICK_INTERVAL);

        // Active MIDI record mode runs at 60 Hz.
        app.midi_record_mode = MidiRecordMode::Live;
        assert_eq!(app.tick_interval(), StudioApp::ACTIVE_TICK_INTERVAL);
        app.midi_record_mode = MidiRecordMode::Off;
        assert_eq!(app.tick_interval(), StudioApp::IDLE_TICK_INTERVAL);

        // Open native plugin UI window runs at 60 Hz, returning to idle once closed.
        app.plugin_slots.push(PluginSlotSummary {
            slot_id: 1,
            target: SlotTarget::MasterInsert,
            descriptor: PluginDescriptor {
                id: "test".into(),
                name: "Test".into(),
                vendor: "Test".into(),
                format: PluginFormat::Vst3,
                kind: PluginKind::Effect,
                path: None,
            },
            bypassed: false,
            has_native_ui: true,
            native_ui_open: true,
            params: Vec::new(),
            param_values: Vec::new(),
        });
        assert_eq!(app.tick_interval(), StudioApp::ACTIVE_TICK_INTERVAL);
        app.plugin_slots[0].native_ui_open = false;
        assert_eq!(app.tick_interval(), StudioApp::IDLE_TICK_INTERVAL);
    }

    #[test]
    fn recent_exists_cache_and_selected_note_index_lookup_work_accurately() {
        let (mut app, _) = StudioApp::new(None);
        let dir =
            std::env::temp_dir().join(format!("maac-studio-recent-cache-{}", std::process::id()));
        let _ = std::fs::create_dir_all(&dir);
        let existing = dir.join("exists.maac");
        std::fs::write(&existing, "// test\n").unwrap();
        let missing = dir.join("missing.maac");

        assert!(app.recent_entry_exists(&existing));
        assert!(!app.recent_entry_exists(&missing));
        // Deleting on disk still serves the cached value without re-stat'ing inside view().
        let _ = std::fs::remove_file(&existing);
        assert!(app.recent_entry_exists(&existing));
        let _ = std::fs::remove_dir_all(&dir);

        // Verify O(1) self-validating selected_note lookup stays accurate across index changes.
        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../examples/hello.maac");
        let proj = load_and_compile(&path).expect("compile hello");
        if let Some(note) = proj.notes.last() {
            let target_addr = note.address.clone();
            app.selected_note_address = Some(target_addr.clone());
            // First lookup resolves and caches index; second hits cached index directly.
            assert_eq!(
                app.selected_note(&proj).map(|n| n.address.as_str()),
                Some(target_addr.as_str())
            );
            assert!(app.selected_note_idx.get().is_some());
            assert_eq!(
                app.selected_note(&proj).map(|n| n.address.as_str()),
                Some(target_addr.as_str())
            );
        }
    }
}
