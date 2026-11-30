# rename-to-clipcut.ps1 — Fase 3 rebrand, JALANKAN DI WINDOWS, DI CLONE ClipCut
# Dry-run dulu, cek diff, baru commit. Jangan jalankan langsung di GitHub web.
# Usage:
#   .\scripts\rename-to-clipcut.ps1 -DryRun
#   .\scripts\rename-to-clipcut.ps1
param([switch]$DryRun)

$ErrorActionPreference = "Stop"
if (-not (Test-Path "src\Cargo.toml")) { throw "Jalankan dari root repo ClipCut (harus ada src\Cargo.toml)" }

Write-Host "=== ClipCut rename — Fase 3 (internal crates) ===" -ForegroundColor Cyan
Write-Host "DryRun: $DryRun" -ForegroundColor Yellow
Write-Host "JANGAN rename folder src\crates\concat-clip — itu modul baru, sudah benar." -ForegroundColor Yellow

# 1. Rename folder crate, KECUALI concat-clip
Get-ChildItem "src\crates" -Directory | Where-Object {
  $_.Name -like "concat-*" -and $_.Name -ne "concat-clip"
} | ForEach-Object {
  $new = $_.Name -replace "^concat-", "clipcut-"
  Write-Host "Folder: $($_.Name) -> $new"
  if (-not $DryRun) { Rename-Item $_.FullName $new }
}

# Folder app utama: src\crates\concat -> src\crates\clipcut
if (Test-Path "src\crates\concat") {
  Write-Host "Folder: concat -> clipcut"
  if (-not $DryRun) { Rename-Item "src\crates\concat" "clipcut" }
}

# 2. Ganti teks di Cargo.toml dan .rs — HANYA pola yang aman, cek diff sesudahnya
#    - "concat-" di nama package / dependency -> "clipcut-"
#    - "concat_" di use statement Rust -> "clipcut_"
#    - "concat::" -> "clipcut::"
#    JANGAN ganti kata "concatenate" dan jangan sentuh LICENSE / models /
$files = Get-ChildItem -Recurse -Include *.toml,*.rs,*.md,*.slint,*.kt,*.yml,*.yaml -Path src,docs,.github,android-native,scripts -File -ErrorAction SilentlyContinue |
  Where-Object { $_.FullName -notmatch "\\target\\" -and $_.FullName -notmatch "\\concat-clip\\" }

foreach ($f in $files) {
  $text = Get-Content $f.FullName -Raw -ErrorAction SilentlyContinue
  if (-not $text) { continue }
  $orig = $text
  $text = $text -replace "concat-", "clipcut-"
  $text = $text -replace "concat_", "clipcut_"
  $text = $text -replace "concat::", "clipcut::"
  # Nama app saja, bukan kata kerja: "Concat" di awal kalimat / judul -> "ClipCut"
  # (cek diff manual — baris ini paling berisiko, jangan auto-commit tanpa baca diff)
  if ($text -ne $orig) {
    Write-Host "Edit: $($f.FullName)"
    if (-not $DryRun) { Set-Content $f.FullName $text -NoNewline }
  }
}

Write-Host ""
Write-Host "Selesai. Langkah selanjutnya (WAJIB sebelum commit):" -ForegroundColor Cyan
Write-Host "  git status"
Write-Host "  git diff --stat"
Write-Host "  git diff | Select-String -Pattern 'concatenate'  # harus kosong / tidak ada yang rusak"
Write-Host "  cargo fmt --check"
Write-Host "  cargo test"
Write-Host "Kalau ada yang merah, revert: git checkout -- . dan git clean -fd src/crates"
