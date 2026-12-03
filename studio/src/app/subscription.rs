//! Global iced event subscriptions (16 ms tick, keyboard shortcuts, musical typing, file drag-and-drop).

use super::*;

impl StudioApp {
    pub fn subscription(&self) -> Subscription<Message> {
        let tick = iced::time::every(Duration::from_millis(16)).map(|_| Message::Tick);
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
