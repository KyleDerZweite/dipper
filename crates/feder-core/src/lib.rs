pub mod audio;
pub mod capture;
#[cfg(target_os = "windows")]
mod capture_windows;
pub mod cleanup;
pub mod dictation;
pub mod dictionary;
pub mod journal;
pub mod protocol;
pub mod recognition;
pub mod settings;
pub mod target;
