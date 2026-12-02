//! Auto-cut Klipku untuk fork Concat.
//!
//! Alur: download segmen YouTube -> transkripsi Whisper ->
//! face tracking YuNet -> project Concat 9:16 yang masih bisa diedit.
//!
//! Aturan Concat yang diikuti di sini:
//! - Time pakai Rational di concat-core, bukan f64, saat sudah masuk timeline.
//!   Di modul ini (tracking mentah) f32 masih dipakai seperti Klipku,
//!   konversi ke Rational dilakukan di `project.rs` saat bikin keyframe.
//! - Threads, bukan async. Semua fungsi di sini sync.
//! - Jangan bikin crate ini depend ke UI (Slint/Tauri).

pub mod download;
pub mod face;
pub mod moments;
pub mod project;
pub mod transcribe;

use std::path::PathBuf;

/// Satu permintaan Auto Clip dari dialog di editor.
#[derive(Debug, Clone)]
pub struct AutoClipRequest {
    pub url: String,
    pub start_time: String, // "mm:ss" atau "hh:mm:ss", seperti Klipku
    pub end_time: String,
    pub is_pov: bool,
    /// Smoothing POVTracker, 0.05 = halus / cinematic (default Klipku).
    pub alpha: f32,
    /// Model id selected in Settings > Transcriber, e.g. "small".
    pub whisper_model: String,
    pub channel_name: Option<String>,
    /// Folder project Concat yang akan dibuat.
    pub output_project: PathBuf,
}

/// Progress job, dikirim ke UI / JSON-RPC seperti export job di Concat.
#[derive(Debug, Clone)]
pub struct ClipProgress {
    pub stage: &'static str, // "download" | "transcribe" | "moments" | "track" | "project" | "done" | "error"
    pub progress: f32,       // 0.0 .. 100.0
    pub message: String,
}
