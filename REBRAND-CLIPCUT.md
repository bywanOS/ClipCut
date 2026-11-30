# Rebrand Concat → ClipCut

Repo: `bywanOS/ClipCut`, fork dari `jub0t/concat`, 2.164 file, AGPL-3.0.
Nama repo dan deskripsi sudah ClipCut: "The open-source Clip Cut and Edit videos".

## Temuan pemetaan (30 Nov 2026)

- 25+ crate di `src/crates/` bernama `concat-*`: `concat-core`, `concat-media`, `concat-doc`, `concat-render`, `concat-effects`, `concat-export`, `concat-api`, `concat-server`, `concat-cli`, `concat-host`, `concat-speech`, `concat`, dll.
- Workspace di `src/Cargo.toml`: `members = ["crates/*"]`, `[workspace.dependencies]` berisi semua `concat-* = { path = "crates/concat-*" }`, plus `concat = { path = "crates/concat" }`.
- Binary utama: crate `concat`, `[package] name = "concat"`, `[[bin]] name = "concat"`, deskripsi "Concat, the editor window". Komentar di Cargo.toml: "The product's name is the binary's name".
- CLI: crate `concat-cli`, bin `concat-cli`, deskripsi "Command line driver for the Concat engine".
- README.md: judul "Concat", badge dan link masih ke `jub0t/Concat`, `concatapp.com`, `concat --mcp`, `cargo run -p concat`.
- Aset brand: `assets/brand/concat-*`, `assets/concat-mark-dark.png`, `assets/icons/concat.ico`, `assets/windows/concat.iss` / `concat.wxs`, `android-native/app/src/main/java/app/concat/editor/`.
- UI: Slint di `src/crates/concat/src/` — teks "Concat" tersebar di sana, plus `.claude/skills/run-concat/`.

## Prinsip rename yang aman

1. **Jangan rename semua crate sekaligus lewat edit web.** Itu 2.164 file, `use concat::*`, `concat-*` di Cargo.toml, nama folder, dan test. Satu ganti yang kelewat = build rusak.
2. **Pisah 3 fase.** Fase 1 langsung kelihatan dan aman. Fase 2 ganti binary. Fase 3 rename internal, pakai script + `cargo test` di Windows, bukan edit manual.
3. **Jangan hapus atribusi upstream.** Tetap tulis "Forked from jub0t/concat" di README, dan pertahankan LICENSE AGPL-3.0 + THIRD_PARTY_NOTICES.md.
4. **Jangan ganti dulu:** nama folder `src/crates/concat-*`, nama package internal, `assets/brand/concat-*`, dan package Android `app.concat.editor`, sampai Fase 3 siap di-test.

## Fase 1 — Yang kelihatan (dilakukan sekarang via browser)

- README.md → judul "ClipCut", deskripsi ClipCut, link ke `bywanOS/ClipCut`, `clipcut --mcp`, `cargo run -p clipcut`.
- `src/crates/concat/Cargo.toml` → `[package] name = "clipcut"`, `[[bin]] name = "clipcut"`, deskripsi "ClipCut, the editor window".
- `src/Cargo.toml` → `clipcut = { path = "crates/concat" }` (ganti baris `concat = ...`), dan `[profile.release.package.clipcut]` / `[profile.quick.package.clipcut]` (ganti `package.concat`).
- Alasan aman: tidak ada crate lain yang `use concat::` (crate `concat` adalah app paling atas, dependency mengarah ke bawah, bukan sebaliknya). Cek ulang dengan `cargo test` setelah ini.

## Fase 2 — Binary + CLI (setelah Fase 1 hijau)

- `concat-cli` → `clipcut-cli`, bin `clipcut-cli`, deskripsi "Command line driver for the ClipCut engine".
- `concat --mcp` → `clipcut --mcp`, `concat-cli serve` → `clipcut-cli serve`.
- Windows installer `assets/windows/concat.iss` / `.wxs` → `clipcut.iss` / `.wxs`, dan nama produk di dalamnya.
- Ikon: ganti `assets/icons/concat.ico` dan `assets/concat-mark-dark.png` dengan logo ClipCut kalau sudah ada desainnya (Bywan yang desain).

## Fase 3 — Rename internal penuh (pakai script, di Windows)

- Script: `scripts/rename-to-clipcut.ps1` di scaffold ini.
- Yang dilakukan script (dry-run dulu, cek diff, baru commit):
  - Rename folder `src/crates/concat-*` → `src/crates/clipcut-*`, dan `src/crates/concat` → `src/crates/clipcut` (hati-hati, folder ini juga berisi `concat-clip` baru — jangan rename itu).
  - Ganti di semua `Cargo.toml`: `name = "concat-*"` → `"clipcut-*"`, dan `concat-* = { path = ... }` → `clipcut-*`.
  - Ganti di semua `.rs`: `use concat_::` / `concat-` → `clipcut_::` / `clipcut-`, dan string `"concat"` yang merujuk ke nama app (bukan ke kata kerja "concatenate").
  - Ganti `app.concat.editor` → `app.clipcut.editor` di Android, dan `.claude/skills/run-concat` → `run-clipcut`.
  - Jangan sentuh: kata "concatenate" di komentar, LICENSE, dan file di `models/`.
- Setelah script: `cargo fmt --check && cargo clippy --all-targets && cargo test` di Windows. Kalau ada yang merah, revert commit itu, jangan lanjut.

## Yang tidak diganti

- Lisensi tetap AGPL-3.0-or-later.
- `concat-clip` (modul Auto Clip baru) sudah bernama ClipCut-friendly, jangan rename lagi.
- Model Whisper di `%APPDATA%\Klipku\models` — tidak ada hubungannya dengan nama app.
