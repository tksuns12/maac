//! Shared pure-Rust workbench services for MaaC Studio and the `MaaC Arranger`
//! VST3/CLAP plugin.
//!
//! Keeps GUI frameworks (`iced`, `egui`) and audio-device/plugin ABIs (`cpal`,
//! `nih-plug`) completely out of the shared logic layer while preventing drift
//! between Studio and Plugin workflows.

pub mod agent;
pub mod code_view;
pub mod listen;
pub mod midi;
pub mod score;
pub mod watcher;
