# clipcut-clip

Auto-cut dari Klipku, di-port buat fork ClipCut.

## Yang di-port 1:1 dari Klipku

- `download.rs` — dari `klipku/src-tauri/src/downloader.rs`. yt-dlp `--download-sections`, retry 3x.
  - Diubah dari tokio async jadi `std::process::Command` sync, mengikuti gaya ClipCut (threads, bukan async).
- `face.rs` — dari `klipku/src-tauri/src/reframe.rs`. `FaceDetector` YuNet ONNX 320x320 via `tract-onnx`, threshold 0.5, + `POVTracker` EMA alpha 0.05.
  - Tidak diubah logikanya, cuma komentar dan nama error.

## Yang sengaja TIDAK di-port mentah

- `renderer.rs` Klipku — jangan render MP4 langsung. Di fork, output tracking adalah daftar keyframe `crop_x(t)`, lalu `clipcut-doc` yang bikin project 9:16. Lihat `../FORK-CONCAT-AUTO-CUT.md`.
- `transcriber.rs` whisper-cli — jangan pakai whisper-cli kalau `clipcut-speech` sudah jalan. Model Bywan itu format Hugging Face folder (`whisper-small/` dan `whisper-turbo/` di `%APPDATA%\Klipku\models`), bukan ggml. Pilih: convert HF → ggml, atau load HF via sherpa-onnx, atau pertahankan transcriber Klipku sebagai fallback.
- UI Tauri Klipku — diganti dialog Slint di crate `clipcut`.

## Config

Lihat `../../config/models.toml`. Path model Bywan sudah diisi di situ.
